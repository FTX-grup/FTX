mod archive;
#[cfg(test)]
mod tests;
use archive::import_archive;
pub use archive::read_mrpack;
mod local_add;
pub use local_add::add_local_mods;

pub(crate) mod cover;

use crate::{
    backend::{DownloadSpec, MODRINTH_GROWTH_BUDGET, download_modpack_files, matches},
    progress::Progress,
};
use anyhow::{Context, Result, bail, ensure};
use image::{DynamicImage, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::{Builder, NamedTempFile};
use uuid::Uuid;

const MAX_CONTENT: u64 = 16 * 1024 * 1024 * 1024;
const MAX_INDEX: u64 = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
static STORE_LOCK: Mutex<()> = Mutex::new(());

fn vanilla() -> String {
    "vanilla".into()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pack {
    pub name: String,
    pub game: String,
    #[serde(default = "vanilla")]
    pub loader: String,
    #[serde(default)]
    pub version: String,
}

impl Pack {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty()
                && self.name.chars().count() <= 80
                && !self.name.chars().any(char::is_control),
            "Invalid modpack name"
        );
        ensure!(valid_game_version(&self.game), "Invalid Minecraft version");
        ensure!(
            matches!(
                self.loader.as_str(),
                "vanilla" | "fabric" | "forge" | "neoforge" | "quilt"
            ),
            "Unsupported mod loader"
        );
        ensure!(
            if self.loader == "vanilla" {
                self.version.is_empty()
            } else {
                version_syntax(&self.version, b".+_~-")
            },
            "Invalid loader version"
        );
        Ok(())
    }
    fn base_label(&self) -> String {
        let loader = match self.loader.as_str() {
            "vanilla" => "Vanilla",
            "fabric" => "Fabric",
            "forge" => "Forge",
            "neoforge" => "NeoForge",
            "quilt" => "Quilt",
            other => other,
        };
        format!("{loader} {}", self.game)
    }
    pub fn label(&self) -> String {
        let base = self.base_label();
        if self.name.to_lowercase() == base.to_lowercase() {
            self.name.clone()
        } else {
            format!("{}  ·  {base}", self.name)
        }
    }
}

/// Validate one on-disk game ID, including the internal spaces in Mojang pre-release IDs.
/// Catalogue membership and download verification are separate from filename safety.
pub(crate) fn valid_game_version(value: &str) -> bool {
    version_syntax(value, b".+_~- ") && !value.ends_with(['.', ' ']) && !windows_reserved(value)
}

fn version_syntax(value: &str, punctuation: &[u8]) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || punctuation.contains(&c))
}

