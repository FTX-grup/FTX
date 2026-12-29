use crate::paths::Paths;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
#[cfg(not(windows))]
use std::io::ErrorKind;
#[cfg(any(not(windows), test))]
use std::io::Write;
#[cfg(not(windows))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Custom library location; config and account state stay in the app directory.
    pub install_root: Option<PathBuf>,
    pub language: String,
    pub nickname: String,
    pub account_mode: String,
    pub last_version: String,
    pub show_snapshots: bool,
    pub show_installed_only: bool,
    pub java_mode: String,
    pub java_path: String,
    pub ram_auto: bool,
    pub ram_mb: u32,
    pub profiles: HashMap<String, String>,
    /// Base for optimistic three-way merges; never stored in the human-readable JSON.
    /// A checkpoint has no checkpoint of its own, so clones remain bounded.
    #[serde(skip)]
    #[doc(hidden)]
    pub observed: Option<Arc<Config>>,
}

impl PartialEq for Config {
    fn eq(&self, rhs: &Self) -> bool {
        self.install_root == rhs.install_root
            && self.language == rhs.language
            && self.nickname == rhs.nickname
            && self.account_mode == rhs.account_mode
            && self.last_version == rhs.last_version
            && self.show_snapshots == rhs.show_snapshots
            && self.show_installed_only == rhs.show_installed_only
            && self.java_mode == rhs.java_mode
            && self.java_path == rhs.java_path
            && self.ram_auto == rhs.ram_auto
            && self.ram_mb == rhs.ram_mb
            && self.profiles == rhs.profiles
    }
}
impl Eq for Config {}

#[derive(Debug)]
pub(crate) struct SettingsBusy;
impl std::fmt::Display for SettingsBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Launcher settings are busy; retry when the other operation finishes")
    }
}
impl std::error::Error for SettingsBusy {}

#[derive(Debug)]
pub(crate) struct SettingsConflict(&'static str);
impl std::fmt::Display for SettingsConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Settings changed in another window ({}); reopen settings and retry",
            self.0
        )
    }
}
impl std::error::Error for SettingsConflict {}

/// Equal concurrent edits are idempotent. Never silently choose either side of
/// a conflicting edit; unrelated edits apply on top of the latest disk value.
fn merge_field<T: PartialEq + Clone>(
    base: &T,
    edited: &T,
    live: &T,
    name: &'static str,
) -> Result<T> {
    if edited == base || edited == live {
        Ok(live.clone())
    } else if live == base {
        Ok(edited.clone())
    } else {
        Err(SettingsConflict(name).into())
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            install_root: None,
            language: "ru".into(),
            nickname: "Player".into(),
            account_mode: "offline".into(),
            last_version: String::new(),
            show_snapshots: false,
            show_installed_only: false,
            java_mode: "auto".into(),
            java_path: String::new(),
            ram_auto: true,
            ram_mb: ram_limits().default_mb,
            profiles: HashMap::new(),
            observed: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RamLimits {
    pub total_mb: Option<u32>,
    pub default_mb: u32,
    pub minimum_mb: u32,
    pub maximum_mb: u32,
}

impl RamLimits {
    pub fn new(total_mb: Option<u32>) -> Self {
        let total_mb = total_mb.filter(|n| *n > 0);
        let default_mb = total_mb.map(|n| (n / 2).max(1)).unwrap_or(4096);
        let minimum_mb = default_mb.min(1024);
        let maximum_mb = total_mb
            .map(|n| default_mb.max(n.saturating_sub(1024) / 512 * 512))
            .unwrap_or(16384);
        Self {
            total_mb,
            default_mb,
            minimum_mb,
            maximum_mb,
        }
    }

    pub fn clamp(&self, mb: u32) -> u32 {
        if mb == self.default_mb {
            return mb;
        }
        if mb <= self.minimum_mb {
            return self.minimum_mb;
        }
        if mb >= self.maximum_mb {
            return self.maximum_mb;
        }
        // Use the Python launcher's round-to-even 512 MiB slider increments.
        let whole = mb / 512;
        let rem = mb % 512;
        let rounded = whole + u32::from(rem > 256 || (rem == 256 && whole % 2 != 0));
        (rounded * 512).clamp(self.minimum_mb, self.maximum_mb)
    }
}

static RAM_LIMITS: LazyLock<RamLimits> = LazyLock::new(|| RamLimits::new(installed_ram_mb()));

pub fn ram_limits() -> RamLimits {
    *RAM_LIMITS
}

pub fn installed_ram_mb() -> Option<u32> {
    #[cfg(windows)]
    {
        let mut kb = 0u64;
        // The destination pointer lives for the duration of this synchronous call.
        let ok = unsafe {
            windows_sys::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory(
                &mut kb,
            )
        };
        (ok != 0 && kb >= 1024).then(|| (kb / 1024).min(u64::from(u32::MAX)) as u32)
    }
    #[cfg(target_os = "linux")]
    {
        let contents = fs::read_to_string("/proc/meminfo").ok()?;
        let kb = contents.lines().find_map(|line| {
            line.strip_prefix("MemTotal:")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })?;
        (kb >= 1024).then(|| (kb / 1024).min(u64::from(u32::MAX)) as u32)
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        None
    }
}

#[cfg(windows)]
mod guard;
#[cfg(windows)]
pub(crate) use guard::dpapi as dpapi_scoped;

fn parse_object(data: &[u8]) -> Result<Map<String, Value>> {
    let data = data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(data);
    let value: Value = serde_json::from_slice(data)
        .context("Launcher configuration is damaged; its file was not altered")?;
    match value {
        Value::Object(object) => Ok(object),
        _ => bail!("Launcher configuration is damaged; its file was not altered"),
    }
}

#[cfg(not(windows))]
fn read_object(path: &Path) -> Result<Option<Map<String, Value>>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Cannot read launcher configuration"),
    };
    Ok(Some(parse_object(&data)?))
}

