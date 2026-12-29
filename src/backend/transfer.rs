use crate::progress::Progress;
use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::Client;
use sha1::{Digest, Sha1};
use sha2::Sha512;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

// Keep the earliest actionable batch failure, instead of the cancelled
// sibling encountered first when joining download workers.
#[derive(Debug)]
pub(crate) struct DownloadFailure {
    pub(crate) file: String,
    pub(crate) cause: anyhow::Error,
}

impl DownloadFailure {
    fn new(path: &Path, cause: anyhow::Error) -> Self {
        Self {
            file: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            cause,
        }
    }
}
impl std::fmt::Display for DownloadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Downloading {}", self.file)
    }
}
impl std::error::Error for DownloadFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

#[derive(Debug)]
pub(crate) struct ResponseLengthMismatch {
    pub(crate) expected: Option<u64>,
    pub(crate) actual: u64,
    requested: reqwest::Url,
}
impl std::fmt::Display for ResponseLengthMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.expected {
            Some(expected) => write!(
                f,
                "Unexpected response length: expected {expected} bytes, server reports {} bytes",
                self.actual
            ),
            None => write!(
                f,
                "Unexpected response length: server reports {} bytes",
                self.actual
            ),
        }
    }
}
impl std::error::Error for ResponseLengthMismatch {}

#[derive(Clone, Debug, Default)]
pub struct DownloadSpec {
    pub urls: Vec<String>,
    pub size: Option<u64>,
    pub sha1: Option<String>,
    pub sha512: Option<String>,
}

pub(super) fn digest_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut string = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        string.push(HEX[(byte >> 4) as usize] as char);
        string.push(HEX[(byte & 15) as usize] as char);
    }
    string
}

impl DownloadSpec {
    pub(super) fn from_value(value: &serde_json::Value) -> Result<Self> {
        ensure!(value.is_object(), "Invalid download descriptor");
        let mut out = Self::default();
        if let Some(v) = value.get("url") {
            let url = v.as_str().context("Invalid download URL")?;
            if !url.is_empty() {
                out.urls.push(url.to_string());
            }
        }
        if let Some(v) = value.get("size") {
            out.size = Some(v.as_u64().context("Invalid download size")?);
        }
        for (key, len, slot) in [
            ("sha1", 40, &mut out.sha1),
            ("sha512", 128, &mut out.sha512),
        ] {
            if let Some(v) = value.get(key) {
                let digest = v.as_str().context("Invalid checksum")?;
                // Official Forge profiles can use an empty checksum for a generated artifact.
                if digest.is_empty() {
                    continue;
                }
                ensure!(
                    digest.len() == len && digest.bytes().all(|c| c.is_ascii_hexdigit()),
                    "Invalid {key}"
                );
                *slot = Some(digest.to_ascii_lowercase());
            }
        }
        Ok(out)
    }
    pub(super) fn url(url: impl Into<String>) -> Self {
        Self {
            urls: vec![url.into()],
            ..Self::default()
        }
    }
    pub(super) fn fallback(mut self, url: String) -> Self {
        if self.urls.is_empty() {
            self.urls.push(url);
        }
        self
    }
}

pub(super) fn valid_segment(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with('.')
        || name.ends_with(' ')
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '|' | '?' | '*' | '"')
        })
    {
        return false;
    }
    !crate::windows_names::reserved_stem(name.split('.').next().unwrap_or_default())
}

pub(super) fn safe_relative(value: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in value.split(['/', '\\']) {
        ensure!(valid_segment(part), "Unsafe file path");
        out.push(part);
    }
    ensure!(
        out.components().all(|c| matches!(c, Component::Normal(_))),
        "Unsafe relative file path"
    );
    Ok(out)
}

/// Inspect a path without following a link. A single metadata read supplies
/// the existence, file-type and reparse-point checks for this path.
fn unlinked_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                !meta.file_type().is_symlink(),
                "Automatic repair is disabled; linked path not allowed: {}",
                path.display()
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes() & 0x400 == 0,
                    "Automatic repair is disabled; reparse point not allowed: {}",
                    path.display()
                );
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn no_link(path: &Path) -> Result<()> {
    unlinked_metadata(path)?;
    Ok(())
}

pub(super) fn checked(root: &Path, rel: &Path) -> Result<PathBuf> {
    no_link(root)?;
    let mut path = root.to_owned();
    for element in rel.components() {
        if let Component::Normal(name) = element {
            ensure!(
                name.to_str().is_some_and(valid_segment),
                "Invalid file path"
            );
            path.push(name);
            no_link(&path)?;
        } else {
            bail!("Invalid relative path");
        }
    }
    Ok(path)
}

// Return the leaf metadata already inspected by the full path walk. This
// avoids a second stat of every parent and a third stat of the destination
// for callers that must also verify an existing file's type and length.
fn inspect_destination(path: &Path) -> Result<Option<fs::Metadata>> {
    ensure!(!path.as_os_str().is_empty(), "Invalid destination");
    let leaf = unlinked_metadata(path)?;
    for ancestor in path.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        if let Some(meta) = unlinked_metadata(ancestor)
            .with_context(|| format!("Cannot inspect destination parent {}", ancestor.display()))?
        {
            ensure!(
                meta.is_dir(),
                "Destination parent is not a directory: {}",
                ancestor.display()
            );
        }
    }
    Ok(leaf)
}
pub(crate) fn safe_destination(path: &Path) -> Result<()> {
    inspect_destination(path)?;
    Ok(())
}

