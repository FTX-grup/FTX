use super::transfer::{
    DownloadSpec, atomic_write_missing, checked, download_files, fetch_bytes, matches,
    safe_relative, valid_segment,
};
use crate::progress::Progress;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::UNIX_EPOCH,
};

const CATALOG: &str = "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";
static RUNTIME_CATALOG: OnceLock<Mutex<Option<Value>>> = OnceLock::new();

fn platform() -> &'static str {
    if cfg!(target_os = "windows") {
        if cfg!(target_arch = "aarch64") {
            "windows-arm64"
        } else if cfg!(target_arch = "x86") {
            "windows-x86"
        } else {
            "windows-x64"
        }
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "mac-os-arm64"
        } else {
            "mac-os"
        }
    } else if cfg!(target_arch = "x86") {
        "linux-i386"
    } else if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux"
    }
}

fn runtime_catalog(progress: &Progress) -> Result<Value> {
    progress.check()?;
    let cache = RUNTIME_CATALOG.get_or_init(|| Mutex::new(None));
    if let Some(cached) = cache
        .lock()
        .map_err(|_| anyhow::anyhow!("Runtime cache unavailable"))?
        .as_ref()
        .cloned()
    {
        return Ok(cached);
    }
    let data: Value = serde_json::from_slice(&fetch_bytes(&DownloadSpec::url(CATALOG), progress)?)?;
    let platform_data = data
        .get(platform())
        .filter(|v| v.is_object())
        .context("No Java runtime for this platform")?
        .clone();
    *cache
        .lock()
        .map_err(|_| anyhow::anyhow!("Runtime cache unavailable"))? = Some(platform_data.clone());
    Ok(platform_data)
}

fn java_major(name: &str) -> Option<u32> {
    let name = name.strip_prefix("1.").unwrap_or(name);
    let number: String = name.chars().take_while(|c| c.is_ascii_digit()).collect();
    number.parse().ok()
}

fn component_release<'a>(catalog: &'a Value, component: &str) -> Result<&'a Value> {
    ensure!(
        valid_segment(component)
            && component
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')),
        "Invalid runtime component"
    );
    catalog
        .get(component)
        .and_then(Value::as_array)
        .context("Java runtime component not found")?
        .iter()
        .filter(|v| v["manifest"].is_object() && v["version"]["name"].is_string())
        .max_by_key(|v| v["version"]["released"].as_str().unwrap_or(""))
        .context("Java runtime component unavailable for this platform")
}

