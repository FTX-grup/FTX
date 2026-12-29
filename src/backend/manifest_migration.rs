//! Narrow recovery for the first publisher enrollment of a transferred library.
//! Never called by Play or normal repair of previously verified installations.
//! Neither executable bytes nor expected URLs/hashes come from unchecked JSON.
use super::{library_integrity, minecraft, transfer};
use crate::progress::Progress;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha512};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAX_ORIGINAL: u64 = 512 * 1024 * 1024;

// tempfile publishes through Win32, where ordinary path strings can hit
// MAX_PATH. Keep the native extended-length root after rejecting all links;
// canonicalizing before the link check would defeat that check.
pub(super) fn checked_root(root: &Path) -> Result<PathBuf> {
    transfer::safe_destination(root)?;
    #[cfg(windows)]
    {
        Ok(fs::canonicalize(root)?)
    }
    #[cfg(not(windows))]
    {
        Ok(root.to_owned())
    }
}

fn key(path: &Path) -> String {
    let result = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        result.to_lowercase()
    } else {
        result
    }
}

// A transferred version must not replace an artifact owned by a version
// that was already authenticated (or by a separately attested installer).
fn protected_paths(root: &Path, progress: &Progress) -> Result<HashSet<String>> {
    let dir = transfer::checked(root, Path::new(".ftx-integrity/manifests-v1"))?;
    let mut paths = HashSet::new();
    if !dir.try_exists()? {
        return Ok(paths);
    }
    for (n, entry) in fs::read_dir(dir)?.enumerate() {
        progress.check()?;
        ensure!(
            n < 16384,
            "Too many receipts to establish exclusive ownership"
        );
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|v| v.strip_suffix(".dat")) else {
            continue;
        };
        let m = minecraft::verified_manifest(root, id)
            .context("Cannot establish exclusive ownership of a transferred artifact")?;
        for version in [Some(id), m["inheritsFrom"].as_str(), m["jar"].as_str()]
            .into_iter()
            .flatten()
        {
            paths.insert(key(&minecraft::version_jar_path(root, version)?));
        }
        if let Some(libs) = m["libraries"].as_array() {
            for f in minecraft::library_files(root, libs)? {
                paths.insert(key(&f.path));
            }
        }
    }
    Ok(paths)
}

pub(super) fn repair(root: &Path, id: &str, publisher: &Value, progress: &Progress) -> Result<()> {
    repair_with(root, id, publisher, progress, |p, s, t| {
        transfer::download_file(p, s, t)
    })
}