#[derive(Clone, Debug)]
pub struct PackEntry {
    pub id: String,
    pub folder: PathBuf,
    pub pack: Option<Pack>,
    pub broken: bool,
    pub problem: Option<String>,
}
impl PackEntry {
    pub fn game_dir(&self) -> PathBuf {
        self.folder.join("game")
    }
    pub fn label(&self) -> String {
        let folder_name = self
            .folder
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        if let Some(pack) = &self.pack {
            let label = pack.label();
            if self.problem.as_deref() == Some("duplicate")
                || (folder_name != pack.name
                    && folder_name != folder_name_for(pack)
                    && !valid_id(&folder_name))
            {
                format!("{folder_name}  ·  {label}")
            } else {
                label
            }
        } else {
            folder_name.into_owned()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredSpec {
    size: u64,
    // Optional describes the publisher's install choice, not whether a selected file is verified.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    optional: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    sha1: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    sha512: String,
    #[serde(default)]
    mirrors: Vec<String>,
}
impl StoredSpec {
    fn validate(mut self, local: bool) -> Result<Self> {
        ensure!(self.size <= MAX_CONTENT, "Modpack exceeds maximum size");
        ensure!(
            !self.sha1.is_empty() || !self.sha512.is_empty(),
            "Missing checksum"
        );
        for (value, len) in [(&self.sha1, 40), (&self.sha512, 128)] {
            ensure!(
                value.is_empty()
                    || value.len() == len && value.bytes().all(|c| c.is_ascii_hexdigit()),
                "Invalid checksum"
            );
        }
        self.sha1.make_ascii_lowercase();
        self.sha512.make_ascii_lowercase();
        let mut mirrors = Vec::new();
        for value in self.mirrors {
            if trusted_url(&value) && !mirrors.contains(&value) {
                mirrors.push(value);
                if mirrors.len() == 8 {
                    break;
                }
            }
        }
        ensure!(!mirrors.is_empty() || local, "No trusted download mirror");
        self.mirrors = mirrors;
        Ok(self)
    }
    fn download(&self) -> DownloadSpec {
        DownloadSpec {
            urls: self.mirrors.clone(),
            size: Some(self.size),
            sha1: (!self.sha1.is_empty()).then(|| self.sha1.clone()),
            sha512: (!self.sha512.is_empty()).then(|| self.sha512.clone()),
        }
    }
}

fn trusted_url(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some("cdn.modrinth.com" | "github.com" | "raw.githubusercontent.com" | "gitlab.com")
        )
}

fn windows_reserved(name: &str) -> bool {
    crate::windows_names::reserved_stem(
        name.split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' '),
    )
}
fn safe_relative(value: &str) -> Result<PathBuf> {
    let mut result = PathBuf::new();
    for component in value.split(['/', '\\']) {
        ensure!(!component.is_empty() && !component.ends_with(['.', ' ']) &&
                !windows_reserved(component) && !component.chars().any(|c| c.is_control() ||
                    matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')),
            "Unsafe modpack path");
        result.push(component);
    }
    ensure!(
        result
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_))),
        "Unsafe modpack path"
    );
    Ok(result)
}
fn rel_text(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
fn path_key(path: &Path) -> String {
    rel_text(path).to_lowercase()
}
fn is_mod(path: &Path) -> bool {
    path.components().count() >= 2
        && path
            .components()
            .next()
            .is_some_and(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("mods"))
        && path
            .extension()
            .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("jar"))
}
fn check_file_tree<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Result<()> {
    let keys: BTreeSet<_> = paths.into_iter().map(path_key).collect();
    for key in &keys {
        for (index, _) in key.match_indices('/') {
            ensure!(
                !keys.contains(&key[..index]),
                "Conflicting modpack file and directory paths"
            );
        }
    }
    Ok(())
}
fn add_size(total: &mut u64, size: u64) -> Result<()> {
    *total = total
        .checked_add(size)
        .context("Modpack exceeds maximum size")?;
    ensure!(*total <= MAX_CONTENT, "Modpack exceeds maximum size");
    Ok(())
}
const IMPORT_DISK_RESERVE: u64 = 16 * 1024 * 1024;

fn import_space_needed(
    archive: &Mrpack,
    include_optional: bool,
    local: &[PathBuf],
) -> Result<(u64, u64)> {
    let mut payload = 0;
    for f in archive
        .files
        .values()
        .filter(|f| !f.optional || include_optional)
    {
        add_size(&mut payload, f.spec.size)?;
    }
    for f in archive.overrides.values() {
        add_size(&mut payload, f.size)?;
    }
    for f in local {
        add_size(&mut payload, fs::metadata(f)?.len())?;
    }
    // Reserve the bounded authoritative Modrinth correction budget before
    // writing anything. Even if every correction grows a payload, it cannot
    // exceed MAX_CONTENT or the checked available space.
    let growth = MODRINTH_GROWTH_BUDGET.min(MAX_CONTENT - payload);
    let required = fs::metadata(&archive.path)?
        .len()
        .checked_add(payload)
        .and_then(|n| n.checked_add(growth))
        .and_then(|n| n.checked_add(IMPORT_DISK_RESERVE))
        .context("Modpack exceeds maximum size")?;
    Ok((required, growth))
}

#[cfg(windows)]
fn check_import_space(root: &Path, required: u64) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0u64;
    // Directory has already been checked as an existing, non-reparse-point store root.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error())
            .context("Cannot check free space for modpack import");
    }
    ensure!(
        available >= required,
        "Not enough free space for modpack import ({required} bytes required)"
    );
    Ok(())
}

fn no_link(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                !metadata.file_type().is_symlink(),
                "Linked modpack paths are not allowed"
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    metadata.file_attributes() & 0x400 == 0,
                    "Linked modpack paths are not allowed"
                );
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn checked_path(base: &Path, path: &Path) -> Result<PathBuf> {
    no_link(base)?;
    let mut target = base.to_path_buf();
    let safe = safe_relative(&rel_text(path))?;
    for component in safe.components() {
        target.push(component.as_os_str());
        no_link(&target)?;
    }
    Ok(target)
}

