//! Construct Minecraft's argument vector and supervise the spawned Java process.
use crate::{
    auth::{self, ElySession},
    backend,
    config::Config,
    java,
    progress::{GameCloseState, Progress},
};
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant, SystemTime},
};

/// Intentionally no Debug implementation: game arguments may include a session token.
pub struct LaunchCommand {
    executable: PathBuf,
    args: Vec<String>,
    authenticated: bool,
}

fn valid_nickname(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn safe_id(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':', '\0'])
}

fn argument_list(value: &Value, features: &HashMap<String, bool>) -> Result<Vec<String>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let group = value
        .as_array()
        .ok_or_else(|| anyhow!("Malformed game arguments"))?;
    let mut args = Vec::new();
    for item in group {
        if let Some(arg) = item.as_str() {
            args.push(arg.to_owned());
            continue;
        }
        if !item.is_object() {
            bail!("Malformed conditional game argument");
        }
        if !backend::rules_allow(&item["rules"], features)?
            || !backend::rules_allow(&item["compatibilityRules"], features)?
        {
            continue;
        }
        if let Some(arg) = item["value"].as_str() {
            args.push(arg.to_owned());
        } else if let Some(values) = item["value"].as_array() {
            for arg in values {
                args.push(
                    arg.as_str()
                        .ok_or_else(|| anyhow!("Malformed conditional game argument"))?
                        .to_owned(),
                );
            }
        } else {
            bail!("Malformed conditional game argument");
        }
    }
    Ok(args)
}

fn legacy_args(text: &str) -> Result<Vec<String>> {
    // Split the manifest's argument string, not the shell's syntax. Expansion happens afterward.
    let mut args = Vec::new();
    let mut token = String::new();
    let mut quote = None;
    let mut active = false;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => {
                quote = None;
                active = true;
            }
            Some(_) => token.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                active = true;
            }
            None if c.is_whitespace() => {
                if active {
                    args.push(std::mem::take(&mut token));
                    active = false;
                }
            }
            None => {
                token.push(c);
                active = true;
            }
        }
    }
    if quote.is_some() {
        bail!("Malformed quoted legacy game argument");
    }
    if active {
        args.push(token);
    }
    Ok(args)
}

fn expand(arg: &str, replacements: &HashMap<&str, String>) -> Result<String> {
    let re = Regex::new(r"\$\{([^}]+)\}").expect("static regex");
    let mut result = String::new();
    let mut last = 0;
    for capture in re.captures_iter(arg) {
        let whole = capture.get(0).unwrap();
        let key = capture.get(1).unwrap().as_str();
        let value = replacements
            .get(key)
            .ok_or_else(|| anyhow!("Unsupported Minecraft argument placeholder"))?;
        result.push_str(&arg[last..whole.start()]);
        result.push_str(value);
        last = whole.end();
    }
    result.push_str(&arg[last..]);
    if result.contains("${") || result.contains('\0') {
        bail!("Unresolved or invalid Minecraft argument");
    }
    Ok(result)
}

/// Forge/NeoForge's bootstrap module path must ignore the actual inherited client JAR.
fn expand_jvm_arg(
    raw: &str,
    replacements: &HashMap<&str, String>,
    version: &str,
    jar: &str,
) -> Result<String> {
    let mut expanded = expand(raw, replacements)?;
    let canonical_forge = version
        .strip_prefix(jar)
        .and_then(|suffix| suffix.strip_prefix("-forge-"))
        .is_some_and(|release| !release.is_empty());
    if (version.starts_with("neoforge-") || canonical_forge)
        && jar != version
        && raw
            .strip_prefix("-DignoreList=")
            .is_some_and(|v| v.split(',').any(|s| s == "${version_name}.jar"))
    {
        let client = format!("{jar}.jar");
        let list = expanded.strip_prefix("-DignoreList=").unwrap_or("");
        if !list.split(',').any(|s| s == client) {
            expanded.push(',');
            expanded.push_str(&client);
        }
    }
    Ok(expanded)
}

fn without_xbox(args: Vec<String>) -> Vec<String> {
    let mut result = Vec::new();
    let mut items = args.into_iter();
    while let Some(arg) = items.next() {
        if matches!(arg.as_str(), "--xuid" | "--clientId") {
            items.next();
        } else if !arg.starts_with("--xuid=") && !arg.starts_with("--clientId=") {
            result.push(arg);
        }
    }
    result
}

fn classpath_text(paths: &[PathBuf]) -> Result<String> {
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut entries = Vec::new();
    for path in paths {
        crate::paths::check_java_classpath_path(path)?;
        let text = path
            .to_str()
            .ok_or_else(|| anyhow!("Invalid classpath encoding"))?;
        if text.contains('\0') {
            bail!("Invalid classpath entry");
        }
        entries.push(text);
    }
    if entries.is_empty() {
        bail!("Minecraft classpath is empty");
    }
    Ok(entries.join(sep))
}

