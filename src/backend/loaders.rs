use super::{
    minecraft::{
        ScanCache, install_locked_with_scan, is_ready, library_files, migrate_loader_profile,
        pin_loader_profile, raw_manifest, repair_profile, validate_arguments,
        vanilla_receipt_present, verified_loader_present, verified_manifest, version_manifest_path,
    },
    transfer::{
        DownloadSpec, atomic_write_missing, checked, download_file, ensure_missing_or_valid,
        fetch_bytes, fetch_catalog_bytes, matches, safe_relative, valid_segment,
    },
};
use crate::progress::Progress;
use anyhow::{Context, Result, anyhow, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};
use zip::ZipArchive;

const FABRIC: &str = "https://meta.fabricmc.net/v2/versions/loader";
const QUILT: &str = "https://meta.quiltmc.org/v3/versions/loader";
const FORGE_META: &str =
    "https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml";
const NEO_META: &str =
    "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge";
const INSTALL_TIMEOUT: Duration = Duration::from_secs(900);
const LOADER_TTL: Duration = Duration::from_secs(300);
const LOADER_BODY_LIMIT: u64 = 8 * 1024 * 1024;
const LOADER_CACHE_BUDGET: usize = 16 * 1024 * 1024;
const LOADER_CACHE_ENTRIES: usize = 24;
type CachedBytes = Arc<[u8]>;
#[derive(Default)]
struct CacheState {
    bodies: HashMap<String, (Instant, CachedBytes)>,
    pending: HashSet<String>,
}
struct ResponseCache {
    state: Mutex<CacheState>,
    available: Condvar,
    ttl: Duration,
    max_entries: usize,
    byte_budget: usize,
}
impl ResponseCache {
    fn new(ttl: Duration, max_entries: usize, byte_budget: usize) -> Self {
        Self {
            state: Mutex::new(CacheState::default()),
            available: Condvar::new(),
            ttl,
            max_entries,
            byte_budget,
        }
    }

    // One live request per URL. Different URLs do not block each other's
    // network requests. Bound both age and memory; expired/failed metadata is
    // not silently accepted to choose a "latest stable" version.
    fn get(
        &self,
        url: &str,
        progress: &Progress,
        fetch: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<CachedBytes> {
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| anyhow!("Loader cache unavailable"))?;
            loop {
                progress.check()?;
                state
                    .bodies
                    .retain(|_, (when, _)| when.elapsed() < self.ttl);
                if let Some((_, bytes)) = state.bodies.get(url) {
                    return Ok(Arc::clone(bytes));
                }
                if state.pending.insert(url.to_owned()) {
                    break;
                }
                state = self
                    .available
                    .wait_timeout(state, Duration::from_millis(50))
                    .map_err(|_| anyhow!("Loader cache unavailable"))?
                    .0;
            }
        }
        let fetched = fetch().and_then(|bytes| {
            progress.check()?;
            ensure!(
                bytes.len() as u64 <= LOADER_BODY_LIMIT,
                "Oversize loader metadata"
            );
            Ok(Arc::<[u8]>::from(bytes))
        });
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("Loader cache unavailable"))?;
        state.pending.remove(url);
        if let Ok(bytes) = &fetched {
            if bytes.len() <= self.byte_budget && self.max_entries > 0 {
                while !state.bodies.is_empty()
                    && (state.bodies.len() >= self.max_entries
                        || state.bodies.values().map(|(_, v)| v.len()).sum::<usize>()
                            > self.byte_budget - bytes.len())
                {
                    let oldest = state
                        .bodies
                        .iter()
                        .min_by_key(|(_, (time, _))| *time)
                        .map(|(key, _)| key.to_owned())
                        .unwrap();
                    state.bodies.remove(&oldest);
                }
                state
                    .bodies
                    .insert(url.to_owned(), (Instant::now(), Arc::clone(bytes)));
            }
        }
        self.available.notify_all();
        fetched
    }
}
static LOADER_CACHE: OnceLock<ResponseCache> = OnceLock::new();
fn response_cache() -> &'static ResponseCache {
    LOADER_CACHE
        .get_or_init(|| ResponseCache::new(LOADER_TTL, LOADER_CACHE_ENTRIES, LOADER_CACHE_BUDGET))
}
fn fetch_loader_catalog(url: &str, progress: &Progress) -> Result<Vec<u8>> {
    fetch_catalog_bytes(&DownloadSpec::url(url), progress, LOADER_BODY_LIMIT)
}
const FORGE_PROMOS: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";

fn version_segment(value: &str) -> bool {
    valid_segment(value)
        && value.len() <= 96
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '_' | '~' | '-'))
}
fn meta_host(loader: &str) -> Option<&'static str> {
    match loader {
        "fabric" => Some(FABRIC),
        "quilt" => Some(QUILT),
        _ => None,
    }
}

fn neo_game(version: &str) -> Option<String> {
    let parts = version.split('.').collect::<Vec<_>>();
    if parts.len() < 3 {
        return None;
    }
    let major = parts[0].parse::<u32>().ok()?;
    let minor = parts[1].parse::<u32>().ok()?;
    if major == 0 {
        return None;
    }
    if major >= 26 {
        let game = format!("{major}.{minor}.{}", parts[2].split('-').next()?);
        return Some(game.strip_suffix(".0").unwrap_or(&game).to_string());
    }
    Some(if minor == 0 {
        format!("1.{major}")
    } else {
        format!("1.{major}.{minor}")
    })
}

fn sort_key(version: &str) -> (Vec<u64>, bool, u8, Vec<u64>, String) {
    let (release, suffix) = version.split_once('-').unwrap_or((version, ""));
    let number = |s: &str| {
        s.split(|c: char| !c.is_ascii_digit())
            .filter_map(|p| p.parse::<u64>().ok())
            .collect::<Vec<_>>()
    };
    (
        number(release),
        suffix.is_empty(),
        match suffix.to_ascii_lowercase().as_str() {
            s if s.starts_with("rc") => 3,
            s if s.starts_with("beta") => 2,
            s if s.starts_with("alpha") => 1,
            _ => 0,
        },
        number(suffix),
        version.to_owned(),
    )
}

fn stable_selection((_, stable): (Vec<String>, Option<String>)) -> Vec<String> {
    stable.into_iter().collect()
}

pub fn loader_versions(loader: &str, game: &str, progress: &Progress) -> Result<Vec<String>> {
    Ok(stable_selection(available_loaders(loader, game, progress)?))
}

pub fn loader_catalog(
    loader: &str,
    game: &str,
    progress: &Progress,
) -> Result<(Vec<String>, Option<String>)> {
    // Legacy callers may explicitly ask for a recommended Forge build. New
    // packs only need the compatible versions, so never wait for promotions.
    let (versions, mut recommended) = available_loaders(loader, game, progress)?;
    if loader == "forge" && !versions.is_empty() {
        if let Ok(bytes) = response_cache().get(FORGE_PROMOS, progress, || {
            let bytes = fetch_loader_catalog(FORGE_PROMOS, progress)?;
            let data: Value = serde_json::from_slice(&bytes)?;
            ensure!(data["promos"].is_object(), "Invalid Forge promotions");
            Ok(bytes)
        }) {
            if let Ok(document) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(v) = document["promos"][format!("{game}-recommended")].as_str() {
                    if versions.iter().any(|x| x == v) && forge_release(v, game) {
                        recommended = Some(v.to_owned());
                    }
                }
            }
        }
        progress.check()?;
    }
    Ok((versions, recommended))
}

fn available_loaders(
    loader: &str,
    game: &str,
    progress: &Progress,
) -> Result<(Vec<String>, Option<String>)> {
    available_loaders_with(loader, game, progress, response_cache(), |url| {
        fetch_loader_catalog(url, progress)
    })
}

