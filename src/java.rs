//! Java discovery: honor a complete manual selection; recover an incomplete runtime automatically.
use crate::{backend, paths::Paths, progress::Progress};
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;

use std::{
    collections::HashSet,
    env, fs,
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JavaCandidate {
    pub path: PathBuf,
    pub major: u32,
    pub version: String,
}

fn executable_name() -> &'static str {
    if cfg!(windows) { "java.exe" } else { "java" }
}

pub(crate) fn no_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn launch_path(path: &Path) -> PathBuf {
    if cfg!(windows)
        && path
            .file_name()
            .is_some_and(|v| v.to_string_lossy().eq_ignore_ascii_case("java.exe"))
    {
        let windowless = path.with_file_name("javaw.exe");
        if windowless.is_file() {
            return windowless;
        }
    }
    path.to_owned()
}

fn parse_major(text: &str) -> Option<u32> {
    let re = Regex::new(r#"(?i)\bversion\s+"(?:1\.)?(\d{1,3})[.+_"\-]"#).ok()?;
    re.captures(text)?.get(1)?.as_str().parse().ok()
}

pub fn probe(path: &Path) -> Result<JavaCandidate> {
    probe_with_progress(path, &Progress::new())
}

/// Check exactly one JVM, allowing the caller to cancel its version probe.
/// A cancellation only terminates the Child spawned by this invocation.
pub fn probe_with_progress(path: &Path, progress: &Progress) -> Result<JavaCandidate> {
    progress.check()?;
    // Use the same release metadata as the passive catalog before executing
    // anything; a lone java.exe can answer -version without being a runtime.
    let metadata = metadata_candidate(path)?;
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        env::current_dir()?.join(path)
    };
    let console = path.with_file_name(executable_name());
    let mut cmd = Command::new(&console);
    // Files avoid a pipe deadlock if a Windows Java shim leaves a descendant
    // holding stdout/stderr open after its own process has exited.
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout.try_clone()?))
        .stderr(Stdio::from(stderr.try_clone()?));
    no_console(&mut cmd);
    progress.check()?;
    let mut child = cmd
        .spawn()
        .context("Could not start Java to check its version")?;
    let status = wait_for_probe(&mut child, &stdout, &stderr, progress)?;
    progress.check()?;
    if !status.success() {
        bail!("Java version check failed");
    }
    let mut data = Vec::new();
    stderr.seek(SeekFrom::Start(0))?;
    stderr.take(32768).read_to_end(&mut data)?;
    stdout.seek(SeekFrom::Start(0))?;
    stdout.take(32768).read_to_end(&mut data)?;
    let major = parse_major(&String::from_utf8_lossy(&data))
        .ok_or_else(|| anyhow!("Could not identify Java version"))?;
    anyhow::ensure!(
        metadata.major == major,
        "Java executable and release metadata disagree"
    );
    progress.check()?;
    Ok(JavaCandidate {
        path,
        major,
        version: format!("Java {major}"),
    })
}

fn wait_for_probe(
    child: &mut std::process::Child,
    stdout: &fs::File,
    stderr: &fs::File,
    progress: &Progress,
) -> Result<std::process::ExitStatus> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Err(error) = progress.check() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        // If a temporary output handle fails, still reap this child.
        let lengths = (|| -> std::io::Result<_> {
            Ok((stdout.metadata()?.len(), stderr.metadata()?.len()))
        })();
        let (out_len, err_len) = match lengths {
            Ok(lengths) => lengths,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        };
        if out_len > 128 * 1024 || err_len > 128 * 1024 {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Java version check produced too much output");
        }
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(40)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("Java did not respond to its version check");
            }
        }
    }
}

fn fallback_major(version: &str) -> u32 {
    let re = Regex::new(r"^(\d+)\.(\d+)(?:\.(\d+))?").expect("static regex");
    let Some(groups) = re.captures(version) else {
        return 17;
    };
    let number = |index| {
        groups
            .get(index)
            .and_then(|v| v.as_str().parse::<u32>().ok())
            .unwrap_or(0)
    };
    let (major, minor, patch) = (number(1), number(2), number(3));
    if major >= 26 {
        25
    } else if major == 1 && minor <= 16 {
        8
    } else if major == 1 && (minor, patch) >= (20, 5) {
        21
    } else {
        17
    }
}

fn valid_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() < 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn requirements(root: &Path, version: &str) -> (u32, Option<String>) {
    let fallback = fallback_major(version);
    let Ok(manifest) = backend::load_manifest(root, version) else {
        return (fallback, None);
    };
    let info = &manifest["javaVersion"];
    let major = info["majorVersion"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .unwrap_or(fallback);
    let component = info["component"]
        .as_str()
        .filter(|s| valid_component(s))
        .map(str::to_owned);
    (major, component)
}

fn compatible(required: u32, actual: u32) -> bool {
    required == actual || (required == 16 && actual == 17)
}

fn platform() -> &'static str {
    match (env::consts::OS, env::consts::ARCH) {
        ("windows", "aarch64") => "windows-arm64",
        ("windows", "x86") => "windows-x86",
        ("windows", _) => "windows-x64",
        ("macos", "aarch64") => "mac-os-arm64",
        ("macos", _) => "mac-os",
        ("linux", "x86") => "linux-i386",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", _) => "linux",
        _ => "unsupported",
    }
}

