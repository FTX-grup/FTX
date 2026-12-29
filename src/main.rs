#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::{Context, Result, bail};
use ftx::{backend, config::Config, java, launch, paths::Paths, progress::Progress};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

const HELP: &str = "FTX Minecraft Java Edition launcher\n\nUsage: ftx [--data-dir PATH]\n       ftx --data-dir PATH --install VERSION\n       ftx --data-dir PATH --play VERSION\n\n  --data-dir PATH     Override the per-user FTX data directory\n  --install VERSION  Verify/install the version and Java without launching\n  --play VERSION     Launch a ready, installed version as offline Player\n  --help             Show this help\n  --version          Show the launcher version\n\nCLI install/play requires an isolated data directory and never loads saved accounts.";

fn main() {
    // The default hook prints panic payloads even for caught worker panics.
    // Payloads may carry credentials or raw third-party responses. Keep only
    // the generic diagnostic and let the existing worker recovery handle it.
    std::panic::set_hook(Box::new(|_| {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "FTX: unexpected internal error");
    }));
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let cli = args.iter().any(|arg| {
        matches!(
            arg.to_str(),
            Some("--help" | "-h" | "--version" | "-V" | "--install" | "--play")
        )
    });
    #[cfg(all(windows, not(debug_assertions)))]
    if cli {
        // The release executable has no console when double-clicked. Attach
        // only for explicit CLI use, and leave redirected output intact.
        use windows_sys::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
        };
        let output = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if output.is_null() || output == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
        }
    }

    if let Err(error) = run(args.into_iter()) {
        eprintln!("FTX: {error:#}");
        if !cli {
            rfd::MessageDialog::new()
                .set_title("FTX")
                .set_level(rfd::MessageLevel::Error)
                .set_description(format!("{error:#}"))
                .show();
        }
        std::process::exit(1);
    }
}

enum Mode {
    Gui,
    Install(String),
    Play(String),
}

fn safe_version(version: &str) -> bool {
    ftx::paths::check_java_classpath_path(Path::new(version)).is_ok()
        && !version.trim().is_empty()
        && !matches!(version, "." | "..")
        && !version.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
        && !version.ends_with(['.', ' '])
        && matches!(
            Path::new(version).components().next(),
            Some(Component::Normal(_))
        )
        && Path::new(version).components().count() == 1
}

fn same_tree(root: &Path, target: &Path) -> bool {
    let normalized = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    let root = normalized(root);
    let target = normalized(target);
    #[cfg(windows)]
    {
        let normalize_case = |p: PathBuf| {
            PathBuf::from(
                p.to_string_lossy()
                    .trim_start_matches(r"\\?\")
                    .to_ascii_lowercase(),
            )
        };
        normalize_case(target).starts_with(normalize_case(root))
    }
    #[cfg(not(windows))]
    {
        target.starts_with(root)
    }
}

fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut root: Option<PathBuf> = None;
    let mut mode = Mode::Gui;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => {
                println!("{HELP}");
                return Ok(());
            }
            Some("--version" | "-V") => {
                println!("FTX {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--data-dir") => {
                if root.is_some() {
                    bail!("--data-dir may only be specified once");
                }
                let value = args.next().context("--data-dir needs a directory path")?;
                if value.is_empty() {
                    bail!("--data-dir needs a nonempty directory path");
                }
                root = Some(std::path::absolute(PathBuf::from(value))?);
            }
            Some("--install" | "--play") => {
                if !matches!(mode, Mode::Gui) {
                    bail!("Choose only one of --install or --play");
                }
                let version = args
                    .next()
                    .context("A Minecraft version is required")?
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("Invalid version encoding"))?;
                if !safe_version(&version) {
                    bail!("Invalid Minecraft version ID");
                }
                mode = if arg == "--install" {
                    Mode::Install(version)
                } else {
                    Mode::Play(version)
                };
            }
            _ => bail!("Unrecognized command-line argument; use --help"),
        }
    }
    if !matches!(mode, Mode::Gui) {
        let path = root.as_ref().context(
            "CLI install/play requires --data-dir pointing to an isolated data directory",
        )?;
        if path
            .components()
            .any(|component| component == Component::ParentDir)
        {
            bail!("CLI data directory must not contain parent-directory traversal");
        }
        if let Ok(default) = Paths::default_root()
            && same_tree(&default, path)
        {
            bail!("CLI testing cannot use the default FTX user data directory");
        }
    }
    let paths = Paths::new(match root {
        Some(root) => root,
        None => Paths::default_root()?,
    });

    if !matches!(mode, Mode::Gui) {
        ftx::paths::check_java_classpath_path(paths.install_root())?;
    }
    match mode {
        Mode::Gui => ftx::ui::run(paths),
        Mode::Install(version) => {
            let progress = Progress::new();
            println!("Preparing Minecraft {version}");
            backend::install(&paths.minecraft, &version, &progress)?;
            println!("Checking compatible Java");
            java::ensure(&paths, &paths.minecraft, &version, None, &progress)?;
            println!("Minecraft {version} and Java are ready");
            Ok(())
        }
        Mode::Play(version) => {
            let progress = Progress::new();
            let mut config = Config::default();
            config.ram_auto = false;
            config.ram_mb = Config::ram_limits().clamp(2048);
            // Isolated testing never loads or modifies an existing account.
            let profile = paths.minecraft.join("profiles").join(&version);
            println!("Checking Minecraft {version} before launch");
            launch::play(
                &paths,
                &paths.minecraft,
                &version,
                &profile,
                &config,
                None,
                &progress,
                |_| {},
                || println!("Minecraft process started"),
            )?;
            println!("Minecraft process exited successfully");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_version_folders() {
        for bad in ["", "..", ".", "../test", "a\\b", "c:foo", "a\0b", "1.2.3."] {
            assert!(!safe_version(bad));
        }
        for good in ["1.21.5", "1.0", "26w01a", "1.14.2 Pre-Release 1"] {
            assert!(safe_version(good));
        }
    }

    #[test]
    fn cli_rejects_incompatible_directory_before_preparation() {
        let temp = tempfile::tempdir().unwrap();
        let bad = temp.path().join(if cfg!(windows) {
            "Games;FTX"
        } else {
            "Games:FTX"
        });
        for command in ["--install", "--play"] {
            let args = [
                OsString::from("--data-dir"),
                bad.clone().into_os_string(),
                OsString::from(command),
                OsString::from("test-missing"),
            ];
            let error = run(args.into_iter()).unwrap_err();
            assert!(error.to_string().contains("classpath entries"));
            assert!(!bad.exists());
        }
        if cfg!(windows) {
            assert!(!safe_version("a;b"));
        }
    }

    #[test]
    fn unknown_cli_argument_never_echoes_possible_secret() {
        let error = run([OsString::from("synthetic-password-or-secret")].into_iter()).unwrap_err();
        assert!(error.to_string().contains("Unrecognized"));
        assert!(!format!("{error:#} {error:?}").contains("synthetic-password-or-secret"));
    }

    #[test]
    fn requires_explicit_qa_data_dir() {
        for command in ["--install", "--play"] {
            assert!(run([OsString::from(command), OsString::from("1.21.5")].into_iter()).is_err());
        }
    }
}