#[derive(Debug)]
pub(crate) struct ArchivePathConflict {
    pub(crate) relative: String,
    first_size: u64,
    second_size: u64,
}
impl std::fmt::Display for ArchivePathConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Duplicate modpack file path: {} ({} and {} bytes)",
            self.relative, self.first_size, self.second_size
        )
    }
}
impl std::error::Error for ArchivePathConflict {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ArchiveFile {
    path: PathBuf,
    spec: StoredSpec,
    optional: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OverrideFile {
    path: PathBuf,
    zip_index: usize,
    size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mrpack {
    pub pack: Pack,
    pub optional_count: usize,
    path: PathBuf,
    digest: String,
    files: BTreeMap<String, ArchiveFile>,
    overrides: BTreeMap<String, OverrideFile>,
}

impl Mrpack {
    /// SHA-512 of the entire input file, already calculated for consistent preview/import.
    pub(crate) fn archive_digest(&self) -> &str {
        &self.digest
    }

    pub fn file_count(&self) -> usize {
        self.files.len() + self.overrides.len()
    }
}

fn lowercase_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        result.push(HEX[(b >> 4) as usize] as char);
        result.push(HEX[(b & 15) as usize] as char);
    }
    result
}
fn stream_hash<R: Read, W: Write>(
    source: &mut R,
    output: &mut W,
    task: &Progress,
    limit: u64,
) -> Result<(String, u64)> {
    let mut hash = Sha512::new();
    let mut buffer = [0u8; 256 * 1024];
    let mut length = 0u64;
    loop {
        task.check()?;
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        length = length
            .checked_add(n as u64)
            .context("File exceeds maximum size")?;
        ensure!(length <= limit, "File exceeds declared size");
        hash.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
    }
    Ok((lowercase_hex(&hash.finalize()), length))
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Metadata {
    id: String,
    pack: Pack,
    managed: BTreeMap<String, StoredSpec>,
}

#[derive(Serialize, Deserialize)]
struct DiskPack {
    #[serde(default)]
    id: Option<String>,
    #[serde(flatten)]
    pack: Pack,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    managed_mods: BTreeMap<String, StoredSpec>,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn folder_name_for(pack: &Pack) -> String {
    let mut name = String::new();
    for c in pack.name.chars() {
        if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            if !name.ends_with('_') {
                name.push('_');
            }
        } else {
            name.push(c);
        }
    }
    let mut name = name.trim_matches([' ', '.']).to_owned();
    if name.is_empty() || name.chars().all(|c| c == '_') {
        name = pack.base_label();
    }
    if windows_reserved(&name) || valid_id(&name) {
        name.insert(0, '_');
    }
    name
}
fn root_check(root: &Path) -> Result<()> {
    for parent in root.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        no_link(parent)?;
    }
    Ok(())
}
/// A persistent lock file serializes commit phases across launcher processes.
fn lock_store(root: &Path) -> Result<File> {
    root_check(root)?;
    let path = root.join(".lock");
    no_link(&path)?;
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)?;
    ensure!(file.metadata()?.is_file(), "Invalid modpack lock");
    file.lock().context("Cannot lock modpack storage")?;
    no_link(&path)?;
    Ok(file)
}
fn destination(root: &Path, pack: &Pack) -> Result<PathBuf> {
    let names: BTreeSet<_> = fs::read_dir(root)?
        .map(|item| item.map(|entry| entry.file_name().to_string_lossy().to_lowercase()))
        .collect::<io::Result<_>>()?;
    let base = folder_name_for(pack);
    let mut name = base.clone();
    let mut suffix = 2u32;
    while names.contains(&name.to_lowercase()) {
        name = format!("{base} ({suffix})");
        suffix = suffix.checked_add(1).context("Too many modpacks")?;
    }
    Ok(root.join(name))
}

