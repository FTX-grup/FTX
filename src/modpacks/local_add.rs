//! Bounded, two-phase import. The journal contains names, identities and digests,
//! never one open handle per mod. Metadata is published only after every JAR.
use super::*;
use tempfile::TempDir;

#[cfg(windows)]
#[path = "local_add_windows.rs"]
mod platform;

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    pub(super) type Identity = (u64, u64);
    pub(super) fn identity(file: &File) -> Result<Identity> {
        let m = file.metadata()?;
        Ok((m.dev(), m.ino()))
    }
    pub(super) fn pin_dirs(path: &Path) -> Result<()> {
        root_check(path)
    }
    pub(super) fn pin_dir(path: &Path) -> Result<()> {
        no_link(path)
    }
    pub(super) fn open_regular(path: &Path) -> Result<File> {
        no_link(path)?;
        let f = File::open(path)?;
        ensure!(f.metadata()?.is_file(), "Expected regular file");
        Ok(f)
    }
    pub(super) fn open_source(path: &Path) -> Result<File> {
        open_regular(path)
    }
    pub(super) fn publish(file: &File, source: &Path, dest: &Path) -> Result<()> {
        ensure!(
            identity(file)? == identity(&open_regular(source)?)?,
            "Staged mod changed"
        );
        // Hard-link preserves no-clobber semantics on POSIX. The owner-only
        // staging directory retains its link until TempDir drops.
        fs::hard_link(source, dest)?;
        Ok(())
    }
    pub(super) fn unlink(file: &File, dest: &Path) -> Result<()> {
        if identity(file)? == identity(&open_regular(dest)?)? {
            fs::remove_file(dest)?;
        }
        Ok(())
    }
}

struct Pending {
    source: PathBuf,
    relative: PathBuf,
    id: platform::Identity,
    spec: StoredSpec,
}

impl Pending {
    fn verified(&self, file: &mut File, task: &Progress) -> Result<bool> {
        if platform::identity(file)? != self.id || file.metadata()?.len() != self.spec.size {
            return Ok(false);
        }
        let (hash, size) = stream_hash(file, &mut io::sink(), task, self.spec.size)?;
        Ok(hash == self.spec.sha512 && size == self.spec.size)
    }
    fn publish(&self, game: &Path, task: &Progress) -> Result<()> {
        let dest = checked_path(game, &self.relative)?;
        let mut file = platform::open_regular(&self.source)?;
        ensure!(self.verified(&mut file, task)?, "Staged local mod changed");
        task.check()?;
        platform::publish(&file, &self.source, &dest)
    }
    fn undo(&self, game: &Path, task: &Progress) -> Result<()> {
        let dest = checked_path(game, &self.relative)?;
        let mut file = match platform::open_regular(&dest) {
            Ok(file) => file,
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if self.verified(&mut file, task)? {
            platform::unlink(&file, &dest)?;
        }
        Ok(())
    }
}

fn stage(
    folder: &TempDir,
    sources: &[PathBuf],
    existing: &mut BTreeSet<String>,
    info: &mut Metadata,
    task: &Progress,
) -> Result<Vec<Pending>> {
    ensure!(
        info.managed.len().saturating_add(sources.len()) <= MAX_ENTRIES,
        "Too many managed files"
    );
    let mut total = 0;
    for spec in info.managed.values() {
        add_size(&mut total, spec.size)?;
    }
    let mut pending = Vec::with_capacity(sources.len());
    task.maximum(sources.len() as u64);
    for (index, source) in sources.iter().enumerate() {
        task.check()?;
        let name = source
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid mod filename")?;
        let relative = Path::new("mods").join(safe_relative(name)?);
        ensure!(
            is_mod(&relative) && existing.insert(path_key(&relative)),
            "Duplicate or invalid local JAR: {name}"
        );
        let mut input = platform::open_source(source)?;
        // Predictable ordinal names are valid only inside this fresh private staging directory.
        let path = folder.path().join(index.to_string());
        let mut output = File::create_new(&path)?;
        let (sha512, size) = stream_hash(&mut input, &mut output, task, MAX_CONTENT - total)?;
        add_size(&mut total, size)?;
        output.sync_all()?;
        let id = platform::identity(&output)?;
        let spec = StoredSpec {
            size,
            sha512,
            sha1: String::new(),
            mirrors: Vec::new(),
            optional: false,
        };
        info.managed.insert(rel_text(&relative), spec.clone());
        pending.push(Pending {
            source: path,
            relative,
            id,
            spec,
        });
        task.progress(index as u64 + 1);
    }
    Ok(pending)
}

fn commit(
    pending: &[Pending],
    game: &Path,
    task: &Progress,
    finish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut added = 0;
    let result = (|| {
        for entry in pending {
            task.check()?;
            entry.publish(game, task)?;
            added += 1;
        }
        task.check()?;
        finish()
    })();
    if let Err(primary) = result {
        // Do not let the user's cancellation interrupt cleanup.
        let cleanup = Progress::new();
        let mut failures = 0;
        for entry in pending[..added].iter().rev() {
            if entry.undo(game, &cleanup).is_err() {
                failures += 1;
            }
        }
        if failures != 0 {
            return Err(primary.context(format!(
                "Could not roll back {failures} local mod(s); original metadata preserved"
            )));
        }
        return Err(primary);
    }
    Ok(())
}

/// Stage copies before touching the instance. Never replace existing mods.
pub fn add_local_mods(
    root: &Path,
    entry: &PackEntry,
    files: &[PathBuf],
    task: &Progress,
) -> Result<()> {
    ensure!(
        !files.is_empty() && files.len() <= MAX_ENTRIES,
        "Choose local JAR files"
    );
    task.check()?;
    let _lock = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _disk_lock = lock_store(root)?;
    let mut info = current_metadata(root, entry, task)?;
    ensure!(info.pack.loader != "vanilla", "Mods require a mod loader");
    // The identity and duplicate-ID inventory were just verified under both store locks.
    verify_managed_payloads(entry, &info, task)?;
    let game = entry.game_dir();
    let _parents = platform::pin_dirs(&game)?;
    let mods_dir = checked_path(&game, Path::new("mods"))?;
    match fs::create_dir(&mods_dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let _live = platform::pin_dir(&mods_dir)?;
    let mut existing: BTreeSet<_> = info.managed.keys().map(|s| s.to_lowercase()).collect();
    for file in fs::read_dir(&mods_dir)? {
        existing.insert(path_key(&Path::new("mods").join(file?.file_name())));
    }
    let folder = Builder::new()
        .prefix(".adding-mods-")
        .tempdir_in(&entry.folder)?;
    let _stage = platform::pin_dir(folder.path())?;
    let pending = stage(&folder, files, &mut existing, &mut info, task)?;
    commit(&pending, &game, task, || {
        write_metadata(&entry.folder, &info)
    })
}

#[cfg(test)]
#[path = "local_add_tests.rs"]
mod tests;