fn safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// Missing runtime files are incomplete, while modified existing files are
/// hard errors. Never run a managed Java whose verify-only preflight failed.
fn bundled_ready(root: &Path, component: &str, progress: &Progress) -> Result<bool> {
    if !valid_component(component) {
        return Ok(false);
    }
    let folder = root.join("runtime").join(component).join(platform());
    let marker = folder.join(format!("{component}.sha1"));
    let marker_meta = match fs::symlink_metadata(&marker) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // The simple runtime/<name>/bin layout is explicitly unmanaged.
            // A Mojang platform/component folder without inventory is incomplete.
            return match fs::symlink_metadata(&folder) {
                Ok(_) => Ok(false),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
                Err(e) => Err(e)
                    .context("Automatic repair is disabled; Could not inspect Java runtime folder"),
            };
        }
        Err(e) => {
            return Err(e).context(
                "Automatic repair is disabled; Could not inspect existing Java inventory",
            );
        }
    };
    if !marker_meta.is_file() || marker_meta.file_type().is_symlink() {
        bail!(
            "Automatic repair is disabled; Existing Java inventory is not a regular file; FTX left it unchanged"
        );
    }
    let registry = String::from_utf8(backend::read_file_limited(&marker, 16 * 1024 * 1024)
        .context("Automatic repair is disabled; Could not read existing Java inventory; FTX left it unchanged")?)?;
    if registry.is_empty() {
        bail!(
            "Automatic repair is disabled; existing Java inventory is empty. Back up or move the runtime manually."
        );
    }

    let base = folder.join(component);
    let canonical_base = match base.canonicalize() {
        Ok(p) => Some(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(e)
                .context("Automatic repair is disabled; Could not inspect Java runtime files");
        }
    };
    let mut missing = false;
    let mut registered = HashSet::new();
    for line in registry.lines() {
        progress.check()?;
        let (name, info) = line
            .split_once(" /#// ")
            .ok_or_else(|| anyhow!("Automatic repair is disabled; Existing Java inventory is invalid; FTX left it unchanged"))?;
        let hash = info.split_whitespace().next().ok_or_else(|| {
            anyhow!("Automatic repair is disabled; Existing Java inventory has an invalid checksum; FTX left it unchanged")
        })?;
        let relative = Path::new(name);
        if !safe_relative(relative)
            || hash.len() != 40
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || !registered.insert(relative.to_path_buf())
        {
            bail!(
                "Automatic repair is disabled; Existing Java inventory is invalid; FTX left it unchanged"
            );
        }
        let path = base.join(relative);
        let spec = backend::DownloadSpec {
            sha1: Some(hash.to_ascii_lowercase()),
            ..Default::default()
        };
        if backend::ensure_missing_or_valid(&path, &spec).with_context(|| {
            format!("Automatic repair is disabled; Existing Java runtime file differs; FTX left it unchanged. Back up or move it manually: {}", path.display())
        })? {
            let canonical = path.canonicalize()?;
            if !canonical_base.as_ref().is_some_and(|base| canonical.starts_with(base)) {
                bail!("Automatic repair is disabled; Java runtime file escaped its installation; FTX left it unchanged");
            }
        } else {
            missing = true;
        }
    }
    if registered.is_empty() {
        bail!(
            "Automatic repair is disabled; Existing Java inventory contains no files; FTX left it unchanged"
        );
    }
    let executable = bundled_executable(root, component);
    let relative_executable = executable.strip_prefix(&base)?;
    // Path spelling from Mojang inventory uses forward slashes, Windows Path
    // comparisons may retain its separators. Normalize only for this lookup.
    let in_inventory = |p: &Path| {
        let wanted = p.to_string_lossy().replace('\\', "/");
        registered.iter().any(|r| {
            r.to_string_lossy()
                .replace('\\', "/")
                .eq_ignore_ascii_case(&wanted)
        })
    };
    if !in_inventory(relative_executable) {
        bail!(
            "Automatic repair is disabled; Existing Java inventory omits its expected executable; FTX left it unchanged"
        );
    }
    if cfg!(windows)
        && executable.with_file_name("javaw.exe").is_file()
        && !in_inventory(&relative_executable.with_file_name("javaw.exe"))
    {
        bail!(
            "Automatic repair is disabled; Existing Java windowless executable is not in the inventory; FTX left it unchanged"
        );
    }
    Ok(!missing)
}