pub(crate) fn lock_config(paths: &Paths) -> Result<fs::File> {
    let parent = paths
        .config
        .parent()
        .context("Configuration path has no parent")?;
    #[cfg(windows)]
    {
        guard::check_directory(&paths.root)?;
        guard::check_directory(parent)?;
    }
    fs::create_dir_all(parent).context("Cannot create launcher configuration directory")?;
    let lock_path = parent.join(".lock");
    #[cfg(windows)]
    {
        guard::check_directory(&paths.root)?;
        guard::check_directory(parent)?;
        guard::check_regular_file(&lock_path)?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .context("Cannot open launcher configuration lock")?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(SettingsBusy.into()),
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(e).context("Cannot lock launcher configuration");
        }
    }
    Ok(lock)
}

/// The launcher owns this handle while its window is running. Dropping it
/// stops the background Windows configuration guard.
pub(crate) struct ConfigWatcher {
    #[cfg(windows)]
    _watch: guard::Watch,
}

impl Config {
    pub(crate) fn watch(
        paths: &Paths,
        on_error: impl Fn() + Send + 'static,
    ) -> Result<ConfigWatcher> {
        #[cfg(windows)]
        {
            Ok(ConfigWatcher {
                _watch: guard::Watch::start(paths.clone(), on_error)?,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (paths, on_error);
            Ok(ConfigWatcher {})
        }
    }

    pub fn validate_nickname(nickname: &str) -> Result<()> {
        if !(1..=16).contains(&nickname.len())
            || !nickname
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            bail!("Nickname must be 1–16 characters: A–Z, a–z, 0–9 or _");
        }
        Ok(())
    }

    pub fn ram_limits() -> RamLimits {
        ram_limits()
    }

    pub fn load(paths: &Paths) -> Result<Self> {
        #[cfg(windows)]
        let object = guard::load(paths)?;
        #[cfg(not(windows))]
        let object = read_object(&paths.config)?;
        Ok(Self::from_optional_object(paths, object)?.checkpoint())
    }

    /// Caller holds the settings lock while loading the corresponding account state.
    pub(crate) fn load_locked(paths: &Paths) -> Result<Self> {
        #[cfg(windows)]
        let object = guard::load_locked(paths)?;
        #[cfg(not(windows))]
        let object = read_object(&paths.config)?;
        Ok(Self::from_optional_object(paths, object)?.checkpoint())
    }

    fn from_optional_object(paths: &Paths, object: Option<Map<String, Value>>) -> Result<Self> {
        let config = match object {
            Some(mut raw) => {
                let root = match raw.remove("install_root") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(PathBuf::from(s)),
                    Some(_) => bail!("Invalid library folder setting; settings were not changed"),
                };
                let mut cfg = Self::from_object(raw);
                cfg.install_root = root;
                cfg
            }
            None => Self::default(),
        };
        paths.with_install_root(config.install_root.as_deref())?;
        Ok(config)
    }

