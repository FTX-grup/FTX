//! Fallback for pinned Forge installers that predate the official headless client option.
//! The caller supplies a SHA-1 verified installer JAR and its own embedded manifests.
use super::{
    minecraft::{library_files, maven_path},
    transfer::{
        DownloadSpec, atomic_write_missing, checked, digest_hex, download_files,
        ensure_missing_or_valid, matches, safe_relative, valid_segment,
    },
};
use crate::progress::Progress;
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;
use sha1::{Digest, Sha1};
use sha2::Sha512;
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use zip::{ZipArchive, result::ZipError};

const MAX_EMBEDDED: u64 = 512 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15 * 60);

fn artifact_path(root: &Path, name: &str) -> Result<PathBuf> {
    checked(root, &PathBuf::from("libraries").join(maven_path(name)?))
}

fn allowed_maven(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "maven.minecraftforge.net"
                    | "libraries.minecraft.net"
                    | "maven.neoforged.net"
                    | "repo.maven.apache.org"
                    | "repo1.maven.org"
                    | "maven.fabricmc.net"
                    | "maven.quiltmc.org"
                    | "files.minecraftforge.net"
                    | "piston-data.mojang.com"
                    | "piston-meta.mojang.com"
                    | "launchermeta.mojang.com"
            )
        )
}

fn verify_bytes(bytes: &[u8], spec: &DownloadSpec) -> bool {
    spec.size
        .is_none_or(|expected| expected == bytes.len() as u64)
        && spec
            .sha1
            .as_ref()
            .is_none_or(|expected| expected.eq_ignore_ascii_case(&digest_hex(&Sha1::digest(bytes))))
        && spec.sha512.as_ref().is_none_or(|expected| {
            expected.eq_ignore_ascii_case(&digest_hex(&Sha512::digest(bytes)))
        })
}

fn extract(
    archive: &mut ZipArchive<File>,
    name: &str,
    progress: &Progress,
) -> Result<Option<Vec<u8>>> {
    // Upstream data references may start with /, but ZIP entry names are always relative.
    let name = name.trim_start_matches('/');
    safe_relative(name)?;
    let mut file = match archive.by_name(name) {
        Ok(file) => file,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        file.enclosed_name().is_some()
            && !file.is_dir()
            && file.size() <= MAX_EMBEDDED
            && file
                .unix_mode()
                .is_none_or(|mode| mode & 0o170000 != 0o120000),
        "Unsafe embedded installer file"
    );
    let declared = file.size();
    // Never reserve a large amount solely from an untrusted ZIP header.
    let mut bytes = Vec::with_capacity(declared.min(65536) as usize);
    let mut buffer = [0u8; 65536];
    loop {
        progress.check()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        ensure!(
            bytes.len() as u64 + n as u64 <= declared,
            "Embedded installer file exceeds declared length"
        );
        bytes.extend_from_slice(&buffer[..n]);
    }
    ensure!(
        bytes.len() as u64 == declared,
        "Truncated embedded installer file"
    );
    Ok(Some(bytes))
}

fn library_entry_name(root: &Path, path: &Path, prefix: &str) -> Result<String> {
    let relative = path
        .strip_prefix(root.join("libraries"))?
        .to_str()
        .context("Invalid Maven library path")?
        .replace('\\', "/");
    safe_relative(&relative)?;
    Ok(format!("{prefix}/{relative}"))
}