fn bundled_executable(root: &Path, component: &str) -> PathBuf {
    let base = root
        .join("runtime")
        .join(component)
        .join(platform())
        .join(component);
    if cfg!(target_os = "macos") {
        base.join("jre.bundle/Contents/Home/bin")
            .join(executable_name())
    } else {
        base.join("bin").join(executable_name())
    }
}

fn children(path: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(path)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_type().ok()?.is_dir().then(|| e.path()))
}

fn scan_dirs(
    root: &Path,
    skip_component: Option<&str>,
    progress: &Progress,
) -> Result<Vec<PathBuf>> {
    let mut directories = Vec::new();
    for dir in children(&root.join("runtime")) {
        progress.check()?;
        let Some(component) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if skip_component == Some(component) {
            continue;
        }
        // Inventory verification is performed on the chosen candidate, not for
        // every unrelated component during directory enumeration.
        if let Some(parent) = bundled_executable(root, component).parent() {
            directories.push(parent.to_path_buf());
        }
        // Unmanaged runtime/<name>/bin is only executable when explicitly selected.
    }
    Ok(directories)
}

fn system_dirs() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(home) = env::var_os("JAVA_HOME") {
        let home = PathBuf::from(home);
        if home.is_absolute() {
            directories.push(home.join("bin"));
            directories.push(home.join("jre").join("bin"));
        }
    }
    // PATH (including cwd/shims) is not authority to execute an unknown Java
    // binary. Respect explicit JAVA_HOME and platform installation roots; other
    // runtimes remain usable via Settings' explicit Java chooser.
    #[cfg(windows)]
    {
        let programs = env::var_os("PROGRAMFILES")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        for vendor in [
            "Java",
            "Eclipse Adoptium",
            "BellSoft",
            "Azul",
            "Amazon Corretto",
            "Microsoft",
        ] {
            directories.extend(children(&programs.join(vendor)).map(|dir| dir.join("bin")));
        }
        if let Some(x86) = env::var_os("PROGRAMFILES(X86)") {
            directories
                .extend(children(&PathBuf::from(x86).join("Java")).map(|dir| dir.join("bin")));
        }
    }
    #[cfg(not(windows))]
    {
        directories.extend(children(Path::new("/usr/lib/jvm")).map(|dir| dir.join("bin")));
        directories.extend(
            children(Path::new("/Library/Java/JavaVirtualMachines"))
                .map(|dir| dir.join("Contents/Home/bin")),
        );
    }
    directories
}

// Both packs and standalone games share the selected library's Java store.
// Discover former default runtimes in place, without copying them.
fn runtime_roots(paths: &Paths, game_root: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for candidate in [
        game_root.to_owned(),
        paths.minecraft.clone(),
        paths.modpacks.join(".runtime"),
        paths.root.join("minecraft_data"),
        paths.root.join("modpacks").join(".runtime"),
    ] {
        if !roots.contains(&candidate) {
            roots.push(candidate);
        }
    }
    roots
}

fn cache_file(paths: &Paths, major: u32) -> PathBuf {
    paths
        .root
        .join("config")
        .join("java-cache")
        .join(format!("{major}.json"))
}

fn read_json_cache<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&backend::read_file_limited(path, 32 * 1024).ok()?).ok()
}

fn read_hint(paths: &Paths, major: u32) -> Option<PathBuf> {
    read_json_cache(&cache_file(paths, major))
}

fn library_history(paths: &Paths) -> PathBuf {
    paths.root.join("config/java-cache/previous-libraries.json")
}

// Only record libraries the user actually selected. Never walk historical
// directories: use them only to validate a single previously discovered path.
pub fn record_library_change(previous: &Paths, next: &Paths) {
    if previous.root != next.root || previous.minecraft == next.minecraft {
        return;
    }
    let file = library_history(next);
    let mut old: Vec<PathBuf> = read_json_cache(&file).unwrap_or_default();
    for root in [
        previous.minecraft.clone(),
        previous.modpacks.join(".runtime"),
    ] {
        if root.is_absolute() {
            old.retain(|item| item != &root);
            old.insert(0, root);
        }
    }
    old.truncate(16);
    let _ = write_json_cache(&file, &old);
}

fn previous_candidate(paths: &Paths, candidate: &Path) -> Option<(PathBuf, String)> {
    let history: Vec<PathBuf> = read_json_cache(&library_history(paths))?;
    for root in history.into_iter().take(16).filter(|r| r.is_absolute()) {
        let Ok(relative) = candidate.strip_prefix(root.join("runtime")) else {
            continue;
        };
        let Some(Component::Normal(first)) = relative.components().next() else {
            continue;
        };
        let Some(component) = first.to_str().filter(|s| valid_component(s)) else {
            continue;
        };
        let console = bundled_executable(&root, component);
        if candidate == console
            || (cfg!(windows) && candidate == console.with_file_name("javaw.exe"))
        {
            return Some((root, component.to_owned()));
        }
    }
    None
}