    fn from_object(mut raw: Map<String, Value>) -> Self {
        let mut config = Self::default();
        for (key, field) in [
            ("language", &mut config.language),
            ("nickname", &mut config.nickname),
            ("account_mode", &mut config.account_mode),
            ("last_version", &mut config.last_version),
            ("java_mode", &mut config.java_mode),
            ("java_path", &mut config.java_path),
        ] {
            if let Some(Value::String(s)) = raw.remove(key) {
                *field = s;
            }
        }
        let read_bool = |v: Option<Value>| match v {
            Some(Value::Bool(true)) => true,
            Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
            _ => false,
        };
        config.show_snapshots = read_bool(raw.remove("show_snapshots"));
        config.show_installed_only = read_bool(raw.remove("show_installed_only"));
        let mb = match raw.remove("ram_mb") {
            Some(Value::Number(n)) => n.as_u64().unwrap_or_default(),
            Some(Value::String(s)) => s.parse::<u64>().unwrap_or_default(),
            _ => 0,
        }
        .min(u64::from(u32::MAX)) as u32;
        config.ram_auto = mb == 0
            || match raw.remove("ram_auto") {
                Some(Value::Bool(true)) => true,
                None => mb == 4096, // legacy Python preference, when RAM auto did not exist
                _ => false,
            };
        config.ram_mb = mb;
        if let Some(Value::Object(profiles)) = raw.remove("profiles") {
            config.profiles = profiles
                .into_iter()
                .filter_map(|(version, mode)| {
                    let mode = mode.as_str()?;
                    (mode == "shared" || mode == "separate").then(|| (version, mode.to_owned()))
                })
                .collect();
        }
        config.normalized()
    }

    pub fn normalized(mut self) -> Self {
        if !matches!(self.language.as_str(), "en" | "ru") {
            self.language = "ru".into();
        }
        if Self::validate_nickname(&self.nickname).is_err() {
            self.nickname = "Player".into();
        }
        if self.account_mode != "ely" {
            self.account_mode = "offline".into();
        }
        if self.java_mode != "manual" || self.java_path.trim().is_empty() {
            self.java_mode = "auto".into();
            self.java_path.clear();
        }
        self.profiles
            .retain(|_, mode| matches!(mode.as_str(), "shared" | "separate"));
        let limits = ram_limits();
        if self.ram_auto || self.ram_mb == 0 {
            self.ram_auto = true;
            self.ram_mb = limits.default_mb;
        } else {
            self.ram_mb = limits.clamp(self.ram_mb);
        }
        self
    }

    fn checkpoint(mut self) -> Self {
        self.observed = None;
        self.observed = Some(Arc::new(self.clone()));
        self
    }

    fn merge_onto(&self, live: Self) -> Result<Self> {
        let default = Self::default();
        let base = self.observed.as_deref().unwrap_or(&default);
        let edited = self.clone().normalized();
        let mut out = live.clone();
        macro_rules! field {
            ($key:ident) => {
                out.$key = merge_field(&base.$key, &edited.$key, &live.$key, stringify!($key))?
            };
        }
        field!(language);
        field!(nickname);
        field!(account_mode);
        field!(last_version);
        field!(install_root);
        field!(show_snapshots);
        field!(show_installed_only);
        (out.java_mode, out.java_path) = merge_field(
            &(base.java_mode.clone(), base.java_path.clone()),
            &(edited.java_mode, edited.java_path),
            &(live.java_mode, live.java_path),
            "java",
        )?;
        (out.ram_auto, out.ram_mb) = merge_field(
            &(base.ram_auto, base.ram_mb),
            &(edited.ram_auto, edited.ram_mb),
            &(live.ram_auto, live.ram_mb),
            "memory",
        )?;
        for key in base
            .profiles
            .keys()
            .chain(edited.profiles.keys())
            .collect::<HashSet<_>>()
        {
            let mode = merge_field(
                &base.profiles.get(key),
                &edited.profiles.get(key),
                &live.profiles.get(key),
                "profile",
            )?;
            match mode {
                Some(value) => {
                    out.profiles.insert(key.clone(), value.clone());
                }
                None => {
                    out.profiles.remove(key);
                }
            }
        }
        Ok(out)
    }