/// Pure command construction from an installed manifest. An authenticated caller
/// passes a preverified auth library path; this function does not download files.
pub fn build_command(
    root: &Path,
    version: &str,
    game_dir: &Path,
    java_path: &Path,
    config: &Config,
    session: Option<&ElySession>,
    agent: Option<&Path>,
) -> Result<LaunchCommand> {
    crate::paths::check_java_classpath_path(root)?;
    if !safe_id(version) {
        bail!("Invalid Minecraft version");
    }
    crate::paths::check_java_classpath_path(&root.join("versions").join(version))?;
    if session.is_none() && !valid_nickname(&config.nickname) {
        bail!("Nickname must contain 1–16 Latin letters, digits or underscores");
    }
    if config.ram_mb == 0 {
        bail!("Invalid memory allocation");
    }
    let manifest = backend::load_manifest(root, version)?;
    let cp = classpath_text(&backend::classpath(root, version, &manifest)?)?;
    let natives = backend::natives_dir(root, version)?;
    let main_class = manifest["mainClass"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace) && !s.starts_with('-'))
        .ok_or_else(|| anyhow!("Missing Minecraft main class"))?;
    let asset_id = manifest["assets"]
        .as_str()
        .or_else(|| manifest["assetIndex"]["id"].as_str())
        .unwrap_or("legacy");
    if !safe_id(asset_id) {
        bail!("Invalid asset index");
    }
    let (player, uuid, token, user_type) = match session {
        Some(s) => (
            s.username.clone(),
            s.uuid.clone(),
            s.access_token().to_owned(),
            "mojang",
        ),
        None => (
            config.nickname.clone(),
            auth::offline_uuid(&config.nickname),
            "0".to_owned(),
            "legacy",
        ),
    };
    let jar = manifest["jar"].as_str().unwrap_or(version);
    if !safe_id(jar) {
        bail!("Invalid client jar ID");
    }

    let replacements = HashMap::from([
        ("auth_player_name", player),
        ("version_name", version.to_owned()),
        ("game_directory", game_dir.to_string_lossy().into_owned()),
        (
            "assets_root",
            root.join("assets").to_string_lossy().into_owned(),
        ),
        (
            "game_assets",
            root.join("assets")
                .join("virtual")
                .join(asset_id)
                .to_string_lossy()
                .into_owned(),
        ),
        ("assets_index_name", asset_id.to_owned()),
        ("auth_uuid", uuid.clone()),
        ("auth_access_token", token.clone()),
        ("auth_session", format!("token:{token}:{uuid}")),
        ("user_properties", "{}".to_owned()),
        ("profile_properties", "{}".to_owned()),
        ("user_type", user_type.to_owned()),
        (
            "version_type",
            manifest["type"].as_str().unwrap_or("release").to_owned(),
        ),
        ("natives_directory", natives.to_string_lossy().into_owned()),
        ("launcher_name", "FTX".to_owned()),
        ("launcher_version", crate::VERSION.to_owned()),
        ("classpath", cp.clone()),
        (
            "classpath_separator",
            if cfg!(windows) { ";" } else { ":" }.to_owned(),
        ),
        (
            "library_directory",
            root.join("libraries").to_string_lossy().into_owned(),
        ),
        (
            "primary_jar",
            root.join("versions")
                .join(jar)
                .join(format!("{jar}.jar"))
                .to_string_lossy()
                .into_owned(),
        ),
    ]);

    let features = HashMap::from([
        ("is_demo_user".into(), false),
        ("has_custom_resolution".into(), false),
        ("has_quick_plays_support".into(), false),
        ("is_quick_play_singleplayer".into(), false),
        ("is_quick_play_multiplayer".into(), false),
        ("is_quick_play_realms".into(), false),
    ]);
    let mut args = Vec::new();
    if session.is_some() {
        let agent = agent.ok_or_else(|| anyhow!("Ely.by auth library is missing"))?;
        args.push(format!(
            "-javaagent:{}=https://authserver.ely.by/api/authlib-injector",
            agent.display()
        ));
    }
    args.push(format!("-Xmx{}M", config.ram_mb));
    let jvm = argument_list(&manifest["arguments"]["jvm"], &features)?;
    let mut jvm = jvm
        .iter()
        .map(|s| expand_jvm_arg(s, &replacements, version, jar))
        .collect::<Result<Vec<_>>>()?;
    if session.is_some() {
        // Pinned authlib-injector 1.2.8 can log its transformed arguments.
        // Disable its own disk log, and do not enable verbose/authlib tracing
        // from imported/loader JVM options. Game logging remains intact.
        jvm.retain(|a| {
            a != "-Dauthlibinjector.debug" && !a.starts_with("-Dauthlibinjector.debug=")
        });
        jvm.push("-Dauthlibinjector.noLogFile".to_owned());
    }
    if !jvm.iter().any(|a| a.starts_with("-Djava.library.path=")) {
        jvm.push(format!("-Djava.library.path={}", natives.display()));
    }
    if !jvm
        .iter()
        .any(|a| a.starts_with("-Dminecraft.launcher.brand="))
    {
        jvm.push("-Dminecraft.launcher.brand=FTX".to_owned());
    }
    if !jvm
        .iter()
        .any(|a| a.starts_with("-Dminecraft.launcher.version="))
    {
        jvm.push(format!("-Dminecraft.launcher.version={}", crate::VERSION));
    }
    if !jvm.iter().any(|a| {
        matches!(a.as_str(), "-cp" | "-classpath" | "--class-path")
            || a.starts_with("--class-path=")
    }) {
        jvm.push("-cp".to_owned());
        jvm.push(cp);
    }
    args.extend(jvm);
    // Mojang's pinned log configuration is a Java argument separate from arguments.jvm.
    let logging = &manifest["logging"]["client"];
    if let Some(argument) = logging["argument"].as_str() {
        let id = logging["file"]["id"]
            .as_str()
            .filter(|s| safe_id(s))
            .ok_or_else(|| anyhow!("Invalid Minecraft logging config"))?;
        let path = root.join("assets").join("log_configs").join(id);
        let mut log_replacements = replacements.clone();
        log_replacements.insert("path", path.to_string_lossy().into_owned());
        args.push(expand(argument, &log_replacements)?);
    }
    args.push(main_class.to_owned());

    let game = if manifest["arguments"]["game"].is_array() {
        argument_list(&manifest["arguments"]["game"], &features)?
    } else if let Some(legacy) = manifest["minecraftArguments"].as_str() {
        legacy_args(legacy)?
    } else {
        bail!("Missing Minecraft game arguments");
    };
    let game = without_xbox(game);
    let mut game = game
        .iter()
        .map(|s| expand(s, &replacements))
        .collect::<Result<Vec<_>>>()?;
    if session.is_some() {
        if !game.iter().any(|a| a == "--accessToken") || !game.iter().any(|a| a == "--uuid") {
            bail!("This Minecraft version does not support Ely.by authentication");
        }
        if let Some(pos) = game.iter().position(|a| a == "--userType") {
            let value = game
                .get_mut(pos + 1)
                .ok_or_else(|| anyhow!("Malformed user type argument"))?;
            *value = "mojang".to_owned();
        }
    }
    args.extend(game);
    Ok(LaunchCommand {
        executable: java_path.to_owned(),
        args,
        authenticated: session.is_some(),
    })
}