fn available_loaders_with(
    loader: &str,
    game: &str,
    progress: &Progress,
    cache: &ResponseCache,
    fetch: impl Fn(&str) -> Result<Vec<u8>>,
) -> Result<(Vec<String>, Option<String>)> {
    ensure!(version_segment(game), "Invalid Minecraft version");
    progress.check()?;
    if loader == "vanilla" {
        return Ok((Vec::new(), None));
    }
    let url = match loader {
        "fabric" | "quilt" => format!("{}/{game}", meta_host(loader).unwrap()),
        "forge" => FORGE_META.to_owned(),
        "neoforge" => NEO_META.to_owned(),
        _ => bail!("Unsupported loader"),
    };
    let bytes = cache.get(&url, progress, || {
        match fetch(&url) {
            Ok(bytes) => {
                // Cache solely validated publisher catalog responses, not malformed
                // bodies or transport failures. Filtering is done for each game.
                parse_versions(loader, game, &bytes)?;
                Ok(bytes)
            }
            Err(error) => {
                progress.check()?;
                let status = error
                    .downcast_ref::<reqwest::Error>()
                    .and_then(|e| e.status())
                    .map(|status| status.as_u16());
                if confirms_unsupported_game(loader, game, status, |url| {
                    cache
                        .get(url, progress, || {
                            let raw = fetch(url)?;
                            game_catalog_contains(&raw, game)?;
                            Ok(raw)
                        })
                        .map(|bytes| bytes.to_vec())
                })? {
                    Ok(b"[]".to_vec())
                } else {
                    Err(error)
                }
            }
        }
    })?;
    progress.check()?;
    parse_versions(loader, game, &bytes)
}

/// Distinguish incompatible versions from failure to load metadata. Never
/// convert a timeout, a server failure, or an invalid game catalog to an
/// unsupported-version result. This closure is injectable for offline tests.
fn confirms_unsupported_game(
    loader: &str,
    game: &str,
    loader_status: Option<u16>,
    fetch_catalog: impl FnOnce(&str) -> Result<Vec<u8>>,
) -> Result<bool> {
    if !matches!(loader_status, Some(400 | 404)) {
        return Ok(false);
    }
    let catalog_url = match loader {
        "fabric" => "https://meta.fabricmc.net/v2/versions/game",
        "quilt" => "https://meta.quiltmc.org/v3/versions/game",
        _ => return Ok(false),
    };
    Ok(!game_catalog_contains(&fetch_catalog(catalog_url)?, game)?)
}

fn game_catalog_contains(bytes: &[u8], game: &str) -> Result<bool> {
    let data: Value = serde_json::from_slice(bytes)?;
    let games = data.as_array().context("Invalid loader game catalog")?;
    ensure!(!games.is_empty(), "Empty loader game catalog");
    let mut supported = false;
    for item in games {
        let version = item["version"]
            .as_str()
            .filter(|version| !version.trim().is_empty())
            .context("Invalid loader game catalog version")?;
        ensure!(
            item["stable"].is_boolean(),
            "Invalid loader game catalog stability"
        );
        // A few official snapshot identifiers contain spaces. Do not apply
        // local filesystem-segment rules while validating publisher metadata.
        supported |= version == game;
    }
    Ok(supported)
}

// Quilt has no stability field in its publisher response; the plain
// numeric release syntax is the affirmative signal. Unknown suffixes are
// never promoted to stable. Forge's historical coordinates may append the
// exact game version (e.g. 10.13.4.1614-1.7.10), not a pre-release label.
fn numeric_release(version: &str) -> bool {
    let mut parts = version.split('.');
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    [first, second]
        .into_iter()
        .chain(parts)
        .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
}

fn forge_release(version: &str, game: &str) -> bool {
    numeric_release(version)
        || version
            .strip_suffix(&format!("-{game}"))
            .is_some_and(numeric_release)
}
/// Pure parsing lets the offline regression suite exercise all four publisher formats.
fn parse_versions(loader: &str, game: &str, bytes: &[u8]) -> Result<(Vec<String>, Option<String>)> {
    let mut versions = Vec::new();
    let mut stable = HashSet::new();
    if meta_host(loader).is_some() {
        let data: Value = serde_json::from_slice(bytes)?;
        for item in data.as_array().context("Invalid loader catalog")? {
            let version = item["loader"]["version"]
                .as_str()
                .context("Missing loader catalog version")?;
            ensure!(version_segment(version), "Invalid loader version");
            let publisher_stable = match item["loader"].get("stable") {
                Some(value) => value.as_bool().context("Invalid loader stability")?,
                None if loader == "quilt" => numeric_release(version),
                None => bail!("Missing Fabric loader stability"),
            };
            if publisher_stable && numeric_release(version) {
                stable.insert(version.to_owned());
            }
            versions.push(version.to_owned());
        }
    } else if loader == "neoforge" {
        let data: Value = serde_json::from_slice(bytes)?;
        for item in data["versions"]
            .as_array()
            .context("Invalid NeoForge catalog")?
        {
            let version = item.as_str().context("Invalid NeoForge version")?;
            ensure!(version_segment(version), "Invalid NeoForge version");
            if neo_game(version).as_deref() == Some(game) {
                if numeric_release(version) {
                    stable.insert(version.to_owned());
                }
                versions.push(version.to_owned());
            }
        }
    } else if loader == "forge" {
        let xml = std::str::from_utf8(bytes)?;
        ensure!(
            xml.contains("<versioning>") && xml.contains("<versions>"),
            "Invalid Forge catalog"
        );
        let re = Regex::new(r"<version>\s*([^<\s]+)\s*</version>")?;
        let prefix = format!("{game}-");
        for item in re.captures_iter(xml) {
            if let Some(version) = item[1].strip_prefix(&prefix) {
                ensure!(version_segment(version), "Invalid Forge version");
                if forge_release(version, game) {
                    stable.insert(version.to_owned());
                }
                versions.push(version.to_owned());
            }
        }
    } else {
        bail!("Unsupported loader");
    }
    versions.sort_by_key(|v| std::cmp::Reverse(sort_key(v)));
    versions.dedup();
    let recommended = versions.iter().find(|v| stable.contains(*v)).cloned();
    Ok((versions, recommended))
}

pub fn loader_id(game: &str, loader: &str, version: &str) -> String {
    match loader {
        "vanilla" => game.to_owned(),
        "fabric" => format!("fabric-loader-{version}-{game}"),
        "quilt" => format!("quilt-loader-{version}-{game}"),
        "forge" => format!("{game}-forge-{version}"),
        "neoforge" => format!("neoforge-{version}"),
        _ => format!("{loader}-{game}-{version}"),
    }
}

fn profile_valid(data: &Value, game: &str, target: &str) -> Result<()> {
    ensure!(
        data["id"].as_str() == Some(target)
            && data["inheritsFrom"].as_str() == Some(game)
            && data["mainClass"]
                .as_str()
                .is_some_and(|x| !x.trim().is_empty()),
        "Loader profile does not match selected version"
    );
    ensure!(
        data.get("libraries").is_none_or(Value::is_array),
        "Invalid loader libraries"
    );
    validate_arguments(data, true)
}

/// Existing loader metadata is immutable. Validate the JSON before making
/// any network/install changes, and never replace a mismatching manifest.
fn existing_profile(root: &Path, game: &str, target: &str) -> Result<Option<Value>> {
    let path = version_manifest_path(root, target)
        .context("Automatic repair is disabled; unsafe existing loader profile path")?;
    if !path
        .try_exists()
        .context("Automatic repair is disabled; cannot inspect existing loader profile")?
    {
        return Ok(None);
    }
    let data = raw_manifest(root, target).context(
        "Automatic repair is disabled; existing loader profile is unreadable or invalid",
    )?;
    profile_valid(&data, game, target)
        .context("Automatic repair is disabled; existing loader profile is invalid")?;
    Ok(Some(data))
}