pub fn runtime_component_for(major: u32, progress: &Progress) -> Result<String> {
    let catalog = runtime_catalog(progress)?;
    let mut best: Option<(String, String)> = None;
    for (component, _) in catalog.as_object().context("Invalid runtime catalog")? {
        progress.check()?;
        if let Ok(release) = component_release(&catalog, component) {
            if release["version"]["name"].as_str().and_then(java_major) == Some(major) {
                let released = release["version"]["released"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
                if best.as_ref().is_none_or(|(date, _)| *date < released) {
                    best = Some((released, component.to_owned()));
                }
            }
        }
    }
    best.map(|(_, name)| name)
        .with_context(|| format!("Java {major} runtime unavailable"))
}

fn runtime_executable(base: &Path) -> Result<PathBuf> {
    let candidates: &[&str] = if cfg!(windows) {
        &["bin/javaw.exe", "bin/java.exe"]
    } else if cfg!(target_os = "macos") {
        &["jre.bundle/Contents/Home/bin/java", "bin/java"]
    } else {
        &["bin/java"]
    };
    for rel in candidates {
        let executable = checked(base, &safe_relative(rel)?)?;
        if executable.is_file() {
            return Ok(executable);
        }
    }
    bail!("Java runtime executable missing")
}

fn link_target(base: &Path, link_relative: &Path, target: &str) -> Result<PathBuf> {
    ensure!(
        !target.is_empty() && !Path::new(target).is_absolute(),
        "Unsafe runtime link"
    );
    // Links may use .., but their lexical target must remain in the installed runtime.
    let normalized = target.replace('\\', "/");
    let mut relative = link_relative.parent().unwrap_or(Path::new("")).to_owned();
    for part in normalized.split('/') {
        match part {
            "." => (),
            ".." => {
                ensure!(relative.pop(), "Runtime link escaped installation");
            }
            part => {
                ensure!(valid_segment(part), "Unsafe runtime link");
                relative.push(part);
            }
        }
    }
    ensure!(
        relative
            .components()
            .all(|p| matches!(p, Component::Normal(_))),
        "Unsafe runtime link"
    );
    checked(base, &relative)
}

fn create_link(base: &Path, relative: &Path, target: &str) -> Result<()> {
    let path = base.join(relative);
    let target_path = link_target(base, relative, target)?;
    ensure!(target_path.exists(), "Runtime link target missing");
    if let Ok(existing) = fs::symlink_metadata(&path) {
        if existing.file_type().is_symlink() {
            ensure!(
                fs::canonicalize(&path)? == fs::canonicalize(&target_path)?,
                "Automatic repair is disabled; Unexpected Java runtime link"
            );
            return Ok(());
        }
        bail!("Automatic repair is disabled; Unexpected Java runtime file at link location");
    }
    if let Some(parent) = relative.parent() {
        fs::create_dir_all(checked(base, parent)?)?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, &path)?;
    #[cfg(windows)]
    {
        if target_path.is_dir() {
            std::os::windows::fs::symlink_dir(target, &path)?;
        } else {
            std::os::windows::fs::symlink_file(target, &path)?;
        }
    }
    Ok(())
}

/// A nonempty launcher inventory is existing installation metadata, not a
/// repair target. Verify it against the official manifest without rewriting it.
fn registry_matches(marker: &Path, base: &Path, files: &[(PathBuf, DownloadSpec)]) -> Result<bool> {
    let raw = match super::transfer::read_file_limited(marker, 16 * 1024 * 1024) {
        Ok(s) => s,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(false);
        }
        Err(e) => {
            return Err(e).context("Automatic repair is disabled; Could not read existing Java inventory; it was not changed");
        }
    };
    let raw = String::from_utf8(raw)?;
    // Existing empty markers are not a fresh install.
    if raw.is_empty() {
        bail!(
            "Automatic repair is disabled; existing Java inventory is empty. Back up or move the runtime manually."
        );
    }
    let mut expected = std::collections::HashMap::new();
    for (path, spec) in files {
        let name = path
            .strip_prefix(base)?
            .to_string_lossy()
            .replace('\\', "/");
        expected.insert(
            name,
            spec.sha1.as_deref().context("Missing runtime checksum")?,
        );
    }
    for line in raw.lines() {
        let (name, info) = line.split_once(" /#// ").context(
            "Automatic repair is disabled; Invalid existing Java inventory; FTX left it unchanged",
        )?;
        let hash = info.split_whitespace().next().context(
            "Automatic repair is disabled; Invalid existing Java inventory; FTX left it unchanged",
        )?;
        let normalized = name.replace('\\', "/");
        let verified = expected
            .remove(&normalized)
            .is_some_and(|value| value.eq_ignore_ascii_case(hash));
        ensure!(
            verified,
            "Automatic repair is disabled; Existing Java inventory differs from the official runtime; FTX left it unchanged. Back up or move the runtime manually."
        );
    }
    ensure!(
        expected.is_empty(),
        "Automatic repair is disabled; Existing Java inventory is incomplete; FTX left it unchanged. Back up or move the runtime manually."
    );
    Ok(true)
}

/// Publish only a genuinely absent inventory; a matching existing inventory
/// remains untouched and an empty/malformed marker is an explicit error.
fn publish_registry(
    marker: &Path,
    base: &Path,
    files: &[(PathBuf, DownloadSpec)],
    contents: &[u8],
) -> Result<()> {
    if !registry_matches(marker, base, files)? {
        atomic_write_missing(marker, contents)?;
    }
    Ok(())
}

fn version_matches(path: &Path, expected: &str) -> Result<bool> {
    let actual = match super::transfer::read_file_limited(path, 4096) {
        Ok(s) => String::from_utf8(s)?,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(false);
        }
        Err(e) => {
            return Err(e).context(
                "Automatic repair is disabled; Could not read existing Java version metadata",
            );
        }
    };
    ensure!(
        actual.trim() == expected,
        "Automatic repair is disabled; Existing Java version metadata differs; FTX left it unchanged. Back up or move the runtime manually."
    );
    Ok(true)
}