fn embedded_bytes(
    archive: &mut ZipArchive<File>,
    root: &Path,
    path: &Path,
    spec: &mut DownloadSpec,
    progress: &Progress,
) -> Result<Option<Vec<u8>>> {
    for prefix in ["maven", "cache"] {
        let name = library_entry_name(root, path, prefix)?;
        if let Some(bytes) = extract(archive, &name, progress)? {
            ensure!(
                verify_bytes(&bytes, spec),
                "Embedded loader library failed checksum validation"
            );
            // Bytes with no separate digest remain backed by the verified whole installer JAR.
            if spec.sha1.is_none() {
                spec.sha1 = Some(digest_hex(&Sha1::digest(&bytes)));
            }
            if spec.size.is_none() {
                spec.size = Some(bytes.len() as u64);
            }
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

fn load_embedded(
    archive: &mut ZipArchive<File>,
    root: &Path,
    path: &Path,
    spec: &mut DownloadSpec,
    progress: &Progress,
) -> Result<bool> {
    if let Some(bytes) = embedded_bytes(archive, root, path, spec, progress)? {
        if !ensure_missing_or_valid(path, spec)? {
            progress.check()?;
            atomic_write_missing(path, &bytes)?;
        }
        return Ok(true);
    }
    Ok(false)
}

fn combine_spec(old: &mut DownloadSpec, new: &DownloadSpec) -> Result<()> {
    for (left, right) in [(&old.sha1, &new.sha1), (&old.sha512, &new.sha512)] {
        ensure!(
            left.as_ref()
                .zip(right.as_ref())
                .is_none_or(|(a, b)| a.eq_ignore_ascii_case(b)),
            "Conflicting installer library hashes"
        );
    }
    ensure!(
        old.size.zip(new.size).is_none_or(|(a, b)| a == b),
        "Conflicting installer library sizes"
    );
    if old.sha1.is_none() {
        old.sha1 = new.sha1.clone();
    }
    if old.sha512.is_none() {
        old.sha512 = new.sha512.clone();
    }
    if old.size.is_none() {
        old.size = new.size;
    }
    for url in &new.urls {
        if !old.urls.contains(url) {
            old.urls.push(url.clone());
        }
    }
    Ok(())
}

/// Merge all publisher descriptors before any downloads or embedded writes.
fn library_inventory(
    root: &Path,
    install: &Value,
    version: &Value,
    progress: &Progress,
) -> Result<HashMap<PathBuf, DownloadSpec>> {
    let mut known = HashMap::<PathBuf, DownloadSpec>::new();
    for profile in [install, version] {
        let libs = profile
            .get("libraries")
            .map(|v| v.as_array().context("Malformed installer libraries"))
            .transpose()?;
        let Some(libs) = libs else {
            continue;
        };
        for library in libs {
            progress.check()?;
            for entry in library_files(root, std::slice::from_ref(library))? {
                let mut spec = entry.spec;
                let path = entry.path;
                // Explicitly blank download URLs designate embedded or generated files.
                let generated = entry.classpath
                    && library
                        .get("downloads")
                        .and_then(|v| v.get("artifact"))
                        .is_some_and(|a| a["url"].as_str().is_none_or(str::is_empty));
                if generated {
                    spec.urls.clear();
                }
                if let Some(prior) = known.get_mut(&path) {
                    combine_spec(prior, &spec)?;
                } else {
                    known.insert(path, spec);
                }
            }
        }
    }
    Ok(known)
}

/// Read-only preflight: a publisher installer/processor must never be used to
/// replace a corrupt existing artifact. Embedded bytes can supply an otherwise
/// missing checksum; generated files can use their declared processor hashes.
fn checked_library_inventory(
    archive: &mut ZipArchive<File>,
    root: &Path,
    install: &Value,
    version: &Value,
    existing_outputs: &HashMap<PathBuf, DownloadSpec>,
    progress: &Progress,
) -> Result<HashMap<PathBuf, DownloadSpec>> {
    let mut known = library_inventory(root, install, version, progress)?;
    for (path, spec) in &mut known {
        progress.check()?;
        if !path
            .try_exists()
            .context("Automatic repair is disabled; cannot inspect existing installer artifact")?
        {
            continue;
        }
        if let Some(output) = existing_outputs.get(path) {
            combine_spec(spec, output)?;
        }
        if spec.sha1.is_none() && spec.sha512.is_none() {
            let _ = embedded_bytes(archive, root, path, spec, progress)?;
        }
        ensure!(
            spec.sha1.is_some() || spec.sha512.is_some(),
            "Automatic repair is disabled; cannot verify existing installer artifact without a checksum"
        );
        ensure_missing_or_valid(path, spec)?;
    }
    Ok(known)
}

/// Fetch only missing checksum-pinned artifacts from known publisher/Maven
/// hosts, or extract missing embedded artifacts from the verified installer.
fn prepare_libraries(
    root: &Path,
    archive: &mut ZipArchive<File>,
    mut known: HashMap<PathBuf, DownloadSpec>,
    progress: &Progress,
) -> Result<HashMap<PathBuf, DownloadSpec>> {
    let mut remote = HashMap::new();
    for (path, spec) in &mut known {
        progress.check()?;
        let verified = spec.sha1.is_some() || spec.sha512.is_some();
        if verified && ensure_missing_or_valid(path, spec)? {
            continue;
        }
        if load_embedded(archive, root, path, spec, progress)? {
            continue;
        }
        // An existing unverified artifact may have appeared after preflight.
        ensure!(
            !path.try_exists().context(
                "Automatic repair is disabled; cannot inspect existing installer artifact"
            )?,
            "Automatic repair is disabled; cannot safely prepare existing unverified installer artifact"
        );
        if !spec.urls.is_empty() {
            ensure!(
                spec.sha1.is_some() || spec.sha512.is_some(),
                "Missing checksum for installer library {}",
                path.display()
            );
            ensure!(
                spec.urls.iter().all(|url| allowed_maven(url)),
                "Unapproved installer library repository"
            );
            remote.insert(path.clone(), spec.clone());
        }
    }
    download_files(
        remote.into_iter().collect(),
        "Downloading loader processor libraries",
        progress,
    )?;
    Ok(known)
}

fn token_expand(pattern: &str, tokens: &HashMap<String, String>) -> Result<String> {
    let mut chars = pattern.chars();
    let mut result = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => result.push(
                chars
                    .next()
                    .context("Unfinished installer argument escape")?,
            ),
            '{' | '\'' => {
                let close = if c == '{' { '}' } else { '\'' };
                let mut key = String::new();
                loop {
                    match chars.next().context("Unclosed installer argument token")? {
                        '\\' => key.push(chars.next().context("Unfinished token escape")?),
                        c if c == close => break,
                        c => key.push(c),
                    }
                }
                if c == '\'' {
                    result.push_str(&key);
                } else {
                    result.push_str(
                        tokens
                            .get(&key)
                            .with_context(|| format!("Unknown loader processor token {key}"))?,
                    );
                }
            }
            c => result.push(c),
        }
    }
    ensure!(!result.contains('\0'), "Invalid installer argument");
    Ok(result)
}

fn bracket_artifact(input: &str) -> Option<&str> {
    input.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .context("Invalid installer file name")
}

fn argument(root: &Path, raw: &str, data: &HashMap<String, String>) -> Result<String> {
    let value = if let Some(artifact) = bracket_artifact(raw) {
        path_text(&artifact_path(root, artifact)?)?
    } else {
        token_expand(raw, data)?
    };
    if value.starts_with("https://") || value.starts_with("http://") {
        ensure!(allowed_maven(&value), "Unapproved installer processor URL");
    } else {
        let path = Path::new(&value);
        if path.is_absolute() {
            let relative = path
                .strip_prefix(root)
                .context("Processor argument points outside runtime")?;
            checked(root, relative)?;
        } else {
            ensure!(
                !path.components().any(|p| matches!(
                    p,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )),
                "Unsafe processor argument path"
            );
        }
    }
    Ok(value)
}

fn client_data(
    root: &Path,
    temp: &Path,
    installer: &Path,
    game: &str,
    install: &Value,
    archive: &mut ZipArchive<File>,
    progress: &Progress,
) -> Result<HashMap<String, String>> {
    let mut data = HashMap::new();
    if let Some(raw) = install.get("data") {
        for (key, item) in raw.as_object().context("Invalid installer data map")? {
            progress.check()?;
            let value = item["client"]
                .as_str()
                .context("Missing client installer data")?;
            let value = if let Some(artifact) = bracket_artifact(value) {
                path_text(&artifact_path(root, artifact)?)?
            } else if let Some(literal) =
                value.strip_prefix('\'').and_then(|s| s.strip_suffix('\''))
            {
                literal.to_owned()
            } else {
                let entry = value.trim_start_matches('/');
                let relative = safe_relative(entry)?;
                let bytes =
                    extract(archive, entry, progress)?.context("Installer data file missing")?;
                let path = checked(temp, &relative)?;
                atomic_write_missing(&path, &bytes)?;
                path_text(&path)?
            };
            ensure!(!value.contains('\0'), "Invalid installer data");
            data.insert(key.clone(), value);
        }
    }
    data.insert("SIDE".into(), "client".into());
    data.insert("MINECRAFT_VERSION".into(), game.to_owned());
    data.insert("ROOT".into(), path_text(root)?);
    data.insert(
        "LIBRARY_DIR".into(),
        path_text(&checked(root, Path::new("libraries"))?)?,
    );
    data.insert(
        "MINECRAFT_JAR".into(),
        path_text(&checked(
            root,
            &PathBuf::from("versions")
                .join(game)
                .join(format!("{game}.jar")),
        )?)?,
    );
    data.insert("INSTALLER".into(), path_text(installer)?);
    Ok(data)
}

fn output_path(
    root: &Path,
    source: &str,
    target: &str,
    raw: &str,
    tokens: &HashMap<String, String>,
) -> Result<PathBuf> {
    let resolved = if let Some(name) = bracket_artifact(raw) {
        artifact_path(root, name)?
    } else {
        PathBuf::from(token_expand(raw, tokens)?)
    };
    ensure!(resolved.is_absolute(), "Processor output must be absolute");
    let relative = resolved
        .strip_prefix(root)
        .context("Processor output outside runtime")?;
    ensure!(
        relative.starts_with("libraries")
            || relative.starts_with(PathBuf::from("versions").join(source))
            || relative.starts_with(PathBuf::from("versions").join(target)),
        "Processor output outside loader artifacts"
    );
    ensure!(relative.file_name().is_some(), "Invalid processor output");
    checked(root, relative)
}

fn outputs(
    root: &Path,
    source: &str,
    target: &str,
    proc: &Value,
    tokens: &HashMap<String, String>,
) -> Result<Vec<(PathBuf, DownloadSpec)>> {
    let Some(raw) = proc.get("outputs") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, hash) in raw
        .as_object()
        .context("Invalid installer processor outputs")?
    {
        let path = output_path(root, source, target, name, tokens)?;
        let sha1 = token_expand(
            hash.as_str().context("Invalid processor output hash")?,
            tokens,
        )?
        .to_ascii_lowercase();
        ensure!(
            sha1.len() == 40 && sha1.bytes().all(|c| c.is_ascii_hexdigit()),
            "Invalid processor output SHA-1"
        );
        out.push((
            path,
            DownloadSpec {
                sha1: Some(sha1),
                ..Default::default()
            },
        ));
    }
    Ok(out)
}