fn profile_matches_if_present(
    root: &Path,
    game: &str,
    target: &str,
    expected: &Value,
) -> Result<bool> {
    let Some(current) = existing_profile(root, game, target)? else {
        return Ok(false);
    };
    ensure!(
        current == *expected,
        "Automatic repair is disabled; existing loader profile differs from the verified profile"
    );
    Ok(true)
}

fn write_profile_missing(root: &Path, game: &str, target: &str, expected: &Value) -> Result<()> {
    if !profile_matches_if_present(root, game, target, expected)? {
        atomic_write_missing(
            &version_manifest_path(root, target)?,
            &serde_json::to_vec_pretty(expected)?,
        )?;
    }
    pin_loader_profile(root, target, expected)
}

// Only normalize the fields FTX itself changes when aliasing an installer
// profile. Every other field, including all launch arguments, must agree.
fn official_installer_profile(
    root: &Path,
    game: &str,
    id: &str,
    publisher: &Value,
) -> Result<Value> {
    let source = publisher["id"]
        .as_str()
        .context("Installer profile ID missing")?;
    ensure!(
        valid_segment(source)
            && source != game
            && id != game
            && publisher["inheritsFrom"].as_str().unwrap_or(game) == game,
        "Installer profile does not match the selected Minecraft version"
    );
    let mut expected = publisher.clone();
    expected["id"] = json!(id);
    expected["inheritsFrom"] = json!(game);
    if source != id {
        let own = checked(
            root,
            &PathBuf::from("versions").join(id).join(format!("{id}.jar")),
        )?;
        if own.try_exists()? {
            // client_spec separately verifies the client against a publisher
            // checksum or an independently authenticated installer output.
            expected["jar"] = json!(id);
        } else if expected.get("jar").is_none() {
            expected["jar"] = json!(game);
        }
    }
    profile_valid(&expected, game, id)?;
    Ok(expected)
}

fn check_installer_profile(root: &Path, game: &str, id: &str, publisher: &Value) -> Result<bool> {
    let expected = official_installer_profile(root, game, id, publisher)?;
    profile_matches_if_present(root, game, id, &expected)
}