pub fn install_java(root: &Path, component: &str, progress: &Progress) -> Result<PathBuf> {
    crate::paths::check_java_classpath_path(root)?;
    progress.check()?;
    let _lock = super::loaders::lock_install_root(root, progress)?;
    progress.status("Reading Java runtime catalog");
    let catalog = runtime_catalog(progress)?;
    let release = component_release(&catalog, component)?;
    let manifest_spec = DownloadSpec::from_value(&release["manifest"])?;
    ensure!(
        manifest_spec.sha1.is_some(),
        "Java manifest checksum missing"
    );
    let data: Value = serde_json::from_slice(&fetch_bytes(&manifest_spec, progress)?)?;
    let folder = checked(
        root,
        &PathBuf::from("runtime").join(component).join(platform()),
    )?;
    let release_name = release["version"]["name"]
        .as_str()
        .context("Missing Java version")?;
    prepare_runtime(
        &folder,
        component,
        release_name,
        &data,
        progress,
        |files, progress| download_files(files, "Installing Java", progress),
        |exe| {
            let required = java_major(release_name).context("Invalid official Java version")?;
            let actual = crate::java::probe_with_progress(exe, progress)
                .context("Could not verify prepared Java")?;
            ensure!(
                actual.major == required,
                "Prepared Java does not match the official release"
            );
            Ok(())
        },
    )
}

fn prepare_runtime(
    folder: &Path,
    component: &str,
    release_name: &str,
    data: &Value,
    progress: &Progress,
    download: impl FnOnce(Vec<(PathBuf, DownloadSpec)>, &Progress) -> Result<()>,
    validate: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    use super::transfer::safe_destination;
    progress.check()?;
    // Caller holds the installation lock. Only this component's platform directory
    // can be replaced. Never discover or follow an external Java or a reparse point.
    safe_destination(folder)?;
    let parent = folder
        .parent()
        .context("Missing Java component directory")?;
    fs::create_dir_all(parent)?;
    safe_destination(parent)?;
    let existing = inspect_managed_folder(folder, component)?;
    let stage = tempfile::Builder::new()
        .prefix(".ftx-java-stage-")
        .tempdir_in(parent)?;
    let executable = stage_runtime(
        stage.path(),
        &folder.join(component),
        component,
        release_name,
        data,
        progress,
        download,
    )?;
    // Probe only a complete, publisher-verified runtime. A failed probe never
    // displaces the active installation. This runs java -version, not Minecraft.
    validate(&executable)?;
    progress.check()?;
    ensure!(
        inspect_managed_folder(folder, component)? == existing,
        "Java folder changed during preparation; no files replaced"
    );
    let result = folder.join(executable.strip_prefix(stage.path())?);
    publish_runtime(folder, stage.path(), existing, progress, |a, b| {
        fs::rename(a, b)
    })?;
    Ok(result)
}

// Recheck before publishing too: an unrelated top-level addition during a
// long download must not be moved into the backup by surprise.
fn inspect_managed_folder(folder: &Path, component: &str) -> Result<bool> {
    use super::transfer::safe_destination;
    safe_destination(folder)?;
    Ok(match fs::symlink_metadata(folder) {
        Ok(meta) => {
            ensure!(meta.is_dir(), "Java runtime path is not a directory");
            // An unrelated folder should not silently be displaced.
            let inventory_name = format!("{component}.sha1");
            for entry in fs::read_dir(folder)? {
                let entry = entry?;
                let name = entry.file_name();
                ensure!(
                    name == component || name == inventory_name.as_str() || name == ".version",
                    "Unrecognized item in managed Java folder; left unchanged"
                );
                safe_destination(&entry.path())?;
                if name != component {
                    ensure!(
                        entry.file_type()?.is_file(),
                        "Invalid Java metadata location"
                    );
                    fs::File::open(entry.path()).context("Cannot read original Java metadata")?;
                } else {
                    ensure!(
                        entry.file_type()?.is_dir(),
                        "Invalid Java component directory"
                    );
                }
            }
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    })
}

fn publish_runtime(
    folder: &Path,
    stage: &Path,
    existing: bool,
    progress: &Progress,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<()> {
    use super::transfer::safe_destination;
    progress.check()?;
    safe_destination(folder)?;
    safe_destination(stage)?;
    let parent = folder
        .parent()
        .context("Missing Java component directory")?;
    let backup = parent.join(format!(".ftx-java-backup-{}", uuid::Uuid::new_v4()));
    if existing {
        // Never use an auto-deleting TempDir for the old runtime. On an OS
        // lock/error or an interrupted promotion, original bytes stay available.
        ensure!(
            !backup.try_exists()?,
            "Java backup destination already exists"
        );
        rename(folder, &backup)
            .context("Could not preserve existing Java; close programs using it")?;
    }
    let promote = || -> Result<()> {
        progress.check()?;
        safe_destination(folder)?;
        ensure!(
            !folder.try_exists()?,
            "Java folder changed during preparation"
        );
        rename(stage, folder).context("Could not publish verified Java")
    };
    if let Err(error) = promote() {
        if existing {
            // Do not overwrite a concurrent creator. Keep the intact backup
            // even if another process prevents restoring the original location.
            if !matches!(folder.try_exists(), Ok(false)) || rename(&backup, folder).is_err() {
                return Err(error)
                    .with_context(|| format!("Original Java preserved at {}", backup.display()));
            }
        }
        return Err(error);
    }
    Ok(())
}

/// Copy into a private staging area, never hard-link to mutable runtime files.
/// Read/access errors are not mismatches. Hash the copy before accepting it.
fn reuse_verified(
    source: &Path,
    dest: &Path,
    spec: &DownloadSpec,
    progress: &Progress,
) -> Result<bool> {
    super::transfer::safe_destination(source)?;
    let meta = match fs::symlink_metadata(source) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).context("Cannot inspect original Java file"),
    };
    ensure!(meta.is_file(), "Original Java entry is not a regular file");
    let source_file = fs::File::open(source).context("Cannot read original Java file")?;
    let meta = source_file.metadata()?;
    ensure!(meta.is_file(), "Original Java entry is not a regular file");
    let size = spec.size.context("Missing official Java file size")?;
    if meta.len() != size {
        return Ok(false);
    }
    let mut temp = super::transfer::temp_for(dest)?;
    let mut src = source_file.take(size.saturating_add(1));
    // Bounded reads keep cancel responsive for larger modules files.
    let mut buf = [0u8; 65536];
    loop {
        progress.check()?;
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        std::io::Write::write_all(temp.as_file_mut(), &buf[..n])?;
    }
    if !matches(temp.path(), spec) {
        return Ok(false);
    }
    temp.persist_noclobber(dest).map_err(|e| e.error)?;
    Ok(true)
}