fn processor_main_class(path: &Path) -> Result<String> {
    let mut jar = ZipArchive::new(File::open(path)?)?;
    let item = jar.by_name("META-INF/MANIFEST.MF")?;
    let declared = item.size();
    ensure!(declared <= 64 * 1024, "Processor manifest too large");
    let bytes = String::from_utf8(super::transfer::read_limited(item, declared)?)?;
    ensure!(
        bytes.len() as u64 == declared,
        "Processor manifest length mismatch"
    );
    let mut value = None::<String>;
    for line in bytes.lines() {
        if line.is_empty() {
            break;
        }
        if let Some(continuation) = line.strip_prefix(' ') {
            if let Some(prior) = value.as_mut() {
                prior.push_str(continuation);
            }
        } else if value.is_some() {
            break;
        } else if let Some((key, entry)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("Main-Class") {
                value = Some(entry.trim_start().to_owned());
            }
        }
    }
    let class = value.context("Processor main class missing")?;
    ensure!(
        !class.is_empty()
            && !class.starts_with('-')
            && class
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'$')),
        "Invalid processor main class"
    );
    Ok(class)
}

fn verified_dependency(
    root: &Path,
    artifact: &str,
    known: &HashMap<PathBuf, DownloadSpec>,
) -> Result<PathBuf> {
    let path = artifact_path(root, artifact)?;
    let spec = known
        .get(&path)
        .context("Processor dependency missing from verified installer inventory")?;
    ensure!(
        (spec.sha1.is_some() || spec.sha512.is_some()) && matches(&path, spec),
        "Automatic repair is disabled; unverified loader processor dependency"
    );
    Ok(path)
}