fn read_metadata(folder: &Path) -> Result<Metadata> {
    no_link(folder)?;
    let file = folder.join("pack.json");
    let game = folder.join("game");
    no_link(&file)?;
    no_link(&game)?;
    ensure!(game.is_dir() && file.is_file(), "Invalid modpack metadata");
    ensure!(
        file.metadata()?.len() <= MAX_INDEX,
        "Modpack metadata is too large"
    );
    let mut bytes = Vec::new();
    File::open(&file)?
        .take(MAX_INDEX + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_INDEX,
        "Modpack metadata is too large"
    );
    let value: DiskPack =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))?;
    let uid = value.id.unwrap_or_else(|| {
        folder
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    });
    ensure!(valid_id(&uid), "Invalid modpack identifier");
    value.pack.validate()?;
    let mut managed = BTreeMap::new();
    let mut keys = BTreeSet::new();
    let mut total = 0;
    for (name, spec) in value.managed_mods {
        let relative = safe_relative(&name)?;
        ensure!(
            is_mod(&relative) && keys.insert(path_key(&relative)),
            "Invalid managed mod path"
        );
        let is_local = spec.mirrors.is_empty();
        let spec = spec.validate(is_local)?;
        add_size(&mut total, spec.size)?;
        managed.insert(rel_text(&relative), spec);
    }
    check_file_tree(managed.keys().map(Path::new))?;
    Ok(Metadata {
        id: uid,
        pack: value.pack,
        managed,
    })
}
fn write_metadata(folder: &Path, info: &Metadata) -> Result<()> {
    no_link(folder)?;
    let dest = folder.join("pack.json");
    no_link(&dest)?;
    let data = serde_json::to_vec_pretty(&DiskPack {
        id: Some(info.id.clone()),
        pack: info.pack.clone(),
        managed_mods: info.managed.clone(),
    })?;
    ensure!(
        data.len() as u64 <= MAX_INDEX,
        "Modpack metadata is too large"
    );
    let mut temp = NamedTempFile::new_in(folder)?;
    temp.write_all(&data)?;
    temp.as_file().sync_all()?;
    no_link(&dest)?;
    temp.persist(&dest).map_err(|e| e.error)?;
    Ok(())
}
fn broken_entry(folder: PathBuf) -> PackEntry {
    let hash = Sha512::digest(folder.to_string_lossy().as_bytes());
    let key = lowercase_hex(&hash);
    PackEntry {
        id: format!("pack:invalid:{}", &key[..32]),
        folder,
        pack: None,
        broken: true,
        problem: Some("invalid".into()),
    }
}
fn good_entry(folder: PathBuf, info: &Metadata) -> PackEntry {
    PackEntry {
        id: format!("pack:{}", info.id),
        folder,
        pack: Some(info.pack.clone()),
        broken: false,
        problem: None,
    }
}

fn scan(root: &Path, progress: &Progress, check_mods: bool) -> Result<Vec<PackEntry>> {
    root_check(root)?;
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut result = Vec::<(SystemTime, PackEntry)>::new();
    let mut ids = BTreeMap::<String, Vec<usize>>::new();
    for item in fs::read_dir(root)? {
        progress.check()?;
        let item = item?;
        let folder = item.path();
        let name = item.file_name();
        if name.to_string_lossy().starts_with('.') || no_link(&folder).is_err() || !folder.is_dir()
        {
            continue;
        }
        let file = folder.join("pack.json");
        if !file.exists() && !folder.join("game").exists() {
            continue;
        }
        let (stamp, mut entry) = match read_metadata(&folder) {
            Ok(info) => {
                let mut entry = good_entry(folder.clone(), &info);
                ids.entry(info.id.clone()).or_default().push(result.len());
                if check_mods {
                    for (path, spec) in &info.managed {
                        progress.check()?;
                        let ready = checked_path(&entry.game_dir(), Path::new(path))
                            .is_ok_and(|p| matches(&p, &spec.download()));
                        if !ready {
                            entry.broken = true;
                            entry.problem = Some(format!("missing_mod:{path}"));
                            break;
                        }
                    }
                }
                let stamp = file
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                (stamp, entry)
            }
            Err(_) => (UNIX_EPOCH, broken_entry(folder.clone())),
        };
        // Ensure invalid metadata can never be mistaken for a launchable instance.
        if entry.pack.is_none() {
            entry.broken = true;
        }
        result.push((stamp, entry));
    }
    for group in ids.values().filter(|group| group.len() > 1) {
        for index in group {
            result[*index].1.broken = true;
            result[*index].1.problem = Some("duplicate".into());
        }
    }
    result.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.folder.cmp(&b.1.folder)));
    Ok(result.into_iter().map(|(_, entry)| entry).collect())
}
pub fn list(root: &Path, progress: &Progress) -> Result<Vec<PackEntry>> {
    scan(root, progress, true)
}

