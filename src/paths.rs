use anyhow::{Context, Result, ensure};
use std::path::{Component, Path, PathBuf};

/// A library folder may contain a separator that cannot be escaped inside
/// Java's classpath list. Spaces and non-ASCII characters are not separators.
#[derive(Debug)]
pub struct ClasspathSeparator;

impl std::fmt::Display for ClasspathSeparator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if cfg!(windows) {
            f.write_str("Choose a library folder without a semicolon (;) because Java uses it to separate classpath entries")
        } else {
            f.write_str("Choose a library folder without a colon (:) because Java uses it to separate classpath entries")
        }
    }
}

impl std::error::Error for ClasspathSeparator {}

pub fn check_java_classpath_path(path: &Path) -> Result<()> {
    let separator = if cfg!(windows) { ';' } else { ':' };
    if path.as_os_str().to_string_lossy().contains(separator) {
        return Err(ClasspathSeparator.into());
    }
    Ok(())
}

/// Data locations are independent of both the executable and current working
/// directory. A standalone launcher and updates share the same user data.
#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
    pub minecraft: PathBuf,
    pub modpacks: PathBuf,
    pub config: PathBuf,
}

impl Paths {
    pub fn new(root: PathBuf) -> Self {
        Self {
            minecraft: root.join("minecraft_data"),
            modpacks: root.join("modpacks"),
            config: root.join("config").join("config.json"),
            root,
        }
    }

    /// The stable settings/account root never follows the library preference.
    pub fn install_root(&self) -> &Path {
        self.minecraft
            .parent()
            .expect("minecraft_data has a parent")
    }

    /// Select a library without copying, deleting, or merging existing files.
    /// An absolute path is intentionally retained even if its drive is offline.
    pub fn with_install_root(&self, selected: Option<&Path>) -> Result<Self> {
        let mut paths = Self::new(self.root.clone());
        if let Some(dir) = selected {
            ensure!(
                dir.is_absolute() && !dir.components().any(|c| matches!(c, Component::ParentDir)),
                "Choose an absolute library folder without parent traversal"
            );
            paths.minecraft = dir.join("minecraft_data");
            paths.modpacks = dir.join("modpacks");
        }
        Ok(paths)
    }

    /// Only called when the user commits a different library on the settings screen.
    /// Do not accept a missing/unwritable destination then fail every later install.
    pub fn check_chosen_directory(&self) -> Result<()> {
        let dir = self.install_root();
        check_java_classpath_path(dir)?;
        ensure!(dir.is_dir(), "The selected library folder is unavailable");
        let probe = tempfile::Builder::new()
            .prefix(".ftx-write-check-")
            .tempfile_in(dir)
            .context("Cannot write to the selected library folder")?;
        probe
            .close()
            .context("Cannot remove the temporary library check")?;
        Ok(())
    }

    pub fn uses_legacy_shared(&self, legacy_mode: Option<&str>) -> bool {
        self.install_root() == self.root && legacy_mode == Some("shared")
    }

    /// Only an explicitly shared game in the original library continues to
    /// use its old saves. New vanilla games get their own directory by default.
    pub fn vanilla_game_dir(&self, version: &str, legacy_mode: Option<&str>) -> PathBuf {
        if self.uses_legacy_shared(legacy_mode) {
            self.minecraft.clone()
        } else {
            self.minecraft.join("profiles").join(version)
        }
    }

    pub fn default_root() -> Result<PathBuf> {
        #[cfg(windows)]
        let base = std::env::var_os("APPDATA")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .filter(|s| !s.is_empty())
                    .map(|home| PathBuf::from(home).join("AppData").join("Roaming"))
            })
            .context("Cannot locate Windows roaming AppData")?;
        #[cfg(not(windows))]
        let base = std::env::var_os("XDG_DATA_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".local").join("share"))
            })
            .context("Cannot locate the user data directory")?;

        Ok(base.join("FTX"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_layout() {
        let paths = Paths::new(PathBuf::from("ftx"));
        assert_eq!(paths.minecraft, paths.root.join("minecraft_data"));
        assert_eq!(paths.modpacks, paths.root.join("modpacks"));
        assert_eq!(paths.config, paths.root.join("config/config.json"));
    }

    #[test]
    fn incompatible_classpath_library_is_rejected_before_probe() {
        let temp = tempfile::tempdir().unwrap();
        let bad = temp.path().join(if cfg!(windows) {
            "Games;FTX"
        } else {
            "Games:FTX"
        });
        std::fs::create_dir(&bad).unwrap();
        let good = temp.path().join("Игры FTX");
        std::fs::create_dir(&good).unwrap();
        let anchor = Paths::new(temp.path().join("profile"));
        let chosen = anchor.with_install_root(Some(&bad)).unwrap();
        assert!(chosen.check_chosen_directory().is_err());
        assert_eq!(std::fs::read_dir(&bad).unwrap().count(), 0);
        anchor
            .with_install_root(Some(&good))
            .unwrap()
            .check_chosen_directory()
            .unwrap();
        assert_eq!(std::fs::read_dir(&good).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn defaults_to_roaming_appdata() {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            assert_eq!(
                Paths::default_root().unwrap(),
                PathBuf::from(appdata).join("FTX")
            );
        }
    }
}
