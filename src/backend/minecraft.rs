#[cfg(test)]
use super::transfer::atomic_write;
use super::transfer::{
    DownloadSpec, atomic_write_missing, checked, digest_hex, download_files,
    ensure_missing_or_valid, fetch_bytes, fetch_catalog_bytes, matches, read_file_limited,
    safe_relative, valid_segment, write_advisory_cache,
};
use crate::progress::Progress;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::Value;
use sha1::{Digest, Sha1};
use sha2::Sha512;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use zip::ZipArchive;

const CATALOG: &str = "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";
const LIBRARIES: &str = "https://libraries.minecraft.net/";
const ASSETS: &str = "https://resources.download.minecraft.net/";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionEntry {
    pub id: String,
    pub kind: String,
    pub installed: bool,
    pub broken: bool,
    pub release_time: String,
}

pub(super) fn version_manifest_path(root: &Path, version: &str) -> Result<PathBuf> {
    ensure!(valid_segment(version), "Invalid Minecraft version");
    checked(
        root,
        &PathBuf::from("versions")
            .join(version)
            .join(format!("{version}.json")),
    )
}

pub(super) fn version_jar_path(root: &Path, version: &str) -> Result<PathBuf> {
    ensure!(valid_segment(version), "Invalid Minecraft JAR ID");
    checked(
        root,
        &PathBuf::from("versions")
            .join(version)
            .join(format!("{version}.jar")),
    )
}

fn manifest_pin(root: &Path, version: &str) -> Result<PathBuf> {
    ensure!(valid_segment(version), "Invalid Minecraft version");
    checked(
        root,
        &PathBuf::from(".ftx-integrity/manifests-v1").join(format!("{version}.dat")),
    )
}

const MANIFEST_LIMIT: u64 = 16 * 1024 * 1024;

fn optional_file<T>(r: Result<T>) -> Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn receipt(root: &Path, id: &str) -> Result<Option<Vec<u8>>> {
    optional_file(super::library_integrity::read_pin(
        root,
        &version_manifest_path(root, id)?,
        &manifest_pin(root, id)?,
    ))
}

// v1 vanilla receipts are publisher SHA-1s. Loader receipts identify the
// exact bytes previously compared to an independent official profile.
fn verify_receipt(record: &[u8], bytes: &[u8]) -> Result<()> {
    let value = std::str::from_utf8(record)?;
    let matches = if let Some(expected) = value.strip_prefix("loader-sha512:") {
        expected.len() == 128 && digest_hex(&Sha512::digest(bytes)).eq_ignore_ascii_case(expected)
    } else {
        value.len() == 40 && digest_hex(&Sha1::digest(bytes)).eq_ignore_ascii_case(value)
    };
    ensure!(
        matches,
        "Minecraft manifest differs from its recorded publisher checksum; file was not changed"
    );
    Ok(())
}

fn parse_manifest(bytes: &[u8], id: &str) -> Result<Value> {
    let data: Value = serde_json::from_slice(bytes)?;
    ensure!(
        data["id"].as_str() == Some(id),
        "Mismatched Minecraft version ID"
    );
    Ok(data)
}

fn read_manifest(root: &Path, id: &str, require_receipt: bool) -> Result<Value> {
    let path = version_manifest_path(root, id)?;
    let bytes = read_file_limited(&path, MANIFEST_LIMIT)
        .with_context(|| format!("Reading {}", path.display()))?;
    if let Some(record) = receipt(root, id)? {
        verify_receipt(&record, &bytes)?;
    } else {
        ensure!(
            !require_receipt,
            "Manifest origin not verified; prepare this version online once"
        );
    }
    parse_manifest(&bytes, id)
}

// Metadata hints and installer comparison only. Never derive executable
// commands or trusted download references from this optional-receipt reader.
pub(super) fn raw_manifest(root: &Path, id: &str) -> Result<Value> {
    read_manifest(root, id, false)
}

pub(super) fn verified_manifest(root: &Path, id: &str) -> Result<Value> {
    read_manifest(root, id, true)
}

pub(super) fn pin_loader_profile(root: &Path, id: &str, expected: &Value) -> Result<()> {
    let path = version_manifest_path(root, id)?;
    let bytes = read_file_limited(&path, MANIFEST_LIMIT)?;
    ensure!(
        parse_manifest(&bytes, id)? == *expected,
        "Existing loader manifest differs from verified publisher profile; file was not changed"
    );
    let record = format!("loader-sha512:{}", digest_hex(&Sha512::digest(&bytes)));
    super::library_integrity::store_pin(root, &path, &manifest_pin(root, id)?, record.as_bytes())
}

pub(super) fn vanilla_receipt_present(root: &Path, id: &str) -> Result<bool> {
    let Some(record) = receipt(root, id)? else {
        return Ok(false);
    };
    ensure!(
        record.len() == 40 && record.iter().all(u8::is_ascii_hexdigit),
        "Expected a vanilla publisher receipt"
    );
    Ok(true)
}

pub(super) fn verified_loader_present(root: &Path, id: &str) -> Result<bool> {
    let Some(record) = receipt(root, id)? else {
        return Ok(false);
    };
    ensure!(
        record.starts_with(b"loader-sha512:"),
        "Expected a loader publisher receipt"
    );
    let Some(bytes) = optional_file(read_file_limited(
        &version_manifest_path(root, id)?,
        MANIFEST_LIMIT,
    ))?
    else {
        return Ok(false);
    };
    verify_receipt(&record, &bytes)?;
    Ok(true)
}

// Preserve the exact local formatting on equality and never enroll bytes just
// because they were present. An interrupted migration is safe to repeat.
pub(super) fn migrate_loader_profile(
    root: &Path,
    id: &str,
    expected: &Value,
    progress: &Progress,
) -> Result<()> {
    progress.check()?;
    let path = version_manifest_path(root, id)?;
    let old = optional_file(read_file_limited(&path, MANIFEST_LIMIT))?;
    let official = serde_json::to_vec_pretty(expected)?;
    ensure!(
        expected["id"].as_str() == Some(id) && official.len() as u64 <= MANIFEST_LIMIT,
        "Invalid official loader profile"
    );
    let old_present = old.is_some();
    if let Some(old) = old {
        if parse_manifest(&old, id).ok().as_ref() != Some(expected) {
            replace_legacy_manifest(root, id, &old, &official, progress)?;
        }
    } else {
        // If a pinned file is missing, do not choose a new serialization
        // unless it can be verified against the exact previous receipt.
        if let Some(record) = receipt(root, id)? {
            verify_receipt(&record, &official)?;
        }
        atomic_write_missing(&path, &official)?;
    }
    if old_present && receipt(root, id)?.is_none() {
        super::manifest_migration::repair(root, id, expected, progress)?;
    }
    pin_loader_profile(root, id, expected)
}

// Under the install lock, retain old bytes before replacing an unattested
// transferred manifest with independently verified publisher metadata.
pub(super) fn replace_legacy_manifest(
    root: &Path,
    id: &str,
    original: &[u8],
    official: &[u8],
    progress: &Progress,
) -> Result<()> {
    use std::io::Write;
    let root_buf = super::manifest_migration::checked_root(root)?;
    let root = root_buf.as_path();
    let path = version_manifest_path(root, id)?;
    ensure!(
        receipt(root, id)?.is_none(),
        "Refusing to replace an attested manifest"
    );
    let fingerprint = digest_hex(&Sha512::digest(original));
    let backup = checked(
        root,
        &PathBuf::from(".ftx-integrity/manifest-backups-v1")
            .join(id)
            .join(format!("{fingerprint}.json")),
    )?;
    let mut staged = super::transfer::temp_for(&path)?;
    staged.write_all(official)?;
    staged.as_file().sync_all()?;
    progress.check()?;
    atomic_write_missing(&backup, original)?;
    ensure!(
        read_file_limited(&path, MANIFEST_LIMIT)? == original && receipt(root, id)?.is_none(),
        "Manifest changed during preparation; not replaced"
    );
    progress.check()?;
    staged.persist(&path).map_err(|e| e.error)?;
    Ok(())
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing or invalid manifest field {key}"))
}

fn platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}
fn arch_names() -> &'static [&'static str] {
    if cfg!(target_arch = "x86_64") {
        &["x86_64", "amd64", "x64", "64"]
    } else if cfg!(target_arch = "aarch64") {
        &["aarch64", "arm64"]
    } else if cfg!(target_arch = "x86") {
        &["x86", "i386", "32"]
    } else {
        &[std::env::consts::ARCH]
    }
}
fn platform_version() -> String {
    if cfg!(windows) {
        // Windows 10 and Windows 11 have NT major/minor 10.0.
        return "10.0".to_owned();
    }
    fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default()
}