// This preference cache is advisory. A read-only profile must still be able to
// play; a damaged hint never grants authority to execute an arbitrary path.
fn remember(paths: &Paths, major: u32, path: &Path) -> Result<()> {
    if read_hint(paths, major).as_deref() == Some(path) {
        return Ok(());
    }
    write_json_cache(&cache_file(paths, major), path)
}

fn write_json_cache<T: serde::Serialize + ?Sized>(file: &Path, value: &T) -> Result<()> {
    let folder = file.parent().context("Missing Java cache directory")?;
    backend::safe_destination(file)?;
    fs::create_dir_all(folder)?;
    backend::safe_destination(file)?;
    let mut temp = tempfile::NamedTempFile::new_in(folder)?;
    serde_json::to_writer(temp.as_file_mut(), value)?;
    backend::safe_destination(file)?;
    temp.persist(file)?;
    Ok(())
}

/// Validate a manually chosen executable if it belongs to this launcher's
/// managed cache; external Java installations remain explicitly user-selected.
fn managed_candidate_ready(root: &Path, path: &Path, progress: &Progress) -> Result<bool> {
    let runtime = root.join("runtime");
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        env::current_dir()?.join(path)
    };
    let relative = absolute
        .strip_prefix(&runtime)
        .ok()
        .map(Path::to_owned)
        .or_else(|| {
            let base = runtime.canonicalize().ok()?;
            path.canonicalize()
                .ok()?
                .strip_prefix(base)
                .ok()
                .map(Path::to_owned)
        });
    if let Some(relative) = relative {
        if let Some(Component::Normal(name)) = relative.components().next() {
            if let Some(component) = name.to_str() {
                let expected = bundled_executable(root, component);
                let actual = runtime.join(&relative);
                if expected == actual
                    || (cfg!(windows) && actual == expected.with_file_name("javaw.exe"))
                {
                    return bundled_ready(root, component, progress);
                }
                // Deliberately selected legacy unmanaged Java is allowed only
                // outside the Mojang platform/component inventory tree.
                return Ok(!relative.starts_with(Path::new(component).join(platform())));
            }
        }
    }
    Ok(true)
}

#[derive(Debug)]
struct IncompleteJavaMetadata;
impl std::fmt::Display for IncompleteJavaMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Java installation is missing usable release metadata")
    }
}
impl std::error::Error for IncompleteJavaMetadata {}

/// Catalog checks are read-only. They inspect the standard JDK release file
/// rather than spawning java.exe simply because a user opened the picker.
/// The launch path still verifies the actual executable and required version.
fn metadata_candidate(path: &Path) -> Result<JavaCandidate> {
    ensure_java_name(path)?;
    let console = path.with_file_name(executable_name());
    if !console.is_file() {
        return Err(anyhow!("Missing Java console executable").context(IncompleteJavaMetadata));
    }
    let major = release_major(&console).context(IncompleteJavaMetadata)?;
    Ok(JavaCandidate {
        path: path.into(),
        major,
        version: format!("Java {major}"),
    })
}

fn release_major(console: &Path) -> Result<u32> {
    let home = console
        .parent()
        .and_then(Path::parent)
        .context("Invalid Java home")?;
    let release = home.join("release");
    let parent_release = home
        .file_name()
        .is_some_and(|name| name == "jre")
        .then(|| home.parent().map(|p| p.join("release")))
        .flatten();
    let file = if release.is_file() {
        release
    } else {
        parent_release.context("Missing Java release metadata")?
    };
    let raw = String::from_utf8(backend::read_file_limited(&file, 64 * 1024)?)?;
    let version = raw
        .lines()
        .find_map(|line| line.strip_prefix("JAVA_VERSION="))
        .map(|s| s.trim().trim_matches('"'))
        .context("Missing Java version in metadata")?;
    parse_major(&format!(r#"version "{}""#, version)).context("Unknown Java version in metadata")
}

fn ensure_java_name(path: &Path) -> Result<()> {
    if !path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        matches!(
            n.to_ascii_lowercase().as_str(),
            "java" | "javaw.exe" | "java.exe"
        )
    }) {
        bail!("Not a Java executable");
    }
    match fs::metadata(path) {
        Ok(m) if m.is_file() => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(anyhow!(e).context(IncompleteJavaMetadata))
        }
        Err(error) => Err(error.into()),
        _ => bail!("Not a Java executable"),
    }
}