pub(super) fn temp_for(path: &Path) -> Result<tempfile::NamedTempFile> {
    safe_destination(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    safe_destination(path)?;
    Ok(tempfile::Builder::new()
        .prefix(".ftx-")
        .suffix(".part")
        .tempfile_in(parent)?)
}

#[cfg(test)]
fn commit(path: &Path, mut temporary: tempfile::NamedTempFile) -> Result<()> {
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    safe_destination(path)?;
    temporary.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
pub(super) fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    let mut temporary = temp_for(path)?;
    temporary.write_all(contents)?;
    commit(path, temporary)
}

/// Read-only check for immutable content. A missing destination is distinct
/// from an existing but unreadable, unsafe, or mismatching file.
/// Never treat inspection failures as permission to replace user data.
pub fn ensure_missing_or_valid(path: &Path, spec: &DownloadSpec) -> Result<bool> {
    let inspected = inspect_destination(path).with_context(|| {
        format!(
            "Automatic repair is disabled; unsafe or inaccessible destination: {}",
            path.display()
        )
    })?;
    let Some(meta) = inspected else {
        return Ok(false);
    };
    ensure!(
        matches_metadata(path, spec, &meta),
        "Automatic repair is disabled; existing file differs from expected data or cannot be verified: {}. Back it up or remove it manually before retrying.",
        path.display()
    );
    Ok(true)
}

pub(super) fn commit_missing(
    path: &Path,
    mut temporary: tempfile::NamedTempFile,
    spec: &DownloadSpec,
) -> Result<()> {
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    // Recheck after the download: another process may have installed the same bytes.
    if ensure_missing_or_valid(path, spec)? {
        return Ok(());
    }
    match temporary.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) => {
            // A concurrent publisher cannot be overwritten, even when it races
            // the preceding check. Accept only verified matching content.
            if ensure_missing_or_valid(path, spec)? {
                return Ok(());
            }
            Err(error.error)
                .with_context(|| format!("Could not publish missing file {}", path.display()))
        }
    }
}

/// Overwrite only an explicitly designated advisory metadata cache, never an
/// installed artifact. A read-only profile simply cannot persist the hint.
pub(super) fn write_advisory_cache(path: &Path, contents: &[u8]) -> Result<()> {
    let mut temporary = temp_for(path)?;
    temporary.write_all(contents)?;
    temporary.flush()?;
    safe_destination(path)?;
    temporary.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Atomically create a missing verified immutable copy. Matching existing bytes
/// are accepted; altered files are never discarded or overwritten.
pub fn atomic_write_missing(path: &Path, contents: &[u8]) -> Result<()> {
    let spec = DownloadSpec {
        size: Some(contents.len() as u64),
        sha512: Some(digest_hex(&Sha512::digest(contents))),
        ..Default::default()
    };
    if ensure_missing_or_valid(path, &spec)? {
        return Ok(());
    }
    let mut temporary = temp_for(path)?;
    temporary.write_all(contents)?;
    commit_missing(path, temporary, &spec)
}

pub fn matches(path: &Path, spec: &DownloadSpec) -> bool {
    let Ok(Some(meta)) = inspect_destination(path) else {
        return false;
    };
    matches_metadata(path, spec, &meta)
}
fn matches_metadata(path: &Path, spec: &DownloadSpec, meta: &fs::Metadata) -> bool {
    if !meta.is_file() || spec.size.is_some_and(|size| meta.len() != size) {
        return false;
    }
    if spec.sha1.is_none() && spec.sha512.is_none() {
        return spec.size.is_some() || meta.len() > 0;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut sha1 = spec.sha1.as_ref().map(|_| Sha1::new());
    let mut sha512 = spec.sha512.as_ref().map(|_| Sha512::new());
    let mut buffer = [0u8; 65536];
    let mut count = 0u64;
    loop {
        let Ok(n) = file.read(&mut buffer) else {
            return false;
        };
        if n == 0 {
            break;
        }
        let Some(next) = count.checked_add(n as u64) else {
            return false;
        };
        count = next;
        if spec.size.is_some_and(|size| count > size) {
            return false;
        }
        if let Some(hash) = &mut sha1 {
            hash.update(&buffer[..n]);
        }
        if let Some(hash) = &mut sha512 {
            hash.update(&buffer[..n]);
        }
    }
    spec.size.is_none_or(|size| size == count)
        && sha1
            .zip(spec.sha1.as_ref())
            .is_none_or(|(h, expected)| digest_hex(&h.finalize()).eq_ignore_ascii_case(expected))
        && sha512
            .zip(spec.sha512.as_ref())
            .is_none_or(|(h, expected)| digest_hex(&h.finalize()).eq_ignore_ascii_case(expected))
}

/// Maximum applies to actual bytes delivered, not a potentially stale length.
pub(crate) fn read_limited(reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    reader.take(limit.saturating_add(1)).read_to_end(&mut out)?;
    ensure!(out.len() as u64 <= limit, "File exceeds allowed size");
    Ok(out)
}

pub(crate) fn read_file_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    safe_destination(path)?;
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "Invalid or oversized file"
    );
    read_limited(file, limit)
}

fn acceptable_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        || cfg!(test)
            && url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
}