pub fn rules_allow(rules: &Value, features: &HashMap<String, bool>) -> Result<bool> {
    if rules.is_null() {
        return Ok(true);
    }
    let rules = rules.as_array().context("Invalid Minecraft rules")?;
    if rules.is_empty() {
        return Ok(true);
    }
    let mut allowed = false;
    for rule in rules {
        ensure!(rule.is_object(), "Invalid Minecraft rule");
        let action = text(rule, "action")?;
        ensure!(
            matches!(action, "allow" | "disallow"),
            "Invalid Minecraft rule action"
        );
        let mut active = true;
        if let Some(os) = rule.get("os") {
            let os = os.as_object().context("Invalid OS rule")?;
            ensure!(
                os.values().all(Value::is_string),
                "Invalid OS rule properties"
            );
            if let Some(name) = os.get("name").and_then(Value::as_str) {
                active &= name == platform();
            }
            if let Some(arch) = os.get("arch").and_then(Value::as_str) {
                active &= arch_names().contains(&arch);
            }
            if let Some(version) = os.get("version").and_then(Value::as_str) {
                active &= Regex::new(version)
                    .context("Invalid OS version rule")?
                    .is_match(&platform_version());
            }
        }
        if let Some(required) = rule.get("features") {
            for (name, value) in required.as_object().context("Invalid feature rules")? {
                let expected = value.as_bool().context("Invalid feature rule")?;
                active &= features.get(name).copied().unwrap_or(false) == expected;
            }
        }
        if active {
            allowed = action == "allow";
        }
    }
    Ok(allowed)
}

pub(super) fn validate_arguments(data: &Value, inherited: bool) -> Result<()> {
    let legacy = data.get("minecraftArguments");
    if let Some(legacy) = legacy {
        ensure!(
            legacy.as_str().is_some_and(|s| !s.trim().is_empty()),
            "Invalid legacy Minecraft arguments"
        );
    }
    let arguments = data.get("arguments");
    if let Some(arguments) = arguments {
        ensure!(arguments.is_object(), "Invalid Minecraft arguments");
        ensure!(
            inherited || legacy.is_some() || arguments.get("game").is_some(),
            "Missing Minecraft game arguments"
        );
        for key in ["game", "jvm"] {
            if let Some(items) = arguments.get(key) {
                for arg in items
                    .as_array()
                    .context("Invalid Minecraft argument list")?
                {
                    if arg.is_string() {
                        continue;
                    }
                    ensure!(arg.is_object(), "Invalid conditional argument");
                    rules_allow(&arg["rules"], &HashMap::new())?;
                    rules_allow(&arg["compatibilityRules"], &HashMap::new())?;
                    let value = &arg["value"];
                    ensure!(
                        value.is_string()
                            || value
                                .as_array()
                                .is_some_and(|v| v.iter().all(Value::is_string)),
                        "Invalid conditional argument value"
                    );
                }
            }
        }
    } else {
        ensure!(inherited || legacy.is_some(), "Missing Minecraft arguments");
    }
    Ok(())
}

fn coordinate(name: &str) -> Result<(PathBuf, String)> {
    let (name, extension) = name.split_once('@').unwrap_or((name, "jar"));
    let parts: Vec<_> = name.split(':').collect();
    ensure!(
        (3..=4).contains(&parts.len())
            && valid_segment(extension)
            && parts.iter().all(|p| valid_segment(p)),
        "Invalid Maven coordinates"
    );
    let (group, artifact, version) = (parts[0], parts[1], parts[2]);
    let mut path = PathBuf::new();
    for segment in group.split('.') {
        ensure!(valid_segment(segment), "Invalid Maven group");
        path.push(segment);
    }
    path.push(artifact);
    path.push(version);
    let classifier = parts.get(3).map(|s| format!("-{s}")).unwrap_or_default();
    let filename = format!("{artifact}-{version}{classifier}.{extension}");
    path.push(filename);
    Ok((path, format!("{group}:{artifact}{classifier}@{extension}")))
}

pub(super) fn maven_path(name: &str) -> Result<PathBuf> {
    Ok(coordinate(name)?.0)
}
fn maven_identity(lib: &Value) -> Result<String> {
    Ok(coordinate(text(lib, "name")?)?.1)
}

fn merge_manifests(mut base: Value, child: Value, jar: String) -> Result<Value> {
    let parent = base.as_object_mut().context("Invalid parent manifest")?;
    let child = child.as_object().context("Invalid child manifest")?;
    for (key, value) in child {
        match key.as_str() {
            "libraries" => {
                let child_libs = value.as_array().context("Invalid loader libraries")?;
                let prior = parent
                    .get(key)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut libs = child_libs.clone();
                let mut keys = HashSet::new();
                for lib in child_libs {
                    keys.insert(maven_identity(lib)?);
                }
                for lib in prior {
                    // Only child entries override parent libraries. Matching siblings in
                    // a Mojang manifest may be OS alternatives or extraction records.
                    if !keys.contains(&maven_identity(&lib)?) {
                        libs.push(lib);
                    }
                }
                parent.insert(key.clone(), Value::Array(libs));
            }
            "arguments" => {
                let mut args = parent
                    .get(key)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (group, items) in value.as_object().context("Invalid inherited arguments")? {
                    let mut merged = args
                        .get(group)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    merged.extend(
                        items
                            .as_array()
                            .context("Invalid inherited argument list")?
                            .iter()
                            .cloned(),
                    );
                    args.insert(group.clone(), Value::Array(merged));
                }
                parent.insert(key.clone(), Value::Object(args));
            }
            "inheritsFrom" => (),
            "downloads" => {
                let mut downloads = parent
                    .get(key)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                downloads.extend(value.as_object().context("Invalid downloads")?.clone());
                parent.insert(key.clone(), Value::Object(downloads));
            }
            _ => {
                parent.insert(key.clone(), value.clone());
            }
        }
    }
    parent.insert("jar".into(), Value::String(jar));
    parent.remove("inheritsFrom");
    Ok(base)
}

fn load_recursive(root: &Path, version: &str, seen: &mut HashSet<String>) -> Result<Value> {
    ensure!(
        seen.len() < 32 && seen.insert(version.to_owned()),
        "Cyclic or excessive manifest inheritance"
    );
    let data = verified_manifest(root, version)?;
    validate_arguments(&data, data.get("inheritsFrom").is_some())?;
    let result = if let Some(parent) = data.get("inheritsFrom") {
        let parent = parent.as_str().context("Invalid inherited version")?;
        let base = load_recursive(root, parent, seen)?;
        let jar = if let Some(jar) = data.get("jar") {
            jar.as_str().context("Invalid inherited JAR ID")?.to_owned()
        } else if version_jar_path(root, version)?.is_file() {
            version.to_owned()
        } else {
            base["jar"].as_str().unwrap_or(parent).to_owned()
        };
        ensure!(valid_segment(&jar), "Invalid inherited JAR ID");
        merge_manifests(base, data, jar)?
    } else {
        let jar = data
            .get("jar")
            .map(|v| v.as_str().context("Invalid JAR ID"))
            .transpose()?
            .unwrap_or(version);
        ensure!(valid_segment(jar), "Invalid JAR ID");
        let mut result = data.clone();
        result["jar"] = Value::String(jar.to_owned());
        result
    };
    seen.remove(version);
    ensure!(
        text(&result, "mainClass").is_ok()
            && text(&result, "type").is_ok()
            && result["libraries"].is_array(),
        "Incomplete Minecraft manifest"
    );
    validate_arguments(&result, false)?;
    Ok(result)
}

pub fn load_manifest(root: &Path, version: &str) -> Result<Value> {
    load_recursive(root, version, &mut HashSet::new())
}

#[derive(Clone)]
pub(super) struct LibraryFile {
    pub(super) path: PathBuf,
    pub(super) spec: DownloadSpec,
    pub(super) classpath: bool,
    pub(super) native: Option<Vec<String>>,
}