/// Enumerate validated identities and duplicate/invalid metadata without reading
/// managed mod payloads. A valid metadata entry is NOT proof of readiness.
pub(crate) fn list_metadata(root: &Path, progress: &Progress) -> Result<Vec<PackEntry>> {
    scan(root, progress, false)
}

#[derive(Debug)]
pub(crate) struct PackNameTaken;

impl std::fmt::Display for PackNameTaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("A modpack with that name already exists")
    }
}
impl std::error::Error for PackNameTaken {}

fn check_name(root: &Path, pack: &Pack, progress: &Progress) -> Result<()> {
    let name = pack.name.to_lowercase();
    ensure!(
        !scan(root, progress, false)?.iter().any(|e| e
            .pack
            .as_ref()
            .is_some_and(|p| p.name.to_lowercase() == name)),
        PackNameTaken
    );
    Ok(())
}
fn check_membership(root: &Path, folder: &Path) -> Result<()> {
    root_check(root)?;
    ensure!(
        folder.parent() == Some(root)
            && folder
                .file_name()
                .is_some_and(|s| !s.to_string_lossy().starts_with('.')),
        "Invalid modpack folder"
    );
    no_link(folder)
}
fn current_metadata(root: &Path, entry: &PackEntry, progress: &Progress) -> Result<Metadata> {
    check_membership(root, &entry.folder)?;
    let info = read_metadata(&entry.folder)?;
    ensure!(
        entry.id == format!("pack:{}", info.id) && entry.pack.as_ref() == Some(&info.pack),
        "The modpack changed; refresh the catalog"
    );
    let current = scan(root, progress, false)?
        .into_iter()
        .filter(|e| e.id == entry.id)
        .collect::<Vec<_>>();
    ensure!(
        current.len() == 1 && current[0].folder == entry.folder,
        "Duplicate or changed modpack"
    );
    Ok(info)
}
/// Resolve the exact selected instance from validated metadata without hashing
/// any mod payloads. This is not a readiness or integrity check: callers that
/// prepare or launch a game must still run verify_mods_strict on this result.
pub(crate) fn selected_metadata(
    root: &Path,
    entry: &PackEntry,
    progress: &Progress,
) -> Result<PackEntry> {
    progress.check()?;
    let info = current_metadata(root, entry, progress)?;
    Ok(good_entry(entry.folder.clone(), &info))
}

pub fn reassign_id(root: &Path, entry: &PackEntry) -> Result<String> {
    reassign_id_with_progress(root, entry, &Progress::new())
}

pub(crate) fn reassign_id_with_progress(
    root: &Path,
    entry: &PackEntry,
    progress: &Progress,
) -> Result<String> {
    progress.check()?;
    let _lock = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _disk_lock = lock_store(root)?;
    check_membership(root, &entry.folder)?;
    let current = scan(root, progress, false)?;
    let current = current
        .iter()
        .find(|e| e.id == entry.id && e.folder == entry.folder)
        .context("The modpack changed; refresh the catalog")?;
    ensure!(
        current.problem.as_deref() == Some("duplicate"),
        "The selected modpack is not a duplicate"
    );
    let mut info = read_metadata(&entry.folder)?;
    info.id = Uuid::new_v4().simple().to_string();
    progress.check()?; // Last cancellable point before atomic metadata publication.
    write_metadata(&entry.folder, &info)?;
    Ok(format!("pack:{}", info.id))
}

/// Readable legacy paths remain valid until this explicit migration is invoked.
/// Metadata is committed before a successful directory rename; the ID survives even
/// when a directory is locked or a user-created name already exists.
pub fn rename_legacy_folders(root: &Path, progress: &Progress) -> Result<usize> {
    if !root.exists() {
        return Ok(0);
    }
    let _lock = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _disk_lock = lock_store(root)?;
    let entries = scan(root, progress, false)?;
    let mut failures = 0;
    for entry in entries.into_iter().rev() {
        progress.check()?;
        if entry.broken
            || !entry
                .folder
                .file_name()
                .is_some_and(|s| valid_id(&s.to_string_lossy()))
        {
            continue;
        }
        let result = (|| -> Result<()> {
            let info = read_metadata(&entry.folder)?;
            write_metadata(&entry.folder, &info)?;
            let next = destination(root, &info.pack)?;
            fs::rename(&entry.folder, next)?;
            Ok(())
        })();
        if result.is_err() {
            failures += 1;
        }
    }
    Ok(failures)
}

