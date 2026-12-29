//! User-scoped Windows configuration guard. The editable JSON is a projection
//! of the last launcher-approved value, not a source of truth after migration.
//! DPAPI provides authenticated encryption; the fixed entropy labels separate
//! this data from other DPAPI uses. This is not protection against a process
//! with the same Windows user's permissions or against rollback of all files.
use super::{Config, Paths, lock_config, parse_object};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};
use std::os::windows::fs::MetadataExt;
use std::{
    fs::{self, File, Metadata},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

const MAX_CONFIG: u64 = 8 * 1024 * 1024;
const MAX_PROTECTED: u64 = MAX_CONFIG + 64 * 1024;
const GOOD_CONTEXT: &[u8] = b"FTX/config-guard/v1/last-good";
const REJECTED_CONTEXT: &[u8] = b"FTX/config-guard/v1/rejected";
const MARKER: &[u8] = b"FTX config guard initialized, version 1\n";

fn sibling(paths: &Paths, name: &str) -> PathBuf {
    paths.config.with_file_name(name)
}

fn backup_path(paths: &Paths) -> PathBuf {
    sibling(paths, ".config-guard-v1.dat")
}

fn marker_path(paths: &Paths) -> PathBuf {
    sibling(paths, ".config-guard-v1.marker")
}

fn rejected_path(paths: &Paths) -> PathBuf {
    // Retain the latest rejected input, encrypted, rather than accumulating a
    // collection of potentially sensitive plaintext copies.
    sibling(paths, ".config-rejected-v1.dat")
}

fn no_reparse(metadata: &Metadata) -> bool {
    !metadata.file_type().is_symlink() && metadata.file_attributes() & 0x400 == 0
}

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => bail!("Cannot inspect launcher configuration; files were not altered"),
    }
}

pub(super) fn check_directory(path: &Path) -> Result<()> {
    if let Some(meta) = metadata(path)? {
        ensure!(
            meta.is_dir() && no_reparse(&meta),
            "Unsafe launcher configuration directory; files were not altered"
        );
    }
    Ok(())
}

pub(super) fn check_regular_file(path: &Path) -> Result<()> {
    if let Some(meta) = metadata(path)? {
        ensure!(
            meta.is_file() && no_reparse(&meta),
            "Unsafe launcher configuration file; files were not altered"
        );
    }
    Ok(())
}

fn read_optional(path: &Path, max: u64) -> Result<Option<Vec<u8>>> {
    check_regular_file(path)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => bail!("Cannot read launcher configuration; files were not altered"),
    };
    let meta = file
        .metadata()
        .context("Cannot inspect launcher configuration")?;
    ensure!(
        meta.is_file() && no_reparse(&meta) && meta.len() <= max,
        "Unsafe or oversized launcher configuration; files were not altered"
    );
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .context("Cannot read launcher configuration")?;
    ensure!(
        bytes.len() as u64 <= max,
        "Oversized launcher configuration; files were not altered"
    );
    Ok(Some(bytes))
}

fn replace_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    check_regular_file(path)?;
    let parent = path
        .parent()
        .context("Invalid launcher configuration path")?;
    check_directory(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .context("Cannot create temporary launcher configuration")?;
    temp.write_all(bytes)
        .context("Cannot write launcher configuration")?;
    temp.as_file()
        .sync_all()
        .context("Cannot flush launcher configuration")?;
    check_regular_file(path)?;
    temp.persist(path)
        .map_err(|_| anyhow::anyhow!("Cannot replace launcher configuration"))?;
    Ok(())
}