fn lib_url(lib: &Value, rel: &Path) -> Result<String> {
    let repo = lib
        .get("url")
        .map(|r| r.as_str().context("Invalid library repository"))
        .transpose()?
        .unwrap_or(LIBRARIES);
    // Official legacy Mojang metadata sometimes uses its HTTP repository URL.
    let repo = match repo.trim_end_matches('/') {
        "http://libraries.minecraft.net" => LIBRARIES,
        "http://files.minecraftforge.net/maven" | "https://files.minecraftforge.net/maven" => {
            "https://maven.minecraftforge.net/"
        }
        "http://maven.minecraftforge.net" => "https://maven.minecraftforge.net/",
        _ => repo,
    };
    let relative = rel.to_string_lossy().replace('\\', "/");
    Ok(format!("{}/{}", repo.trim_end_matches('/'), relative))
}

fn artifact_rel(spec: &Value, coordinate: &Path) -> Result<PathBuf> {
    spec.get("path")
        .map(|p| safe_relative(p.as_str().context("Invalid artifact path")?))
        .transpose()
        .map(|p| p.unwrap_or_else(|| coordinate.to_owned()))
}

pub(super) fn library_files(root: &Path, libraries: &[Value]) -> Result<Vec<LibraryFile>> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for lib in libraries {
        if !rules_allow(&lib["rules"], &HashMap::new())? {
            continue;
        }
        let coordinate = maven_path(text(lib, "name")?)?;
        let downloads = &lib["downloads"];
        ensure!(
            downloads.is_null() || downloads.is_object(),
            "Invalid library downloads"
        );
        if downloads.get("artifact").is_some() || downloads.get("classifiers").is_none() {
            let artifact = downloads.get("artifact").unwrap_or(lib);
            let rel = artifact_rel(artifact, &coordinate)?;
            // A legacy library's top-level URL is its repository, not the artifact itself.
            let mut spec = DownloadSpec::from_value(artifact)?;
            if downloads.get("artifact").is_none() {
                spec.urls.clear();
            }
            // Explicit empty URLs designate generated/embedded loader artifacts.
            let spec =
                if downloads.get("artifact").is_some() && artifact["url"].as_str() == Some("") {
                    spec
                } else {
                    spec.fallback(lib_url(lib, &rel)?)
                };
            let path = checked(root, &PathBuf::from("libraries").join(&rel))?;
            if seen.insert(path.clone()) {
                files.push(LibraryFile {
                    path,
                    spec,
                    classpath: true,
                    native: None,
                });
            }
        }
        if let Some(natives) = lib.get("natives") {
            ensure!(natives.is_object(), "Invalid native classifiers");
            if let Some(native) = natives.get(platform()) {
                let classifier = native
                    .as_str()
                    .context("Invalid native classifier")?
                    .replace(
                        "${arch}",
                        if cfg!(target_pointer_width = "64") {
                            "64"
                        } else {
                            "32"
                        },
                    );
                ensure!(valid_segment(&classifier), "Invalid native classifier");
                let native_spec = downloads
                    .get("classifiers")
                    .and_then(|c| c.get(&classifier));
                let fallback = coordinate.with_file_name(format!(
                    "{}-{classifier}.{}",
                    coordinate
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .context("Invalid library path")?,
                    coordinate
                        .extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or("jar")
                ));
                let rel = if let Some(spec) = native_spec {
                    artifact_rel(spec, &fallback)?
                } else {
                    fallback
                };
                let spec = if let Some(spec) = native_spec {
                    DownloadSpec::from_value(spec)?
                } else {
                    DownloadSpec::default()
                }
                .fallback(lib_url(lib, &rel)?);
                let excludes = lib
                    .get("extract")
                    .and_then(|v| v.get("exclude"))
                    .map(|v| -> Result<Vec<String>> {
                        v.as_array()
                            .context("Invalid native exclusions")?
                            .iter()
                            .map(|v| {
                                v.as_str()
                                    .map(str::to_owned)
                                    .context("Invalid native exclusion")
                            })
                            .collect()
                    })
                    .transpose()?
                    .unwrap_or_default();
                let path = checked(root, &PathBuf::from("libraries").join(&rel))?;
                if seen.insert(path.clone()) {
                    files.push(LibraryFile {
                        path,
                        spec,
                        classpath: false,
                        native: Some(excludes),
                    });
                }
            }
        }
    }
    Ok(files)
}

pub(super) fn install_library_files(
    root: &Path,
    libraries: &[Value],
    progress: &Progress,
) -> Result<Vec<LibraryFile>> {
    let mut files = library_files(root, libraries)?;
    for file in &mut files {
        progress.check()?;
        file.spec =
            super::library_integrity::secure_spec(root, &file.path, &file.spec, Some(progress))?;
    }
    Ok(files)
}

pub fn classpath(root: &Path, version: &str, manifest: &Value) -> Result<Vec<PathBuf>> {
    let mut paths = library_files(
        root,
        manifest["libraries"]
            .as_array()
            .context("Invalid libraries")?,
    )?
    .into_iter()
    .filter(|f| f.classpath)
    .map(|f| f.path)
    .collect::<Vec<_>>();
    let jar = manifest
        .get("jar")
        .map(|v| v.as_str().context("Invalid JAR ID"))
        .transpose()?
        .unwrap_or(version);
    paths.push(version_jar_path(root, jar)?);
    Ok(paths)
}

fn native_owner(root: &Path, version: &str, seen: &mut HashSet<String>) -> Result<String> {
    ensure!(
        seen.len() < 32 && seen.insert(version.to_string()),
        "Cyclic native inheritance"
    );
    let raw = verified_manifest(root, version)?;
    if let Some(parent) = raw.get("inheritsFrom").and_then(Value::as_str) {
        let has_native = if let Some(libs) = raw.get("libraries").and_then(Value::as_array) {
            library_files(root, libs)?
                .iter()
                .any(|f| f.native.is_some())
        } else {
            false
        };
        if !has_native {
            return native_owner(root, parent, seen);
        }
    }
    Ok(version.to_owned())
}

pub fn natives_dir(root: &Path, version: &str) -> Result<PathBuf> {
    let owner = native_owner(root, version, &mut HashSet::new())?;
    checked(root, &PathBuf::from("versions").join(owner).join("natives"))
}

#[derive(Clone, Copy)]
enum NativeMode {
    Verify,
    Preflight,
    CreateMissing,
}

fn verify_natives(
    archive: &Path,
    directory: &Path,
    excludes: &[String],
    mode: NativeMode,
    progress: &Progress,
) -> Result<bool> {
    let mut archive = ZipArchive::new(File::open(archive)?)?;
    ensure!(archive.len() <= 65_536, "Too many native archive entries");
    let mut native_bytes = 0u64;
    let mut native_entries = 0usize;
    let mut missing = Vec::new();
    for i in 0..archive.len() {
        progress.check()?;
        let mut item = archive.by_index(i)?;
        let name = item.name()?.into_owned();
        if item.is_dir()
            || excludes.iter().any(|x| name.starts_with(x))
            || ![".dll", ".so", ".jnilib", ".dylib"]
                .iter()
                .any(|ext| name.to_ascii_lowercase().ends_with(ext))
        {
            continue;
        }
        ensure!(
            item.enclosed_name().is_some()
                && item
                    .unix_mode()
                    .is_none_or(|mode| mode & 0o170000 != 0o120000),
            "Unsafe native archive entry"
        );
        let size = item.size();
        ensure!(size <= 256 * 1024 * 1024, "Native binary too large");
        native_entries += 1;
        native_bytes = native_bytes
            .checked_add(size)
            .context("Native size overflow")?;
        ensure!(
            native_entries <= 4096 && native_bytes <= 512 * 1024 * 1024,
            "Native archive budget exceeded"
        );
        let relative = safe_relative(&name)?;
        let target = checked(directory, &relative)?;
        let mut data = Vec::with_capacity(size.min(16 * 1024 * 1024) as usize);
        let mut buffer = [0u8; 65536];
        // ZipArchive verifies CRC when reading to EOF. Also cap actual output
        // and honor cancellation while reading large native binaries.
        loop {
            progress.check()?;
            let n = item.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            ensure!(
                data.len() as u64 + n as u64 <= size,
                "Native binary exceeds declared size"
            );
            data.extend_from_slice(&buffer[..n]);
        }
        ensure!(data.len() as u64 == size, "Incorrect native binary size");
        match mode {
            NativeMode::Verify => {
                if read_file_limited(&target, size).ok().as_deref() != Some(data.as_slice()) {
                    return Ok(false);
                }
            }
            NativeMode::Preflight | NativeMode::CreateMissing => {
                let spec = DownloadSpec {
                    size: Some(size),
                    sha512: Some(digest_hex(&Sha512::digest(&data))),
                    ..Default::default()
                };
                if !ensure_missing_or_valid(&target, &spec)?
                    && matches!(mode, NativeMode::CreateMissing)
                {
                    missing.push((target, data));
                }
            }
        }
    }
    // All known native targets were inspected before publishing the missing ones.
    for (target, data) in missing {
        progress.check()?;
        atomic_write_missing(&target, &data)?;
    }
    Ok(true)
}