/// An invalid managed mod, exposed without any absolute or unrelated file path.
#[derive(Debug)]
pub struct ManagedFileMismatch {
    pub relative: String,
    reason: &'static str,
}
impl std::fmt::Display for ManagedFileMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Managed mod {}: {}. Check the original file manually.",
            self.reason, self.relative
        )
    }
}
impl std::error::Error for ManagedFileMismatch {}

/// Verify every managed JAR before launch without downloading, creating, or
/// changing any files. The caller can report the first invalid relative path
/// and let the player resolve it themselves.
pub fn verify_mods_strict(root: &Path, entry: &PackEntry, progress: &Progress) -> Result<()> {
    progress.check()?;
    let current = current_metadata(root, entry, progress)?;
    verify_managed_payloads(entry, &current, progress)
}

/// The catalog already checked identities and duplicate IDs in one metadata
/// inventory. Re-read only this instance here, not every other pack for every
/// row. Launch/install continue using verify_mods_strict (fresh global identity).
pub(crate) fn verify_catalog_mods(
    root: &Path,
    entry: &PackEntry,
    progress: &Progress,
) -> Result<()> {
    progress.check()?;
    check_membership(root, &entry.folder)?;
    let current = read_metadata(&entry.folder)?;
    ensure!(
        entry.id == format!("pack:{}", current.id) && entry.pack.as_ref() == Some(&current.pack),
        "The modpack changed; refresh the catalog"
    );
    verify_managed_payloads(entry, &current, progress)
}

fn verify_managed_payloads(
    entry: &PackEntry,
    current: &Metadata,
    progress: &Progress,
) -> Result<()> {
    let game = entry.game_dir();
    for (relative, spec) in &current.managed {
        progress.check()?;
        // Metadata has already validated these as relative managed mod paths.
        let mismatch = |reason: &'static str| ManagedFileMismatch {
            relative: relative.clone(),
            reason,
        };
        let dest = checked_path(&game, Path::new(relative))
            .map_err(|_| mismatch("unsafe or unreadable path"))?;
        match fs::symlink_metadata(&dest) {
            Ok(metadata) if !metadata.is_file() => return Err(mismatch("changed").into()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(mismatch("missing").into());
            }
            Err(_) => return Err(mismatch("unreadable").into()),
        }
        // matches is a read-only size/hash check, even when the stored spec
        // includes remote mirrors. Strict verification never uses those URLs.
        if !matches(&dest, &spec.download()) {
            return Err(mismatch("changed or unreadable").into());
        }
    }
    progress.check()
}

fn copy_file<R: Read>(
    source: &mut R,
    game: &Path,
    relative: &Path,
    progress: &Progress,
    limit: u64,
) -> Result<StoredSpec> {
    let target = checked_path(game, relative)?;
    fs::create_dir_all(target.parent().context("Invalid modpack path")?)?;
    let target = checked_path(game, relative)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    let (sha512, size) = stream_hash(source, &mut output, progress, limit)?;
    output.flush()?;
    Ok(StoredSpec {
        optional: false,
        size,
        sha1: String::new(),
        sha512,
        mirrors: Vec::new(),
    })
}
fn default_icon() -> DynamicImage {
    let mut image = RgbaImage::new(256, 256);
    // Small isometric cube, with the same violet palette as the original launcher.
    let polygons = [
        (
            [(128, 16), (226, 72), (128, 128), (30, 72)],
            [196, 181, 253, 255],
        ),
        (
            [(30, 72), (128, 128), (128, 240), (30, 184)],
            [139, 92, 246, 255],
        ),
        (
            [(128, 128), (226, 72), (226, 184), (128, 240)],
            [91, 33, 182, 255],
        ),
    ];
    for (corners, color) in polygons {
        for y in 0..256 {
            for x in 0..256 {
                let cross = |a: (i32, i32), b: (i32, i32)| {
                    (b.0 - a.0) * (y as i32 - a.1) - (b.1 - a.1) * (x as i32 - a.0)
                };
                if (0..4).all(|n| cross(corners[n], corners[(n + 1) % 4]) >= 0) {
                    image.put_pixel(x, y, Rgba(color));
                }
            }
        }
    }
    DynamicImage::ImageRgba8(image)
}