#[derive(Debug)]
pub struct GameExit {
    pub code: Option<i32>,
    pub log: Option<PathBuf>,
    reason: Option<&'static str>,
}
impl std::fmt::Display for GameExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code {
            Some(code) => write!(f, "Minecraft exited with code {code}")?,
            None => f.write_str("Minecraft terminated unexpectedly")?,
        }
        if let Some(reason) = self.reason {
            write!(f, ". {reason}")?;
        }
        Ok(())
    }
}
impl std::error::Error for GameExit {}

fn log_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    backend::safe_destination(path).ok()?;
    let meta = fs::metadata(path).ok()?;
    meta.is_file()
        .then_some((meta.modified().ok()?, meta.len()))
}

fn diagnosis(path: &Path) -> Option<&'static str> {
    // Only show known diagnostics, never raw game log content (chat can be private).
    backend::safe_destination(path).ok()?;
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(65536))).ok()?;
    let mut bytes = Vec::new();
    file.take(65536).read_to_end(&mut bytes).ok()?;
    let tail = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    for (marker, reason) in [
        (
            "outofmemoryerror",
            "Minecraft ran out of memory. Check the RAM setting.",
        ),
        (
            "java.lang.module.resolutionexception",
            "Conflicting Java modules prevented Minecraft from starting.",
        ),
        (
            "unsupportedclassversionerror",
            "The Java version is not compatible.",
        ),
        (
            "glfw error",
            "Graphics initialization failed. Check the graphics driver.",
        ),
        (
            "noclassdeffounderror",
            "A game library is missing or incompatible.",
        ),
    ] {
        if tail.contains(marker) {
            return Some(reason);
        }
    }
    None
}

const GAME_POLL_INTERVAL: Duration = Duration::from_millis(100);
const CLOSE_RETRY_INTERVAL: Duration = Duration::from_millis(250);
const CLOSE_WINDOW_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_EXIT_NOTICE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseAttempt {
    Posted,
    NoWindow,
    Unsupported,
}

/// The worker polls only while the game's own Child is live. A pending request
/// may wait for a game window, but a delivered request is never automatically
/// posted again. A long-running game gives the user an explicit retry option.
#[derive(Default)]
struct CloseSupervisor {
    pending_since: Option<Instant>,
    next_attempt: Option<Instant>,
    sent_since: Option<Instant>,
}

impl CloseSupervisor {
    fn poll(
        &mut self,
        state: GameCloseState,
        now: Instant,
        attempt: impl FnOnce() -> CloseAttempt,
    ) -> Option<GameCloseState> {
        match state {
            GameCloseState::Pending => {
                self.sent_since = None;
                let since = *self.pending_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= CLOSE_WINDOW_TIMEOUT {
                    *self = Self::default();
                    return Some(GameCloseState::Unavailable);
                }
                if self.next_attempt.is_some_and(|next| now < next) {
                    return None;
                }
                self.next_attempt = Some(now + CLOSE_RETRY_INTERVAL);
                match attempt() {
                    CloseAttempt::Posted => {
                        self.pending_since = None;
                        self.next_attempt = None;
                        self.sent_since = Some(now);
                        Some(GameCloseState::Sent)
                    }
                    CloseAttempt::NoWindow => None,
                    CloseAttempt::Unsupported => {
                        *self = Self::default();
                        Some(GameCloseState::Unsupported)
                    }
                }
            }
            GameCloseState::Sent => {
                self.pending_since = None;
                self.next_attempt = None;
                let since = *self.sent_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= CLOSE_EXIT_NOTICE_TIMEOUT {
                    *self = Self::default();
                    Some(GameCloseState::StillRunning)
                } else {
                    None
                }
            }
            _ => {
                *self = Self::default();
                None
            }
        }
    }
}