#[derive(Default)]
pub(crate) struct ScanCache {
    files: HashMap<(PathBuf, Option<u64>, Option<String>, Option<String>), bool>,
    versions: HashMap<(PathBuf, String), bool>,
    natives: HashMap<(PathBuf, PathBuf, Vec<String>), bool>,
}
impl ScanCache {
    // Each catalog generation and each locked preparation owns its fresh
    // read-only scan. No cached snapshot crosses into a later operation or Play.
    pub(crate) fn ready(
        &mut self,
        root: &Path,
        version: &str,
        progress: &Progress,
    ) -> Result<bool> {
        progress.check()?;
        let key = (root.to_owned(), version.to_owned());
        if let Some(&ready) = self.versions.get(&key) {
            return Ok(ready);
        }
        let result = ready_impl(root, version, progress, false, self);
        progress.check()?;
        let ready = result.unwrap_or(false);
        self.versions.insert(key, ready);
        Ok(ready)
    }

    fn natives_ready(
        &mut self,
        archive: &Path,
        directory: &Path,
        excludes: &[String],
        progress: &Progress,
    ) -> Result<bool> {
        progress.check()?;
        let key = (
            archive.to_owned(),
            directory.to_owned(),
            excludes.to_owned(),
        );
        if let Some(&ready) = self.natives.get(&key) {
            return Ok(ready);
        }
        let ready = verify_natives(archive, directory, excludes, NativeMode::Verify, progress)?;
        self.natives.insert(key, ready);
        Ok(ready)
    }

    fn matches(&mut self, path: &Path, spec: &DownloadSpec) -> bool {
        let key = (
            path.to_owned(),
            spec.size,
            spec.sha1.clone(),
            spec.sha512.clone(),
        );
        *self.files.entry(key).or_insert_with(|| matches(path, spec))
    }
}