/// A validated download origin may stay on that origin or follow only its known CDN.
fn redirect_allowed(first: &reqwest::Url, next: &reqwest::Url) -> bool {
    if !acceptable_url(first) || !acceptable_url(next) || first.scheme() != next.scheme() {
        return false;
    }
    if first.origin() == next.origin() {
        return true;
    }
    let from = first.host_str().unwrap_or("");
    let to = next.host_str().unwrap_or("");
    match from {
        "github.com" => matches!(
            to,
            "release-assets.githubusercontent.com"
                | "objects.githubusercontent.com"
                | "raw.githubusercontent.com"
                | "codeload.github.com"
        ),
        "gitlab.com" => to == "storage.googleapis.com" && next.path().starts_with("/gprd-"),
        "files.minecraftforge.net" => to == "maven.minecraftforge.net",
        "launchermeta.mojang.com" | "launcher.mojang.com" => {
            matches!(to, "piston-meta.mojang.com" | "piston-data.mojang.com")
        }
        "repo1.maven.org" => to == "repo.maven.apache.org",
        _ => false,
    }
}

// Keep a single small I/O runtime for all installs. The synchronous public
// API is called from FTX worker threads. Dropping a pending HTTP future on
// cancellation stops ownership of that request; no abandoned file writer or
// detached thread survives the operation.
fn net_runtime() -> Result<&'static tokio::runtime::Runtime> {
    static RT: std::sync::OnceLock<io::Result<tokio::runtime::Runtime>> =
        std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
    })
    .as_ref()
    .map_err(|e| anyhow!("Could not initialize transfer runtime: {e}"))
}
async fn interruptible<F, T>(future: F, progress: &Progress, stopped: &AtomicBool) -> Result<T>
where
    F: std::future::Future<Output = reqwest::Result<T>>,
{
    let mut future = std::pin::pin!(future);
    loop {
        progress.check()?;
        ensure!(!stopped.load(Ordering::Relaxed), "Download cancelled");
        if let Ok(value) = tokio::time::timeout(Duration::from_millis(100), future.as_mut()).await {
            return Ok(value?);
        }
    }
}

fn http() -> Result<Client> {
    http_with_timeout(Duration::from_secs(120))
}

fn http_with_timeout(timeout: Duration) -> Result<Client> {
    Ok(Client::builder()
        .user_agent(crate::USER_AGENT)
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10
                || !attempt
                    .previous()
                    .first()
                    .is_some_and(|first| redirect_allowed(first, attempt.url()))
            {
                attempt.error("Unsafe redirect")
            } else {
                attempt.follow()
            }
        }))
        .build()?)
}