#[cfg(windows)]
fn post_game_close(child: &Child) -> CloseAttempt {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::{HANDLE, HWND, LPARAM, WAIT_TIMEOUT},
        System::Threading::WaitForSingleObject,
        UI::WindowsAndMessaging::{
            EnumWindows, GA_ROOT, GetAncestor, GetWindowThreadProcessId, IsWindowVisible,
            PostMessageW, WM_CLOSE,
        },
    };
    use windows_sys::core::BOOL;

    struct TrackedChild {
        handle: HANDLE,
        pid: u32,
        posted: bool,
    }

    // EnumWindows visits top-level HWNDs synchronously. The callback never
    // signals a window unless its owner PID is exactly the retained, live
    // process handle's PID; no process search or termination by name is used.
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: EnumWindows receives a live pointer to this stack value and
        // invokes the callback synchronously, on this worker thread.
        let tracked = unsafe { &mut *(data as *mut TrackedChild) };
        if hwnd.is_null() || unsafe { WaitForSingleObject(tracked.handle, 0) } != WAIT_TIMEOUT {
            return 1;
        }
        let mut owner = 0;
        if unsafe { GetWindowThreadProcessId(hwnd, &mut owner) } == 0
            || owner != tracked.pid
            || unsafe { IsWindowVisible(hwnd) } == 0
            || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd
        {
            return 1;
        }

        // Recheck liveness and the precise HWND's ownership immediately before
        // posting. Retaining Child also retains the original process object.
        let mut current_owner = 0;
        if unsafe { WaitForSingleObject(tracked.handle, 0) } == WAIT_TIMEOUT
            && unsafe { IsWindowVisible(hwnd) } != 0
            && unsafe { GetWindowThreadProcessId(hwnd, &mut current_owner) } != 0
            && current_owner == tracked.pid
            && unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } != 0
        {
            tracked.posted = true;
        }
        1
    }

    // Borrow the handle from the exact Child returned by Command::spawn.
    // Do not duplicate, reopen, close or terminate a process by PID.
    let mut tracked = TrackedChild {
        handle: child.as_raw_handle() as HANDLE,
        pid: child.id(),
        posted: false,
    };
    if tracked.handle.is_null() || tracked.pid == 0 {
        return CloseAttempt::Unsupported;
    }
    if unsafe { WaitForSingleObject(tracked.handle, 0) } != WAIT_TIMEOUT {
        return CloseAttempt::NoWindow;
    }
    // SAFETY: the handle is borrowed from Child for the duration of this call;
    // the callback pointer and TrackedChild context remain valid throughout the
    // synchronous enumeration. WM_CLOSE is asynchronous and not a forced kill.
    unsafe { EnumWindows(Some(visit), (&mut tracked as *mut TrackedChild) as LPARAM) };
    if tracked.posted {
        CloseAttempt::Posted
    } else {
        CloseAttempt::NoWindow
    }
}

#[cfg(not(windows))]
fn post_game_close(_child: &Child) -> CloseAttempt {
    // No generic process termination is substituted for graceful window close.
    CloseAttempt::Unsupported
}

fn wait_for_game(child: &mut Child, progress: &Progress) -> std::io::Result<ExitStatus> {
    let mut close = CloseSupervisor::default();
    loop {
        // A natural exit is always authoritative, including while a close
        // request is pending. The Child is retained for the whole wait.
        if let Some(exit) = child.try_wait()? {
            return Ok(exit);
        }
        if let Some(next) = close.poll(progress.game_close_state(), Instant::now(), || {
            post_game_close(child)
        }) {
            progress.finish_game_close_request(next);
        }
        std::thread::sleep(GAME_POLL_INTERVAL);
    }
}

fn game_process(command: &LaunchCommand, folder: &Path) -> Command {
    let mut process = Command::new(&command.executable);
    process
        .args(&command.args)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if command.authenticated {
        // These variables can insert options that re-enable authlib's secret
        // tracing or emit other diagnostics. Change only this child environment,
        // never the user's environment or offline Minecraft launches.
        for name in ["JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS"] {
            process.env_remove(name);
        }
    }
    java::no_console(&mut process);
    process
}

pub fn run_game(
    command: LaunchCommand,
    folder: &Path,
    progress: &Progress,
    on_start: impl FnOnce(),
) -> Result<()> {
    check_game_dir_path(folder)?;
    let log = folder.join("logs").join("latest.log");
    let previous = log_stamp(&log);
    // Do not attach Command/args to errors. They contain session credentials.
    let mut child = game_process(&command, folder)
        .spawn()
        .map_err(|_| anyhow!("Could not start Java"))?;
    // Drop the launch arguments (including the access token) before waiting for the game.
    drop(command);
    progress.mark_game_started();
    on_start();
    let result = wait_for_game(&mut child, progress);
    progress.mark_game_exited();
    let exit = result.context("Could not wait for Minecraft")?;
    if !exit.success() {
        let current = log_stamp(&log);
        let log = if current.is_some() && current != previous {
            Some(log)
        } else {
            None
        };
        let reason = log.as_deref().and_then(diagnosis);
        return Err(GameExit {
            code: exit.code(),
            log,
            reason,
        }
        .into());
    }
    Ok(())
}

fn check_game_dir_path(folder: &Path) -> Result<()> {
    if folder
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        bail!("Invalid game directory");
    }
    backend::safe_destination(folder)
}

fn prepare_game_directory(root: &Path, version: &str, folder: &Path) -> Result<()> {
    // Validate every existing ancestor before following is_dir, including for
    // a pre-existing vanilla profile. Never write through links or junctions.
    check_game_dir_path(folder)?;
    if folder.is_dir() {
        return Ok(());
    }
    // Shared/separate profiles may be created when played for the first time.
    // Do not recreate a vanished modpack/world folder as an empty game.
    if folder != root && folder != root.join("profiles").join(version) {
        bail!("Selected game directory is missing");
    }
    fs::create_dir_all(folder)?;
    check_game_dir_path(folder)
}