    /// Apply only the caller's changes, preserving unrelated concurrent and unknown settings.
    pub fn save(&mut self, paths: &Paths) -> Result<()> {
        let _lock = lock_config(paths)?;
        self.save_locked(paths)
    }

    // For callers that also update state associated with this configuration under the same lock.
    pub(crate) fn save_locked(&mut self, paths: &Paths) -> Result<()> {
        self.save_checked_locked(paths, |_| Ok(()))
    }

    pub(crate) fn save_checked_locked(
        &mut self,
        paths: &Paths,
        before_commit: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<()> {
        Self::validate_nickname(&self.nickname)?;
        paths.with_install_root(self.install_root.as_deref())?;
        #[cfg(windows)]
        let mut object = guard::load_locked(paths)?.unwrap_or_default();
        #[cfg(not(windows))]
        let mut object = read_object(&paths.config)?.unwrap_or_default();
        let live = Self::from_optional_object(paths, Some(object.clone()))?;
        let previous_root = live.install_root.clone();
        let merged = self.merge_onto(live)?;
        // An older incompatible path remains readable so Settings can correct
        // it. Reject any newly chosen location before committing preferences.
        if merged.install_root != previous_root {
            let chosen = paths.with_install_root(merged.install_root.as_deref())?;
            crate::paths::check_java_classpath_path(chosen.install_root())?;
        }
        before_commit(&merged)?;
        let Value::Object(known) = serde_json::to_value(&merged)? else {
            bail!("Cannot encode launcher configuration");
        };
        object.extend(known);
        let mut data = serde_json::to_vec_pretty(&object)?;
        data.push(b'\n');
        #[cfg(windows)]
        {
            guard::commit_locked(paths, &data)?;
        }
        #[cfg(not(windows))]
        {
            let parent = paths
                .config
                .parent()
                .context("Configuration path has no parent")?;
            let mut temporary = tempfile::NamedTempFile::new_in(parent)
                .context("Cannot create temporary settings file")?;
            temporary.write_all(&data)?;
            temporary.as_file().sync_all()?;
            temporary
                .persist(&paths.config)
                .context("Cannot replace launcher configuration")?;
        }
        *self = merged.checkpoint();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_writers_in_two_processes_preserve_library_language_and_account() {
        use std::process::Command;
        use std::time::{Duration, Instant};
        const VAR: &str = "FTX_TEST_STALE_WRITER_FIXTURE";
        fn wait_file(p: &std::path::Path) {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !p.is_file() {
                assert!(Instant::now() < deadline, "timed out waiting for test peer");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        if let Ok(directory) = std::env::var(VAR) {
            let root = PathBuf::from(directory);
            // Only act inside a fresh test fixture initialized by the parent test.
            assert!(root.starts_with(std::env::temp_dir()) && root.join("test-fixture").is_file());
            let paths = Paths::new(root.join("data"));
            let mut stale = Config::load(&paths).unwrap();
            fs::write(root.join("ready"), b"").unwrap();
            wait_file(&root.join("continue"));
            stale.nickname = "SecondPlayer".into();
            stale.save(&paths).unwrap();
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("data"));
        let mut first = Config::default();
        first.save(&paths).unwrap();
        fs::write(dir.path().join("test-fixture"), b"").unwrap();
        let mut child=Command::new(std::env::current_exe().unwrap())
            .args(["--exact","config::tests::concurrent_writers_in_two_processes_preserve_library_language_and_account","--nocapture"])
            .env(VAR,dir.path()).spawn().unwrap();
        wait_file(&dir.path().join("ready"));
        let chosen = dir.path().join("library");
        fs::create_dir(&chosen).unwrap();
        first.install_root = Some(chosen.clone());
        first.language = "en".into();
        first.save(&paths).unwrap();
        fs::write(dir.path().join("continue"), b"").unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let passed = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status.success();
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(passed);
        let stored = Config::load(&paths).unwrap();
        assert_eq!(stored.nickname, "SecondPlayer");
        assert_eq!(stored.language, "en");
        assert_eq!(stored.install_root, Some(chosen));
    }

    #[test]
    fn stale_writers_merge_fields_and_profile_keys_but_conflicts_do_not_commit() {
        let d = tempfile::tempdir().unwrap();
        let p = Paths::new(d.path().into());
        let mut a = Config::load(&p).unwrap();
        let mut b = Config::load(&p).unwrap();
        a.language = "en".into();
        a.profiles.insert("one".into(), "shared".into());
        a.save(&p).unwrap();
        b.nickname = "QAPlayer".into();
        b.profiles.insert("two".into(), "separate".into());
        b.save(&p).unwrap();
        assert_eq!(b.language, "en");
        assert_eq!(b.profiles.len(), 2);
        assert_eq!(Config::load(&p).unwrap(), b);
        let mut newer = b.clone();
        newer.nickname = "New".into();
        newer.save(&p).unwrap();
        b.nickname = "Conflict".into();
        let before = fs::read(&p.config).unwrap();
        assert!(b.save(&p).unwrap_err().is::<SettingsConflict>());
        assert_eq!(fs::read(&p.config).unwrap(), before);
    }

    #[test]
    fn held_configuration_lock_returns_busy_without_waiting_or_writing() {
        let d = tempfile::tempdir().unwrap();
        let p = Paths::new(d.path().into());
        let mut cfg = Config::default();
        cfg.save(&p).unwrap();
        let lock = lock_config(&p).unwrap();
        let previous = fs::read(&p.config).unwrap();
        cfg.nickname = "NotYet".into();
        let start = std::time::Instant::now();
        assert!(cfg.save(&p).unwrap_err().is::<SettingsBusy>());
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        assert_eq!(fs::read(&p.config).unwrap(), previous);
        drop(lock);
        cfg.save(&p).unwrap();
        assert_eq!(Config::load(&p).unwrap().nickname, "NotYet");
    }

    #[test]
    fn missing_config_is_read_only_and_uses_auto_ram() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().into());
        let config = Config::load(&paths).unwrap();
        assert_eq!(config.nickname, "Player");
        assert_eq!(config.language, "ru");
        assert_eq!(config.ram_mb, ram_limits().default_mb);
        assert!(config.ram_auto);
        assert!(!paths.config.exists());
    }

    #[test]
    fn validates_offline_nickname() {
        assert!(Config::validate_nickname("A_123").is_ok());
        for invalid in ["", "bad name", "тест", "12345678901234567", "../name"] {
            assert!(Config::validate_nickname(invalid).is_err());
        }
    }

    #[test]
    fn normalization_and_unknown_settings_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().into());
        fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
        let old = serde_json::json!({
            "language":"bad", "show_snapshots":"true", "java_mode":"manual",
            "java_path":"", "ram_mb":4096, "future_key":123,
            "profiles":{"foo":"separate","bad":"bad"}
        });
        fs::write(&paths.config, serde_json::to_vec(&old).unwrap()).unwrap();
        let mut config = Config::load(&paths).unwrap();
        assert_eq!(config.language, "ru");
        assert!(config.show_snapshots && config.ram_auto);
        assert_eq!(config.java_mode, "auto");
        assert_eq!(config.profiles.len(), 1);
        config.save(&paths).unwrap();
        let new: Value = serde_json::from_slice(&fs::read(&paths.config).unwrap()).unwrap();
        assert_eq!(new["future_key"], 123);
        assert_eq!(Config::load(&paths).unwrap(), config);
    }