fn stage_runtime(
    folder: &Path,
    old_base: &Path,
    component: &str,
    release_name: &str,
    data: &Value,
    progress: &Progress,
    download: impl FnOnce(Vec<(PathBuf, DownloadSpec)>, &Progress) -> Result<()>,
) -> Result<PathBuf> {
    let inventory = data["files"]
        .as_object()
        .context("Invalid Java runtime inventory")?;
    let base = checked(folder, Path::new(component))?;
    let marker = checked(folder, &PathBuf::from(format!("{component}.sha1")))?;
    let mut files = Vec::new();
    let mut links = Vec::new();
    let mut dirs = Vec::new();
    let mut execs = Vec::new();
    for (name, item) in inventory {
        progress.check()?;
        let relative = safe_relative(name)?;
        let path = base.join(&relative);
        match item["type"].as_str() {
            Some("file") => {
                let path = checked(&base, &relative)?;
                let spec = DownloadSpec::from_value(&item["downloads"]["raw"])?;
                ensure!(
                    spec.sha1.is_some() && spec.size.is_some(),
                    "Java runtime file checksum missing"
                );
                if item["executable"].as_bool() == Some(true) {
                    execs.push(path.clone());
                }
                files.push((path, spec));
            }
            Some("directory") => {
                dirs.push(checked(&base, &relative)?);
            }
            Some("link") => {
                let target = item["target"]
                    .as_str()
                    .context("Invalid Java runtime link")?;
                link_target(&base, &relative, target)?;
                // Validate the parent independently: the actual path may already be a valid link.
                if let Some(parent) = relative.parent() {
                    checked(&base, parent)?;
                }
                links.push((relative, target.to_owned()));
            }
            _ => bail!("Unknown Java runtime entry: {}", path.display()),
        }
    }
    ensure!(!files.is_empty(), "Empty Java runtime inventory");
    progress.check()?;
    let version_path = checked(folder, Path::new(".version"))?;
    fs::create_dir_all(&base)?;
    for dir in dirs {
        fs::create_dir_all(dir)?;
    }
    let mut pending = Vec::new();
    for (path, spec) in &files {
        progress.check()?;
        let source = checked(old_base, path.strip_prefix(&base)?)?;
        if !reuse_verified(&source, path, spec, progress)? {
            pending.push((path.clone(), spec.clone()));
        }
    }
    if !pending.is_empty() {
        download(pending, progress)?;
    }
    progress.check()?;
    #[cfg(unix)]
    for path in execs {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&path)?.permissions();
        permissions.set_mode(permissions.mode() | 0o111);
        fs::set_permissions(path, permissions)?;
    }
    #[cfg(not(unix))]
    let _ = execs;
    // Upstream may contain link chains. Build existing targets first, then the remaining links.
    while !links.is_empty() {
        progress.check()?;
        let prior = links.len();
        let mut rest = Vec::new();
        for (relative, target) in links {
            if link_target(&base, &relative, &target)?.exists() {
                create_link(&base, &relative, &target)?;
            } else {
                rest.push((relative, target));
            }
        }
        ensure!(
            rest.len() < prior,
            "Java runtime link targets are missing or cyclic"
        );
        links = rest;
    }
    let executable = runtime_executable(&base)?;
    let mut list = String::new();
    for (path, spec) in &files {
        progress.check()?;
        ensure!(
            matches(&path, &spec),
            "Prepared Java file failed verification: {}",
            path.strip_prefix(&base)?.display()
        );
        let name = path
            .strip_prefix(&base)?
            .to_string_lossy()
            .replace('\\', "/");
        let timestamp = fs::metadata(&path)?
            .created()
            .or_else(|_| fs::metadata(&path)?.modified())?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        list.push_str(&format!(
            "{name} /#// {} {timestamp}\n",
            spec.sha1.as_deref().context("Missing checksum")?
        ));
    }
    publish_registry(&marker, &base, &files, list.as_bytes())?;
    if !version_matches(&version_path, release_name)? {
        atomic_write_missing(&version_path, release_name.as_bytes())?;
    }

    Ok(executable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn prepare_repairs_only_missing_or_damaged_managed_files_and_keeps_backup() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(platform());
        let base = folder.join("component");
        let exe = if cfg!(windows) {
            "bin/java.exe"
        } else {
            "bin/java"
        };
        fs::create_dir_all(base.join("bin")).unwrap();
        fs::write(base.join(exe), b"abc").unwrap();
        fs::write(base.join("release"), b"bad release").unwrap();
        fs::write(folder.join("component.sha1"), b"broken inventory").unwrap();
        let spec = json!({"type":"file","downloads":{"raw":{"url":"https://example.test/file",
            "size":3, "sha1":"a9993e364706816aba3e25717850c26c9cd0d89d"}}});
        let manifest = json!({"files":{(exe):spec, "release":spec, "lib/test.dat":spec}});
        let got = prepare_runtime(
            &folder,
            "component",
            "17.0.1",
            &manifest,
            &Progress::new(),
            |files, _| {
                let missing: Vec<_> = files.iter().filter(|(p, s)| !matches(p, s)).collect();
                assert_eq!(missing.len(), 2);
                for (p, _) in missing {
                    assert!(!p.ends_with(exe));
                    fs::create_dir_all(p.parent().unwrap())?;
                    fs::write(p, b"abc")?;
                }
                Ok(())
            },
            |p| {
                assert_eq!(fs::read(p)?, b"abc");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(got, base.join(exe));
        assert_eq!(fs::read(base.join("release")).unwrap(), b"abc");
        assert_eq!(fs::read(base.join("lib/test.dat")).unwrap(), b"abc");
        let backups: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|d| {
                d.file_name()
                    .to_string_lossy()
                    .starts_with(".ftx-java-backup-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            fs::read(backups[0].path().join("component/release")).unwrap(),
            b"bad release"
        );
        assert_eq!(
            fs::read(backups[0].path().join("component.sha1")).unwrap(),
            b"broken inventory"
        );
    }
    #[test]
    fn failed_or_cancelled_preparation_never_displaces_the_original() {
        for failure in ["download", "cancel", "hash", "probe"] {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join(platform());
            let base = folder.join("component");
            let exe = if cfg!(windows) {
                "bin/java.exe"
            } else {
                "bin/java"
            };
            fs::create_dir_all(base.join("bin")).unwrap();
            fs::write(base.join(exe), b"old").unwrap();
            fs::write(folder.join(".version"), b"previous").unwrap();
            let source = json!({"type":"file","downloads":{"raw":{"size":3,
                "sha1":"a9993e364706816aba3e25717850c26c9cd0d89d","url":"https://example.test/file"}}});
            let manifest = json!({"files":{(exe):source}});
            let result = prepare_runtime(
                &folder,
                "component",
                "17",
                &manifest,
                &Progress::new(),
                |files, progress| {
                    assert_eq!(files.len(), 1);
                    if failure == "download" {
                        bail!("network unavailable")
                    }
                    fs::create_dir_all(files[0].0.parent().unwrap())?;
                    fs::write(&files[0].0, if failure == "hash" { b"bad" } else { b"abc" })?;
                    if failure == "cancel" {
                        progress.cancel();
                    }
                    Ok(())
                },
                |_| {
                    assert_eq!(failure, "probe");
                    bail!("invalid Java")
                },
            );
            assert!(result.is_err(), "{failure}");
            assert_eq!(fs::read(base.join(exe)).unwrap(), b"old");
            assert_eq!(fs::read(folder.join(".version")).unwrap(), b"previous");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn interrupted_promotion_restores_previous_installation() {
        let dir = tempfile::tempdir().unwrap();
        let active = dir.path().join(platform());
        fs::create_dir_all(&active).unwrap();
        fs::write(active.join("release"), b"original").unwrap();
        let stage = tempfile::tempdir_in(dir.path()).unwrap();
        fs::write(stage.path().join("release"), b"replacement").unwrap();
        let result = publish_runtime(&active, stage.path(), true, &Progress::new(), |a, b| {
            if a == stage.path() {
                return Err(io::Error::other("simulated busy destination"));
            }
            fs::rename(a, b)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(active.join("release")).unwrap(), b"original");
        assert_eq!(
            fs::read(stage.path().join("release")).unwrap(),
            b"replacement"
        );
    }

    #[test]
    fn cancellation_between_renames_restores_original_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let active = dir.path().join(platform());
        fs::create_dir(&active).unwrap();
        fs::write(active.join("example"), b"original").unwrap();
        let stage = tempfile::tempdir_in(dir.path()).unwrap();
        let p = Progress::new();
        let result = publish_runtime(&active, stage.path(), true, &p, |a, b| {
            fs::rename(a, b)?;
            if a == active {
                p.cancel();
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(active.join("example")).unwrap(), b"original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn unrelated_platform_contents_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let active = dir.path().join(platform());
        fs::create_dir_all(&active).unwrap();
        fs::write(active.join("my-note"), b"keep").unwrap();
        assert!(
            prepare_runtime(
                &active,
                "component",
                "17",
                &json!({}),
                &Progress::default(),
                |_, _| panic!("no download expected"),
                |_| panic!("no probe expected")
            )
            .is_err()
        );
        assert_eq!(fs::read(active.join("my-note")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn java_release_lookup() {
        assert_eq!(java_major("1.8.0_51"), Some(8));
        assert_eq!(java_major("17.0.3"), Some(17));
        assert_eq!(java_major("25-ea"), Some(25));
        let data = json!({"java-runtime":{"unexpected":1}});
        assert!(component_release(&data, "java-runtime").is_err());
    }
    #[test]
    fn unsafe_runtime_links_rejected() {
        let root = tempfile::tempdir().unwrap();
        assert!(link_target(root.path(), Path::new("bin/link"), "../../outside").is_err());
        assert!(link_target(root.path(), Path::new("bin/link"), "../safe").is_ok());
    }

    #[test]
    fn differing_runtime_inventory_is_preserved() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("java");
        let marker = root.path().join("java.sha1");
        let existing = b"bin/java.exe /#// 1111111111111111111111111111111111111111 0\n";
        fs::write(&marker, existing).unwrap();
        let files = vec![(
            base.join("bin").join("java.exe"),
            DownloadSpec {
                sha1: Some("2222222222222222222222222222222222222222".into()),
                size: Some(1),
                ..Default::default()
            },
        )];
        assert!(registry_matches(&marker, &base, &files).is_err());
        assert_eq!(fs::read(&marker).unwrap(), existing);
    }

    #[test]
    fn empty_runtime_inventory_is_not_replaced() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("java");
        let marker = root.path().join("java.sha1");
        fs::write(&marker, b"").unwrap();
        let files = vec![(
            base.join("bin").join("java.exe"),
            DownloadSpec {
                sha1: Some("2222222222222222222222222222222222222222".into()),
                size: Some(1),
                ..Default::default()
            },
        )];
        let error = publish_registry(
            &marker,
            &base,
            &files,
            b"bin/java.exe /#// 2222222222222222222222222222222222222222 0\n",
        )
        .expect_err("existing empty inventory must not be repaired");
        assert!(
            error
                .to_string()
                .starts_with("Automatic repair is disabled;")
        );
        assert!(fs::read(&marker).unwrap().is_empty());
    }
}