fn write_icon(folder: &Path, icon: Option<&Path>) -> Result<()> {
    let picture = if let Some(path) = icon {
        cover::local_icon(path)?
    } else {
        default_icon()
    };
    picture.save_with_format(folder.join("icon.png"), image::ImageFormat::Png)?;
    Ok(())
}
/// Adds owner-selected local jars only to an existing, unambiguous modded pack.
pub fn create(
    root: &Path,
    pack: &Pack,
    icon: Option<&Path>,
    mods: &[PathBuf],
    archive: Option<&Mrpack>,
    include_optional: bool,
    progress: &Progress,
) -> Result<PackEntry> {
    create_with_icon(
        root,
        pack,
        mods,
        archive,
        include_optional,
        progress,
        |dir| write_icon(dir, icon),
    )
}

/// Resolve cosmetic data only after staging all payloads, immediately before publication.
/// A failed optional network lookup must not interrupt modpack import.
pub(crate) fn create_with_icon(
    root: &Path,
    pack: &Pack,
    mods: &[PathBuf],
    archive: Option<&Mrpack>,
    include_optional: bool,
    progress: &Progress,
    icon: impl FnOnce(&Path) -> Result<()>,
) -> Result<PackEntry> {
    progress.check()?;
    pack.validate()?;
    check_name(root, pack, progress)?;
    if let Some(source) = archive {
        ensure!(
            pack.game == source.pack.game
                && pack.loader == source.pack.loader
                && pack.version == source.pack.version,
            "Modpack Minecraft or loader version does not match the archive"
        );
    }
    ensure!(
        mods.is_empty() || pack.loader != "vanilla",
        "Mods require a mod loader"
    );
    fs::create_dir_all(root)?;
    root_check(root)?;
    let growth = if let Some(archive) = archive {
        let (required, growth) = import_space_needed(archive, include_optional, mods)?;
        #[cfg(windows)]
        check_import_space(root, required)?;
        #[cfg(not(windows))]
        let _ = required;
        growth
    } else {
        0
    };
    let stage = Builder::new().prefix(".creating-").tempdir_in(root)?;
    let folder = stage.path().join("instance");
    let game = folder.join("game");
    fs::create_dir_all(game.join("mods"))?;
    let (mut managed, mut occupied) = match archive {
        Some(archive) => import_archive(archive, &game, include_optional, progress, growth)?,
        None => (BTreeMap::new(), BTreeSet::new()),
    };
    // Reject name collisions even when running on a case-sensitive host.
    progress.stage("Adding local mods", mods.len() as u64);
    let mut total_size = 0u64;
    for spec in managed.values() {
        add_size(&mut total_size, spec.size)?;
    }
    for (i, path) in mods.iter().enumerate() {
        progress.check()?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid mod filename")?;
        let relative = PathBuf::from("mods").join(safe_relative(name)?);
        ensure!(
            is_mod(&relative) && occupied.insert(path_key(&relative)),
            "Duplicate or invalid local JAR"
        );
        ensure!(path.is_file(), "Local JAR is unavailable");
        let mut source = File::open(path)?;
        let spec = copy_file(
            &mut source,
            &game,
            &relative,
            progress,
            MAX_CONTENT - total_size,
        )?;
        add_size(&mut total_size, spec.size)?;
        managed.insert(rel_text(&relative), spec);
        progress.progress(i as u64 + 1);
    }
    icon(&folder)?;
    let info = Metadata {
        id: Uuid::new_v4().simple().to_string(),
        pack: pack.clone(),
        managed,
    };
    write_metadata(&folder, &info)?;
    let _lock = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _disk_lock = lock_store(root)?;
    check_name(root, pack, progress)?;
    progress.check()?;
    let dest = destination(root, pack)?;
    ensure!(!dest.exists(), PackNameTaken);
    fs::rename(folder, &dest)?;
    Ok(good_entry(dest, &info))
}