fn verify_or_download(
    files: Vec<(PathBuf, DownloadSpec)>,
    status: &str,
    repair: bool,
    progress: &Progress,
    cache: &mut ScanCache,
) -> Result<bool> {
    if repair {
        download_files(files, status, progress)?;
    } else {
        for (path, spec) in files {
            progress.check()?;
            if !cache.matches(&path, &spec) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn client_spec(root: &Path, version: &str, manifest: &Value) -> Result<DownloadSpec> {
    let jar = text(manifest, "jar")?;
    // Parent checks are performed independently. Older Forge profiles may generate a custom local JAR.
    if verified_manifest(root, version)?
        .get("inheritsFrom")
        .is_some()
        && jar == version
    {
        let raw = verified_manifest(root, version)?;
        if let Some(client) = raw.get("downloads").and_then(|v| v.get("client")) {
            return DownloadSpec::from_value(client);
        }
        return super::library_integrity::secure_spec(
            root,
            &version_jar_path(root, version)?,
            &DownloadSpec::default(),
            None,
        );
    }
    if jar != version {
        // The canonical base manifest owns the client checksum even if a loader has its own downloads.
        let raw = verified_manifest(root, jar)?;
        if let Some(client) = raw.get("downloads").and_then(|v| v.get("client")) {
            return DownloadSpec::from_value(client);
        }
    }
    let value = manifest
        .get("downloads")
        .and_then(|v| v.get("client"))
        .context("Missing client download")?;
    DownloadSpec::from_value(value)
}

#[derive(Default)]
struct AssetPlan {
    objects: Vec<(PathBuf, DownloadSpec)>,
    virtual_files: Vec<(PathBuf, PathBuf, DownloadSpec)>,
}

fn asset_plan(root: &Path, assets: &Value, id: &str, progress: &Progress) -> Result<AssetPlan> {
    // The plan only constructs paths and expected hashes. Every consumer
    // performs strict path safety and digest checks before reading or writing
    // asset bytes; don't walk thousands of filesystem parents twice.
    ensure!(valid_segment(id), "Invalid asset index ID");
    let mut objects = HashMap::new();
    let mut virtual_files = Vec::new();
    for (key, item) in assets["objects"]
        .as_object()
        .context("Invalid asset index")?
    {
        progress.check()?;
        let hash = text(item, "hash")?.to_ascii_lowercase();
        ensure!(
            hash.len() == 40 && hash.bytes().all(|c| c.is_ascii_hexdigit()),
            "Invalid asset hash"
        );
        let relative = format!("{}/{}", &hash[..2], &hash);
        let source = root.join("assets/objects").join(&hash[..2]).join(&hash);
        let size = item["size"].as_u64().context("Invalid asset size")?;
        let spec = DownloadSpec {
            urls: vec![format!("{ASSETS}{relative}")],
            size: Some(size),
            sha1: Some(hash),
            sha512: None,
        };
        if let Some(previous) = objects.insert(source.clone(), spec.clone()) {
            ensure!(
                previous.size == spec.size && previous.sha1 == spec.sha1,
                "Conflicting asset index entries"
            );
        }
        if assets["virtual"].as_bool() == Some(true)
            || assets["map_to_resources"].as_bool() == Some(true)
        {
            let virtual_path = root
                .join("assets/virtual")
                .join(id)
                .join(safe_relative(key)?);
            virtual_files.push((source, virtual_path, spec));
        }
    }
    Ok(AssetPlan {
        objects: objects.into_iter().collect(),
        virtual_files,
    })
}

fn bytes_match(bytes: &[u8], spec: &DownloadSpec) -> bool {
    spec.size.is_none_or(|size| size == bytes.len() as u64)
        && spec
            .sha1
            .as_ref()
            .is_none_or(|sha| sha.eq_ignore_ascii_case(&digest_hex(&Sha1::digest(bytes))))
        && spec
            .sha512
            .as_ref()
            .is_none_or(|sha| sha.eq_ignore_ascii_case(&digest_hex(&Sha512::digest(bytes))))
        && (spec.size.is_some() || !bytes.is_empty())
}

fn preflight_assets(plan: &AssetPlan, progress: &Progress) -> Result<()> {
    for (path, spec) in &plan.objects {
        progress.check()?;
        ensure_missing_or_valid(path, spec)?;
    }
    for (_, target, spec) in &plan.virtual_files {
        progress.check()?;
        ensure_missing_or_valid(target, spec)?;
    }
    Ok(())
}

fn validate_or_install_assets(
    plan: AssetPlan,
    install_missing: bool,
    progress: &Progress,
    cache: &mut ScanCache,
) -> Result<bool> {
    if !verify_or_download(
        plan.objects,
        "Downloading assets",
        install_missing,
        progress,
        cache,
    )? {
        return Ok(false);
    }
    if install_missing {
        // Recheck every destination before writing: never replace altered asset copies.
        for (_, target, spec) in &plan.virtual_files {
            progress.check()?;
            ensure_missing_or_valid(target, spec)?;
        }
        for (source, target, spec) in plan.virtual_files {
            progress.check()?;
            if !ensure_missing_or_valid(&target, &spec)? {
                let contents = read_file_limited(
                    &source,
                    spec.size
                        .unwrap_or(512 * 1024 * 1024)
                        .min(512 * 1024 * 1024),
                )?;
                ensure!(
                    bytes_match(&contents, &spec),
                    "Asset source changed during installation: {}",
                    source.display()
                );
                atomic_write_missing(&target, &contents)?;
            }
        }
    } else {
        for (_, target, spec) in plan.virtual_files {
            progress.check()?;
            if !cache.matches(&target, &spec) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn ready_impl(
    root: &Path,
    version: &str,
    progress: &Progress,
    install_missing: bool,
    cache: &mut ScanCache,
) -> Result<bool> {
    progress.check()?;
    let manifest = load_manifest(root, version)?;
    let libraries = manifest["libraries"]
        .as_array()
        .context("Missing libraries")?;
    let library = if install_missing {
        install_library_files(root, libraries, progress)?
    } else {
        let mut files = library_files(root, libraries)?;
        for f in &mut files {
            progress.check()?;
            f.spec = super::library_integrity::secure_spec(root, &f.path, &f.spec, None)?;
        }
        files
    };
    let mut files: Vec<_> = library
        .iter()
        .map(|f| (f.path.clone(), f.spec.clone()))
        .collect();
    files.push((
        version_jar_path(root, text(&manifest, "jar")?)?,
        client_spec(root, version, &manifest)?,
    ));
    if let Some(log) = manifest
        .get("logging")
        .and_then(|l| l.get("client"))
        .and_then(|c| c.get("file"))
    {
        let id = text(log, "id")?;
        ensure!(valid_segment(id), "Invalid logging configuration ID");
        files.push((
            checked(root, &PathBuf::from("assets/log_configs").join(id))?,
            DownloadSpec::from_value(log)?,
        ));
    }
    let index = if manifest.get("assetIndex").is_some() || manifest.get("assets").is_some() {
        let index = manifest.get("assetIndex").context("Missing asset index")?;
        let id = manifest
            .get("assets")
            .and_then(Value::as_str)
            .or_else(|| index["id"].as_str())
            .context("Missing asset ID")?;
        ensure!(valid_segment(id), "Invalid asset index ID");
        let path = checked(
            root,
            &PathBuf::from("assets/indexes").join(format!("{id}.json")),
        )?;
        let spec = DownloadSpec::from_value(index)?;
        files.push((path.clone(), spec.clone()));
        Some((path, id.to_owned(), spec))
    } else {
        None
    };
    let natives = natives_dir(root, version)?;
    let mut planned_assets = None;
    let mut new_index = None;
    if install_missing {
        // Inspect every known game artifact before publishing any of this batch.
        for (path, spec) in &files {
            progress.check()?;
            ensure_missing_or_valid(path, spec)?;
        }
        // If the asset index is missing, inspect its bounded verified download
        // in memory first. This catches known corrupt object/virtual targets
        // before committing the newly downloaded index or game library batch.
        if let Some((index_path, id, spec)) = &index {
            let existing = ensure_missing_or_valid(index_path, spec)?;
            let bytes = if existing {
                read_file_limited(index_path, 64 * 1024 * 1024)?
            } else {
                fetch_bytes(spec, progress)?
            };
            ensure!(
                bytes_match(&bytes, spec),
                "Existing asset index changed during installation: {}",
                index_path.display()
            );
            let assets: Value = serde_json::from_slice(&bytes)?;
            let plan = asset_plan(root, &assets, id, progress)?;
            preflight_assets(&plan, progress)?;
            planned_assets = Some(plan);
            if !existing {
                new_index = Some((index_path.clone(), bytes));
            }
        }
        // Existing verified archives already tell us which native destinations
        // would be unsafe to overwrite. Missing archives cannot be examined yet.
        for lib in &library {
            if let Some(excludes) = &lib.native {
                if ensure_missing_or_valid(&lib.path, &lib.spec)? {
                    verify_natives(
                        &lib.path,
                        &natives,
                        excludes,
                        NativeMode::Preflight,
                        progress,
                    )?;
                }
            }
        }
        if let Some((path, bytes)) = new_index {
            progress.check()?;
            atomic_write_missing(&path, &bytes)?;
        }
    }
    if !verify_or_download(files, "Downloading game", install_missing, progress, cache)? {
        return Ok(false);
    }
    if install_missing {
        // All archives are available now; preflight across them before extracting.
        for lib in &library {
            if let Some(excludes) = &lib.native {
                verify_natives(
                    &lib.path,
                    &natives,
                    excludes,
                    NativeMode::Preflight,
                    progress,
                )?;
            }
        }
        progress.check()?;
        fs::create_dir_all(&natives)?;
    }
    let mode = if install_missing {
        NativeMode::CreateMissing
    } else {
        NativeMode::Verify
    };
    for lib in library {
        if let Some(excludes) = lib.native {
            let valid = if install_missing {
                verify_natives(&lib.path, &natives, &excludes, mode, progress)?
            } else {
                cache.natives_ready(&lib.path, &natives, &excludes, progress)?
            };
            if !valid {
                return Ok(false);
            }
        }
    }
    if let Some(plan) = planned_assets {
        if !validate_or_install_assets(plan, true, progress, cache)? {
            return Ok(false);
        }
    } else if let Some((index, id, spec)) = index {
        let bytes = read_file_limited(&index, 64 * 1024 * 1024)?;
        if !bytes_match(&bytes, &spec) {
            return Ok(false);
        }
        let assets: Value = serde_json::from_slice(&bytes)?;
        let plan = asset_plan(root, &assets, &id, progress)?;
        if !validate_or_install_assets(plan, false, progress, cache)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn is_ready(root: &Path, version: &str, progress: &Progress) -> Result<bool> {
    ScanCache::default().ready(root, version, progress)
}

fn remote_catalog(progress: &Progress) -> Result<Vec<Value>> {
    let document: Value =
        serde_json::from_slice(&fetch_bytes(&DownloadSpec::url(CATALOG), progress)?)?;
    Ok(document["versions"]
        .as_array()
        .context("Invalid Mojang version catalog")?
        .clone())
}

// Only the picker may use these hints. No cached URL, checksum or readiness
// decision is used by install(), is_ready() or launch().
const CATALOG_CACHE_PATH: &str = "config/version-catalog-cache-v1.json";
const CATALOG_FRESH: Duration = Duration::from_secs(10 * 60);
const CATALOG_STALE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const CATALOG_LIMIT: u64 = 8 * 1024 * 1024;

fn parse_remote_entries(bytes: &[u8], progress: &Progress) -> Result<Vec<VersionEntry>> {
    let document: Value = serde_json::from_slice(bytes)?;
    let items = document["versions"]
        .as_array()
        .context("Invalid Mojang version catalog")?;
    let mut entries = HashMap::new();
    for item in items {
        progress.check()?;
        if let (Some(id), Some(kind)) = (item["id"].as_str(), item["type"].as_str()) {
            if valid_segment(id) && matches!(kind, "release" | "snapshot") {
                entries.insert(
                    id.to_owned(),
                    VersionEntry {
                        id: id.to_owned(),
                        kind: kind.to_owned(),
                        release_time: item["releaseTime"].as_str().unwrap_or("").to_owned(),
                        ..Default::default()
                    },
                );
            }
        }
    }
    ensure!(!entries.is_empty(), "Empty Mojang version catalog");
    let mut entries = entries.into_values().collect::<Vec<_>>();
    entries.sort_by(|a, b| {
        b.release_time
            .cmp(&a.release_time)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(entries)
}

fn read_catalog_cache(path: &Path, progress: &Progress) -> Result<(Vec<VersionEntry>, Duration)> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    let age = SystemTime::now().duration_since(metadata.modified()?)?;
    ensure!(
        age <= CATALOG_STALE && metadata.is_file() && metadata.len() <= CATALOG_LIMIT,
        "Invalid or expired version catalog"
    );
    let mut bytes = Vec::new();
    file.take(CATALOG_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= CATALOG_LIMIT,
        "Oversize version catalog"
    );
    Ok((parse_remote_entries(&bytes, progress)?, age))
}

fn remote_entries_with(
    cache_root: &Path,
    force: bool,
    progress: &Progress,
    fetch: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<(Vec<VersionEntry>, bool)> {
    progress.check()?;
    // No cache failure blocks a valid live response, including permissions,
    // old schemas, interrupted writes or untrusted linked destinations.
    let path = checked(cache_root, Path::new(CATALOG_CACHE_PATH)).ok();
    let cache = path
        .as_deref()
        .and_then(|path| read_catalog_cache(path, progress).ok());
    progress.check()?;
    if !force && cache.as_ref().is_some_and(|(_, age)| *age <= CATALOG_FRESH) {
        return Ok((cache.unwrap().0, false));
    }
    let live = fetch().and_then(|bytes| {
        ensure!(
            bytes.len() as u64 <= CATALOG_LIMIT,
            "Oversize version catalog"
        );
        let entries = parse_remote_entries(&bytes, progress)?;
        progress.check()?;
        if let Some(path) = path.as_deref() {
            let _ = write_advisory_cache(path, &bytes);
        }
        Ok(entries)
    });
    progress.check()?;
    match live {
        Ok(entries) => Ok((entries, false)),
        Err(error) => match cache {
            Some((entries, _)) => Ok((entries, true)),
            None => Err(error),
        },
    }
}

/// Fetch only publisher metadata. Local readiness is checked once by the
/// independent local worker, not redundantly in this network worker.
pub(crate) fn remote_version_entries(
    cache_root: &Path,
    force: bool,
    progress: &Progress,
) -> Result<(Vec<VersionEntry>, bool)> {
    remote_entries_with(cache_root, force, progress, || {
        fetch_catalog_bytes(&DownloadSpec::url(CATALOG), progress, CATALOG_LIMIT)
    })
}

pub fn catalog(root: &Path, remote: bool, progress: &Progress) -> Result<Vec<VersionEntry>> {
    catalog_impl(root, remote, true, progress)
}

/// Fast local identity inventory; installed/broken flags remain unknown and
/// must not be presented as verified until a separate readiness check.
pub(crate) fn local_version_metadata(
    root: &Path,
    progress: &Progress,
) -> Result<Vec<VersionEntry>> {
    catalog_impl(root, false, false, progress)
}

fn catalog_impl(
    root: &Path,
    remote: bool,
    verify_local: bool,
    progress: &Progress,
) -> Result<Vec<VersionEntry>> {
    let mut entries = HashMap::new();
    if remote {
        for item in remote_catalog(progress)? {
            progress.check()?;
            if let (Some(id), Some(kind)) = (item["id"].as_str(), item["type"].as_str()) {
                if !valid_segment(id) || !matches!(kind, "release" | "snapshot") {
                    continue;
                }
                entries.insert(
                    id.to_owned(),
                    VersionEntry {
                        id: id.to_owned(),
                        kind: kind.to_owned(),
                        release_time: item["releaseTime"].as_str().unwrap_or("").to_owned(),
                        ..Default::default()
                    },
                );
            }
        }
    }
    let versions = root.join("versions");
    let mut cache = ScanCache::default();
    if versions.is_dir() {
        super::transfer::no_link(&versions)?;
        for entry in fs::read_dir(versions)? {
            progress.check()?;
            let entry = entry?;
            if !entry.file_type()?.is_dir() || super::transfer::no_link(&entry.path()).is_err() {
                continue;
            }
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_segment(&id) {
                continue;
            }
            let data = raw_manifest(root, &id).unwrap_or(Value::Null);
            let installed = if verify_local {
                cache.ready(root, &id, progress)?
            } else {
                false
            };
            progress.check()?;
            let prior = entries.get(&id);
            let kind = data["type"]
                .as_str()
                .or_else(|| prior.map(|e| e.kind.as_str()))
                .unwrap_or("release")
                .to_owned();
            let release_time = data["releaseTime"]
                .as_str()
                .or_else(|| prior.map(|e| e.release_time.as_str()))
                .unwrap_or("")
                .to_owned();
            entries.insert(
                id.clone(),
                VersionEntry {
                    id,
                    kind,
                    installed,
                    broken: verify_local && !installed,
                    release_time,
                },
            );
        }
    }
    let mut entries = entries.into_values().collect::<Vec<_>>();
    entries.sort_by(|a, b| {
        b.release_time
            .cmp(&a.release_time)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(entries)
}

fn install_manifest(
    root: &Path,
    version: &str,
    spec: &DownloadSpec,
    progress: &Progress,
) -> Result<()> {
    install_manifest_with(root, version, spec, progress, || {
        fetch_bytes(spec, progress)
    })
}

fn install_manifest_with(
    root: &Path,
    version: &str,
    spec: &DownloadSpec,
    progress: &Progress,
    fetch: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<()> {
    let digest = spec.sha1.as_deref().context("Missing manifest checksum")?;
    ensure!(
        digest.len() == 40 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid publisher manifest checksum"
    );
    let path = version_manifest_path(root, version)?;
    let pin = receipt(root, version)?;
    if let Some(record) = &pin {
        ensure!(
            record.eq_ignore_ascii_case(digest.as_bytes()),
            "Publisher checksum differs from the previous receipt; file was not changed"
        );
    }
    let old = optional_file(read_file_limited(&path, MANIFEST_LIMIT))?;
    if let (Some(bytes), Some(record)) = (&old, &pin) {
        verify_receipt(record, bytes)?;
    }
    if !old.as_deref().is_some_and(|b| bytes_match(b, spec)) {
        let new = fetch().context(
            "Automatic repair is disabled; no verified publisher replacement is available",
        )?;
        ensure!(
            new.len() as u64 <= MANIFEST_LIMIT && bytes_match(&new, spec),
            "Downloaded manifest checksum mismatch"
        );
        let data = parse_manifest(&new, version)?;
        validate_arguments(&data, false)?;
        progress.check()?;
        if let Some(bytes) = old.as_deref() {
            replace_legacy_manifest(root, version, bytes, &new, progress)?;
        } else {
            atomic_write_missing(&path, &new)?;
        }
    }
    if old.is_some() && pin.is_none() {
        // Hash again in the same read that supplies the trusted repair plan.
        let current = read_file_limited(&path, MANIFEST_LIMIT)?;
        ensure!(
            bytes_match(&current, spec),
            "Manifest changed during transfer"
        );
        super::manifest_migration::repair(
            root,
            version,
            &parse_manifest(&current, version)?,
            progress,
        )?;
    }
    super::library_integrity::store_pin(
        root,
        &path,
        &manifest_pin(root, version)?,
        digest.to_ascii_lowercase().as_bytes(),
    )
}

pub fn install(root: &Path, version: &str, progress: &Progress) -> Result<()> {
    crate::paths::check_java_classpath_path(root)?;
    ensure!(valid_segment(version), "Invalid Minecraft version");
    let _lock = super::loaders::lock_install_root(root, progress)?;
    install_locked(root, version, progress)
}

pub(super) fn install_locked(root: &Path, version: &str, progress: &Progress) -> Result<()> {
    install_locked_with_scan(root, version, progress, &mut ScanCache::default())
}

pub(super) fn install_locked_with_scan(
    root: &Path,
    version: &str,
    progress: &Progress,
    scan: &mut ScanCache,
) -> Result<()> {
    ensure!(valid_segment(version), "Invalid Minecraft version");
    progress.check()?;
    // Known vanilla metadata is verified locally without repeating the
    // catalog request. Absence of a receipt never authorizes local bytes.
    let cached = match receipt(root, version)? {
        Some(record) => {
            ensure!(
                record.len() == 40 && record.iter().all(u8::is_ascii_hexdigit),
                "Expected a vanilla publisher receipt"
            );
            match optional_file(read_file_limited(
                &version_manifest_path(root, version)?,
                MANIFEST_LIMIT,
            ))? {
                Some(bytes) => {
                    verify_receipt(&record, &bytes)?;
                    true
                }
                None => false,
            }
        }
        None => false,
    };
    if cached && scan.ready(root, version, progress)? {
        // Prepared content has just passed a fresh, strict read-only scan under
        // the install lock. Do not start the download/repair pipeline or hash
        // the very same artifacts again.
        return Ok(());
    }
    if !cached {
        progress.status("Checking manifest");
        let entry = remote_catalog(progress)?
            .into_iter()
            .find(|v| v["id"].as_str() == Some(version))
            .with_context(|| format!("Minecraft version {version} not found"))?;
        install_manifest(root, version, &DownloadSpec::from_value(&entry)?, progress)?;
    }
    ensure!(
        ready_impl(root, version, progress, true, &mut ScanCache::default())?,
        "Incomplete Minecraft installation"
    );
    ensure!(
        is_ready(root, version, progress)?,
        "Downloaded game failed validation"
    );
    Ok(())
}

pub(super) fn repair_profile(root: &Path, version: &str, progress: &Progress) -> Result<()> {
    ensure!(
        ready_impl(root, version, progress, true, &mut ScanCache::default())?,
        "Incomplete loader profile"
    );
    ensure!(
        is_ready(root, version, progress)?,
        "Loader profile failed validation"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sha1::{Digest, Sha1};
    #[test]
    fn vanilla_receipt_supports_verified_migration_and_offline_recheck() {
        let dir = tempfile::tempdir().unwrap();
        let id = "plain";
        let path = version_manifest_path(dir.path(), id).unwrap();
        let bytes = br#"{"id":"plain","type":"release"}"#;
        atomic_write_missing(&path, bytes).unwrap();
        assert!(raw_manifest(dir.path(), id).is_ok());
        let spec = DownloadSpec {
            sha1: Some(digest_hex(&Sha1::digest(bytes))),
            ..Default::default()
        };
        install_manifest(dir.path(), id, &spec, &Progress::default()).unwrap();
        assert!(raw_manifest(dir.path(), id).is_ok());
        fs::write(&path, br#"{"id":"plain","type":"snapshot"}"#).unwrap();
        assert!(raw_manifest(dir.path(), id).is_err());
        assert!(install_manifest(dir.path(), id, &spec, &Progress::default()).is_err());
        assert_eq!(
            fs::read(path).unwrap(),
            br#"{"id":"plain","type":"snapshot"}"#
        );
    }
    #[test]
    fn unverified_version_cannot_be_ready_without_publisher_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let id = "unverified";
        let manifest = json!({"id":id,"type":"release","mainClass":"Main","arguments":{"game":[]},"libraries":[],"downloads":{"client":{"size":4,"sha1":digest_hex(&Sha1::digest(b"game"))}}});
        let bytes = serde_json::to_vec(&manifest).unwrap();
        atomic_write_missing(&version_manifest_path(root, id).unwrap(), &bytes).unwrap();
        atomic_write_missing(&version_jar_path(root, id).unwrap(), b"game").unwrap();
        assert!(!is_ready(root, id, &Progress::default()).unwrap());
        let spec = DownloadSpec {
            sha1: Some(digest_hex(&Sha1::digest(&bytes))),
            ..Default::default()
        };
        install_manifest(root, id, &spec, &Progress::default()).unwrap();
        assert!(is_ready(root, id, &Progress::default()).unwrap());
    }
    #[test]
    fn migration_preserves_backup_requires_publishers_exact_bytes_and_skips_network_afterward() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let id = "migration";
        let task = Progress::new();
        let path = version_manifest_path(root, id).unwrap();
        let old = b"broken old version";
        let official=serde_json::to_vec(&json!({"id":id,"mainClass":"Main","type":"release","arguments":{"game":[]},"libraries":[],"downloads":{"client":{"size":4,"sha1":digest_hex(&Sha1::digest(b"game"))}}})).unwrap();
        let spec = DownloadSpec {
            sha1: Some(digest_hex(&Sha1::digest(&official))),
            ..Default::default()
        };
        atomic_write_missing(&path, old).unwrap();
        assert!(
            install_manifest_with(root, id, &spec, &task, || Ok(b"different".to_vec())).is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), old);
        assert!(!manifest_pin(root, id).unwrap().exists());
        install_manifest_with(root, id, &spec, &task, || Ok(official.clone())).unwrap();
        let backup = root
            .join(".ftx-integrity/manifest-backups-v1")
            .join(id)
            .join(format!("{}.json", digest_hex(&Sha512::digest(old))));
        assert_eq!(fs::read(backup).unwrap(), old);
        assert_eq!(fs::read(&path).unwrap(), official);
        atomic_write_missing(&version_jar_path(root, id).unwrap(), b"game").unwrap();
        // Deliberately a made-up ID. It cannot be found in a remote catalog.
        install_locked(root, id, &task).unwrap();
        assert!(is_ready(root, id, &task).unwrap());
        fs::write(&path, b"edited after authentication").unwrap();
        assert!(
            install_manifest_with(root, id, &spec, &task, || panic!(
                "attempted repair after enrollment"
            ))
            .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"edited after authentication");
    }

    #[test]
    fn unverified_parent_or_redirected_jar_manifest_cannot_be_trusted() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let base = json!({"id":"base","type":"release","arguments":{"game":[]},"mainClass":"Test","libraries":[],"downloads":{"client":{"size":1,"sha1":digest_hex(&Sha1::digest(b"x"))}}});
        let child = json!({"id":"child","inheritsFrom":"base","jar":"separate","libraries":[]});
        let other = json!({"id":"separate","downloads":{"client":{"size":1,"sha1":digest_hex(&Sha1::digest(b"x"))}}});
        for (id, v) in [("base", &base), ("child", &child), ("separate", &other)] {
            atomic_write_missing(
                &version_manifest_path(root, id).unwrap(),
                &serde_json::to_vec(v).unwrap(),
            )
            .unwrap();
        }
        pin_loader_profile(root, "child", &child).unwrap();
        assert!(load_manifest(root, "child").is_err());
        pin_loader_profile(root, "base", &base).unwrap();
        atomic_write_missing(&version_jar_path(root, "separate").unwrap(), b"x").unwrap();
        assert!(!is_ready(root, "child", &Progress::new()).unwrap());
    }

    fn write_manifest(root: &Path, id: &str, mut data: Value) {
        data["id"] = json!(id);
        atomic_write(
            &version_manifest_path(root, id).unwrap(),
            &serde_json::to_vec(&data).unwrap(),
        )
        .unwrap();
        pin_loader_profile(root, id, &data).unwrap();
    }
    #[test]
    fn local_catalog_handles_broken_versions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let spec =
            json!({"size":4,"sha1":super::super::transfer::digest_hex(&Sha1::digest(b"game"))});
        write_manifest(
            root,
            "good",
            json!({"type":"release","mainClass":"Game","arguments":{"game":[]},"libraries":[],"downloads":{"client":spec}}),
        );
        atomic_write(&version_jar_path(root, "good").unwrap(), b"game").unwrap();
        atomic_write(&version_manifest_path(root, "bad").unwrap(), b"{").unwrap();
        assert!(is_ready(root, "good", &Progress::default()).unwrap());
        let versions = catalog(root, false, &Progress::default()).unwrap();
        assert_eq!(versions.iter().filter(|v| v.installed).count(), 1);
        assert_eq!(versions.iter().filter(|v| v.broken).count(), 1);
        atomic_write(&version_jar_path(root, "good").unwrap(), b"oops").unwrap();
        assert!(!is_ready(root, "good", &Progress::default()).unwrap());
    }
    fn fixture_catalog(id: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({"versions": [
            {"id": id, "type": "release", "releaseTime": "2026-01-01"},
            {"id": "../unsafe", "type": "release"},
            {"id": "unsupported", "type": "old_beta"}
        ]}))
        .unwrap()
    }

    #[test]
    fn remote_catalog_cache_refreshes_and_falls_back_without_local_readiness() {
        let dir = tempfile::tempdir().unwrap();
        let progress = Progress::new();
        let root = dir.path();
        let (rows, stale) =
            remote_entries_with(root, false, &progress, || Ok(fixture_catalog("1.2"))).unwrap();
        assert!(!stale);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "1.2");
        assert!(!rows[0].installed && !rows[0].broken);
        let (warm, stale) = remote_entries_with(root, false, &progress, || {
            panic!("fresh cache fetched network")
        })
        .unwrap();
        assert_eq!(warm, rows);
        assert!(!stale);
        let (forced, _) =
            remote_entries_with(root, true, &progress, || Ok(fixture_catalog("1.3"))).unwrap();
        assert_eq!(forced[0].id, "1.3");
        let path = root.join(CATALOG_CACHE_PATH);
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(900),
                ),
            )
            .unwrap();
        let (fallback, stale) =
            remote_entries_with(root, false, &progress, || anyhow::bail!("offline")).unwrap();
        assert!(stale);
        assert_eq!(fallback, forced);
        let (refreshed, stale) =
            remote_entries_with(root, false, &progress, || Ok(fixture_catalog("1.4"))).unwrap();
        assert!(!stale);
        assert_eq!(refreshed[0].id, "1.4");
        fs::write(&path, b"invalid").unwrap();
        assert!(remote_entries_with(root, false, &progress, || anyhow::bail!("offline")).is_err());
        progress.cancel();
        assert!(
            remote_entries_with(root, false, &progress, || panic!(
                "cancelled scan fetched network"
            ))
            .is_err()
        );
    }

    #[test]
    fn shared_catalog_scan_never_reuses_results_for_strict_readiness() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let progress = Progress::new();
        write_manifest(
            root,
            "good",
            json!({"type":"release","mainClass":"Game","arguments":{"game":[]},"libraries":[],"downloads":{"client":{"size":4,"sha1":super::super::transfer::digest_hex(&Sha1::digest(b"game"))}}}),
        );
        let jar = version_jar_path(root, "good").unwrap();
        atomic_write(&jar, b"game").unwrap();
        let mut scan = ScanCache::default();
        assert!(scan.ready(root, "good", &progress).unwrap());
        atomic_write(&jar, b"oops").unwrap();
        assert!(scan.ready(root, "good", &progress).unwrap()); // current catalog snapshot only
        assert!(!is_ready(root, "good", &progress).unwrap());
        assert!(!ScanCache::default().ready(root, "good", &progress).unwrap());
    }

    #[test]
    fn inherited_manifest_and_coordinates() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_manifest(
            root,
            "base",
            json!({"type":"release","mainClass":"Base","arguments":{"game":["base"]},"libraries":[{"name":"a.b:lib:1"}],"downloads":{"client":{}}}),
        );
        write_manifest(
            root,
            "child",
            json!({"inheritsFrom":"base","mainClass":"Loader","arguments":{"game":["child"]},"libraries":[{"name":"a.b:lib:2"}]}),
        );
        let merged = load_manifest(root, "child").unwrap();
        assert_eq!(merged["jar"], "base");
        assert_eq!(merged["mainClass"], "Loader");
        assert_eq!(merged["arguments"]["game"], json!(["base", "child"]));
        let jars = classpath(root, "child", &merged).unwrap();
        assert_eq!(jars.len(), 2);
        assert!(jars[0].ends_with(Path::new("libraries/a/b/lib/2/lib-2.jar")));
        assert!(jars[1].ends_with(Path::new("versions/base/base.jar")));
        assert!(
            natives_dir(root, "child")
                .unwrap()
                .ends_with("versions/base/natives")
        );
    }
    #[test]
    fn inherited_legacy_lwjgl_keeps_platform_and_extraction_variants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Mojang 1.16.5 uses the same Maven identity in four distinct
        // records: OS alternatives, followed by their extraction metadata.
        let mac = json!([{"action":"allow","os":{"name":"osx"}}]);
        let other = json!([{"action":"allow"},{"action":"disallow","os":{"name":"osx"}}]);
        let base = json!({"type":"release","mainClass":"Game","arguments":{"game":[]},"libraries":[
            {"name":"org.lwjgl:lwjgl-glfw:3.2.1","rules":mac},
            {"name":"org.lwjgl:lwjgl-glfw:3.2.2","rules":other},
            {"name":"org.lwjgl:lwjgl-glfw:3.2.1","rules":mac,"natives":{"osx":"natives-macos"}},
            {"name":"org.lwjgl:lwjgl-glfw:3.2.2","rules":other,"natives":{"windows":"natives-windows","linux":"natives-linux"}},
            {"name":"example:overridden:1"},
            {"name":"example:overridden:2"}
        ]});
        write_manifest(root, "vanilla", base);
        write_manifest(
            root,
            "fabric",
            json!({"inheritsFrom":"vanilla","libraries":[
                {"name":"example:overridden:3"}
            ]}),
        );
        let vanilla = load_manifest(root, "vanilla").unwrap();
        let fabric = load_manifest(root, "fabric").unwrap();
        let resolved_glfw = |manifest: &Value| {
            library_files(root, manifest["libraries"].as_array().unwrap())
                .unwrap()
                .into_iter()
                .filter(|file| {
                    file.path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("lwjgl-glfw-")
                })
                .map(|file| (file.path, file.classpath, file.native.is_some()))
                .collect::<Vec<_>>()
        };
        let expected = resolved_glfw(&vanilla);
        assert_eq!(expected.len(), 2);
        assert_eq!((expected[0].1, expected[0].2), (true, false));
        assert_eq!((expected[1].1, expected[1].2), (false, true));
        assert_eq!(resolved_glfw(&fabric), expected);
        let cp = classpath(root, "fabric", &fabric).unwrap();
        assert!(cp.contains(&expected[0].0));
        assert!(!cp.contains(&expected[1].0));
        let replacements = cp
            .iter()
            .filter(|file| {
                file.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("overridden-")
            })
            .collect::<Vec<_>>();
        assert_eq!(replacements.len(), 1);
        assert!(replacements[0].ends_with("overridden-3.jar"));
    }
    #[test]
    fn modern_native_artifacts_stay_on_classpath_and_legacy_uses_repo() {
        let root = tempfile::tempdir().unwrap();
        let libs=library_files(root.path(),&[
            json!({"name":"org.lwjgl:lwjgl:3.3.3:natives-windows","downloads":{"artifact":{
                "path":"org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-windows.jar",
                "url":"https://libraries.minecraft.net/org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-windows.jar"}}}),
            json!({"name":"a.b:loader:1","url":"https://maven.fabricmc.net/"}),
        ]).unwrap();
        assert_eq!(libs.len(), 2);
        assert!(libs[0].classpath && libs[0].native.is_none());
        assert!(libs[0].path.ends_with("lwjgl-3.3.3-natives-windows.jar"));
        assert_eq!(
            libs[1].spec.urls[0],
            "https://maven.fabricmc.net/a/b/loader/1/loader-1.jar"
        );
    }
    #[test]
    fn native_only_archive_creates_missing_binary_but_rejects_changes() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let archive_path = root.join("libraries/native.jar");
        fs::create_dir_all(archive_path.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(File::create(&archive_path).unwrap());
        zip.start_file("test.dll", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"native").unwrap();
        zip.finish().unwrap();
        let natives = json!({"windows":"native","linux":"native","osx":"native"});
        write_manifest(
            root,
            "native",
            json!({"type":"release","mainClass":"Game","arguments":{"game":[]},
            "downloads":{"client":{"size":4,"sha1":digest_hex(&Sha1::digest(b"game"))}},
            "libraries":[{"name":"a.b:native:1","natives":natives,"downloads":{"classifiers":{"native":{
                "path":"native.jar","size":fs::metadata(&archive_path).unwrap().len(),"sha1":digest_hex(&Sha1::digest(fs::read(&archive_path).unwrap()))
            }}}}]}),
        );
        atomic_write(&version_jar_path(root, "native").unwrap(), b"game").unwrap();
        assert!(!is_ready(root, "native", &Progress::default()).unwrap());
        repair_profile(root, "native", &Progress::default()).unwrap();
        assert_eq!(
            fs::read(root.join("versions/native/natives/test.dll")).unwrap(),
            b"native"
        );
        assert!(is_ready(root, "native", &Progress::default()).unwrap());
        let mut scan = ScanCache::default();
        let directory = root.join("versions/native/natives");
        for _ in 0..2 {
            assert!(
                scan.natives_ready(&archive_path, &directory, &[], &Progress::new())
                    .unwrap()
            );
        }
        assert_eq!(scan.natives.len(), 1);
        let native = root.join("versions/native/natives/test.dll");
        atomic_write(&native, b"change").unwrap();
        assert!(!is_ready(root, "native", &Progress::default()).unwrap());
        let error = repair_profile(root, "native", &Progress::default()).unwrap_err();
        assert!(error.to_string().contains("Automatic repair is disabled"));
        assert_eq!(fs::read(&native).unwrap(), b"change");
        let manifest = load_manifest(root, "native").unwrap();
        assert_eq!(classpath(root, "native", &manifest).unwrap().len(), 1);
    }
    #[test]
    fn altered_manifest_refuses_automatic_replacement_before_network() {
        let dir = tempfile::tempdir().unwrap();
        let path = version_manifest_path(dir.path(), "test").unwrap();
        atomic_write(&path, b"altered").unwrap();
        let spec = DownloadSpec {
            urls: vec!["not a url".into()],
            size: Some(7),
            sha1: Some(digest_hex(&Sha1::digest(b"correct"))),
            ..Default::default()
        };
        let error = install_manifest(dir.path(), "test", &spec, &Progress::default()).unwrap_err();
        assert!(error.to_string().contains("Automatic repair is disabled"));
        assert_eq!(fs::read(path).unwrap(), b"altered");
    }

    #[test]
    fn altered_asset_preflight_refuses_missing_batch_writes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let hash = digest_hex(&Sha1::digest(b"correct"));
        let index = json!({"virtual":true,"objects":{"logical/file":{"hash":hash,"size":7}}});
        let plan = asset_plan(root, &index, "test", &Progress::default()).unwrap();
        let virtual_path = &plan.virtual_files[0].1;
        atomic_write(virtual_path, b"altered").unwrap();
        let error = preflight_assets(&plan, &Progress::default()).unwrap_err();
        assert!(error.to_string().contains("Automatic repair is disabled"));
        assert_eq!(fs::read(virtual_path).unwrap(), b"altered");
        assert!(!plan.objects[0].0.exists());
    }

    #[test]
    fn malformed_rules_and_inheritance_rejected() {
        let features = HashMap::new();
        assert!(rules_allow(&json!([{"action":"unexpected"}]), &features).is_err());
        assert!(rules_allow(&json!([{"action":"allow","os":{"version":"["}}]), &features).is_err());
        assert!(
            !rules_allow(
                &json!([{"action":"allow","features":{"is_demo_user":true}}]),
                &features
            )
            .unwrap()
        );
        let dir = tempfile::tempdir().unwrap();
        write_manifest(dir.path(), "loop", json!({"inheritsFrom":"loop"}));
        assert!(load_manifest(dir.path(), "loop").is_err());
    }
}