pub(crate) fn available_for_scan(
    paths: &Paths,
    root: &Path,
    version: &str,
    manual: Option<&str>,
    progress: &Progress,
) -> Result<bool> {
    match find_with_policy(
        paths,
        root,
        version,
        manual,
        progress,
        metadata_candidate,
        false,
    ) {
        Ok(path) => Ok(path.is_some()),
        // Repair belongs to Prepare, never to a background scan.
        Err(error) if error.is::<ManagedJavaUnavailable>() => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn find(
    paths: &Paths,
    root: &Path,
    version: &str,
    manual: Option<&str>,
    progress: &Progress,
) -> Result<Option<PathBuf>> {
    find_with(paths, root, version, manual, progress, |path| {
        probe_with_progress(path, progress)
    })
}

fn find_with(
    paths: &Paths,
    root: &Path,
    version: &str,
    manual: Option<&str>,
    progress: &Progress,
    probe_java: impl Fn(&Path) -> Result<JavaCandidate>,
) -> Result<Option<PathBuf>> {
    find_with_policy(paths, root, version, manual, progress, probe_java, true)
}

#[derive(Debug)]
struct ManagedJavaUnavailable;
impl std::fmt::Display for ManagedJavaUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Managed Java is unavailable; prepare Java to recover it")
    }
}
impl std::error::Error for ManagedJavaUnavailable {}

fn find_with_policy(
    paths: &Paths,
    root: &Path,
    version: &str,
    manual: Option<&str>,
    progress: &Progress,
    probe_java: impl Fn(&Path) -> Result<JavaCandidate>,
    save_hint: bool,
) -> Result<Option<PathBuf>> {
    let mut wanted = requirements(root, version);
    // With no game selected the settings chooser may inspect any complete
    // manual JVM. The real game always supplies its own required major.
    if version.is_empty()
        && let Some(path) = manual
        && let Ok(metadata) = metadata_candidate(Path::new(path))
    {
        wanted.0 = metadata.major;
    }
    find_in_roots(
        paths,
        runtime_roots(paths, root),
        wanted,
        manual,
        progress,
        probe_java,
        save_hint,
    )
}

fn find_in_roots(
    paths: &Paths,
    roots: Vec<PathBuf>,
    (required, component): (u32, Option<String>),
    manual: Option<&str>,
    progress: &Progress,
    probe_java: impl Fn(&Path) -> Result<JavaCandidate>,
    save_hint: bool,
) -> Result<Option<PathBuf>> {
    progress.check()?;
    let verified_path = |candidate: JavaCandidate| {
        if save_hint {
            let _ = remember(paths, required, &candidate.path);
        }
        Some(candidate.path)
    };
    if let Some(manual) = manual {
        let path = Path::new(manual);
        let previous = previous_candidate(paths, path);
        let mut trusted = true;
        for root in roots.iter().chain(previous.as_ref().map(|x| &x.0)) {
            if !managed_candidate_ready(root, path, progress)? {
                // An incomplete managed directory is never executed. Search
                // for a healthy peer or let explicit Prepare repair our store.
                trusted = false;
                break;
            }
        }
        if trusted {
            match probe_java(path) {
                Ok(candidate) => {
                    if !compatible(required, candidate.major) {
                        bail!(
                            "Selected Java {} is incompatible; Java {required} is required",
                            candidate.major
                        );
                    }
                    return Ok(Some(candidate.path));
                }
                // Recover an incomplete selection, not an arbitrary non-Java file,
                // a deliberate incompatible override or a failed integrity check.
                Err(error) if error.is::<IncompleteJavaMetadata>() => progress.check()?,
                Err(error) => return Err(error.context("Selected Java is invalid")),
            }
        }
    }
    let mut first_error = None;
    let mut rejected = HashSet::new();
    let mut ready = |root: &Path, component: &str| -> Result<bool> {
        match bundled_ready(root, component, progress) {
            Ok(true) => return Ok(true),
            Ok(false) => (),
            Err(error) => {
                progress.check()?;
                first_error.get_or_insert(error);
            }
        }
        // Exclude the same broken runtime when reached through JAVA_HOME or
        // a saved previous-library path. Never run it, even to query -version.
        let console = bundled_executable(root, component);
        for exe in [console.clone(), launch_path(&console)] {
            if let Ok(actual) = exe.canonicalize() {
                rejected.insert(actual);
            }
        }
        Ok(false)
    };
    if let Some(component) = &component {
        for root in &roots {
            let path = bundled_executable(root, component);
            if ready(root, component)? && path.is_file() {
                if let Ok(candidate) = probe_java(&launch_path(&path)) {
                    if compatible(required, candidate.major) {
                        return Ok(verified_path(candidate));
                    }
                }
            }
        }
    }
    let hint = read_hint(paths, required);
    if let Some(candidate_path) = hint.as_deref()
        && let Some((prior, component)) = previous_candidate(paths, candidate_path)
        && !roots.contains(&prior)
        && candidate_path.is_file()
        && ready(&prior, &component)?
        && let Ok(candidate) = probe_java(candidate_path)
        && compatible(required, candidate.major)
    {
        return Ok(verified_path(candidate));
    }
    let mut seen = rejected;
    let mut alternate = None;
    let mut directories = Vec::new();
    for root in &roots {
        directories.extend(scan_dirs(root, component.as_deref(), progress)?);
    }
    directories.extend(system_dirs());
    // Only reorder the trusted discovery set. A path present in the cache
    // alone is never executed; version and managed inventory checks still run.
    if let Some(hint) = hint {
        directories.sort_by_key(|d| launch_path(&d.join(executable_name())) != hint);
    }
    for directory in directories {
        progress.check()?;
        let path = directory.join(executable_name());
        let Ok(canonical) = path.canonicalize() else {
            continue;
        };
        if !seen.insert(canonical) {
            continue;
        }
        // A runtime whose registry failed must not sneak back in through PATH.
        let mut allowed = true;
        for root in &roots {
            match managed_candidate_ready(root, &path, progress) {
                Ok(true) => (),
                Ok(false) => {
                    allowed = false;
                    break;
                }
                Err(error) => {
                    progress.check()?;
                    first_error.get_or_insert(error);
                    allowed = false;
                    break;
                }
            }
        }
        if !allowed {
            continue;
        }
        if let Ok(candidate) = probe_java(&launch_path(&path)) {
            if candidate.major == required {
                return Ok(verified_path(candidate));
            }
            if compatible(required, candidate.major) && alternate.is_none() {
                alternate = Some(candidate);
            }
        }
    }
    progress.check()?;
    if let Some(candidate) = alternate {
        return Ok(verified_path(candidate));
    }
    if let Some(error) = first_error {
        return Err(error.context(ManagedJavaUnavailable));
    }
    Ok(None)
}