fn console_java(java: &Path) -> Result<PathBuf> {
    let java = if java
        .file_name()
        .and_then(|v| v.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("javaw.exe"))
        && java.with_file_name("java.exe").is_file()
    {
        java.with_file_name("java.exe")
    } else {
        java.to_owned()
    };
    ensure!(java.is_file(), "Java executable missing");
    Ok(std::path::absolute(java)?)
}

fn run_processor(
    root: &Path,
    java: &Path,
    classpath: &[PathBuf],
    main: &str,
    args: &[String],
    log: &File,
    deadline: Instant,
    progress: &Progress,
) -> Result<()> {
    progress.check()?;
    ensure!(Instant::now() < deadline, "Loader processors timed out");
    let classpath = std::env::join_paths(classpath).context("Invalid processor classpath")?;
    let mut command = Command::new(java);
    command
        .arg("-Djava.awt.headless=true")
        .arg("-cp")
        .arg(classpath)
        .arg(main)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .context("Could not start verified loader processor")?;
    let result = loop {
        if let Err(error) = progress.check() {
            break Err(error);
        }
        if Instant::now() >= deadline {
            break Err(anyhow!("Loader processors timed out"));
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(status)) => break Err(anyhow!("Loader processor exited with {status}")),
            Ok(None) => thread::sleep(Duration::from_millis(200)),
            Err(error) => break Err(error.into()),
        }
    };
    if result.is_err() && child.try_wait().ok().flatten().is_none() {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            if let Some(system) = std::env::var_os("SYSTEMROOT") {
                let mut stop = Command::new(PathBuf::from(system).join("System32/taskkill.exe"));
                let _ = stop
                    .args(["/PID", &child.id().to_string(), "/T", "/F"])
                    .creation_flags(0x08000000)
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

fn for_client(proc: &Value) -> Result<bool> {
    ensure!(proc.is_object(), "Invalid installer processor");
    let Some(sides) = proc.get("sides") else {
        return Ok(true);
    };
    let sides = sides.as_array().context("Invalid processor sides")?;
    ensure!(sides.iter().all(Value::is_string), "Invalid processor side");
    Ok(sides.iter().any(|v| v.as_str() == Some("client")))
}

fn client_processors(install: &Value) -> Result<Vec<&Value>> {
    let Some(processors) = install.get("processors") else {
        return Ok(Vec::new());
    };
    let processors = processors
        .as_array()
        .context("Invalid installer processor list")?;
    ensure!(processors.len() <= 1000, "Too many installer processors");
    let mut clients = Vec::new();
    for proc in processors {
        if for_client(proc)? {
            clients.push(proc);
        }
    }
    Ok(clients)
}

/// Check every declared output before any library/processor work. The returned
/// inventory carries publisher hashes for already-present generated libraries.
fn preflight_existing_outputs(
    root: &Path,
    source: &str,
    target: &str,
    clients: &[&Value],
    tokens: &HashMap<String, String>,
    progress: &Progress,
) -> Result<HashMap<PathBuf, DownloadSpec>> {
    let mut existing = HashMap::<PathBuf, DownloadSpec>::new();
    for proc in clients {
        progress.check()?;
        for (path, spec) in outputs(root, source, target, proc, tokens)? {
            if ensure_missing_or_valid(&path, &spec)? {
                if let Some(prior) = existing.get_mut(&path) {
                    combine_spec(prior, &spec)?;
                } else {
                    existing.insert(path, spec);
                }
            }
        }
    }
    Ok(existing)
}

fn existing_output_count(expected: &[(PathBuf, DownloadSpec)]) -> Result<usize> {
    let mut present = 0;
    for (path, spec) in expected {
        if ensure_missing_or_valid(path, spec)? {
            present += 1;
        }
    }
    Ok(present)
}

// Store no digest obtained from an unverified existing file. Every digest in
// known came from the verified installer, an embedded entry, or a declared
// processor output; pin only runtime inputs that lack a publisher descriptor.
fn attest_runtime(
    root: &Path,
    version: &Value,
    known: &HashMap<PathBuf, DownloadSpec>,
    progress: &Progress,
) -> Result<()> {
    for entry in library_files(
        root,
        version["libraries"]
            .as_array()
            .context("Missing loader version libraries")?,
    )? {
        progress.check()?;
        if entry.spec.sha1.is_none() && entry.spec.sha512.is_none() {
            let spec = known
                .get(&entry.path)
                .context("No checksum provenance for runtime library")?;
            ensure!(
                spec.sha1.is_some() || spec.sha512.is_some(),
                "Cannot attest runtime library without a publisher checksum"
            );
            super::library_integrity::record_generated(root, &entry.path, spec)?;
        }
    }
    for (path, spec) in known {
        if path.starts_with(root.join("versions")) && path.extension().is_some_and(|e| e == "jar") {
            progress.check()?;
            super::library_integrity::record_generated(root, path, spec)?;
        }
    }
    Ok(())
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub(super) enum Inspection {
    Preflight,
    AttestAfterInstall,
}

/// Inspect official installer libraries and processor hashes before allowing
/// its broad CLI workflow. Preflight is read-only except private temporary
/// token data; post-install mode publishes only attested checksum receipts.
/// A nonempty result means at least one
/// declared generated output already exists, so prefer strict continuation.
pub(super) fn preflight_install(
    inspection: Inspection,
    root: &Path,
    game: &str,
    source: &str,
    target: &str,
    installer: &Path,
    verified_installer: &DownloadSpec,
    install: &Value,
    version: &Value,
    progress: &Progress,
) -> Result<bool> {
    ensure!(
        valid_segment(game)
            && valid_segment(source)
            && valid_segment(target)
            && source != game
            && target != game,
        "Invalid loader profile IDs"
    );
    ensure!(
        verified_installer.sha1.is_some() && matches(installer, verified_installer),
        "Automatic repair is disabled; loader installer signature mismatch"
    );
    progress.check()?;
    ensure!(
        install["minecraft"].as_str().unwrap_or(game) == game,
        "Wrong installer Minecraft base"
    );
    let root = std::path::absolute(root)?;
    let installer = std::path::absolute(installer)?;
    ensure!(
        installer.starts_with(&root),
        "Unexpected loader installer location"
    );
    let mut archive = ZipArchive::new(File::open(&installer)?)?;
    let folder = checked(&root, Path::new("installers"))?;
    fs::create_dir_all(&folder)?;
    let temp = tempfile::Builder::new()
        .prefix(".processor-preflight-")
        .tempdir_in(&folder)?;
    let tokens = client_data(
        &root,
        temp.path(),
        &installer,
        game,
        install,
        &mut archive,
        progress,
    )?;
    let clients = client_processors(install)?;
    let existing = preflight_existing_outputs(&root, source, target, &clients, &tokens, progress)?;
    let mut known =
        checked_library_inventory(&mut archive, &root, install, version, &existing, progress)?;
    let partial = !existing.is_empty();
    if inspection == Inspection::AttestAfterInstall {
        for (path, spec) in existing {
            if let Some(old) = known.get_mut(&path) {
                combine_spec(old, &spec)?;
            } else {
                known.insert(path, spec);
            }
        }
        attest_runtime(&root, version, &known, progress)?;
    }
    Ok(partial)
}

pub(super) fn install_processors(
    root: &Path,
    game: &str,
    source: &str,
    target: &str,
    installer: &Path,
    verified_installer: &DownloadSpec,
    install: &Value,
    version: &Value,
    java: &Path,
    allow_unchecked_processors: bool,
    progress: &Progress,
) -> Result<()> {
    ensure!(
        valid_segment(game)
            && valid_segment(source)
            && valid_segment(target)
            && source != game
            && target != game,
        "Invalid loader profile IDs"
    );
    progress.check()?;
    ensure!(
        verified_installer.sha1.is_some() && matches(installer, verified_installer),
        "Automatic repair is disabled; loader installer signature mismatch"
    );
    ensure!(
        install["minecraft"].as_str().unwrap_or(game) == game,
        "Wrong installer Minecraft base"
    );
    let root = std::path::absolute(root)?;
    let installer = std::path::absolute(installer)?;
    ensure!(
        installer.starts_with(&root),
        "Unexpected loader installer location"
    );
    let java = console_java(java)?;
    let mut archive = ZipArchive::new(File::open(&installer)?)?;
    let folder = checked(&root, Path::new("installers"))?;
    fs::create_dir_all(&folder)?;
    let temp = tempfile::Builder::new()
        .prefix(".processor-data-")
        .tempdir_in(&folder)?;
    let tokens = client_data(
        &root,
        temp.path(),
        &installer,
        game,
        install,
        &mut archive,
        progress,
    )?;
    ensure!(
        install["processors"].is_array(),
        "Missing installer processor list"
    );
    let clients = client_processors(install)?;
    let existing = preflight_existing_outputs(&root, source, target, &clients, &tokens, progress)?;
    let inventory =
        checked_library_inventory(&mut archive, &root, install, version, &existing, progress)?;
    let mut known = prepare_libraries(&root, &mut archive, inventory, progress)?;
    let deadline = Instant::now() + TIMEOUT;
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(checked(&root, Path::new("loader-processors.log"))?)?;
    progress.stage("Preparing loader processors", clients.len() as u64);
    for (index, proc) in clients.into_iter().enumerate() {
        progress.check()?;
        let expected = outputs(&root, source, target, proc, &tokens)?;
        for (path, spec) in &expected {
            if !ensure_missing_or_valid(path, spec)? && path.starts_with(root.join("libraries")) {
                let mut spec = spec.clone();
                load_embedded(&mut archive, &root, path, &mut spec, progress)?;
            }
        }
        let existing_count = existing_output_count(&expected)?;
        // Checksum-confirmed declared outputs may skip a processor run.
        if !expected.is_empty() && existing_count == expected.len() {
            for (path, spec) in expected {
                if let Some(prior) = known.get_mut(&path) {
                    combine_spec(prior, &spec)?;
                } else {
                    known.insert(path, spec);
                }
            }
            progress.progress((index + 1) as u64);
            continue;
        }
        ensure!(
            existing_count == 0,
            "Automatic repair is disabled; a processor would replace existing output files"
        );
        ensure!(
            !expected.is_empty() || allow_unchecked_processors,
            "Automatic repair is disabled; cannot safely resume a processor without declared output checksums"
        );
        let processor = verified_dependency(
            &root,
            proc["jar"].as_str().context("Missing processor JAR")?,
            &known,
        )?;
        let main = processor_main_class(&processor)?;
        let mut cp = vec![processor];
        if let Some(classpath) = proc.get("classpath") {
            for dep in classpath
                .as_array()
                .context("Invalid processor classpath")?
            {
                cp.push(verified_dependency(
                    &root,
                    dep.as_str().context("Invalid processor dependency")?,
                    &known,
                )?);
            }
        }
        let args = proc
            .get("args")
            .map(|args| args.as_array().context("Invalid processor args"))
            .transpose()?
            .map(|args| {
                args.iter()
                    .map(|arg| {
                        argument(
                            &root,
                            arg.as_str().context("Invalid processor argument")?,
                            &tokens,
                        )
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default();
        // Recheck immediately before invoking the processor: even a late
        // existing output must not be deleted or regenerated automatically.
        ensure!(
            existing_output_count(&expected)? == 0,
            "Automatic repair is disabled; a processor output appeared during preparation"
        );
        for (path, _) in &expected {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
        }
        writeln!(log, "Processor {}: {}", index + 1, main)?;
        log.flush()?;
        run_processor(&root, &java, &cp, &main, &args, &log, deadline, progress).with_context(
            || format!("Processor {} failed; see loader-processors.log", index + 1),
        )?;
        for (path, spec) in expected {
            ensure!(
                matches(&path, &spec),
                "Automatic repair is disabled; processor output failed its publisher checksum"
            );
            if let Some(prior) = known.get_mut(&path) {
                combine_spec(prior, &spec)?;
            } else {
                known.insert(path, spec);
            }
        }
        progress.progress((index + 1) as u64);
    }
    // All loader version libraries must exist before the fallback exposes a runnable profile;
    // this prevents the normal game installer from fetching absent unverified processor output.
    for entry in library_files(
        &root,
        version["libraries"]
            .as_array()
            .context("Missing loader version libraries")?,
    )? {
        progress.check()?;
        let spec = known.get(&entry.path).unwrap_or(&entry.spec);
        ensure!(
            ensure_missing_or_valid(&entry.path, spec)?,
            "Loader processor artifact incomplete: {}",
            entry.path.display()
        );
    }
    attest_runtime(&root, version, &known, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assert_integrity_block(error: anyhow::Error) {
        assert!(error.chain().any(|cause| {
            cause
                .to_string()
                .starts_with("Automatic repair is disabled;")
        }));
    }

    #[test]
    fn corrupt_existing_processor_output_is_not_removed_or_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::path::absolute(dir.path()).unwrap();
        let artifact = "a.b:x:1:output";
        let path = artifact_path(&root, artifact).unwrap();
        let expected_hash = digest_hex(&Sha1::digest(b"verified output"));
        let proc = json!({"outputs":{"[a.b:x:1:output]":expected_hash}});
        let clients = [&proc];
        let tokens = HashMap::new();
        let progress = Progress::new();
        assert!(
            preflight_existing_outputs(&root, "source", "target", &clients, &tokens, &progress)
                .unwrap()
                .is_empty()
        );
        atomic_write_missing(&path, b"modified output").unwrap();
        assert_integrity_block(
            preflight_existing_outputs(&root, "source", "target", &clients, &tokens, &progress)
                .unwrap_err(),
        );
        let expected = outputs(&root, "source", "target", &proc, &tokens).unwrap();
        assert_integrity_block(existing_output_count(&expected).unwrap_err());
        assert_eq!(fs::read(&path).unwrap(), b"modified output");
    }

    #[test]
    fn standalone_hashless_runtime_requires_and_keeps_attested_publisher_digest() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let version = json!({"libraries":[{"name":"example:runtime:1","downloads":{"artifact":{"path":"example/runtime/1/runtime-1.jar","url":""}}}]});
        let files = library_files(root, version["libraries"].as_array().unwrap()).unwrap();
        let path = &files[0].path;
        atomic_write_missing(path, b"official bytes").unwrap();
        assert!(attest_runtime(root, &version, &HashMap::new(), &Progress::new()).is_err());
        let spec = DownloadSpec {
            sha1: Some(digest_hex(&Sha1::digest(b"official bytes"))),
            ..Default::default()
        };
        let known = HashMap::from([(path.clone(), spec)]);
        attest_runtime(root, &version, &known, &Progress::new()).unwrap();
        let pin =
            super::super::library_integrity::secure_spec(root, path, &files[0].spec, None).unwrap();
        assert!(matches(path, &pin));
        fs::write(path, b"changed mirror").unwrap();
        assert!(!matches(path, &pin));
        assert!(attest_runtime(root, &version, &known, &Progress::new()).is_err());
    }

    #[test]
    fn embedded_library_does_not_replace_existing_changed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = artifact_path(root, "a.b:x:1").unwrap();
        atomic_write_missing(&path, b"modified library").unwrap();
        let bundle = root.join("installer.jar");
        let mut zip = zip::ZipWriter::new(File::create(&bundle).unwrap());
        zip.start_file(
            "maven/a/b/x/1/x-1.jar",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"verified embedded library").unwrap();
        zip.finish().unwrap();
        let mut archive = ZipArchive::new(File::open(bundle).unwrap()).unwrap();
        let mut spec = DownloadSpec::default();
        assert_integrity_block(
            load_embedded(&mut archive, root, &path, &mut spec, &Progress::new()).unwrap_err(),
        );
        assert_eq!(fs::read(&path).unwrap(), b"modified library");
    }

    #[test]
    fn token_arguments_and_checksum_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::path::absolute(dir.path()).unwrap();
        let tokens = HashMap::from([
            ("ROOT".into(), path_text(&root).unwrap()),
            ("SIDE".into(), "client".into()),
            ("HASH".into(), "0".repeat(40)),
        ]);
        assert_eq!(
            token_expand("{SIDE}:'literal'", &tokens).unwrap(),
            "client:literal"
        );
        assert!(token_expand("{UNKNOWN}", &tokens).is_err());
        assert_eq!(
            PathBuf::from(argument(&root, "[a.b:x:1:client@jar]", &tokens).unwrap()),
            root.join("libraries/a/b/x/1/x-1-client.jar")
        );
        let proc = json!({"outputs":{"[a.b:x:1:output]":"{HASH}"}});
        assert_eq!(
            outputs(&root, "forge", "target", &proc, &tokens)
                .unwrap()
                .len(),
            1
        );
        assert!(output_path(&root, "forge", "target", "{ROOT}/saves/world", &tokens).is_err());
        assert!(
            output_path(
                &root,
                "forge",
                "target",
                "{ROOT}/libraries/../outside",
                &tokens
            )
            .is_err()
        );
        assert!(argument(&root, "../outside", &tokens).is_err());
    }
    #[test]
    fn only_publisher_hosts_and_verified_deps() {
        assert!(allowed_maven("https://maven.minecraftforge.net/path.jar"));
        assert!(!allowed_maven(
            "https://maven.minecraftforge.net.evil.invalid/path.jar"
        ));
        assert!(!allowed_maven("http://maven.minecraftforge.net/path.jar"));
        let dir = tempfile::tempdir().unwrap();
        let path = artifact_path(dir.path(), "a.b:x:1").unwrap();
        atomic_write_missing(&path, b"artifact").unwrap();
        let mut known = HashMap::new();
        known.insert(path.clone(), DownloadSpec::default());
        assert!(verified_dependency(dir.path(), "a.b:x:1", &known).is_err());
        known.insert(
            path,
            DownloadSpec {
                sha1: Some(digest_hex(&Sha1::digest(b"artifact"))),
                ..Default::default()
            },
        );
        assert!(verified_dependency(dir.path(), "a.b:x:1", &known).is_ok());
    }
    #[test]
    fn manifest_main_class_and_client_sides() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("processor.jar");
        let mut jar = zip::ZipWriter::new(File::create(&path).unwrap());
        jar.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        jar.write_all(b"Manifest-Version: 1.0\r\nMain-Class: tool.Loader\r\n Main\r\n\r\n")
            .unwrap();
        jar.finish().unwrap();
        assert_eq!(processor_main_class(&path).unwrap(), "tool.LoaderMain");
        assert!(for_client(&json!({})).unwrap());
        assert!(!for_client(&json!({"sides":["server"]})).unwrap());
    }
}