/// Scope to the current signed-in Windows user. The context is a purpose
/// identifier, not a secret or key; DPAPI handles key storage and MAC checks.
pub(crate) fn dpapi(data: &[u8], context: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    let src = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len())?,
        pbData: data.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(context.len())?,
        pbData: context.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // The input buffers remain live until the synchronous Windows call returns.
    let okay = unsafe {
        if encrypt {
            CryptProtectData(
                &src,
                null(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &src,
                null_mut(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
    };
    if okay == 0 || out.pbData.is_null() {
        if !out.pbData.is_null() {
            unsafe {
                LocalFree(out.pbData.cast());
            }
        }
        bail!("Windows could not authenticate or protect launcher configuration")
    }
    let max = if encrypt { MAX_PROTECTED } else { MAX_CONFIG };
    let result = unsafe {
        let len = out.cbData as usize;
        let bytes = (u64::from(out.cbData) <= max)
            .then(|| std::slice::from_raw_parts(out.pbData, len).to_vec());
        std::ptr::write_bytes(out.pbData, 0, len);
        LocalFree(out.pbData.cast());
        bytes
    };
    result.context("Invalid protected launcher configuration size")
}

fn validated_object(paths: &Paths, bytes: &[u8]) -> Result<Map<String, Value>> {
    let object = parse_object(bytes)?;
    // Respect the existing legacy parsing/normalization and path validation
    // before making an unsigned file a verified baseline.
    Config::from_optional_object(paths, Some(object.clone()))?;
    Ok(object)
}

fn write_backup(paths: &Paths, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() as u64 <= MAX_CONFIG,
        "Launcher configuration is too large; files were not altered"
    );
    let protected = dpapi(bytes, GOOD_CONTEXT, true)?;
    replace_atomic(&backup_path(paths), &protected)
}

fn ensure_marker(paths: &Paths) -> Result<()> {
    let marker = marker_path(paths);
    check_regular_file(&marker)?;
    if metadata(&marker)?.is_none() {
        replace_atomic(&marker, MARKER)?;
    }
    Ok(())
}

fn quarantine(paths: &Paths, bytes: &[u8]) -> Result<()> {
    let protected = dpapi(bytes, REJECTED_CONTEXT, true)
        .context("Cannot preserve altered launcher configuration")?;
    replace_atomic(&rejected_path(paths), &protected)
        .context("Cannot preserve altered launcher configuration")
}

fn reconcile_primary(paths: &Paths, good: &[u8]) -> Result<()> {
    match read_optional(&paths.config, MAX_CONFIG)? {
        Some(current) if current == good => Ok(()),
        Some(current) => {
            // Never overwrite an edit unless its encrypted quarantine write
            // succeeds. Never parse/integrate untrusted changed JSON.
            quarantine(paths, &current)?;
            replace_atomic(&paths.config, good)
        }
        None => replace_atomic(&paths.config, good),
    }
}

pub(super) fn load(paths: &Paths) -> Result<Option<Map<String, Value>>> {
    let parent = paths
        .config
        .parent()
        .context("Invalid launcher configuration path")?;
    check_directory(&paths.root)?;
    check_directory(parent)?;
    // Maintain the existing read-only first-run behavior. A missing projection
    // but an existing guard is not a new installation.
    if metadata(&paths.config)?.is_none()
        && metadata(&backup_path(paths))?.is_none()
        && metadata(&marker_path(paths))?.is_none()
    {
        return Ok(None);
    }
    let _lock = lock_config(paths)?;
    load_locked(paths)
}

/// Must be called with the launcher configuration lock held.
pub(super) fn load_locked(paths: &Paths) -> Result<Option<Map<String, Value>>> {
    let marker = marker_path(paths);
    check_regular_file(&marker)?;
    let initialized = metadata(&marker)?.is_some();
    match read_optional(&backup_path(paths), MAX_PROTECTED)? {
        Some(record) => {
            let good = dpapi(&record, GOOD_CONTEXT, false)
                .context("Protected launcher configuration is damaged; files were not altered")?;
            let object = validated_object(paths, &good)
                .context("Protected launcher configuration is invalid; files were not altered")?;
            // A valid backup without the marker is an interrupted initialization.
            ensure_marker(paths)?;
            reconcile_primary(paths, &good)?;
            Ok(Some(object))
        }
        None => {
            // Do not allow an unsigned primary to become a new trusted baseline
            // if the independently retained initialization marker exists.
            ensure!(
                !initialized,
                "Protected launcher configuration is missing; files were not altered"
            );
            let Some(legacy) = read_optional(&paths.config, MAX_CONFIG)? else {
                return Ok(None);
            };
            let object = validated_object(paths, &legacy)?;
            write_backup(paths, &legacy)?;
            ensure_marker(paths)?;
            // Preserve the original legacy file format; only reconcile if an
            // external writer changed it during the initial migration.
            reconcile_primary(paths, &legacy)?;
            Ok(Some(object))
        }
    }
}

/// Commit the verified backup first, then publish the human-readable mirror.
/// If interrupted after the protected commit, the next load recovers the new
/// approved bytes; before that commit the previous protected value wins.
pub(super) fn commit_locked(paths: &Paths, bytes: &[u8]) -> Result<()> {
    validated_object(paths, bytes)?;
    // Reconcile any external edit that occurred since the save's first read.
    load_locked(paths)?;
    // Use the authenticated value, never a new read of the editable mirror,
    // when distinguishing an intervening edit from the previous projection.
    let previous = read_optional(&backup_path(paths), MAX_PROTECTED)?
        .map(|record| dpapi(&record, GOOD_CONTEXT, false))
        .transpose()?;
    if previous.as_deref() == Some(bytes) {
        return reconcile_primary(paths, bytes);
    }
    write_backup(paths, bytes)?;
    ensure_marker(paths)?;
    if let Some(current) = read_optional(&paths.config, MAX_CONFIG)? {
        if previous.as_deref() != Some(current.as_slice()) && current != bytes {
            quarantine(paths, &current)?;
        }
    }
    replace_atomic(&paths.config, bytes)
}

/// Recheck an already initialized store, without migrating unsigned data.
fn repair_if_needed(paths: &Paths) -> Result<()> {
    let _lock = lock_config(paths)?;
    ensure!(
        metadata(&backup_path(paths))?.is_some() || metadata(&marker_path(paths))?.is_some(),
        "Protected launcher configuration is missing; files were not altered"
    );
    load_locked(paths)?;
    Ok(())
}

type FileStamp = Option<(u64, u64, u64, u32)>;

#[derive(Clone, PartialEq, Eq)]
struct Signature {
    primary: FileStamp,
    backup: FileStamp,
    marker: FileStamp,
}

impl Signature {
    fn read(paths: &Paths) -> Result<Self> {
        let stamp = |path: &Path| -> Result<FileStamp> {
            Ok(metadata(path)?.map(|meta| {
                (
                    meta.creation_time(),
                    meta.last_write_time(),
                    meta.file_size(),
                    meta.file_attributes(),
                )
            }))
        };
        Ok(Self {
            primary: stamp(&paths.config)?,
            backup: stamp(&backup_path(paths))?,
            marker: stamp(&marker_path(paths))?,
        })
    }

    fn guarded(&self) -> bool {
        self.backup.is_some() || self.marker.is_some()
    }
}

/// No GUI repaints or DPAPI calls for unchanged files. Wait for a stable
/// metadata change before inspecting it to avoid racing an editor's write.
/// The watch never imports a hand-created file into an uninitialized store.
pub(super) struct Watch {
    stop: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl Watch {
    pub(super) fn start(paths: Paths, on_error: impl Fn() + Send + 'static) -> Result<Self> {
        use std::sync::{Arc, Condvar, Mutex};
        use std::time::Duration;
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("ftx-config-guard".into())
            .spawn(move || {
                let (flag, wake) = &*signal;
                let mut seen_guard = false;
                let mut verified = None;
                let mut candidate = None;
                let mut reported_error = false;
                loop {
                    if *flag.lock().unwrap_or_else(|e| e.into_inner()) {
                        break;
                    }
                    let result = Signature::read(&paths).and_then(|next| {
                        seen_guard |= next.guarded();
                        if !seen_guard || verified.as_ref() == Some(&next) {
                            candidate = None;
                            return Ok(());
                        }
                        if candidate.as_ref() == Some(&next) {
                            if *flag.lock().unwrap_or_else(|e| e.into_inner()) {
                                return Ok(());
                            }
                            repair_if_needed(&paths)?;
                            // Keep the observed pre-repair signature; if the
                            // projection changed again during repair, its next
                            // signature still causes an independent check.
                            verified = Some(next);
                            candidate = None;
                        } else {
                            candidate = Some(next);
                        }
                        Ok(())
                    });
                    match result {
                        Ok(()) if candidate.is_none() => reported_error = false,
                        Err(e) if e.is::<super::SettingsBusy>() => {} // retry on next poll
                        Err(_) if !reported_error => {
                            reported_error = true;
                            on_error();
                        }
                        _ => {}
                    }
                    let stopped = flag.lock().unwrap_or_else(|e| e.into_inner());
                    let (stopped, _) = wake
                        .wait_timeout_while(stopped, Duration::from_millis(750), |v| !*v)
                        .unwrap_or_else(|e| e.into_inner());
                    if *stopped {
                        break;
                    }
                }
            })
            .context("Could not start launcher configuration protection")?;
        Ok(Self { stop })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
        wake.notify_all();
        // Do not block UI shutdown on an external process holding the file
        // lock. An already-started atomic repair may finish; no new one starts.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn isolated() -> (tempfile::TempDir, Paths) {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().join("ftx-fixture"));
        (temp, paths)
    }

    #[test]
    fn legacy_migration_manual_change_recovery_and_official_saves() {
        let (_temp, paths) = isolated();
        fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
        let legacy = b"\xef\xbb\xbf{\"nickname\":\"Legacy\",\"future_setting\":\"known\"}\n";
        fs::write(&paths.config, legacy).unwrap();
        let mut cfg = Config::load(&paths).unwrap();
        assert_eq!(cfg.nickname, "Legacy");
        assert_eq!(fs::read(&paths.config).unwrap(), legacy);
        assert!(backup_path(&paths).is_file());
        assert!(marker_path(&paths).is_file());

        let altered = b"{\"nickname\":\"Manual\",\"future_setting\":\"untrusted\",\"credential\":\"synthetic-edit\"}";
        fs::write(&paths.config, altered).unwrap();
        assert_eq!(Config::load(&paths).unwrap().nickname, "Legacy");
        assert_eq!(fs::read(&paths.config).unwrap(), legacy);
        let quarantined = fs::read(rejected_path(&paths)).unwrap();
        assert_eq!(
            dpapi(&quarantined, REJECTED_CONTEXT, false).unwrap(),
            altered
        );
        assert!(
            !quarantined
                .windows(b"synthetic-edit".len())
                .any(|v| v == b"synthetic-edit")
        );

        // Edit after load, then use the official save path. Known settings
        // advance, but unknown keys are inherited only from verified bytes.
        fs::write(&paths.config, altered).unwrap();
        cfg.nickname = "Official".into();
        cfg.save(&paths).unwrap();
        let official = fs::read(&paths.config).unwrap();
        let object: Value = serde_json::from_slice(&official).unwrap();
        assert_eq!(object["nickname"], "Official");
        assert_eq!(object["future_setting"], "known");
        assert!(object.get("credential").is_none());

        // Replay a previously approved primary, with the current backup
        // untouched: the latest approved value wins, not the old projection.
        fs::write(&paths.config, legacy).unwrap();
        assert_eq!(Config::load(&paths).unwrap().nickname, "Official");
        assert_eq!(fs::read(&paths.config).unwrap(), official);
    }

    #[test]
    fn malformed_or_missing_primary_recovers_without_reset() {
        let (_temp, paths) = isolated();
        let mut cfg = Config {
            nickname: "Recovery".into(),
            ..Config::default()
        };
        cfg.save(&paths).unwrap();
        let original = fs::read(&paths.config).unwrap();
        fs::write(&paths.config, b"not JSON").unwrap();
        assert_eq!(Config::load(&paths).unwrap(), cfg.normalized());
        assert_eq!(fs::read(&paths.config).unwrap(), original);
        fs::remove_file(&paths.config).unwrap();
        assert_eq!(Config::load(&paths).unwrap().nickname, "Recovery");
        assert_eq!(fs::read(&paths.config).unwrap(), original);
    }

    #[test]
    fn damaged_or_missing_authenticated_backup_never_trusts_primary_again() {
        let (_temp, paths) = isolated();
        Config::default().save(&paths).unwrap();
        let marker = marker_path(&paths);
        let original_record = fs::read(backup_path(&paths)).unwrap();
        let altered = br#"{"nickname":"Untrusted"}"#;
        fs::write(&paths.config, altered).unwrap();
        fs::write(backup_path(&paths), b"forged data").unwrap();
        assert!(Config::load(&paths).is_err());
        assert!(Config::default().save(&paths).is_err());
        assert_eq!(fs::read(&paths.config).unwrap(), altered);
        fs::remove_file(backup_path(&paths)).unwrap();
        assert!(marker.exists());
        assert!(Config::load(&paths).is_err());
        assert!(Config::default().save(&paths).is_err());
        assert_eq!(fs::read(&paths.config).unwrap(), altered);
        fs::write(backup_path(&paths), original_record).unwrap();
        assert_eq!(Config::load(&paths).unwrap().nickname, "Player");
    }

    #[test]
    fn watcher_repairs_a_manual_edit_without_restart_or_save() {
        let (_temp, paths) = isolated();
        Config::default().save(&paths).unwrap();
        let approved = fs::read(&paths.config).unwrap();
        let (error_tx, error_rx) = std::sync::mpsc::channel();
        let watch = Watch::start(paths.clone(), move || {
            let _ = error_tx.send(());
        })
        .unwrap();
        fs::write(&paths.config, br#"{"nickname":"Manual"}"#).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            assert!(error_rx.try_recv().is_err());
            if fs::read(&paths.config).unwrap() == approved {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "watch did not restore an edit"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        drop(watch);
    }

    #[test]
    fn watcher_does_not_migrate_a_hand_created_first_run_file() {
        let (_temp, paths) = isolated();
        fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
        let watch = Watch::start(paths.clone(), || panic!("uninitialized store failed")).unwrap();
        let manual = br#"{"nickname":"Manual"}"#;
        fs::write(&paths.config, manual).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1700));
        assert!(!backup_path(&paths).exists());
        assert!(!marker_path(&paths).exists());
        assert_eq!(fs::read(&paths.config).unwrap(), manual);
        drop(watch);
    }

    #[test]
    fn backup_first_recovers_interrupted_commit_and_initialization() {
        let (_temp, paths) = isolated();
        Config::default().save(&paths).unwrap();
        let old = fs::read(&paths.config).unwrap();
        let next = serde_json::to_vec_pretty(&json!({"nickname":"Latest"})).unwrap();
        {
            let _lock = lock_config(&paths).unwrap();
            // Simulate interruption after durable protected commit, before
            // the readable projection and initialization marker were published.
            write_backup(&paths, &next).unwrap();
            fs::remove_file(marker_path(&paths)).unwrap();
        }
        assert_eq!(fs::read(&paths.config).unwrap(), old);
        assert_eq!(Config::load(&paths).unwrap().nickname, "Latest");
        assert_eq!(fs::read(&paths.config).unwrap(), next);
        assert!(marker_path(&paths).exists());
    }
}