fn transfer<T: Write + Seek>(
    client: &Client,
    spec: &DownloadSpec,
    output: &mut T,
    reset: impl Fn(&mut T) -> io::Result<()>,
    progress: &Progress,
    stopped: &AtomicBool,
    limit: u64,
    attempts: usize,
) -> Result<()> {
    ensure!(!spec.urls.is_empty(), "No download source");
    let mut last_error = anyhow!("Download failed");
    for attempt in 0..attempts {
        progress.check()?;
        ensure!(!stopped.load(Ordering::Relaxed), "Download cancelled");
        reset(output)?;
        output.seek(SeekFrom::Start(0))?;
        let url = reqwest::Url::parse(&spec.urls[attempt % spec.urls.len()])?;
        ensure!(acceptable_url(&url), "Unsafe download URL");
        let result: Result<()> = net_runtime()?.block_on(async {
            let mut response = interruptible(client.get(url.clone()).send(), progress, stopped)
                .await?
                .error_for_status()?;
            let mut sha1 = spec.sha1.as_ref().map(|_| Sha1::new());
            let mut sha512 = spec.sha512.as_ref().map(|_| Sha512::new());
            let mut count = 0u64;
            if let Some(length) = response.content_length()
                && (length > limit || spec.size.is_some_and(|s| length != s))
            {
                return Err(ResponseLengthMismatch {
                    expected: spec.size,
                    actual: length,
                    requested: url,
                }
                .into());
            }
            while let Some(chunk) = interruptible(response.chunk(), progress, stopped).await? {
                count = count
                    .checked_add(chunk.len() as u64)
                    .context("Download length overflow")?;
                ensure!(
                    count <= limit && spec.size.is_none_or(|s| count <= s),
                    "Oversize download"
                );
                output.write_all(&chunk)?;
                if let Some(hash) = &mut sha1 {
                    hash.update(&chunk);
                }
                if let Some(hash) = &mut sha512 {
                    hash.update(&chunk);
                }
            }
            progress.check()?;
            ensure!(
                spec.size.is_none_or(|s| s == count),
                "Incorrect download size"
            );
            ensure!(count > 0 || spec.size == Some(0), "Empty download");
            ensure!(
                sha1.zip(spec.sha1.as_ref())
                    .is_none_or(|(h, s)| digest_hex(&h.finalize()).eq_ignore_ascii_case(s)),
                "SHA-1 mismatch"
            );
            ensure!(
                sha512
                    .zip(spec.sha512.as_ref())
                    .is_none_or(|(h, s)| digest_hex(&h.finalize()).eq_ignore_ascii_case(s)),
                "SHA-512 mismatch"
            );
            Ok(())
        });
        match result {
            Ok(()) => return Ok(()),
            Err(error) => {
                progress.check()?;
                if stopped.load(Ordering::Relaxed) {
                    return Err(error);
                }
                let permanent = error
                    .downcast_ref::<reqwest::Error>()
                    .and_then(|e| e.status())
                    .is_some_and(|status| {
                        status.is_client_error() && !matches!(status.as_u16(), 408 | 429)
                    });
                last_error = error;
                if permanent && spec.urls.len() == 1 {
                    break;
                }
                if attempt + 1 < attempts {
                    for _ in 0..(5usize << attempt.min(2)) {
                        progress.check()?;
                        ensure!(!stopped.load(Ordering::Relaxed), "Download cancelled");
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }
    }
    Err(last_error)
}

pub(super) fn fetch_bytes(spec: &DownloadSpec, progress: &Progress) -> Result<Vec<u8>> {
    fetch_bytes_with(
        &http()?,
        spec,
        progress,
        64 * 1024 * 1024,
        spec.urls.len().max(3),
    )
}

// Advisory version-picker metadata is small and must not lock the launcher for
// the much longer retry/timeout budget reserved for real artifact downloads.
pub(super) fn fetch_catalog_bytes(
    spec: &DownloadSpec,
    progress: &Progress,
    limit: u64,
) -> Result<Vec<u8>> {
    fetch_bytes_with(
        &http_with_timeout(Duration::from_secs(8))?,
        spec,
        progress,
        limit,
        1,
    )
}

/// Authenticated independent source for old Maven repositories without sidecars.
/// Never use an installed local JAR as its own baseline.
pub(super) fn reference_digest(url: &str, progress: &Progress) -> Result<String> {
    let mut temporary = tempfile::tempfile()?;
    let limits = 512 * 1024 * 1024;
    transfer(
        &http()?,
        &DownloadSpec::url(url),
        &mut temporary,
        |f| f.set_len(0),
        progress,
        &AtomicBool::new(false),
        limits,
        1,
    )?;
    temporary.seek(SeekFrom::Start(0))?;
    let mut h = Sha512::new();
    let mut buf = [0; 64 * 1024];
    loop {
        progress.check()?;
        let n = temporary.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(digest_hex(&h.finalize()))
}

fn fetch_bytes_with(
    client: &Client,
    spec: &DownloadSpec,
    progress: &Progress,
    limit: u64,
    attempts: usize,
) -> Result<Vec<u8>> {
    let mut buffer = io::Cursor::new(Vec::new());
    transfer(
        client,
        spec,
        &mut buffer,
        |v| {
            v.get_mut().clear();
            Ok(())
        },
        progress,
        &AtomicBool::new(false),
        limit,
        attempts,
    )?;
    Ok(buffer.into_inner())
}

pub(crate) const MODRINTH_GROWTH_BUDGET: u64 = 64 * 1024;
const MODRINTH_GROWTH_PER_FILE: u64 = 4 * 1024;

fn reserve_modrinth_growth(remaining: &AtomicU64, old: u64, new: u64) -> Result<()> {
    let growth = new.saturating_sub(old);
    ensure!(
        growth <= MODRINTH_GROWTH_PER_FILE,
        "Modrinth file exceeds correction budget"
    );
    // A conditional subtract, with no wrapping and no change to the budget on failure.
    // compare_exchange_weak also works on toolchains before AtomicU64::try_update.
    let mut available = remaining.load(Ordering::Acquire);
    loop {
        let next = available
            .checked_sub(growth)
            .ok_or_else(|| anyhow!("Modrinth aggregate correction budget exceeded"))?;
        match remaining.compare_exchange_weak(available, next, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => return Ok(()),
            Err(current) => available = current,
        }
    }
}

// Reconcile stale exporter byte-counts ONLY with an exact, authoritative
// Modrinth CDN URL, project/version ID, both original digests and bounded
// observed size. The corrected download is still strictly verified.
fn modrinth_size_request(
    spec: &DownloadSpec,
    mismatch: &ResponseLengthMismatch,
) -> Result<reqwest::Url> {
    let url = &mismatch.requested;
    ensure!(
        acceptable_url(url)
            && url.host_str() == Some("cdn.modrinth.com")
            && url.query().is_none()
            && url.fragment().is_none()
            && spec
                .urls
                .iter()
                .any(|s| reqwest::Url::parse(s).is_ok_and(|v| v == *url)),
        "Not an exact Modrinth URL"
    );
    let parts: Vec<_> = url
        .path_segments()
        .context("Invalid Modrinth file URL")?
        .collect();
    ensure!(
        matches!(parts.as_slice(), ["data", _, "versions", _, _]),
        "Invalid Modrinth file URL"
    );
    for id in [parts[1], parts[3]] {
        ensure!(
            !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_alphanumeric()),
            "Invalid Modrinth ID"
        );
    }
    ensure!(
        mismatch.actual > 0
            && mismatch.expected == spec.size
            && spec.size.is_some_and(|size| mismatch.actual != size
                && mismatch.actual.saturating_sub(size) <= MODRINTH_GROWTH_PER_FILE),
        "Not a bounded size correction"
    );
    let digest = spec.sha512.as_deref().context("Missing SHA-512")?;
    let sha1 = spec.sha1.as_deref().context("Missing SHA-1")?;
    ensure!(
        digest.len() == 128
            && sha1.len() == 40
            && digest
                .bytes()
                .chain(sha1.bytes())
                .all(|b| b.is_ascii_hexdigit()),
        "Invalid pinned hashes"
    );
    Ok(format!("https://api.modrinth.com/v2/version_file/{digest}?algorithm=sha512").parse()?)
}

fn corrected_modrinth_spec(
    spec: &DownloadSpec,
    mismatch: &ResponseLengthMismatch,
    response: &[u8],
) -> Result<DownloadSpec> {
    modrinth_size_request(spec, mismatch)?;
    let data: serde_json::Value = serde_json::from_slice(response)?;
    let parts: Vec<_> = mismatch
        .requested
        .path_segments()
        .context("Invalid Modrinth file URL")?
        .collect();
    ensure!(
        data["id"].as_str() == Some(parts[3]) && data["project_id"].as_str() == Some(parts[1]),
        "Unexpected Modrinth file project"
    );
    let files = data["files"]
        .as_array()
        .context("Missing Modrinth file metadata")?;
    let mut found = files.iter().filter(|entry| {
        entry["url"]
            .as_str()
            .and_then(|s| reqwest::Url::parse(s).ok())
            .is_some_and(|u| u == mismatch.requested)
            && entry["size"].as_u64() == Some(mismatch.actual)
            && entry["hashes"]["sha1"]
                .as_str()
                .zip(spec.sha1.as_deref())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            && entry["hashes"]["sha512"]
                .as_str()
                .zip(spec.sha512.as_deref())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    });
    ensure!(
        found.next().is_some() && found.next().is_none(),
        "No exact authoritative size and hash match"
    );
    let mut corrected = spec.clone();
    corrected.size = Some(mismatch.actual);
    corrected.urls = vec![mismatch.requested.to_string()];
    Ok(corrected)
}

fn authoritative_modrinth_spec(
    spec: &DownloadSpec,
    mismatch: &ResponseLengthMismatch,
    progress: &Progress,
    stopped: &AtomicBool,
) -> Result<DownloadSpec> {
    let url = modrinth_size_request(spec, mismatch)?;
    let mut bytes = io::Cursor::new(Vec::new());
    transfer(
        &http_with_timeout(Duration::from_secs(8))?,
        &DownloadSpec::url(url.to_string()),
        &mut bytes,
        |buf| {
            buf.get_mut().clear();
            Ok(())
        },
        progress,
        stopped,
        512 * 1024,
        1,
    )?;
    corrected_modrinth_spec(spec, mismatch, bytes.get_ref())
}

fn download_with_client(
    client: &Client,
    path: &Path,
    spec: &DownloadSpec,
    progress: &Progress,
    stopped: &AtomicBool,
    modrinth_growth: Option<&AtomicU64>,
) -> Result<Option<u64>> {
    progress.check()?;
    if ensure_missing_or_valid(path, spec)? {
        return Ok(None);
    }
    ensure!(
        !spec.urls.is_empty(),
        "No download source for missing file {}",
        path.display()
    );
    let mut temporary = temp_for(path)?;
    let result = transfer(
        client,
        spec,
        temporary.as_file_mut(),
        |f| f.set_len(0),
        progress,
        stopped,
        spec.size
            .unwrap_or(1024 * 1024 * 1024)
            .min(16 * 1024 * 1024 * 1024),
        spec.urls.len().max(3),
    );
    let corrected;
    let (spec, correction) = match result {
        Ok(()) => (spec, None),
        Err(error) if modrinth_growth.is_some() => {
            let Some(mismatch) = error.downcast_ref::<ResponseLengthMismatch>() else {
                return Err(error);
            };
            if stopped.load(Ordering::Relaxed) {
                return Err(error);
            }
            progress.check()?;
            // Preserve the original expected/actual rejection when the
            // authority is unavailable or differs. Never trust the header alone.
            corrected = match authoritative_modrinth_spec(spec, mismatch, progress, stopped) {
                Ok(value) => value,
                Err(_) => return Err(error),
            };
            let size = corrected.size.context("Missing authoritative size")?;
            let old = mismatch.expected.context("Missing pinned size")?;
            if reserve_modrinth_growth(modrinth_growth.expect("checked in match guard"), old, size)
                .is_err()
            {
                return Err(error);
            }
            transfer(
                client,
                &corrected,
                temporary.as_file_mut(),
                |f| f.set_len(0),
                progress,
                stopped,
                size,
                1,
            )?;
            (&corrected, Some(size))
        }
        Err(error) => return Err(error),
    };
    progress.check()?;
    ensure!(!stopped.load(Ordering::Relaxed), "Download cancelled");
    // Some old Maven descriptors do not supply a digest. Verify the newly
    // received bytes against a strong local digest when resolving a concurrent
    // publication rather than accepting an arbitrary same-size file.
    let mut published = spec.clone();
    if published.sha1.is_none() && published.sha512.is_none() {
        let file = temporary.as_file_mut();
        file.seek(SeekFrom::Start(0))?;
        let mut hash = Sha512::new();
        let mut buffer = [0u8; 65536];
        loop {
            progress.check()?;
            ensure!(!stopped.load(Ordering::Relaxed), "Download cancelled");
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        published.size = Some(file.metadata()?.len());
        published.sha512 = Some(digest_hex(&hash.finalize()));
    }
    progress.check()?;
    ensure!(!stopped.load(Ordering::Relaxed), "Download cancelled");
    commit_missing(path, temporary, &published)?;
    Ok(correction)
}

pub fn download_file(path: &Path, spec: &DownloadSpec, progress: &Progress) -> Result<()> {
    progress.check()?;
    if ensure_missing_or_valid(path, spec)? {
        return Ok(());
    }
    ensure!(
        !spec.urls.is_empty(),
        "No download source for missing file {}",
        path.display()
    );
    download_with_client(
        &http()?,
        path,
        spec,
        progress,
        &AtomicBool::new(false),
        None,
    )
    .map(|_| ())
}

pub fn download_files(
    files: Vec<(PathBuf, DownloadSpec)>,
    status: &str,
    progress: &Progress,
) -> Result<()> {
    download_files_impl(files, status, progress, None).map(|_| ())
}
pub(crate) fn download_modpack_files(
    files: Vec<(PathBuf, DownloadSpec)>,
    status: &str,
    progress: &Progress,
    growth_budget: u64,
) -> Result<BTreeMap<PathBuf, u64>> {
    ensure!(
        growth_budget <= MODRINTH_GROWTH_BUDGET,
        "Invalid import growth budget"
    );
    download_files_impl(files, status, progress, Some(growth_budget))
}

fn download_files_impl(
    files: Vec<(PathBuf, DownloadSpec)>,
    status: &str,
    progress: &Progress,
    growth_budget: Option<u64>,
) -> Result<BTreeMap<PathBuf, u64>> {
    let mut pending = Vec::new();
    for (path, spec) in files {
        progress.check()?;
        if !ensure_missing_or_valid(&path, &spec)? {
            ensure!(
                !spec.urls.is_empty(),
                "No download source for missing file {}",
                path.display()
            );
            pending.push((path, spec));
        }
    }
    let total = pending.len();
    if total == 0 {
        return Ok(BTreeMap::new());
    }
    progress.stage(status, total as u64);
    let queue = Mutex::new(pending.into_iter());
    let stopped = AtomicBool::new(false);
    let first_failure = Mutex::new(None);
    let corrections = Mutex::new(BTreeMap::new());
    let modrinth_growth = growth_budget.map(AtomicU64::new);
    let count = AtomicU64::new(0);
    let update_lock = Mutex::new(());
    let client = http()?;
    thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::new();
        for _ in 0..total.min(8) {
            handles.push(scope.spawn(|| -> Result<()> {
                while !stopped.load(Ordering::Relaxed) {
                    let next = queue
                        .lock()
                        .map_err(|_| anyhow!("Download queue failed"))?
                        .next();
                    let Some((path, spec)) = next else {
                        break;
                    };
                    match download_with_client(
                        &client,
                        &path,
                        &spec,
                        progress,
                        &stopped,
                        modrinth_growth.as_ref(),
                    ) {
                        Ok(Some(size)) => {
                            corrections
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(path, size);
                        }
                        Ok(None) => (),
                        Err(error) => {
                            if !stopped.swap(true, Ordering::AcqRel) {
                                // Cancellation-induced errors can come only after
                                // this flag has been set. Do not let them hide the cause.
                                *first_failure.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(anyhow::Error::new(DownloadFailure::new(&path, error)));
                            }
                            break;
                        }
                    }
                    let _guard = update_lock
                        .lock()
                        .map_err(|_| anyhow!("Download update failed"))?;
                    let done = count.fetch_add(1, Ordering::Relaxed) + 1;
                    progress.progress(done);
                }
                Ok(())
            }));
        }
        let mut failure = None;
        for handle in handles {
            match handle.join() {
                Ok(Ok(())) => (),
                Ok(Err(e)) => {
                    if failure.is_none() {
                        failure = Some(e);
                    }
                }
                Err(_) => {
                    if failure.is_none() {
                        failure = Some(anyhow!("Download worker failed"));
                    }
                }
            }
        }
        let primary = first_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(error) = primary.or(failure) {
            return Err(error);
        }
        progress.check()?;
        Ok(())
    })?;
    Ok(corrections.into_inner().unwrap_or_else(|e| e.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_modrinth_reservations_do_not_overdraw() {
        let budget = AtomicU64::new(3);
        let successes = std::thread::scope(|scope| {
            (0..8)
                .map(|_| scope.spawn(|| reserve_modrinth_growth(&budget, 10, 11).is_ok()))
                .collect::<Vec<_>>()
                .into_iter()
                .filter_map(|worker| worker.join().unwrap().then_some(()))
                .count()
        });
        assert_eq!(successes, 3);
        assert_eq!(budget.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn redirects_preserve_service_boundaries() {
        let url = |s: &str| reqwest::Url::parse(s).unwrap();
        let start = url("https://github.com/project/download");
        assert!(redirect_allowed(
            &start,
            &url("https://release-assets.githubusercontent.com/x")
        ));
        assert!(!redirect_allowed(
            &start,
            &url("https://unrelated.invalid/file")
        ));
        assert!(!redirect_allowed(
            &start,
            &url("https://release-assets.githubusercontent.com:8080/file")
        ));
        assert!(!redirect_allowed(
            &url("https://cdn.modrinth.com/a"),
            &url("https://github.com/b")
        ));
    }

    #[test]
    fn cancellation_interrupts_silent_http_without_publishing() {
        use std::{net::TcpListener, sync::mpsc};
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/slow", listener.local_addr().unwrap());
        let (accepted, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let sink = tempfile::tempdir().unwrap();
        let path = sink.path().join("download");
        let sink_path = path.clone();
        let progress = Progress::new();
        let worker_progress = progress.clone();
        thread::scope(|scope| {
            scope.spawn(move || {
                let (_socket, _) = listener.accept().unwrap();
                accepted.send(()).unwrap();
                let _ = wait.recv_timeout(Duration::from_secs(5));
            });
            scope.spawn(move || {
                let outcome = download_file(&sink_path, &DownloadSpec::url(url), &worker_progress);
                let _ = finished.send(outcome);
            });
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            progress.cancel();
            let done = result.recv_timeout(Duration::from_secs(2));
            let _ = release.send(());
            assert!(done.unwrap().is_err());
        });
        assert!(!path.exists());
    }

    #[test]
    fn modrinth_old_size_only_corrected_by_authoritative_exact_url_and_both_hashes() {
        use serde_json::json;
        let bytes = b"publisher bytes";
        let url = "https://cdn.modrinth.com/data/Ab1/versions/Cd2/example.jar";
        let spec = DownloadSpec {
            urls: vec![url.into()],
            size: Some(100),
            sha1: Some(digest_hex(&Sha1::digest(bytes))),
            sha512: Some(digest_hex(&Sha512::digest(bytes))),
        };
        let mismatch = ResponseLengthMismatch {
            expected: spec.size,
            actual: bytes.len() as u64,
            requested: url.parse().unwrap(),
        };
        let metadata = json!({"id":"Cd2","project_id":"Ab1","files":[{
            "url": url, "size": bytes.len(),
            "hashes":{"sha1":spec.sha1.as_ref().unwrap(),"sha512":spec.sha512.as_ref().unwrap()}}]});
        let response = serde_json::to_vec(&metadata).unwrap();
        let corrected = corrected_modrinth_spec(&spec, &mismatch, &response).unwrap();
        assert_eq!(corrected.size, Some(bytes.len() as u64));
        assert_eq!(corrected.sha1, spec.sha1);
        assert_eq!(corrected.sha512, spec.sha512);
        assert_eq!(corrected.urls, vec![url.to_owned()]);
        assert_eq!(
            modrinth_size_request(&spec, &mismatch).unwrap().host_str(),
            Some("api.modrinth.com")
        );

        // No publication of modified/corrupt bytes, even when their length
        // matches the newly-authorized size.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mod.jar");
        fs::write(&file, bytes).unwrap();
        assert!(ensure_missing_or_valid(&file, &spec).is_err());
        assert!(ensure_missing_or_valid(&file, &corrected).unwrap());
        fs::write(&file, vec![0u8; bytes.len()]).unwrap();
        assert!(ensure_missing_or_valid(&file, &corrected).is_err());

        for key in ["sha1", "sha512"] {
            let mut bad = metadata.clone();
            bad["files"][0]["hashes"][key] = json!("modified");
            assert!(
                corrected_modrinth_spec(&spec, &mismatch, &serde_json::to_vec(&bad).unwrap())
                    .is_err()
            );
        }
        for uri in [
            "https://cdn.modrinth.com/data/Ab1/versions/Cd2/other.jar",
            "https://unrelated.invalid/data/Ab1/versions/Cd2/example.jar",
        ] {
            let mut bad = metadata.clone();
            bad["files"][0]["url"] = json!(uri);
            assert!(
                corrected_modrinth_spec(&spec, &mismatch, &serde_json::to_vec(&bad).unwrap())
                    .is_err()
            );
        }
        let bad = ResponseLengthMismatch {
            actual: 101,
            expected: spec.size,
            requested: url.parse().unwrap(),
        };
        assert!(corrected_modrinth_spec(&spec, &bad, &response).is_err());

        // The old exporter can also be short by a byte. Only an exact match
        // to authoritative metadata and the separately reserved budget allows it.
        let mut undersized = spec.clone();
        undersized.size = Some(bytes.len() as u64 - 1);
        let one_more = ResponseLengthMismatch {
            actual: bytes.len() as u64,
            expected: undersized.size,
            requested: url.parse().unwrap(),
        };
        assert_eq!(
            corrected_modrinth_spec(&undersized, &one_more, &response)
                .unwrap()
                .size,
            Some(bytes.len() as u64)
        );
        let remaining = AtomicU64::new(3);
        reserve_modrinth_growth(&remaining, 10, 11).unwrap();
        reserve_modrinth_growth(&remaining, 10, 12).unwrap();
        assert!(reserve_modrinth_growth(&remaining, 10, 11).is_err());
        reserve_modrinth_growth(&remaining, 10, 9).unwrap();
        assert_eq!(remaining.load(Ordering::Relaxed), 0);
        let remaining = AtomicU64::new(MODRINTH_GROWTH_BUDGET);
        assert!(
            reserve_modrinth_growth(&remaining, 10, 10 + MODRINTH_GROWTH_PER_FILE + 1).is_err()
        );
        let oversized = ResponseLengthMismatch {
            actual: 100 + MODRINTH_GROWTH_PER_FILE + 1,
            expected: spec.size,
            requested: url.parse().unwrap(),
        };
        assert!(modrinth_size_request(&spec, &oversized).is_err());
        for missing in [
            b"".as_slice(),
            b"{}".as_slice(),
            b"not available".as_slice(),
        ] {
            assert!(corrected_modrinth_spec(&spec, &mismatch, missing).is_err());
        }
        let mut no_sha1 = spec.clone();
        no_sha1.sha1 = None;
        assert!(corrected_modrinth_spec(&no_sha1, &mismatch, &response).is_err());
    }

    #[test]
    fn concurrent_downloads_report_the_first_failure_not_a_cancelled_sibling() {
        use std::{net::TcpListener, sync::mpsc};
        let slow = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let missing = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let slow_url = format!("http://{}/slow", slow.local_addr().unwrap());
        let missing_url = format!("http://{}/missing", missing.local_addr().unwrap());
        let (started, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let dir = tempfile::tempdir().unwrap();
        let other_file = dir.path().join("first-worker.jar");
        let missing_file = dir.path().join("missing-mod.jar");
        thread::scope(|scope| {
            scope.spawn(move || {
                let (_socket, _) = slow.accept().unwrap();
                started.send(()).unwrap();
                let _ = wait.recv_timeout(Duration::from_secs(5));
            });
            scope.spawn(move || {
                let (mut socket, _) = missing.accept().unwrap();
                ready.recv_timeout(Duration::from_secs(5)).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = [0; 4096];
                let _ = socket.read(&mut request).unwrap();
                socket
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
            });
            let result = download_files(
                vec![
                    (other_file.clone(), DownloadSpec::url(slow_url)),
                    (missing_file.clone(), DownloadSpec::url(missing_url)),
                ],
                "QA",
                &Progress::new(),
            );
            let _ = release.send(());
            let error = result.unwrap_err();
            let root = error.downcast_ref::<DownloadFailure>().unwrap();
            assert_eq!(root.file, "missing-mod.jar");
            assert_eq!(
                root.cause
                    .downcast_ref::<reqwest::Error>()
                    .and_then(|e| e.status())
                    .map(|s| s.as_u16()),
                Some(404)
            );
        });
        assert!(!other_file.exists());
        assert!(!missing_file.exists());
    }

    #[test]
    fn bounded_reader_checks_the_actual_delivered_length() {
        assert!(read_limited(&b"abcd"[..], 3).is_err());
        assert_eq!(read_limited(&b"abc"[..], 3).unwrap(), b"abc");
    }

    #[test]
    fn single_metadata_walk_preserves_destination_type_checks() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        atomic_write(&file, b"data").unwrap();
        let spec = DownloadSpec {
            size: Some(4),
            sha1: Some(digest_hex(&Sha1::digest(b"data"))),
            ..Default::default()
        };
        assert!(matches(&file, &spec));
        assert!(ensure_missing_or_valid(&file, &spec).unwrap());
        assert!(ensure_missing_or_valid(&file.join("impossible"), &spec).is_err());
        assert!(!matches(&file.join("impossible"), &spec));
        assert!(!ensure_missing_or_valid(&dir.path().join("absent/file"), &spec).unwrap());
        assert!(ensure_missing_or_valid(dir.path(), &spec).is_err());
    }

    #[test]
    fn verifies_both_hashes_and_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("asset");
        atomic_write(&path, b"original").unwrap();
        let spec = DownloadSpec {
            size: Some(8),
            sha1: Some(digest_hex(&Sha1::digest(b"original"))),
            sha512: Some(digest_hex(&Sha512::digest(b"original"))),
            ..Default::default()
        };
        assert!(matches(&path, &spec));
        atomic_write(&path, b"modified").unwrap();
        assert!(!matches(&path, &spec));
    }
    #[test]
    fn cancel_preserves_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("asset");
        atomic_write(&path, b"original").unwrap();
        let progress = Progress::default();
        progress.cancel();
        let spec = DownloadSpec {
            urls: vec!["https://invalid.example/file".into()],
            size: Some(3),
            ..Default::default()
        };
        assert!(download_file(&path, &spec, &progress).is_err());
        assert_eq!(fs::read(path).unwrap(), b"original");
    }
    #[test]
    fn existing_mismatch_is_rejected_before_network_or_batch_writes() {
        let dir = tempfile::tempdir().unwrap();
        let altered = dir.path().join("altered");
        let missing = dir.path().join("missing");
        atomic_write(&altered, b"changed").unwrap();
        let spec = DownloadSpec {
            urls: vec!["not a url".into()],
            size: Some(7),
            sha1: Some(digest_hex(&Sha1::digest(b"correct"))),
            ..Default::default()
        };
        assert!(ensure_missing_or_valid(&missing, &spec).is_ok_and(|v| !v));
        let error = download_file(&altered, &spec, &Progress::default()).unwrap_err();
        assert!(error.to_string().contains("Automatic repair is disabled"));
        let error = download_files(
            vec![(missing.clone(), spec.clone()), (altered.clone(), spec)],
            "Test",
            &Progress::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("Automatic repair is disabled"));
        assert!(!missing.exists());
        assert_eq!(fs::read(altered).unwrap(), b"changed");
    }

    #[test]
    fn no_clobber_atomic_creation_handles_existing_and_racing_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("asset");
        atomic_write_missing(&path, b"valid").unwrap();
        atomic_write_missing(&path, b"valid").unwrap();
        assert!(atomic_write_missing(&path, b"other").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"valid");
        // Simulate a second installer publishing while our temporary file is pending.
        let other = dir.path().join("race");
        let mut temporary = temp_for(&other).unwrap();
        temporary.write_all(b"wanted").unwrap();
        atomic_write_missing(&other, b"racer!").unwrap();
        let spec = DownloadSpec {
            size: Some(6),
            sha512: Some(digest_hex(&Sha512::digest(b"wanted"))),
            ..Default::default()
        };
        assert!(commit_missing(&other, temporary, &spec).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"racer!");
        fs::create_dir(dir.path().join("directory")).unwrap();
        assert!(
            ensure_missing_or_valid(&dir.path().join("directory"), &DownloadSpec::default())
                .is_err()
        );
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        for bad in [
            "../outside",
            "/abs",
            "C:/outside",
            "a/../b",
            "a\\..\\b",
            "a/NUL.txt",
            "a//b",
            "a/space ",
        ] {
            assert!(safe_relative(bad).is_err(), "{bad}");
        }
        assert_eq!(
            safe_relative("libraries/example.jar").unwrap(),
            Path::new("libraries").join("example.jar")
        );
    }
}