    #[test]
    fn classpath_separator_root_cannot_be_saved_but_legacy_choice_can_be_corrected() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().join("settings"));
        let bad = temp.path().join(if cfg!(windows) {
            "Library;FTX"
        } else {
            "Library:FTX"
        });
        let good = temp.path().join("Библиотека Minecraft");
        let mut config = Config::default();
        config.save(&paths).unwrap();
        let original = fs::read(&paths.config).unwrap();
        config.install_root = Some(bad.clone());
        let error = config.save(&paths).unwrap_err();
        assert!(error.is::<crate::paths::ClasspathSeparator>());
        assert_eq!(fs::read(&paths.config).unwrap(), original);
        assert!(!bad.exists());

        // Simulate old settings that predate this validation, not a real user's files.
        let mut legacy: Value = serde_json::from_slice(&original).unwrap();
        legacy["install_root"] = serde_json::to_value(&bad).unwrap();
        #[cfg(windows)]
        {
            let _lock = lock_config(&paths).unwrap();
            guard::commit_locked(&paths, &serde_json::to_vec(&legacy).unwrap()).unwrap();
        }
        #[cfg(not(windows))]
        fs::write(&paths.config, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let mut restored = Config::load(&paths).unwrap();
        assert_eq!(restored.install_root.as_ref(), Some(&bad));
        restored.language = "en".into();
        restored.save(&paths).unwrap();
        restored.install_root = Some(good.clone());
        restored.save(&paths).unwrap();
        let reloaded = Config::load(&paths).unwrap();
        assert_eq!(reloaded.install_root, Some(good));
        assert_eq!(reloaded.language, "en");
        assert!(!bad.exists());
    }

    #[test]
    fn library_choice_survives_settings_reload_and_defaults_remain_non_destructive() {
        let temp = tempfile::tempdir().unwrap();
        let anchor = Paths::new(temp.path().join("settings"));
        let mut cfg = Config::load(&anchor).unwrap();
        assert!(cfg.install_root.is_none());
        assert!(!anchor.root.exists());
        let custom = temp.path().join("chosen library");
        std::fs::create_dir_all(&custom).unwrap();
        cfg.install_root = Some(custom.clone());
        cfg.save(&anchor).unwrap();
        let reload = Config::load(&anchor).unwrap();
        let paths = anchor
            .with_install_root(reload.install_root.as_deref())
            .unwrap();
        assert_eq!(paths.config, anchor.config);
        assert_eq!(paths.root, anchor.root);
        assert_eq!(paths.minecraft, custom.join("minecraft_data"));
        assert_eq!(paths.modpacks, custom.join("modpacks"));
        paths.check_chosen_directory().unwrap();
        assert_eq!(std::fs::read_dir(&custom).unwrap().count(), 0);
        let missing = anchor
            .with_install_root(Some(&temp.path().join("gone")))
            .unwrap();
        assert!(missing.check_chosen_directory().is_err());
        assert!(!missing.install_root().exists());
        assert!(!custom.join("config").exists());
        assert!(
            !paths.minecraft.exists(),
            "saving a preference must not install a game"
        );

        let saved = fs::read(&anchor.config).unwrap();
        cfg.install_root = Some("relative/folder".into());
        assert!(cfg.save(&anchor).is_err());
        assert_eq!(fs::read(&anchor.config).unwrap(), saved);
        cfg.install_root = None;
        cfg.save(&paths).unwrap();
        let reset = Config::load(&anchor).unwrap();
        assert!(reset.install_root.is_none());
        assert_eq!(
            anchor.with_install_root(None).unwrap().minecraft,
            anchor.minecraft
        );
    }

    #[test]
    fn each_new_version_has_its_own_worlds_and_legacy_shared_is_not_applied_to_new_libraries() {
        let temp = tempfile::tempdir().unwrap();
        let anchor = Paths::new(temp.path().join("original"));
        let old_world = anchor.minecraft.join("saves").join("world.dat");
        fs::create_dir_all(old_world.parent().unwrap()).unwrap();
        fs::write(&old_world, b"old world").unwrap();
        let mut cfg = Config::default();
        cfg.profiles.insert("1.20".into(), "shared".into());
        cfg.save(&anchor).unwrap();
        let initial = Config::load(&anchor).unwrap();
        let mode = initial.profiles.get("1.20").map(String::as_str);
        assert_eq!(anchor.vanilla_game_dir("1.20", mode), anchor.minecraft);
        let other = anchor
            .with_install_root(Some(&temp.path().join("new")))
            .unwrap();
        assert_ne!(other.vanilla_game_dir("1.20", mode), other.minecraft);
        let a = other.vanilla_game_dir("1.20", mode);
        let b = other.vanilla_game_dir("1.21", None);
        assert_ne!(a, b);
        for (folder, data) in [(&a, "first"), (&b, "second")] {
            fs::create_dir_all(folder.join("saves")).unwrap();
            fs::write(folder.join("saves/world.dat"), data).unwrap();
        }
        let restored = other.with_install_root(None).unwrap();
        assert_eq!(
            fs::read(
                restored
                    .vanilla_game_dir("1.20", mode)
                    .join("saves/world.dat")
            )
            .unwrap(),
            b"old world"
        );
        assert_eq!(fs::read(a.join("saves/world.dat")).unwrap(), b"first");
        assert_eq!(fs::read(b.join("saves/world.dat")).unwrap(), b"second");
    }

    #[test]
    fn imported_and_created_packs_use_the_same_selected_library_after_restart() {
        use crate::{modpacks, progress::Progress};
        use zip::{ZipWriter, write::SimpleFileOptions};
        let temp = tempfile::tempdir().unwrap();
        let app = Paths::new(temp.path().join("roaming"));
        let selected = temp.path().join("Games Library");
        fs::create_dir_all(&selected).unwrap();
        Config {
            install_root: Some(selected.clone()),
            ..Config::default()
        }
        .save(&app)
        .unwrap();
        let cfg = Config::load(&app).unwrap();
        let paths = app.with_install_root(cfg.install_root.as_deref()).unwrap();
        let input = temp.path().join("fixture.mrpack");
        {
            let mut z = ZipWriter::new(fs::File::create(&input).unwrap());
            let opt = SimpleFileOptions::default();
            z.start_file("modrinth.index.json", opt).unwrap();
            let index = serde_json::json!({"game":"minecraft","formatVersion":1,"name":"Imported","dependencies":{"minecraft":"1.20.4","fabric-loader":"0.15.6"},"files":[]});
            z.write_all(index.to_string().as_bytes()).unwrap();
            z.start_file("overrides/config/options.txt", opt).unwrap();
            z.write_all(b"imported marker").unwrap();
            z.finish().unwrap();
        }
        let progress = Progress::new();
        let archive = modpacks::read_mrpack(&input, &progress).unwrap();
        let imported = modpacks::create(
            &paths.modpacks,
            &archive.pack,
            None,
            &[],
            Some(&archive),
            false,
            &progress,
        )
        .unwrap();
        let fresh = modpacks::Pack {
            name: "Another".into(),
            ..archive.pack.clone()
        };
        let created =
            modpacks::create(&paths.modpacks, &fresh, None, &[], None, false, &progress).unwrap();
        assert_eq!(imported.folder.parent(), Some(paths.modpacks.as_path()));
        assert_eq!(created.folder.parent(), Some(paths.modpacks.as_path()));
        assert_ne!(created.game_dir(), imported.game_dir());
        assert_eq!(
            fs::read(imported.game_dir().join("config/options.txt")).unwrap(),
            b"imported marker"
        );
        assert!(!created.game_dir().join("config/options.txt").exists());
        assert!(!app.modpacks.exists());
        let reloaded = Config::load(&app).unwrap();
        let roots = app
            .with_install_root(reloaded.install_root.as_deref())
            .unwrap();
        assert_eq!(modpacks::list(&roots.modpacks, &progress).unwrap().len(), 2);
    }

    #[test]
    fn corrupted_config_is_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().into());
        fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
        fs::write(&paths.config, b"broken").unwrap();
        assert!(Config::load(&paths).is_err());
        assert!(Config::default().save(&paths).is_err());
        assert_eq!(fs::read(&paths.config).unwrap(), b"broken");
    }

    #[test]
    fn ram_limits_leave_memory_for_os() {
        let limits = RamLimits::new(Some(8192));
        assert_eq!(limits.default_mb, 4096);
        assert_eq!(limits.minimum_mb, 1024);
        assert_eq!(limits.maximum_mb, 7168);
        assert_eq!(limits.clamp(9999), 7168);
        assert_eq!(limits.clamp(0), 1024);
        assert_eq!(limits.clamp(2304), 2048);
        assert_eq!(RamLimits::new(None).default_mb, 4096);
        assert_eq!(RamLimits::new(Some(512)).clamp(1024), 256);
    }
}