/// Resolve each resource parent without following an escaping directory or
/// creating anything during the verify-only pass.
fn resource_parent(
    resources: &Path,
    relative: &Path,
    canonical_game: &Path,
    create: bool,
) -> Result<PathBuf> {
    let mut directories = vec![resources.to_owned()];
    let mut path = resources.to_owned();
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            path.push(component.as_os_str());
            directories.push(path.clone());
        }
    }
    for directory in directories {
        backend::no_link(&directory)?;
        match fs::symlink_metadata(&directory) {
            Ok(meta) => {
                if !meta.is_dir()
                    || meta.file_type().is_symlink()
                    || !directory.canonicalize()?.starts_with(canonical_game)
                {
                    bail!(
                        "Automatic repair is disabled; Resource directory escapes the game or is not a regular directory; FTX left it unchanged"
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    fs::create_dir(&directory)?;
                    if !directory.canonicalize()?.starts_with(canonical_game) {
                        bail!("Resource directory escapes the selected game");
                    }
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path)
}

/// Legacy mapped resources are immutable copies of verified game assets.
/// Preflight the complete list, then publish only genuinely missing files.
/// Existing modified player resources are never replaced or silently ignored.
fn materialize_resources(
    root: &Path,
    version: &str,
    game_dir: &Path,
    progress: &Progress,
) -> Result<()> {
    let manifest = backend::load_manifest(root, version)?;
    let Some(id) = manifest["assets"]
        .as_str()
        .or_else(|| manifest["assetIndex"]["id"].as_str())
    else {
        return Ok(());
    };
    if !safe_id(id) {
        bail!("Invalid Minecraft asset index");
    }
    let index = root
        .join("assets")
        .join("indexes")
        .join(format!("{id}.json"));
    if !index.is_file() {
        return Ok(());
    }
    let index: Value =
        serde_json::from_slice(&backend::read_file_limited(&index, 64 * 1024 * 1024)?)?;
    if index["map_to_resources"].as_bool() != Some(true) {
        return Ok(());
    }
    let assets = index["objects"]
        .as_object()
        .ok_or_else(|| anyhow!("Invalid Minecraft asset index"))?;
    let canonical_game = game_dir.canonicalize()?;
    let virtual_dir = root.join("assets").join("virtual").join(id);
    let canonical_virtual = virtual_dir.canonicalize()?;
    let resources = game_dir.join("resources");
    progress.status("Checking legacy game resources");

    let mut missing = Vec::new();
    for (name, item) in assets {
        progress.check()?;
        let relative = Path::new(name);
        if name.contains(['\\', ':', '\0'])
            || name
                .split('/')
                .any(|part| part.is_empty() || matches!(part, "." | ".."))
            || !relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            bail!("Unsafe legacy asset path");
        }
        let hash = item["hash"]
            .as_str()
            .filter(|hash| hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| anyhow!("Invalid legacy resource checksum"))?;
        let size = item["size"]
            .as_u64()
            .ok_or_else(|| anyhow!("Invalid legacy resource size"))?;
        let spec = backend::DownloadSpec {
            size: Some(size),
            sha1: Some(hash.to_ascii_lowercase()),
            ..Default::default()
        };
        let source = virtual_dir.join(relative);
        if !source.canonicalize()?.starts_with(&canonical_virtual)
            || !backend::ensure_missing_or_valid(&source, &spec)?
        {
            bail!("Verified legacy asset source is missing or unsafe");
        }

        resource_parent(&resources, relative, &canonical_game, false)?;
        let target = resources.join(relative);
        if !backend::ensure_missing_or_valid(&target, &spec).with_context(|| format!(
            "Automatic repair is disabled; Existing game resource differs; FTX left it unchanged. Back up or move it manually: {}",
            target.display()
        ))? {
            missing.push((source, relative.to_owned(), target, spec));
        }
    }

    progress.status("Installing missing legacy game resources");
    for (source, relative, target, spec) in missing {
        progress.check()?;
        if backend::ensure_missing_or_valid(&target, &spec)? {
            continue;
        }
        let parent = resource_parent(&resources, &relative, &canonical_game, true)?;
        let mut temp = tempfile::NamedTempFile::new_in(&parent)?;
        let source = fs::File::open(source)?;
        let expected_size = spec.size.unwrap_or_default();
        std::io::copy(
            &mut source.take(expected_size.saturating_add(1)),
            temp.as_file_mut(),
        )?;
        temp.as_file().sync_all()?;
        if !backend::ensure_missing_or_valid(temp.path(), &spec)? {
            bail!("Legacy resource copy is incomplete");
        }
        progress.check()?;
        if let Err(error) = temp.persist_noclobber(&target) {
            if error.error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error.error.into());
            }
            // A simultaneous writer may only win if it published the verified copy.
            if !backend::ensure_missing_or_valid(&target, &spec)? {
                bail!(
                    "Automatic repair is disabled; Legacy resource changed during preparation; FTX left it unchanged"
                );
            }
        }
    }
    Ok(())
}