fn repair_with(
    root: &Path,
    id: &str,
    publisher: &Value,
    progress: &Progress,
    mut obtain: impl FnMut(&Path, &transfer::DownloadSpec, &Progress) -> Result<()>,
) -> Result<()> {
    let root_buf = checked_root(root)?;
    let root = root_buf.as_path();
    let mut targets = Vec::new();
    if let Some(libs) = publisher["libraries"].as_array() {
        targets.extend(
            minecraft::library_files(root, libs)?
                .into_iter()
                .map(|f| (f.path, f.spec)),
        );
    }
    // An inherited loader borrows the base client unless an actual official
    // own-client descriptor explicitly exists. Never repair a generated JAR.
    if let Some(client) = publisher.pointer("/downloads/client") {
        targets.push((
            minecraft::version_jar_path(root, id)?,
            transfer::DownloadSpec::from_value(client)?,
        ));
    }
    let mut owners = None;
    for (path, spec) in targets {
        progress.check()?;
        if !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("jar"))
            || (spec.sha1.is_none() && spec.sha512.is_none())
            || spec.urls.is_empty()
            || !spec.urls.iter().all(|url| {
                reqwest::Url::parse(url).is_ok_and(|u| library_integrity::approved_repository(&u))
            })
            || !path.try_exists()?
            || transfer::matches(&path, &spec)
        {
            continue;
        }
        if owners.is_none() {
            owners = Some(protected_paths(root, progress)?);
        }
        ensure!(
            !owners.as_ref().is_some_and(|set| set.contains(&key(&path)))
                && !library_integrity::has_artifact_receipt(root, &path)?,
            "Automatic repair is disabled; a modified artifact is shared with a previously verified installation"
        );
        let parent = path.parent().context("Missing artifact directory")?;
        transfer::safe_destination(&path)?;
        let staging = tempfile::Builder::new()
            .prefix(".ftx-migrate-")
            .tempdir_in(parent)?;
        let replacement = staging.path().join("verified.new");
        obtain(&replacement, &spec, progress)?;
        ensure!(
            transfer::matches(&replacement, &spec),
            "Invalid replacement download"
        );
        let mut src = File::open(&path)?;
        let meta = src.metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_ORIGINAL,
            "Original is not a bounded regular JAR"
        );
        let rel = path.strip_prefix(root)?;
        let backup_dir = transfer::checked(
            root,
            &PathBuf::from(".ftx-integrity/artifact-backups-v1").join(rel),
        )?;
        let mut backup = transfer::temp_for(&backup_dir.join("backup"))?;
        let mut hash = Sha512::new();
        let mut size = 0u64;
        let mut block = [0u8; 65536];
        loop {
            progress.check()?;
            let n = src.read(&mut block)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            ensure!(size <= MAX_ORIGINAL, "Original exceeded backup limit");
            hash.update(&block[..n]);
            backup.write_all(&block[..n])?;
        }
        drop(src);
        let digest = transfer::digest_hex(&hash.finalize());
        let backup_spec = transfer::DownloadSpec {
            size: Some(size),
            sha512: Some(digest.clone()),
            ..Default::default()
        };
        let backup_path = transfer::checked(&backup_dir, Path::new(&format!("{digest}.bak")))?;
        transfer::commit_missing(&backup_path, backup, &backup_spec)?;
        progress.check()?;
        transfer::safe_destination(&path)?;
        ensure!(
            transfer::matches(&path, &backup_spec),
            "Transferred artifact changed during validation"
        );
        fs::rename(&replacement, &path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sha1::Sha1;
    fn spec(bytes: &[u8], url: &str) -> Value {
        json!({"sha1":transfer::digest_hex(&Sha1::digest(bytes)),"size":bytes.len(),"url":url})
    }
    #[test]
    fn first_transfer_repairs_only_official_unshared_jars_and_preserves_originals() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let id = "1.20.4";
        let good = b"official fixture";
        let old = b"old bytes";
        let client = minecraft::version_jar_path(root, id).unwrap();
        let lib = root.join("libraries/org/test/lib/1/lib-1.jar");
        let okay = root.join("libraries/org/test/ok/1/ok-1.jar");
        let user = root.join("mods/untouched.jar");
        for p in [&client, &lib, &user] {
            transfer::atomic_write_missing(p, old).unwrap();
        }
        transfer::atomic_write_missing(&okay, good).unwrap();
        let manifest = json!({"id":id,"downloads":{"client":spec(good,"https://piston-data.mojang.com/fake.jar")},
             "libraries":[{"name":"org.test:lib:1","downloads":{"artifact":spec(good,"https://libraries.minecraft.net/fake.jar")}},
                          {"name":"org.test:ok:1","downloads":{"artifact":spec(good,"https://libraries.minecraft.net/ok.jar")}}]});
        let mut count = 0;
        repair_with(root, id, &manifest, &Progress::new(), |p, _, _| {
            count += 1;
            transfer::atomic_write_missing(p, good)
        })
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(fs::read(&client).unwrap(), good);
        assert_eq!(fs::read(&lib).unwrap(), good);
        assert_eq!(fs::read(user).unwrap(), old);
        let suffix = format!("{}.bak", transfer::digest_hex(&Sha512::digest(old)));
        for p in [&client, &lib] {
            assert_eq!(
                fs::read(
                    root.join(".ftx-integrity/artifact-backups-v1")
                        .join(p.strip_prefix(root).unwrap())
                        .join(&suffix)
                )
                .unwrap(),
                old
            );
        }
        repair_with(root, id, &manifest, &Progress::new(), |_, _, _| {
            panic!("healthy JAR fetched again")
        })
        .unwrap();
    }
    #[cfg(windows)]
    #[test]
    fn ordinary_windows_paths_keep_deep_maven_backup_writable() {
        let temp = tempfile::tempdir().unwrap();
        let plain = temp.path().to_string_lossy();
        let root = PathBuf::from(plain.strip_prefix(r"\\?\").unwrap_or(&plain))
            .join("test-isolated-unprefixed-windows-installation-root");
        let id = "1.20.4";
        let artifact = "publisher-official-client-codec-library";
        let rel = format!(
            "libraries/com/publisher/launcher/components/{artifact}/1.2.12/{artifact}-1.2.12.jar"
        );
        let path = root.join(&rel);
        let old = b"original transfer";
        let good = b"official verified";
        transfer::atomic_write_missing(&path, old).unwrap();
        let manifest = json!({"id":id,"libraries":[{"name":format!("com.publisher.launcher.components:{artifact}:1.2.12"),"downloads":{"artifact":spec(good,"https://libraries.minecraft.net/codec.jar")}}]});
        let backup = root
            .join(".ftx-integrity/artifact-backups-v1")
            .join(&rel)
            .join(format!(
                "{}.bak",
                transfer::digest_hex(&Sha512::digest(old))
            ));
        assert!(backup.as_os_str().len() > 260);
        repair_with(&root, id, &manifest, &Progress::new(), |p, _, _| {
            transfer::atomic_write_missing(p, good)
        })
        .unwrap();
        assert_eq!(fs::read(backup).unwrap(), old);
        assert_eq!(fs::read(path).unwrap(), good);
    }
    #[test]
    fn transfer_without_verified_download_or_exclusive_ownership_never_replaces_an_artifact() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let lib = root.join("libraries/org/test/lib/1/lib-1.jar");
        let old = b"unchanged";
        transfer::atomic_write_missing(&lib, old).unwrap();
        let artifact = json!({"name":"org.test:lib:1","downloads":{"artifact":spec(b"published","https://libraries.minecraft.net/x.jar")}});
        let incoming = json!({"id":"incoming","libraries":[artifact.clone()]});
        assert!(
            repair_with(
                root,
                "incoming",
                &incoming,
                &Progress::new(),
                |_, _, _| anyhow::bail!("offline")
            )
            .is_err()
        );
        assert!(
            repair_with(root, "incoming", &incoming, &Progress::new(), |p, _, _| {
                transfer::atomic_write_missing(p, b"invalid")
            })
            .is_err()
        );
        assert_eq!(fs::read(&lib).unwrap(), old);
        let owner = json!({"id":"confirmed","libraries":[artifact]});
        let owner_path = minecraft::version_manifest_path(root, "confirmed").unwrap();
        transfer::atomic_write_missing(&owner_path, &serde_json::to_vec(&owner).unwrap()).unwrap();
        minecraft::pin_loader_profile(root, "confirmed", &owner).unwrap();
        assert!(
            repair_with(
                root,
                "incoming",
                &incoming,
                &Progress::new(),
                |_, _, _| panic!("shared artifact fetch")
            )
            .is_err()
        );
        assert_eq!(fs::read(lib).unwrap(), old);
    }
}