pub fn ensure(
    paths: &Paths,
    root: &Path,
    version: &str,
    manual: Option<&str>,
    progress: &Progress,
) -> Result<PathBuf> {
    crate::paths::check_java_classpath_path(root)?;
    crate::paths::check_java_classpath_path(&paths.minecraft)?;
    match find(paths, root, version, manual, progress) {
        Ok(Some(path)) => return Ok(path),
        Ok(None) => (),
        Err(error) if error.is::<ManagedJavaUnavailable>() => (),
        Err(error) => return Err(error),
    }
    progress.check()?;
    let (required, component) = requirements(root, version);
    let component = match component {
        Some(c) => c,
        None => backend::runtime_component_for(required, progress)?,
    };
    progress.status(&format!("Downloading Java {required}"));
    let root = &paths.minecraft;
    let path = backend::install_java(root, &component, progress)?;
    progress.check()?;
    if !bundled_ready(root, &component, progress)? {
        bail!("Downloaded Java is incomplete");
    }
    let candidate = probe_with_progress(&launch_path(&path), progress)
        .context("Downloaded Java is incomplete")?;
    if !compatible(required, candidate.major) {
        bail!("Downloaded Java is incomplete or does not satisfy Java {required}");
    }
    let _ = remember(paths, required, &candidate.path);
    Ok(candidate.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_probe_never_attempts_to_start_java() {
        let progress = Progress::new();
        assert!(progress.cancel());
        let error = probe_with_progress(Path::new("missing-java.exe"), &progress).unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    }

    #[test]
    fn cancel_reaps_only_owned_probe_child() {
        const MARKER: &str = "FTX_SYNTHETIC_PROBE_CHILD";
        if std::env::var_os(MARKER).is_some() {
            std::thread::sleep(Duration::from_secs(10));
            return;
        }
        let progress = Progress::new();
        let stdout = tempfile::tempfile().unwrap();
        let stderr = tempfile::tempfile().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "java::tests::cancel_reaps_only_owned_probe_child",
            ])
            .env(MARKER, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout.try_clone().unwrap()))
            .stderr(Stdio::from(stderr.try_clone().unwrap()));
        no_console(&mut command);
        let mut child = command.spawn().unwrap();
        let cancellation = progress.clone();
        let cancel = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancellation.cancel()
        });
        let started = Instant::now();
        let error = wait_for_probe(&mut child, &stdout, &stderr, &progress).unwrap_err();
        assert!(cancel.join().unwrap());
        assert!(error.to_string().contains("cancelled"));
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn catalog_reads_jdk_release_without_starting_executable() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin").join(executable_name());
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, b"not executable").unwrap();
        assert!(metadata_candidate(&bin).is_err());
        fs::write(dir.path().join("release"), "JAVA_VERSION=\"17.0.12\"\n").unwrap();
        assert_eq!(metadata_candidate(&bin).unwrap().major, 17);
        fs::write(dir.path().join("release"), "JAVA_VERSION=unknown").unwrap();
        assert!(metadata_candidate(&bin).is_err());
    }
    #[test]
    fn ui08_missing_release_never_executes_external_or_replaces_it_and_reuses_healthy_java() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().join("ftx"));
        let bad = temp.path().join("external/bin").join(executable_name());
        fs::create_dir_all(bad.parent().unwrap()).unwrap();
        fs::write(&bad, b"external executable").unwrap();
        let progress = Progress::new();
        for release in [None, Some("JAVA_VERSION=unknown")] {
            if let Some(content) = release {
                fs::write(temp.path().join("external/release"), content).unwrap();
            }
            // Identical rejection before any OS process is created.
            assert!(
                metadata_candidate(&bad)
                    .unwrap_err()
                    .is::<IncompleteJavaMetadata>()
            );
            assert!(
                probe_with_progress(&bad, &progress)
                    .unwrap_err()
                    .is::<IncompleteJavaMetadata>()
            );
        }

        let component = "test-runtime";
        let exe = bundled_executable(&paths.minecraft, component);
        let home = exe.parent().unwrap().parent().unwrap();
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"abc").unwrap();
        fs::write(home.join("release"), b"JAVA_VERSION=17.0.12\n").unwrap();
        let platform_folder = paths
            .minecraft
            .join("runtime")
            .join(component)
            .join(platform());
        let rel = |path: &Path| {
            path.strip_prefix(platform_folder.join(component))
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        };
        fs::write(platform_folder.join(format!("{component}.sha1")), format!(
            "{} /#// a9993e364706816aba3e25717850c26c9cd0d89d 0\n{} /#// 47d647a3f05ef44a46543ef761263a5390f99963 0\n",
            rel(&exe), rel(&home.join("release"))
        )).unwrap();
        assert!(
            available_for_scan(&paths, &paths.minecraft, "1.20.4", bad.to_str(), &progress)
                .unwrap()
        );
        assert!(
            !cache_file(&paths, 17).exists(),
            "catalog must stay read-only"
        );

        let missing_external = temp.path().join("removed/bin").join(executable_name());
        let incomplete_managed = bundled_executable(&paths.minecraft, "unready-runtime");
        fs::create_dir_all(incomplete_managed.parent().unwrap()).unwrap();
        fs::write(&incomplete_managed, b"not inventoried").unwrap();
        for selected in [&bad, &missing_external, &incomplete_managed] {
            let result = find_in_roots(
                &paths,
                vec![paths.minecraft.clone()],
                (17, Some(component.into())),
                selected.to_str(),
                &progress,
                |path| {
                    if path == bad || path == missing_external {
                        return probe_with_progress(path, &progress);
                    }
                    assert_eq!(path, exe, "only the healthy inventoried peer may be probed");
                    metadata_candidate(path)
                },
                true,
            )
            .unwrap();
            assert_eq!(result, Some(exe.clone()));
        }
        assert_eq!(read_hint(&paths, 17), Some(exe));
        assert_eq!(fs::read(&bad).unwrap(), b"external executable");
        assert_eq!(
            fs::read_to_string(temp.path().join("external/release")).unwrap(),
            "JAVA_VERSION=unknown"
        );
    }

    #[test]
    fn fallbacks_and_version_detection() {
        for (version, major) in [
            ("1.7.10", 8),
            ("1.16.5", 8),
            ("1.17", 17),
            ("1.20.4", 17),
            ("1.20.5", 21),
            ("1.21.11", 21),
            ("26.1", 25),
            ("25w01a", 17),
        ] {
            assert_eq!(fallback_major(version), major, "{version}");
        }
        assert_eq!(parse_major("java version \"1.8.0_452\""), Some(8));
        assert_eq!(
            parse_major("openjdk version \"21.0.8\" 2025-07-15"),
            Some(21)
        );
        assert!(parse_major("not Java").is_none());
        assert!(compatible(16, 17));
        assert!(!compatible(8, 21));
    }

    #[test]
    fn legacy_java_is_shared_in_place_across_games_and_folder_changes() {
        let temp = tempfile::tempdir().unwrap();
        let mut paths = Paths::new(temp.path().join("stable-data"));
        let component = "test-runtime";
        paths.minecraft = temp.path().join("old-library/minecraft_data");
        paths.modpacks = temp.path().join("old-library/modpacks");
        let legacy = paths.modpacks.join(".runtime");
        let executable = bundled_executable(&legacy, component);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"abc").unwrap();
        let folder = legacy.join("runtime").join(component).join(platform());
        let rel = executable
            .strip_prefix(folder.join(component))
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        fs::write(
            folder.join(format!("{component}.sha1")),
            format!("{rel} /#// a9993e364706816aba3e25717850c26c9cd0d89d 0\n"),
        )
        .unwrap();

        let before = paths.clone();
        let lookup = |p: &Path| -> Result<JavaCandidate> {
            assert_eq!(p, executable);
            Ok(JavaCandidate {
                path: p.into(),
                major: 17,
                version: "Java 17".into(),
            })
        };
        assert_eq!(
            find_with(
                &paths,
                &paths.minecraft,
                "1.20.4",
                None,
                &Progress::new(),
                lookup
            )
            .unwrap(),
            Some(executable.clone())
        );
        paths.minecraft = temp.path().join("new-library/minecraft_data");
        paths.modpacks = temp.path().join("new-library/modpacks");
        record_library_change(&before, &paths);
        for selected in [&paths.minecraft, &paths.modpacks.join(".runtime")] {
            let actual = find_with(&paths, selected, "1.20.4", None, &Progress::new(), |p| {
                assert_eq!(p, executable);
                Ok(JavaCandidate {
                    path: p.into(),
                    major: 17,
                    version: "Java 17".into(),
                })
            })
            .unwrap()
            .unwrap();
            assert_eq!(actual, executable);
            assert_eq!(read_hint(&paths, 17), Some(executable.clone()));
            assert!(!selected.join("runtime").exists());
            assert!(!paths.root.join("java/runtime").exists());
        }
    }

    #[test]
    fn cache_hint_is_not_authority_to_probe_an_unknown_executable() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().join("ftx"));
        let unknown = temp.path().join("unknown").join(executable_name());
        fs::create_dir_all(unknown.parent().unwrap()).unwrap();
        fs::write(&unknown, b"not java").unwrap();
        remember(&paths, 17, &unknown).unwrap();
        let found = find_with(
            &paths,
            &paths.minecraft,
            "1.20.4",
            None,
            &Progress::new(),
            |p| {
                assert_ne!(p, unknown);
                bail!("No suitable test runtime")
            },
        )
        .unwrap();
        assert!(found.is_none());
    }

    #[test]
    fn invalid_manual_is_not_auto_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let progress = Progress::default();
        assert!(
            find(
                &Paths::new(temp.path().into()),
                temp.path(),
                "1.20.5",
                Some("missing-java.exe"),
                &progress
            )
            .is_err()
        );
    }

    #[test]
    fn damaged_preferred_runtime_is_not_probed_and_healthy_peer_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::new(tmp.path().join("isolated"));
        let second = tmp.path().join("other-managed");
        let component = "runtime-x";
        let bad = bundled_executable(&paths.minecraft, component);
        let good = bundled_executable(&second, component);
        for (root, bytes) in [(&paths.minecraft, &b"bad"[..]), (&second, &b"abc"[..])] {
            let exe = bundled_executable(root, component);
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(&exe, bytes).unwrap();
            let folder = root.join("runtime").join(component).join(platform());
            let rel = exe
                .strip_prefix(folder.join(component))
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            fs::write(
                folder.join(format!("{component}.sha1")),
                format!("{rel} /#// a9993e364706816aba3e25717850c26c9cd0d89d 0\n"),
            )
            .unwrap();
        }
        let wanted = || (17, Some(component.to_string()));
        let got = find_in_roots(
            &paths,
            vec![paths.minecraft.clone(), second.clone()],
            wanted(),
            None,
            &Progress::new(),
            |p| {
                assert_eq!(p, good);
                Ok(JavaCandidate {
                    path: p.into(),
                    major: 17,
                    version: "Java 17".into(),
                })
            },
            false,
        )
        .unwrap();
        assert_eq!(got.as_ref(), Some(&good));
        let err = find_in_roots(
            &paths,
            vec![paths.minecraft.clone()],
            wanted(),
            None,
            &Progress::new(),
            |p| {
                assert_ne!(p, bad);
                bail!("test runtime not offered")
            },
            false,
        )
        .unwrap_err();
        assert!(err.is::<ManagedJavaUnavailable>());
        assert_eq!(fs::read(&bad).unwrap(), b"bad");
        assert!(
            !paths.root.join("config").exists(),
            "scan must not repair or save"
        );
    }

    #[test]
    fn empty_runtime_registry_is_blocked_without_overwrite() {
        let temp = tempfile::tempdir().unwrap();
        let component = "test-runtime";
        let folder = temp.path().join("runtime").join(component).join(platform());
        fs::create_dir_all(&folder).unwrap();
        let marker = folder.join(format!("{component}.sha1"));
        fs::write(&marker, "").unwrap();
        let error = bundled_ready(temp.path(), component, &Progress::default())
            .expect_err("existing empty inventory must not be repaired");
        assert!(
            error
                .to_string()
                .starts_with("Automatic repair is disabled;")
        );
        assert!(fs::read(&marker).unwrap().is_empty());
    }
    #[test]
    fn modified_managed_java_is_reported_not_repaired() {
        let temp = tempfile::tempdir().unwrap();
        let name = "test-runtime";
        let folder = temp.path().join("runtime").join(name).join(platform());
        let base = folder.join(name);
        let executable = bundled_executable(temp.path(), name);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        let existing = b"modified java binary";
        fs::write(&executable, existing).unwrap();
        let file_name = executable
            .strip_prefix(&base)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        fs::write(
            folder.join(format!("{name}.sha1")),
            format!("{file_name} /#// 0000000000000000000000000000000000000000 0\n"),
        )
        .unwrap();
        assert!(bundled_ready(temp.path(), name, &Progress::new()).is_err());
        assert_eq!(fs::read(&executable).unwrap(), existing);
        assert!(managed_candidate_ready(temp.path(), &executable, &Progress::new()).is_err());
    }
}