pub fn play(
    paths: &crate::paths::Paths,
    root: &Path,
    version: &str,
    game_dir: &Path,
    config: &Config,
    session: Option<ElySession>,
    progress: &Progress,
    on_session: impl FnOnce(ElySession),
    on_start: impl FnOnce(),
) -> Result<()> {
    crate::paths::check_java_classpath_path(root)?;
    crate::paths::check_java_classpath_path(&root.join("versions").join(version))?;
    progress.check()?;
    progress.status("Checking Minecraft");
    if !backend::is_ready(root, version, progress)? {
        bail!("Installation incomplete. Prepare the game and try again.");
    }
    progress.check()?;
    progress.status("Checking Java");
    let manual = if config.java_mode == "manual" {
        Some(config.java_path.as_str())
    } else {
        None
    };
    let java = java::find(paths, root, version, manual, progress)?
        .ok_or_else(|| anyhow!("Compatible Java is missing. Install Java before playing."))?;

    let active = if config.account_mode == "ely" {
        let session = session.ok_or_else(|| anyhow!("Sign in to Ely.by before playing"))?;
        progress.check()?;
        progress.status("Checking Ely.by session");
        let refreshed = auth::refresh(&session)?;
        on_session(refreshed.clone());
        Some(refreshed)
    } else {
        None
    };
    progress.check()?;
    let agent = if active.is_some() {
        Some(auth::ensure_agent(root, progress)?)
    } else {
        None
    };
    let command = build_command(
        root,
        version,
        game_dir,
        &java,
        config,
        active.as_ref(),
        agent.as_deref(),
    )?;
    drop(active);
    prepare_game_directory(root, version, game_dir)?;
    materialize_resources(root, version, game_dir, progress)?;
    progress.begin_launch()?;
    run_game(command, game_dir, progress, on_start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn graceful_close_waits_for_window_and_bounds_lookup() {
        let start = Instant::now();
        let mut close = CloseSupervisor::default();
        let mut attempts = 0;
        assert_eq!(
            close.poll(GameCloseState::Pending, start, || {
                attempts += 1;
                CloseAttempt::NoWindow
            }),
            None
        );
        assert_eq!(
            close.poll(
                GameCloseState::Pending,
                start + Duration::from_millis(100),
                || panic!("lookup must be throttled"),
            ),
            None
        );
        assert_eq!(
            close.poll(
                GameCloseState::Pending,
                start + CLOSE_WINDOW_TIMEOUT,
                || panic!("no more lookup after timeout"),
            ),
            Some(GameCloseState::Unavailable)
        );
        assert_eq!(attempts, 1);
    }

    #[test]
    fn graceful_close_does_not_repost_until_explicit_retry() {
        let start = Instant::now();
        let mut close = CloseSupervisor::default();
        let mut posted = 0;
        assert_eq!(
            close.poll(GameCloseState::Pending, start, || {
                posted += 1;
                CloseAttempt::Posted
            }),
            Some(GameCloseState::Sent)
        );
        assert_eq!(
            close.poll(
                GameCloseState::Sent,
                start + Duration::from_secs(1),
                || panic!("sent request must not be posted again"),
            ),
            None
        );
        assert_eq!(
            close.poll(
                GameCloseState::Sent,
                start + CLOSE_EXIT_NOTICE_TIMEOUT,
                || panic!("timeout must not issue another close"),
            ),
            Some(GameCloseState::StillRunning)
        );
        assert_eq!(posted, 1);
        assert_eq!(
            close.poll(
                GameCloseState::StillRunning,
                start + CLOSE_EXIT_NOTICE_TIMEOUT + Duration::from_secs(1),
                || panic!("recoverable state requires explicit retry"),
            ),
            None
        );
        assert_eq!(
            close.poll(
                GameCloseState::Pending,
                start + CLOSE_EXIT_NOTICE_TIMEOUT + Duration::from_secs(2),
                || {
                    posted += 1;
                    CloseAttempt::Posted
                },
            ),
            Some(GameCloseState::Sent)
        );
        assert_eq!(posted, 2);
    }

    #[test]
    fn graceful_close_reports_unsupported_without_retrying() {
        let mut close = CloseSupervisor::default();
        let start = Instant::now();
        assert_eq!(
            close.poll(GameCloseState::Pending, start, || CloseAttempt::Unsupported),
            Some(GameCloseState::Unsupported)
        );
        assert_eq!(
            close.poll(
                GameCloseState::Unsupported,
                start + Duration::from_secs(1),
                || panic!("unsupported platform must not substitute a signal or kill"),
            ),
            None
        );
    }

    fn fixture(root: &Path, version: &str, modern: bool) {
        fixture_with_jvm_option(root, version, modern, None);
    }

    fn fixture_with_jvm_option(root: &Path, version: &str, modern: bool, extra_jvm: Option<&str>) {
        let dir = root.join("versions").join(version);
        fs::create_dir_all(&dir).unwrap();
        let mut data = json!({
            "id":version, "type":"release","mainClass":"net.minecraft.client.main.Main", "libraries":[],
            "assets":"legacy","downloads":{"client":{"size":1,"sha1":"0000000000000000000000000000000000000000","url":"https://example.invalid/client.jar"}}
        });
        if modern {
            data["arguments"] = json!({
                "jvm":["-Djava.library.path=${natives_directory}", "-cp", "${classpath}", {"rules":[{"action":"allow","features":{"has_custom_resolution":true}}],"value":"-Dtest.denied=true"}],
                "game":["--username","${auth_player_name}","--gameDir","${game_directory}","--accessToken","${auth_access_token}","--uuid","${auth_uuid}","--xuid","${auth_xuid}","--clientId","${clientid}"]
            });
        } else {
            data["minecraftArguments"] = json!(
                "--username ${auth_player_name} --gameDir ${game_directory} --session ${auth_session}"
            );
        }
        if let Some(extra) = extra_jvm {
            data["arguments"]["jvm"]
                .as_array_mut()
                .unwrap()
                .push(json!(extra));
        }
        fs::write(
            dir.join(format!("{version}.json")),
            serde_json::to_vec(&data).unwrap(),
        )
        .unwrap();
        backend::attest_fixture(root, version, &data);
        fs::write(dir.join(format!("{version}.jar")), b"x").unwrap();
    }

    #[test]
    fn incompatible_root_is_rejected_before_manifest_loading() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join(if cfg!(windows) {
            "Games;FTX"
        } else {
            "Games:FTX"
        });
        let result = build_command(
            &bad,
            "test",
            &bad,
            Path::new("java"),
            &Config::default(),
            None,
            None,
        );
        let Err(error) = result else {
            panic!("classpath cannot include the separator");
        };
        assert!(error.to_string().contains("classpath entries"));
        assert!(!bad.exists());
    }

    #[test]
    fn authenticated_command_disables_authlib_disk_log_and_debug_output() {
        // Deliberately synthetic credentials, never a saved user session.
        let session: ElySession = serde_json::from_value(json!({
            "username":"Test", "uuid":"a01e3843e5213998958af459800e4d11",
            "access_token":"synthetic-session-secret", "client_token":"synthetic-client-secret"
        }))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        fixture_with_jvm_option(
            dir.path(),
            "test",
            true,
            Some("-Dauthlibinjector.debug=verbose,authlib"),
        );
        let env_names = ["JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS"];
        let parent_before = env_names.map(std::env::var_os);
        let command = build_command(
            dir.path(),
            "test",
            dir.path(),
            &dir.path().join("synthetic-missing-java.exe"),
            &Config::default(),
            Some(&session),
            Some(&dir.path().join("synthetic-agent.jar")),
        )
        .unwrap();
        assert!(
            command
                .args
                .iter()
                .any(|arg| arg == "-Dauthlibinjector.noLogFile")
        );
        assert!(
            !command
                .args
                .iter()
                .any(|arg| arg.starts_with("-Dauthlibinjector.debug"))
        );
        assert!(
            command
                .args
                .windows(2)
                .any(|pair| pair == ["--accessToken", "synthetic-session-secret"])
        );
        assert!(
            !command
                .args
                .iter()
                .any(|arg| arg.contains("synthetic-client-secret"))
        );
        assert!(!dir.path().join("authlib-injector.log").exists());
        let process = game_process(&command, dir.path());
        for key in env_names {
            assert!(
                process
                    .get_envs()
                    .any(|(name, value)| name == key && value.is_none())
            );
        }
        // Attempting to spawn an absent executable exercises the actual launch
        // error, never a real JVM or a real Ely.by account.
        let error = run_game(command, dir.path(), &Progress::new(), || {
            panic!("must not launch")
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "Could not start Java");
        let diagnostic = format!("{error:#} {error:?}");
        assert!(!diagnostic.contains("synthetic-session-secret"));
        assert!(!diagnostic.contains("synthetic-client-secret"));
        assert!(!diagnostic.contains("--accessToken"));
        assert!(parent_before == env_names.map(std::env::var_os));
    }

    #[test]
    fn known_diagnosis_never_includes_raw_game_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("latest.log");
        fs::write(
            &log,
            b"synthetic-session-secret\nNoClassDefFoundError: synthetic-other-secret",
        )
        .unwrap();
        let error = GameExit {
            code: Some(1),
            log: Some(log.clone()),
            reason: diagnosis(&log),
        };
        assert!(error.to_string().contains("game library"));
        assert!(!format!("{error:?} {error}").contains("synthetic-session-secret"));
        assert!(!format!("{error:?} {error}").contains("synthetic-other-secret"));
        assert_eq!(
            fs::read(&log).unwrap(),
            b"synthetic-session-secret\nNoClassDefFoundError: synthetic-other-secret"
        );
    }

    #[test]
    fn modern_command_has_classpath_ram_and_profiles_without_xbox_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Игры FTX");
        fixture(&root, "test", true);
        let config = Config::default();
        let profile = root.join("profiles").join("test");
        let command = build_command(
            &root,
            "test",
            &profile,
            Path::new("java.exe"),
            &config,
            None,
            None,
        )
        .unwrap();
        assert_eq!(command.executable, Path::new("java.exe"));
        assert!(
            command
                .args
                .windows(2)
                .any(|pair| pair[0] == "-cp" && pair[1].contains("Игры FTX"))
        );

        assert!(
            command
                .args
                .contains(&format!("-Dminecraft.launcher.version={}", crate::VERSION))
        );
        assert!(
            !game_process(&command, dir.path())
                .get_envs()
                .any(|(name, _)| name == "JAVA_TOOL_OPTIONS")
        );
        let index = command.args.iter().position(|s| s == "--gameDir").unwrap();
        assert_eq!(command.args[index + 1], profile.to_string_lossy());
        assert!(
            command
                .args
                .iter()
                .any(|s| s == &format!("-Xmx{}M", config.ram_mb))
        );
        assert!(!command.args.iter().any(|s| s.contains("${")
            || s == "--xuid"
            || s == "--clientId"
            || s == "-Dtest.denied=true"));
        assert!(!profile.exists());
    }

    #[test]
    fn inherited_forge_and_neoforge_commands_ignore_client_jar_only_in_bootstrap_list() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (game, version, expected_ignore) in [
            ("1.18.2", "1.18.2-forge-40.3.12", true),
            ("1.20.1", "1.20.1-forge-47.4.20", true),
            ("1.20.4", "1.20.4-forge-49.2.13", true),
            ("1.20.4", "neoforge-20.4.253", true),
            ("1.21.1", "neoforge-21.1.268", true),
            ("1.20.4", "custom-1.20.4-forge-49.2.13", false),
            ("1.20.4", "1.20.4-forge-", false),
            ("1.20.4", "fabric-loader-0.20.1-1.20.4", false),
        ] {
            fixture(root, game, true);
            let folder = root.join("versions").join(version);
            fs::create_dir_all(&folder).unwrap();
            let manifest = json!({
                "id": version, "inheritsFrom": game,
                "arguments": {
                    "jvm": ["-DignoreList=loader,${version_name}.jar", "-Dprofile=${version_name}"],
                    "game": ["--version", "${version_name}"]
                }, "libraries": []
            });
            fs::write(
                folder.join(format!("{version}.json")),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            backend::attest_fixture(root, version, &manifest);
            let command = build_command(
                root,
                version,
                root,
                Path::new("java"),
                &Config::default(),
                None,
                None,
            )
            .unwrap();
            let expected = if expected_ignore {
                format!("-DignoreList=loader,{version}.jar,{game}.jar")
            } else {
                format!("-DignoreList=loader,{version}.jar")
            };
            assert!(command.args.contains(&expected));
            assert!(command.args.contains(&format!("-Dprofile={version}")));
            assert!(
                command
                    .args
                    .windows(2)
                    .any(|p| p[0] == "--version" && p[1] == version)
            );
        }
    }

    #[test]
    fn forge_bootstrap_does_not_add_duplicate_or_invent_ignore_list() {
        for (game, id) in [
            ("1.20.4", "neoforge-xx"),
            ("1.18.2", "1.18.2-forge-40.3.12"),
        ] {
            let map = HashMap::from([("version_name", id.to_owned())]);
            let raw = format!("-DignoreList={game}.jar,${{version_name}}.jar");
            let expected = format!("-DignoreList={game}.jar,{id}.jar");
            assert_eq!(expand_jvm_arg(&raw, &map, id, game).unwrap(), expected);
            for (raw, expected) in [
                ("-DignoreList=loader", "-DignoreList=loader".to_string()),
                (
                    "-DignoreList=prefix-${version_name}.jar",
                    format!("-DignoreList=prefix-{id}.jar"),
                ),
                (
                    "-Danother=${version_name}.jar",
                    format!("-Danother={id}.jar"),
                ),
            ] {
                assert_eq!(expand_jvm_arg(raw, &map, id, game).unwrap(), expected);
            }
            assert_eq!(
                expand_jvm_arg("-DignoreList=${version_name}.jar", &map, id, id).unwrap(),
                format!("-DignoreList={id}.jar")
            );
        }
    }

    #[test]
    #[cfg(any(windows, unix))]
    fn existing_game_directory_through_a_link_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("library");
        let real = tmp.path().join("another-profile");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(real.join("profile")).unwrap();
        let link = root.join("profiles");
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_dir(&real, &link);
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&real, &link);
        #[cfg(windows)]
        if created
            .as_ref()
            .is_err_and(|e| e.raw_os_error() == Some(1314))
        {
            return; // account lacks Windows symlink creation privilege
        }
        created.unwrap();
        assert!(link.join("profile").is_dir());
        assert!(prepare_game_directory(&root, "profile", &link.join("profile")).is_err());
    }

    #[test]
    fn existing_game_directory_with_parent_traversal_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();
        let alias = root.join("..").join("data");
        assert!(alias.is_dir());
        assert!(prepare_game_directory(&root, "test", &alias).is_err());
    }

    #[test]
    fn legacy_command_has_jvm_defaults_and_session_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path(), "test", false);
        let mut config = Config::default();
        config.nickname = "Player".into();
        let command = build_command(
            dir.path(),
            "test",
            dir.path(),
            Path::new("java"),
            &config,
            None,
            None,
        )
        .unwrap();
        assert!(command.args.iter().any(|a| a == "-cp"));
        assert!(
            command
                .args
                .iter()
                .any(|a| a == "token:0:a01e3843-e521-3998-958a-f459800e4d11")
        );
        assert!(
            command
                .args
                .iter()
                .any(|a| a.starts_with("-Djava.library.path="))
        );
    }

    #[test]
    fn outdated_game_folder_is_not_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("vanished").join("world");
        assert!(prepare_game_directory(dir.path(), "test", &gone).is_err());
        assert!(!gone.exists());
    }

    #[test]
    fn game_log_diagnostic_does_not_expose_private_content() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("latest.log");
        fs::write(&log, "private chat\njava.lang.OutOfMemoryError").unwrap();
        assert_eq!(
            diagnosis(&log),
            Some("Minecraft ran out of memory. Check the RAM setting.")
        );
    }

    #[test]
    fn edited_legacy_resources_are_not_replaced_or_silently_accepted() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fixture(root, "test", true);
        let game_dir = root.join("game");
        let resources = game_dir.join("resources");
        let existing = resources.join("edited.txt");
        fs::create_dir_all(&resources).unwrap();
        fs::write(&existing, b"player's edited resource").unwrap();
        let virtual_dir = root.join("assets").join("virtual").join("legacy");
        fs::create_dir_all(&virtual_dir).unwrap();
        fs::write(virtual_dir.join("edited.txt"), b"hello").unwrap();
        fs::write(virtual_dir.join("a-missing.txt"), b"hello").unwrap();
        let indexes = root.join("assets").join("indexes");
        fs::create_dir_all(&indexes).unwrap();
        let hash = "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d";
        fs::write(
            indexes.join("legacy.json"),
            serde_json::to_vec(&json!({
                "map_to_resources": true,
                "objects": {
                    "edited.txt": {"hash":hash,"size":5},
                    "a-missing.txt": {"hash":hash,"size":5}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let error = materialize_resources(root, "test", &game_dir, &Progress::new())
            .expect_err("modified resources must not be repaired");
        assert!(
            error
                .to_string()
                .starts_with("Automatic repair is disabled;")
        );
        assert_eq!(fs::read(&existing).unwrap(), b"player's edited resource");
        assert!(!resources.join("a-missing.txt").exists());
    }
}