fn loader_files_present(root: &Path, id: &str) -> Result<bool> {
    let path = checked(root, &PathBuf::from("versions").join(id))?;
    match fs::read_dir(&path) {
        Ok(mut dir) => Ok(dir.next().transpose()?.is_some()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn marker_spec() -> DownloadSpec {
    DownloadSpec {
        size: Some(0),
        ..Default::default()
    }
}

fn install_meta(
    root: &Path,
    game: &str,
    loader: &str,
    version: &str,
    target: &str,
    progress: &Progress,
) -> Result<()> {
    if verified_loader_present(root, target)? {
        profile_valid(&verified_manifest(root, target)?, game, target)?;
        return repair_profile(root, target, progress);
    }
    progress.check()?;
    let url = format!(
        "{}/{game}/{version}/profile/json",
        meta_host(loader).context("Invalid loader")?
    );
    let mut data: Value = serde_json::from_slice(&fetch_bytes(&DownloadSpec::url(url), progress)?)?;
    ensure!(
        data["inheritsFrom"].as_str() == Some(game),
        "Wrong loader profile base"
    );
    ensure!(data["libraries"].is_array(), "Missing loader libraries");
    data["id"] = json!(target);
    data["jar"] = json!(game);
    profile_valid(&data, game, target)?;
    migrate_loader_profile(root, target, &data, progress)?;
    repair_profile(root, target, progress)
}

fn installer_url(game: &str, loader: &str, version: &str) -> Result<String> {
    ensure!(
        version_segment(game) && version_segment(version),
        "Invalid loader version"
    );
    match loader {
        "forge" => {
            let release = format!("{game}-{version}");
            Ok(format!(
                "https://maven.minecraftforge.net/net/minecraftforge/forge/{release}/forge-{release}-installer.jar"
            ))
        }
        "neoforge" => {
            ensure!(
                neo_game(version).as_deref() == Some(game),
                "NeoForge version does not match Minecraft"
            );
            Ok(format!(
                "https://maven.neoforged.net/releases/net/neoforged/neoforge/{version}/neoforge-{version}-installer.jar"
            ))
        }
        _ => bail!("Unsupported installer"),
    }
}

fn installer_spec(url: &str, progress: &Progress) -> Result<DownloadSpec> {
    let checksum = String::from_utf8(fetch_bytes(
        &DownloadSpec::url(format!("{url}.sha1")),
        progress,
    )?)?;
    let digest = checksum
        .split_whitespace()
        .next()
        .context("Installer checksum missing")?
        .to_ascii_lowercase();
    ensure!(
        digest.len() == 40 && digest.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid loader installer checksum"
    );
    Ok(DownloadSpec {
        urls: vec![url.to_owned()],
        sha1: Some(digest),
        ..Default::default()
    })
}

fn zip_json(archive: &mut ZipArchive<File>, name: &str) -> Result<Value> {
    let item = archive.by_name(name)?;
    let declared = item.size();
    ensure!(
        !item.is_dir() && declared < 16 * 1024 * 1024,
        "Oversize or invalid loader installer manifest"
    );
    // A ZIP directory entry is not a trustworthy bound on inflated bytes.
    let data = super::transfer::read_limited(item, declared)?;
    ensure!(
        data.len() as u64 == declared,
        "Loader manifest length mismatch"
    );
    Ok(serde_json::from_slice(&data)?)
}

fn installer_version_json(archive: &mut ZipArchive<File>, profile: &Value) -> Result<Value> {
    if archive.index_for_name("version.json").is_some() {
        zip_json(archive, "version.json")
    } else {
        let name = profile["json"]
            .as_str()
            .context("Installer version profile missing")?;
        zip_json(archive, name.trim_start_matches('/'))
    }
}

fn embedded_library(
    archive: &mut ZipArchive<File>,
    root: &Path,
    entry_name: &str,
    relative: &Path,
    progress: &Progress,
) -> Result<()> {
    let path = checked(root, &PathBuf::from("libraries").join(relative))?;
    let mut entry = archive.by_name(entry_name)?;
    ensure!(
        !entry.is_dir()
            && entry.size() < 512 * 1024 * 1024
            && entry.unix_mode().is_none_or(|m| m & 0o170000 != 0o120000),
        "Invalid embedded library"
    );
    let declared = entry.size();
    let mut tmp = super::transfer::temp_for(&path)?;
    let spec = copy_embedded(&mut entry, &mut tmp, declared, progress)?;
    progress.check()?;
    super::transfer::commit_missing(&path, tmp, &spec)?;
    // Provenance is the verified official installer, not the local target.
    super::library_integrity::record_generated(root, &path, &spec)
}

// Count actual inflated bytes, and publish only complete, CRC-checked content.
fn copy_embedded(
    reader: &mut impl Read,
    out: &mut impl Write,
    declared: u64,
    progress: &Progress,
) -> Result<DownloadSpec> {
    use sha2::{Digest, Sha512};
    let mut buf = [0u8; 65536];
    let mut hash = Sha512::new();
    let mut total = 0u64;
    loop {
        progress.check()?;
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(total <= declared, "Embedded library exceeds declared size");
        out.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
    }
    ensure!(total == declared, "Truncated embedded library");
    Ok(DownloadSpec {
        size: Some(total),
        sha512: Some(super::transfer::digest_hex(&hash.finalize())),
        ..Default::default()
    })
}

fn legacy_profile(
    archive: &mut ZipArchive<File>,
    root: &Path,
    game: &str,
    target: &str,
    metadata: &Value,
    progress: &Progress,
) -> Result<bool> {
    let Some(data) = metadata.get("versionInfo") else {
        return Ok(false);
    };
    let mut profile = data.clone();
    ensure!(
        profile["inheritsFrom"].as_str().unwrap_or(game) == game,
        "Wrong legacy loader base"
    );
    profile["id"] = json!(target);
    profile["inheritsFrom"] = json!(game);
    profile["jar"] = json!(game);
    profile_valid(&profile, game, target)?;
    profile_matches_if_present(root, game, target, &profile)?;
    // Before the processor-based format, install_profile.json includes versionInfo and an embedded universal JAR.
    if let (Some(path), Some(file)) = (
        metadata["install"]["path"].as_str(),
        metadata["install"]["filePath"].as_str(),
    ) {
        let libs = library_files(root, &[json!({"name":path})])?;
        let library = libs.first().context("Missing legacy loader artifact")?;
        let relative = library.path.strip_prefix(root.join("libraries"))?;
        let entry = file.trim_start_matches('/');
        safe_relative(entry)?;
        progress.check()?;
        embedded_library(archive, root, entry, relative, progress)?;
    }
    write_profile_missing(root, game, target, &profile)?;
    repair_profile(root, target, progress)?;
    Ok(true)
}

fn java_console(path: &Path) -> PathBuf {
    if path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("javaw.exe"))
    {
        let console = path.with_file_name("java.exe");
        if console.is_file() {
            return console;
        }
    }
    path.to_owned()
}

fn run_installer(root: &Path, jar: &Path, java: &Path, progress: &Progress) -> Result<()> {
    let profile = checked(root, Path::new("launcher_profiles.json"))?;
    if !profile.exists() {
        atomic_write_missing(&profile, br#"{"profiles":{},"settings":{},"version":3}"#)?;
    }
    let log = checked(root, Path::new("loader-installer.log"))?;
    let log_file = OpenOptions::new().create(true).append(true).open(&log)?;
    let java = std::path::absolute(java_console(java)).context("Loader installer requires Java")?;
    ensure!(java.is_file(), "Loader installer Java executable missing");
    let jar = std::path::absolute(jar)?;
    let root = std::path::absolute(root)?;
    let mut cmd = Command::new(java);
    cmd.arg("-Djava.awt.headless=true")
        .arg("-jar")
        .arg(jar)
        .arg("--installClient")
        .arg(&root)
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file.try_clone()?))
        .stderr(Stdio::from(log_file));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    progress.check()?;
    progress.status("Running loader client installer");
    let mut child = cmd.spawn().context("Cannot start loader installer")?;
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    let result = loop {
        if let Err(error) = progress.check() {
            break Err(error);
        }
        if Instant::now() >= deadline {
            break Err(anyhow!("Loader installer timed out"));
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(status)) => {
                break Err(anyhow!(
                    "Loader installer failed ({status}); see {}",
                    log.display()
                ));
            }
            Ok(None) => thread::sleep(Duration::from_millis(200)),
            Err(error) => break Err(error.into()),
        }
    };
    if result.is_err() && child.try_wait().ok().flatten().is_none() {
        #[cfg(windows)]
        {
            if let Some(system) = std::env::var_os("SYSTEMROOT") {
                let taskkill = PathBuf::from(system).join("System32/taskkill.exe");
                let _ = Command::new(taskkill)
                    .args(["/PID", &child.id().to_string(), "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn normalize_profile(
    publisher_profile: &Value,
    root: &Path,
    game: &str,
    source: &str,
    target: &str,
    progress: &Progress,
) -> Result<()> {
    progress.check()?;
    let mut data = official_installer_profile(root, game, source, publisher_profile)?;
    ensure!(
        check_installer_profile(root, game, source, publisher_profile)?,
        "Official installer did not produce the expected profile"
    );
    let native = checked(
        root,
        &PathBuf::from("versions")
            .join(source)
            .join(format!("{source}.jar")),
    )?;
    let native_present = native
        .try_exists()
        .context("Automatic repair is disabled; cannot inspect existing loader JAR")?;
    if native_present {
        ensure!(
            native.is_file()
                && ZipArchive::new(
                    File::open(&native)
                        .context("Automatic repair is disabled; cannot read existing loader JAR")?
                )
                .is_ok(),
            "Automatic repair is disabled; existing loader JAR is invalid"
        );
    }
    // If the installer emitted a standalone client, bind it to its publisher
    // descriptor or a receipt from a declared, independently verified output.
    // Never bootstrap a new receipt from the local JAR itself.
    let verified_native = if native_present {
        let publisher = publisher_profile
            .pointer("/downloads/client")
            .map(DownloadSpec::from_value)
            .transpose()?
            .unwrap_or_default();
        let verified =
            super::library_integrity::secure_spec(root, &native, &publisher, Some(progress))?;
        ensure!(
            ensure_missing_or_valid(&native, &verified)?,
            "Missing attested installer client"
        );
        Some(verified)
    } else {
        None
    };
    // The official installer already emitted the final profile ID. Its
    // inherited metadata is valid, so never rewrite it just to normalize JSON.
    if source == target {
        pin_loader_profile(root, target, &data)?;
        return repair_profile(root, target, progress);
    }
    data["id"] = json!(target);
    data["inheritsFrom"] = json!(game);
    let copy_native = if native_present {
        let target_jar = checked(
            root,
            &PathBuf::from("versions")
                .join(target)
                .join(format!("{target}.jar")),
        )?;
        data["jar"] = json!(target);
        Some(target_jar)
    } else {
        if data.get("jar").is_none() {
            data["jar"] = json!(game);
        }
        None
    };
    profile_valid(&data, game, target)?;
    profile_matches_if_present(root, game, target, &data)?;
    if let Some(target_jar) = copy_native {
        // Copy the validated installer output in bounded chunks; never publish
        // a partial alias or replace mismatching contents of an existing one.
        let mut src = File::open(&native)?;
        let size = src.metadata()?.len();
        ensure!(size <= 512 * 1024 * 1024, "Loader JAR exceeds size limit");
        let mut tmp = super::transfer::temp_for(&target_jar)?;
        let _ = copy_embedded(&mut src, &mut tmp, size, progress)?;
        progress.check()?;
        let verified = verified_native
            .as_ref()
            .context("Missing source client receipt")?;
        tmp.flush()?;
        ensure!(
            matches(tmp.path(), verified),
            "Normalized client JAR failed its publisher checksum"
        );
        super::transfer::commit_missing(&target_jar, tmp, verified)?;
        super::library_integrity::record_generated(root, &target_jar, verified)?;
    }
    write_profile_missing(root, game, target, &data)?;
    repair_profile(root, target, progress)
}

fn complete_processors(
    root: &Path,
    game: &str,
    source: &str,
    target: &str,
    cache: &Path,
    spec: &DownloadSpec,
    profile: &Value,
    installed: &Value,
    java: &Path,
    allow_unchecked_processors: bool,
    progress: &Progress,
) -> Result<()> {
    super::processors::install_processors(
        root,
        game,
        source,
        target,
        cache,
        spec,
        profile,
        installed,
        java,
        allow_unchecked_processors,
        progress,
    )?;
    progress.check()?;
    if !check_installer_profile(root, game, source, installed)? {
        let mut source_profile = installed.clone();
        source_profile["id"] = json!(source);
        source_profile["inheritsFrom"] = json!(game);
        profile_valid(&source_profile, game, source)?;
        write_profile_missing(root, game, source, &source_profile)?;
    }
    normalize_profile(installed, root, game, source, target, progress)
}

fn install_forge(
    root: &Path,
    game: &str,
    loader: &str,
    version: &str,
    target: &str,
    java: &Path,
    progress: &Progress,
) -> Result<()> {
    let marker = checked(
        root,
        &PathBuf::from("versions")
            .join(target)
            .join(format!("{target}.installed")),
    )?;
    let marker_present = ensure_missing_or_valid(&marker, &marker_spec())?;
    if marker_present && verified_loader_present(root, target)? {
        profile_valid(&verified_manifest(root, target)?, game, target)?;
        return repair_profile(root, target, progress);
    }
    let url = installer_url(game, loader, version)?;
    let spec = installer_spec(&url, progress)?;
    let cache = checked(
        root,
        &PathBuf::from("installers").join(format!("{loader}-{game}-{version}.jar")),
    )?;
    progress.status("Downloading loader installer");
    download_file(&cache, &spec, progress)?;
    progress.check()?;
    let mut archive = ZipArchive::new(File::open(&cache)?)?;
    let profile = zip_json(&mut archive, "install_profile.json")?;
    if marker_present {
        // A marker is only an installation hint, never proof of origin. Read
        // the verified official installer as data; do not execute it again.
        let expected = if let Some(info) = profile.get("versionInfo") {
            ensure!(
                info["inheritsFrom"].as_str().unwrap_or(game) == game,
                "Wrong legacy loader base"
            );
            let mut expected = info.clone();
            expected["id"] = json!(target);
            expected["inheritsFrom"] = json!(game);
            expected["jar"] = json!(game);
            expected
        } else {
            let installed = installer_version_json(&mut archive, &profile)?;
            let expected = official_installer_profile(root, game, target, &installed)?;
            let libraries = installed["libraries"]
                .as_array()
                .context("Missing loader libraries")?;
            let mut needs_attestation = false;
            for entry in library_files(root, libraries)? {
                if entry.spec.sha1.is_none()
                    && entry.spec.sha512.is_none()
                    && !super::library_integrity::has_artifact_receipt(root, &entry.path)?
                {
                    needs_attestation = true;
                }
            }
            let source = installed["id"]
                .as_str()
                .context("Installer profile ID missing")?;
            let client = checked(
                root,
                &PathBuf::from("versions")
                    .join(source)
                    .join(format!("{source}.jar")),
            )?;
            if (client.try_exists()?
                && !super::library_integrity::has_artifact_receipt(root, &client)?)
                || needs_attestation
            {
                // Recover missing output receipts from the independently verified
                // installer and its declared hashes. Never execute its processors.
                super::manifest_migration::repair(root, target, &expected, progress)?;
                super::processors::preflight_install(
                    super::processors::Inspection::AttestAfterInstall,
                    root,
                    game,
                    source,
                    target,
                    &cache,
                    &spec,
                    &profile,
                    &installed,
                    progress,
                )?;
            }
            expected
        };
        profile_valid(&expected, game, target)?;
        migrate_loader_profile(root, target, &expected, progress)?;
        profile_valid(&verified_manifest(root, target)?, game, target)?;
        return repair_profile(root, target, progress);
    }
    if !legacy_profile(&mut archive, root, game, target, &profile, progress)? {
        let installed = installer_version_json(&mut archive, &profile)?;
        let source = installed["id"]
            .as_str()
            .context("Installer profile ID missing")?;
        ensure!(
            valid_segment(source)
                && source != game
                && target != game
                && installed["inheritsFrom"].as_str().unwrap_or(game) == game,
            "Installer profile does not match selected Minecraft version"
        );
        check_installer_profile(root, game, source, &installed)?;
        check_installer_profile(root, game, target, &installed)?;
        drop(archive);

        // Preflight every known existing publisher library and declared output
        // before invoking the official installer. An existing partial loader
        // proceeds only via verified, missing-output processors; the broader
        // CLI may otherwise overwrite existing loader metadata/artifacts.
        let existing_outputs = super::processors::preflight_install(
            super::processors::Inspection::Preflight,
            root,
            game,
            source,
            target,
            &cache,
            &spec,
            &profile,
            &installed,
            progress,
        )?;
        let partial = existing_outputs
            || loader_files_present(root, source)?
            || loader_files_present(root, target)?;
        if partial {
            complete_processors(
                root, game, source, target, &cache, &spec, &profile, &installed, java, false,
                progress,
            )?;
        } else {
            // New loader installation, with all existing shared artifacts
            // checked above. The SHA-1 verified official installer remains
            // the primary workflow for fresh installs.
            match run_installer(root, &cache, java, progress) {
                Ok(()) => {
                    // Validation failures after successful execution are not
                    // a reason to invoke another installer and overwrite data.
                    let needs_receipts = library_files(
                        root,
                        installed["libraries"]
                            .as_array()
                            .context("Missing loader libraries")?,
                    )?
                    .iter()
                    .any(|entry| entry.spec.sha1.is_none() && entry.spec.sha512.is_none());
                    let own_jar = checked(
                        root,
                        &PathBuf::from("versions")
                            .join(source)
                            .join(format!("{source}.jar")),
                    )?;
                    if needs_receipts || own_jar.try_exists()? {
                        super::processors::preflight_install(
                            super::processors::Inspection::AttestAfterInstall,
                            root,
                            game,
                            source,
                            target,
                            &cache,
                            &spec,
                            &profile,
                            &installed,
                            progress,
                        )?;
                    }
                    normalize_profile(&installed, root, game, source, target, progress)?;
                }
                Err(cli_error) => {
                    // Older pinned installers have no headless client option.
                    // Never start fallback after cancellation or timeout, or
                    // if the failed installer left a corrupt existing output.
                    progress.check()?;
                    if cli_error.to_string().contains("timed out") {
                        return Err(cli_error);
                    }
                    check_installer_profile(root, game, source, &installed)?;
                    check_installer_profile(root, game, target, &installed)?;
                    let existing_outputs = super::processors::preflight_install(
                        super::processors::Inspection::Preflight,
                        root,
                        game,
                        source,
                        target,
                        &cache,
                        &spec,
                        &profile,
                        &installed,
                        progress,
                    )?;
                    let partial = existing_outputs
                        || loader_files_present(root, source)?
                        || loader_files_present(root, target)?;
                    complete_processors(
                        root, game, source, target, &cache, &spec, &profile, &installed, java,
                        !partial, progress,
                    )
                    .with_context(|| format!("Official installer failed: {cli_error}; verified missing-only processor fallback also failed"))?;
                }
            }
        }
    }
    progress.check()?;
    ensure!(
        is_ready(root, target, progress)?,
        "Incomplete Forge/NeoForge runtime"
    );
    atomic_write_missing(&marker, b"")?;
    Ok(())
}
/// Read-only pack runtime preflight; a partially completed Forge installer is never playable.
pub fn pack_ready(
    root: &Path,
    game: &str,
    loader: &str,
    version: &str,
    progress: &Progress,
) -> Result<bool> {
    pack_ready_for_scan(
        root,
        game,
        loader,
        version,
        progress,
        &mut ScanCache::default(),
    )
}

pub(crate) fn pack_ready_for_scan(
    root: &Path,
    game: &str,
    loader: &str,
    version: &str,
    progress: &Progress,
    cache: &mut ScanCache,
) -> Result<bool> {
    pack_ready_with(
        root,
        game,
        loader,
        version,
        progress,
        TargetCheck::Here,
        |id| cache.ready(root, id, progress),
    )
}

/// Only call before launch::play, which strictly checks the same target before
/// checking Java or spawning the game. Never use this as a readiness result.
pub(crate) fn pack_preflight_for_play(
    root: &Path,
    game: &str,
    loader: &str,
    version: &str,
    progress: &Progress,
) -> Result<bool> {
    pack_ready_with(
        root,
        game,
        loader,
        version,
        progress,
        TargetCheck::AtLaunch,
        |id| is_ready(root, id, progress),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetCheck {
    Here,
    AtLaunch,
}

fn pack_ready_with(
    root: &Path,
    game: &str,
    loader: &str,
    version: &str,
    progress: &Progress,
    target_check: TargetCheck,
    mut ready: impl FnMut(&str) -> Result<bool>,
) -> Result<bool> {
    progress.check()?;
    if !version_segment(game)
        || !matches!(
            loader,
            "vanilla" | "fabric" | "quilt" | "forge" | "neoforge"
        )
    {
        return Ok(false);
    }
    if loader == "vanilla" {
        return Ok(version.is_empty() && (target_check == TargetCheck::AtLaunch || ready(game)?));
    }
    if !version_segment(version) {
        return Ok(false);
    }
    // Preserve the strict base preflight when called by Play; launch::play
    // then verifies the exact target independently. For catalog readiness,
    // check the target first: missing loader pins should not cause a lengthy
    // base-game scan that cannot make the target playable.
    if target_check == TargetCheck::AtLaunch && !ready(game)? {
        return Ok(false);
    }
    let target = loader_id(game, loader, version);
    let Ok(data) = verified_manifest(root, &target) else {
        return Ok(false);
    };
    if profile_valid(&data, game, &target).is_err() {
        return Ok(false);
    }
    if meta_host(loader).is_some() {
        if data["jar"].as_str() != Some(game) || !data["libraries"].is_array() {
            return Ok(false);
        }
    } else {
        let marker = checked(
            root,
            &PathBuf::from("versions")
                .join(&target)
                .join(format!("{target}.installed")),
        )?;
        if !matches(&marker, &marker_spec()) {
            return Ok(false);
        }
    }
    if target_check == TargetCheck::AtLaunch {
        Ok(true)
    } else {
        Ok(ready(&target)? && ready(game)?)
    }
}

/// Cross-process guard for writes to one shared Minecraft library. Keep the
/// (empty) lock file stable. Removing it on unlock would race other waiters.
pub(super) fn lock_install_root(root: &Path, progress: &Progress) -> Result<File> {
    progress.check()?;
    super::transfer::safe_destination(root)?;
    fs::create_dir_all(root)?;
    let path = checked(root, Path::new(".ftx-install.lock"))?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Do not follow a replaced lock-file symlink, or allow another process
        // to unlink/rename the lock-file while this handle is open.
        options.custom_flags(0x00200000).share_mode(0x1 | 0x2);
    }
    let file = options
        .open(&path)
        .context("Cannot open Minecraft library lock")?;
    ensure!(file.metadata()?.is_file(), "Invalid Minecraft library lock");
    super::transfer::safe_destination(&path)?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        progress.check()?;
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!("Minecraft library is busy; another installation is in progress")
            }
            Err(std::fs::TryLockError::Error(err)) => {
                return Err(err).context("Cannot lock Minecraft library");
            }
        }
    }
}

fn validate_selection(root: &Path, game: &str, loader: &str, version: &str) -> Result<()> {
    crate::paths::check_java_classpath_path(root)?;
    ensure!(version_segment(game), "Invalid Minecraft version");
    ensure!(
        matches!(
            loader,
            "vanilla" | "fabric" | "quilt" | "forge" | "neoforge"
        ),
        "Unsupported loader"
    );
    ensure!(
        if loader == "vanilla" {
            version.is_empty()
        } else {
            version_segment(version)
        },
        "Invalid loader version"
    );
    Ok(())
}

pub fn install_loader(
    root: &Path,
    game: &str,
    loader: &str,
    version: &str,
    java: &Path,
    progress: &Progress,
) -> Result<String> {
    validate_selection(root, game, loader, version)?;
    progress.check()?;
    let _guard = lock_install_root(root, progress)?;
    let mut scan = ScanCache::default();
    let target = loader_id(game, loader, version);
    if vanilla_receipt_present(root, game)?
        && pack_ready_for_scan(root, game, loader, version, progress, &mut scan)?
    {
        return Ok(target);
    }
    install_locked_with_scan(root, game, progress, &mut scan)?;
    if loader == "vanilla" {
        return Ok(target);
    }
    if meta_host(loader).is_some() {
        install_meta(root, game, loader, version, &target, progress)?;
    } else {
        install_forge(root, game, loader, version, &target, java, progress)?;
    }
    progress.check()?;
    Ok(target)
}

/// Prepare a pack without rescanning ready Minecraft files at every UI/backend
/// boundary. Java still has its own strict policy. Its callback must run outside
/// the shared install lock because managed Java installation acquires that lock.
pub fn prepare_pack_runtime(
    root: &Path,
    game: &str,
    loader: &str,
    version: &str,
    progress: &Progress,
    ensure_java: impl FnOnce() -> Result<PathBuf>,
) -> Result<()> {
    validate_selection(root, game, loader, version)?;
    let ready = {
        let _guard = lock_install_root(root, progress)?;
        let mut scan = ScanCache::default();
        let ready = vanilla_receipt_present(root, game)?
            && pack_ready_for_scan(root, game, loader, version, progress, &mut scan)?;
        if !ready {
            install_locked_with_scan(root, game, progress, &mut scan)?;
        }
        ready
    };
    // Prepare Java even if the Minecraft bytes were already complete.
    progress.check()?;
    let java = ensure_java()?;
    if !ready && loader != "vanilla" {
        // Reacquire the lock and re-establish readiness after installation work;
        // no pre-Java snapshot authorizes a modified/incomplete loader.
        install_loader(root, game, loader, version, &java, progress)?;
    }
    progress.check()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incompatible_game_is_distinct_from_failed_loader_request() {
        let catalog = br#"[{"version":"1.14.4","stable":true},{"version":"1.14 Pre-Release 1","stable":false}]"#;
        for (loader, status, expected_url) in [
            ("fabric", 400, "https://meta.fabricmc.net/v2/versions/game"),
            ("quilt", 404, "https://meta.quiltmc.org/v3/versions/game"),
        ] {
            assert!(
                confirms_unsupported_game(loader, "1.12.2", Some(status), |url| {
                    assert_eq!(url, expected_url);
                    Ok(catalog.to_vec())
                })
                .unwrap()
            );
            // A publisher endpoint can fail for a supported game, too. Keep
            // that failure retriable instead of disabling a compatible loader.
            assert!(
                !confirms_unsupported_game(loader, "1.14.4", Some(status), |_| {
                    Ok(catalog.to_vec())
                })
                .unwrap()
            );
        }
        for status in [
            None,
            Some(401),
            Some(403),
            Some(408),
            Some(429),
            Some(500),
            Some(503),
        ] {
            assert!(
                !confirms_unsupported_game("fabric", "1.12.2", status, |_| {
                    panic!("unrelated errors must not query the game catalog")
                })
                .unwrap()
            );
        }
        assert!(
            !confirms_unsupported_game("forge", "1.12.2", Some(404), |_| {
                panic!("global Maven metadata failures must not query a game catalog")
            })
            .unwrap()
        );
        assert!(
            parse_versions("fabric", "1.12.2", b"[]")
                .unwrap()
                .0
                .is_empty()
        );
    }

    #[test]
    fn unavailable_or_invalid_game_metadata_cannot_prove_incompatibility() {
        assert!(
            confirms_unsupported_game("fabric", "1.12.2", Some(400), |_| {
                bail!("network unavailable")
            })
            .is_err()
        );
        for invalid in [
            &b"[]"[..],
            &b"{}"[..],
            &b"not JSON"[..],
            &br#"[{"version":"1.14.4","stable":true},{"version":null,"stable":false}]"#[..],
            &br#"[{"version":"1.14.4"}]"#[..],
            &br#"[{"version":" "}]"#[..],
        ] {
            assert!(
                confirms_unsupported_game("fabric", "1.12.2", Some(400), |_| {
                    Ok(invalid.to_vec())
                })
                .is_err()
            );
        }
    }
    fn assert_integrity_block(error: anyhow::Error) {
        assert!(error.chain().any(|cause| {
            cause
                .to_string()
                .starts_with("Automatic repair is disabled;")
        }));
    }

    #[test]
    fn existing_invalid_or_modified_loader_profile_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let game = "1.20.4";
        let target = "custom-loader";
        let path = version_manifest_path(root, target).unwrap();
        let expected = json!({
            "id": target, "inheritsFrom": game, "mainClass": "Expected",
            "libraries": []
        });
        let changed = br#"{"id":"custom-loader","inheritsFrom":"1.20.4","mainClass":"Changed","libraries":[]}"#;
        atomic_write_missing(&path, changed).unwrap();
        assert_integrity_block(write_profile_missing(root, game, target, &expected).unwrap_err());
        assert_eq!(fs::read(&path).unwrap(), changed);

        let invalid = version_manifest_path(root, "damaged-loader").unwrap();
        atomic_write_missing(&invalid, b"{bad").unwrap();
        assert_integrity_block(existing_profile(root, game, "damaged-loader").unwrap_err());
        assert_eq!(fs::read(&invalid).unwrap(), b"{bad");
    }

    #[test]
    fn completion_marker_must_be_empty_and_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("loader.installed");
        assert!(!ensure_missing_or_valid(&marker, &marker_spec()).unwrap());
        atomic_write_missing(&marker, b"unexpected marker data").unwrap();
        assert_integrity_block(ensure_missing_or_valid(&marker, &marker_spec()).unwrap_err());
        assert_eq!(fs::read(&marker).unwrap(), b"unexpected marker data");
    }

    #[test]
    fn launch_preflight_defers_only_the_strictly_checked_play_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let game = "1.20.4";
        let ver = "20.4.253";
        let target = loader_id(game, "neoforge", ver);
        let path = version_manifest_path(root, &target).unwrap();
        let data = json!({"id":target,"inheritsFrom":game,"mainClass":"Main","libraries":[]});
        atomic_write_missing(&path, &serde_json::to_vec(&data).unwrap()).unwrap();
        pin_loader_profile(root, &target, &data).unwrap();
        let run = |loader: &str, version: &str, mode: TargetCheck, base_ok: bool| {
            let mut calls = Vec::new();
            let found =
                pack_ready_with(root, game, loader, version, &Progress::new(), mode, |id| {
                    calls.push(id.to_owned());
                    Ok(base_ok || id != game)
                })
                .unwrap();
            (found, calls)
        };
        let base = vec![game.to_owned()];
        assert_eq!(
            run("vanilla", "", TargetCheck::AtLaunch, true),
            (true, vec![])
        );
        assert_eq!(
            run("vanilla", "", TargetCheck::Here, true),
            (true, base.clone())
        );
        assert_eq!(
            run("vanilla", "unexpected", TargetCheck::AtLaunch, true),
            (false, vec![])
        );
        // A missing installer completion marker still prevents Play.
        assert_eq!(
            run("neoforge", ver, TargetCheck::AtLaunch, true),
            (false, base.clone())
        );
        atomic_write_missing(&path.with_extension("installed"), b"").unwrap();
        assert_eq!(
            run("neoforge", ver, TargetCheck::AtLaunch, false),
            (false, base.clone())
        );
        assert_eq!(
            run("neoforge", ver, TargetCheck::AtLaunch, true),
            (true, base)
        );
        assert_eq!(
            run("neoforge", ver, TargetCheck::Here, true),
            (true, vec![target.clone(), game.to_owned()])
        );
        let mut calls = Vec::new();
        let result = pack_ready_with(
            root,
            game,
            "neoforge",
            ver,
            &Progress::new(),
            TargetCheck::Here,
            |id| {
                calls.push(id.to_owned());
                Ok(id == game)
            },
        )
        .unwrap();
        assert!(!result);
        assert_eq!(calls, vec![target]); // no base scan when the target was incomplete
    }

    #[test]
    fn migrated_loader_uses_exact_official_fields_and_preserves_equivalent_formatting() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let game = "1.20.4";
        for (loader, ver) in [
            ("forge", "49.2.13"),
            ("neoforge", "20.4.253"),
            ("fabric", "0.20.1"),
            ("quilt", "0.31.0-beta.9"),
        ] {
            let id = loader_id(game, loader, ver);
            let official =
                json!({"id":id,"inheritsFrom":game,"libraries":[],"mainClass":"Official"});
            let compact = serde_json::to_vec(&official).unwrap();
            let path = version_manifest_path(root, &id).unwrap();
            atomic_write_missing(&path, &compact).unwrap();
            assert!(verified_manifest(root, &id).is_err());
            let expected = official_installer_profile(root, game, &id, &official).unwrap();
            migrate_loader_profile(root, &id, &expected, &Progress::new()).unwrap();
            assert_eq!(verified_manifest(root, &id).unwrap(), official);
            assert_eq!(fs::read(&path).unwrap(), compact);
            // Cosmetic local bytes are also pinned, so a later edit cannot
            // silently become the new baseline without the publisher.
            fs::write(&path, serde_json::to_vec_pretty(&official).unwrap()).unwrap();
            assert!(verified_loader_present(root, &id).is_err());
        }
    }

    #[test]
    fn bounded_embedded_copy_checks_actual_length_and_cancel() {
        let mut sink = Vec::new();
        let p = Progress::new();
        assert!(copy_embedded(&mut &b"data!"[..], &mut sink, 4, &p).is_err());
        assert!(copy_embedded(&mut &b"abc"[..], &mut sink, 4, &p).is_err());
        sink.clear();
        let spec = copy_embedded(&mut &b"data"[..], &mut sink, 4, &p).unwrap();
        assert_eq!(sink, b"data");
        assert_eq!(spec.size, Some(4));
        assert_eq!(spec.sha512.unwrap().len(), 128);
        p.cancel();
        assert!(copy_embedded(&mut &b"data"[..], &mut Vec::new(), 4, &p).is_err());
    }

    #[test]
    fn library_lock_allows_distinct_roots_and_cancelled_wait_then_retry() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let first = lock_install_root(&a, &Progress::new()).unwrap();
        let _distinct = lock_install_root(&dir.path().join("b"), &Progress::new()).unwrap();
        let cancel = Progress::new();
        let waiter = {
            let a = a.clone();
            let progress = cancel.clone();
            thread::spawn(move || lock_install_root(&a, &progress))
        };
        thread::sleep(Duration::from_millis(120));
        assert!(!waiter.is_finished());
        cancel.cancel();
        assert!(waiter.join().unwrap().is_err());
        drop(first);
        assert!(lock_install_root(&a, &Progress::new()).is_ok());
    }

    #[test]
    fn pinned_loader_ids_and_urls() {
        assert_eq!(
            loader_id("1.20.4", "fabric", "0.15.3"),
            "fabric-loader-0.15.3-1.20.4"
        );
        assert_eq!(
            loader_id("1.20.4", "forge", "49.0.1"),
            "1.20.4-forge-49.0.1"
        );
        assert_eq!(loader_id("1.21.1", "neoforge", "21.1.3"), "neoforge-21.1.3");
        assert_eq!(neo_game("21.1.3"), Some("1.21.1".to_owned()));
        assert_eq!(neo_game("26.1.0"), Some("26.1".to_owned()));
        assert!(
            installer_url("1.20.4", "forge", "49.0.1")
                .unwrap()
                .ends_with("/forge-1.20.4-49.0.1-installer.jar")
        );
        assert!(installer_url("1.21.1", "neoforge", "20.4.0").is_err());
        assert!(installer_url("1.21.1", "forge", "../bad").is_err());
    }
    #[test]
    fn partial_forge_install_cannot_be_played() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let base = "1.20.4";
        let target = loader_id(base, "forge", "49.0.1");
        let manifest = json!({"id":base,"type":"release","mainClass":"Base","arguments":{"game":[]},
            "downloads":{"client":{"size":4}},"libraries":[]});
        atomic_write_missing(
            &version_manifest_path(root, base).unwrap(),
            &serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        atomic_write_missing(
            &root.join("versions").join(base).join(format!("{base}.jar")),
            b"game",
        )
        .unwrap();
        let profile = json!({"id":target,"inheritsFrom":base,"mainClass":"Forge","libraries":[]});
        let target_path = version_manifest_path(root, &target).unwrap();
        atomic_write_missing(&target_path, &serde_json::to_vec(&profile).unwrap()).unwrap();
        pin_loader_profile(root, base, &manifest).unwrap();
        pin_loader_profile(root, &target, &profile).unwrap();
        assert!(is_ready(root, &target, &Progress::default()).unwrap());
        assert!(!pack_ready(root, base, "forge", "49.0.1", &Progress::default()).unwrap());
        atomic_write_missing(&target_path.with_extension("installed"), b"").unwrap();
        assert!(pack_ready(root, base, "forge", "49.0.1", &Progress::default()).unwrap());
    }
    #[test]
    fn shared_catalog_url_reused_across_games_not_across_sources() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = ResponseCache::new(LOADER_TTL, 4, 4096);
        let calls = AtomicUsize::new(0);
        let task = Progress::new();
        let fetch = |url: &str| -> Result<Vec<u8>> {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(match url {
                FORGE_META => b"<metadata><versioning><versions><version>1.20.4-49.0.1</version><version>1.21.1-52.1.2</version></versions></versioning></metadata>".to_vec(),
                NEO_META => br#"{"versions":["20.4.12","21.1.1","21.1.3-beta"]}"#.to_vec(),
                _ => panic!("unexpected URL"),
            })
        };
        for (loader, game, expected) in [
            ("forge", "1.20.4", "49.0.1"),
            ("forge", "1.21.1", "52.1.2"),
            ("neoforge", "1.21.1", "21.1.1"),
            ("neoforge", "1.20.4", "20.4.12"),
        ] {
            assert_eq!(
                stable_selection(
                    available_loaders_with(loader, game, &task, &cache, fetch).unwrap()
                ),
                [expected]
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn response_cache_coalesces_inflight_requests_and_bounds_age_and_memory() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        };
        let cache = ResponseCache::new(LOADER_TTL, 2, 8);
        let calls = AtomicUsize::new(0);
        let barrier = Barrier::new(6);
        thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    barrier.wait();
                    let bytes = cache
                        .get("shared", &Progress::new(), || {
                            calls.fetch_add(1, Ordering::Relaxed);
                            thread::sleep(Duration::from_millis(100));
                            Ok(b"same".to_vec())
                        })
                        .unwrap();
                    assert_eq!(&*bytes, b"same");
                });
            }
        });
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        cache
            .get("two", &Progress::new(), || Ok(b"other".to_vec()))
            .unwrap();
        assert!(!cache.state.lock().unwrap().bodies.contains_key("shared"));
        cache
            .get("three", &Progress::new(), || Ok(b"3".to_vec()))
            .unwrap();
        cache
            .get("four", &Progress::new(), || Ok(b"4".to_vec()))
            .unwrap();
        let guard = cache.state.lock().unwrap();
        assert!(guard.bodies.len() <= 2);
        assert!(guard.bodies.values().map(|(_, b)| b.len()).sum::<usize>() <= 8);
        drop(guard);
        let expired = ResponseCache::new(Duration::ZERO, 2, 32);
        expired
            .get("stale", &Progress::new(), || Ok(b"old".to_vec()))
            .unwrap();
        assert_eq!(
            &*expired
                .get("stale", &Progress::new(), || Ok(b"new".to_vec()))
                .unwrap(),
            b"new"
        );
    }

    #[test]
    fn failed_loader_catalog_is_not_incompatibility_or_cached() {
        let task = Progress::new();
        let cache = ResponseCache::new(LOADER_TTL, 4, 4096);
        assert!(
            available_loaders_with("fabric", "1.20.4", &task, &cache, |_| anyhow::bail!(
                "offline"
            ))
            .is_err()
        );
        assert!(
            available_loaders_with("fabric", "1.20.4", &task, &cache, |_| Ok(
                b"invalid".to_vec()
            ))
            .is_err()
        );
        let value = available_loaders_with("fabric", "1.20.4", &task, &cache, |_| {
            Ok(br#"[{"loader":{"version":"0.30.0","stable":true}}]"#.to_vec())
        })
        .unwrap();
        assert_eq!(stable_selection(value), ["0.30.0"]);
        task.cancel();
        assert!(
            available_loaders_with("fabric", "1.20.4", &task, &cache, |_| panic!(
                "cancelled request"
            ))
            .is_err()
        );
    }

    #[test]
    fn new_packs_never_select_nonstable_loader_versions() {
        let scoped = br#"[{"loader":{"version":"0.20.1","stable":true}},
            {"loader":{"version":"0.21.0-beta.17","stable":true}},
            {"loader":{"version":"0.21.0-rc.1","stable":false}},
            {"loader":{"version":"0.22.0","stable":false}}]"#;
        for loader in ["fabric", "quilt"] {
            assert_eq!(
                stable_selection(parse_versions(loader, "1.20.4", scoped).unwrap()),
                ["0.20.1"]
            );
            let beta = br#"[{"loader":{"version":"1.1.0-beta.7","stable":false}}]"#;
            assert!(stable_selection(parse_versions(loader, "1.20.4", beta).unwrap()).is_empty());
        }
        let quilt = br#"[{"loader":{"version":"0.28.0-beta.4"}},{"loader":{"version":"0.24.1"}},{"loader":{"version":"0.24.12"}}]"#;
        assert_eq!(
            stable_selection(parse_versions("quilt", "1.20.4", quilt).unwrap()),
            ["0.24.12"]
        );
        assert!(
            parse_versions("fabric", "1.20.4", br#"[{"loader":{"version":"0.24.1"}}]"#).is_err()
        );
        let forge = b"<metadata><versioning><versions><version>1.20.4-49.0.9</version><version>1.20.4-49.0.12</version><version>1.20.4-50.0.0-preview</version><version>1.20.5-50.1.2</version><version>1.7.10-10.13.4.1614-1.7.10</version></versions></versioning></metadata>";
        assert_eq!(
            stable_selection(parse_versions("forge", "1.20.4", forge).unwrap()),
            ["49.0.12"]
        );
        assert_eq!(
            stable_selection(parse_versions("forge", "1.7.10", forge).unwrap()),
            ["10.13.4.1614-1.7.10"]
        );
        let neo = br#"{"versions":["21.1.5","21.1.12-beta","21.2.98","26.1.2.14","26.1.0.7"]}"#;
        assert_eq!(
            stable_selection(parse_versions("neoforge", "1.21.1", neo).unwrap()),
            ["21.1.5"]
        );
        assert_eq!(
            stable_selection(parse_versions("neoforge", "26.1.2", neo).unwrap()),
            ["26.1.2.14"]
        );
        assert!(stable_selection(parse_versions("neoforge", "1.19.4", neo).unwrap()).is_empty());
    }

    #[test]
    fn semantic_loader_sorting_and_profile_check() {
        let mut versions = vec!["0.15.9", "0.15.10-beta", "0.15.10", "0.14.2"];
        versions.sort_by_key(|v| std::cmp::Reverse(sort_key(v)));
        assert_eq!(versions[0], "0.15.10");
        assert!(
            profile_valid(
                &json!({"id":"loader","inheritsFrom":"base","mainClass":"Main"}),
                "base",
                "loader"
            )
            .is_ok()
        );
        assert!(
            profile_valid(
                &json!({"id":"loader","inheritsFrom":"other","mainClass":"Main"}),
                "base",
                "loader"
            )
            .is_err()
        );
    }
}
