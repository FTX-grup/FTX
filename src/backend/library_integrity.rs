use super::transfer::{
    DownloadSpec, atomic_write_missing, checked, digest_hex, ensure_missing_or_valid,
    fetch_catalog_bytes, read_file_limited,
};
use crate::progress::Progress;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::{
    io,
    path::{Path, PathBuf},
};

/// A publisher sidecar served over authenticated HTTPS, or a local SHA-512 of an
/// independent HTTPS copy if no sidecar exists. This is local continuity, not
/// an independent publisher signature or protection against a local owner who
/// can replace both the store and the launcher.
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
struct Record {
    source: String,
    origin: String,
    sha1: Option<String>,
    sha512: Option<String>,
}

pub(super) fn approved_repository(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && matches!(
            url.host_str(),
            Some(
                "libraries.minecraft.net"
                    | "maven.fabricmc.net"
                    | "maven.quiltmc.org"
                    | "maven.minecraftforge.net"
                    | "files.minecraftforge.net"
                    | "maven.neoforged.net"
                    | "repo1.maven.org"
                    | "repo.maven.apache.org"
                    | "piston-data.mojang.com"
            )
        )
}

fn identity(root: &Path, file: &Path) -> Result<String> {
    let rel = file
        .strip_prefix(root)
        .context("File is outside installation")?;
    Ok(rel
        .to_str()
        .context("Invalid file identity")?
        .replace('\\', "/"))
}
fn fingerprint(root: &Path, file: &Path) -> Result<PathBuf> {
    let identity = identity(root, file)?;
    let name = format!("{}.json", digest_hex(&Sha512::digest(identity.as_bytes())));
    checked(
        root,
        &Path::new(".ftx-integrity").join("libraries-v1").join(name),
    )
}

pub(super) fn has_artifact_receipt(root: &Path, file: &Path) -> Result<bool> {
    Ok(fingerprint(root, file)?.try_exists()?)
}

// DPAPI on Windows authenticates the record under the current OS user.
// Bind the exact relative destination as entropy. A receipt cannot be silently
// substituted across libraries or versions. Non-Windows uses local continuity
// only, not a claim of OS authentication.
pub(super) fn read_pin(root: &Path, file: &Path, pin: &Path) -> Result<Vec<u8>> {
    let data = read_file_limited(pin, 16 * 1024)?;
    #[cfg(windows)]
    {
        let purpose = format!("FTX/integrity-receipt/v1/{}", identity(root, file)?);
        return crate::config::dpapi_scoped(&data, purpose.as_bytes(), false)
            .context("Integrity receipt authentication failed");
    }
    #[cfg(not(windows))]
    {
        let _ = (root, file);
        Ok(data)
    }
}

pub(super) fn store_pin(root: &Path, file: &Path, pin: &Path, data: &[u8]) -> Result<()> {
    ensure!(data.len() <= 8192, "Integrity receipt is too large");
    match read_pin(root, file, pin) {
        Ok(current) => {
            ensure!(
                current == data,
                "Existing integrity record differs; not replaced"
            );
            return Ok(());
        }
        Err(e) if not_found(&e) => {}
        Err(e) => return Err(e),
    }
    #[cfg(windows)]
    let encoded = {
        let purpose = format!("FTX/integrity-receipt/v1/{}", identity(root, file)?);
        crate::config::dpapi_scoped(data, purpose.as_bytes(), true)?
    };
    #[cfg(not(windows))]
    let encoded = data.to_vec();
    // DPAPI output is randomized: accept a concurrent winner only after it
    // authenticates and decrypts to the *same* reference.
    match atomic_write_missing(pin, &encoded) {
        Ok(()) => Ok(()),
        Err(_) if read_pin(root, file, pin).is_ok_and(|value| value == data) => Ok(()),
        Err(e) => Err(e),
    }
}
fn not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}
fn hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|c| c.is_ascii_hexdigit())
}

fn apply(spec: &DownloadSpec, r: &Record, source: &str) -> Result<DownloadSpec> {
    ensure!(
        r.source == source
            && matches!(
                r.origin.as_str(),
                "repository-sidecar" | "https-content" | "verified-installer-output"
            )
            && ((r.origin == "verified-installer-output")
                == (source == "verified-installer-output"))
            && (r.sha1.is_some() || r.sha512.is_some())
            && r.sha1.as_deref().is_none_or(|s| hex(s, 40))
            && r.sha512.as_deref().is_none_or(|s| hex(s, 128)),
        "Invalid library integrity record"
    );
    Ok(DownloadSpec {
        sha1: r.sha1.clone(),
        sha512: r.sha512.clone(),
        ..spec.clone()
    })
}

fn source(spec: &DownloadSpec) -> Result<String> {
    match spec.urls.first() {
        None => Ok("verified-installer-output".into()),
        Some(s) => {
            let url = reqwest::Url::parse(s)?;
            ensure!(
                approved_repository(&url),
                "No trusted checksum source for library"
            );
            Ok(url.to_string())
        }
    }
}

fn sidecar_absent(e: &anyhow::Error) -> bool {
    e.downcast_ref::<reqwest::Error>()
        .and_then(|e| e.status())
        .is_some_and(|s| matches!(s.as_u16(), 404 | 410))
}

fn acquire(source: &str, progress: &Progress) -> Result<Record> {
    ensure!(
        source != "verified-installer-output",
        "Verified installer output receipt is missing; prepare the loader"
    );
    for (extension, len) in [("sha512", 128), ("sha1", 40)] {
        progress.check()?;
        let url = format!("{source}.{extension}");
        let data = match fetch_catalog_bytes(&DownloadSpec::url(url), progress, 4096) {
            Ok(data) => data,
            Err(err) if sidecar_absent(&err) => continue,
            Err(err) => {
                return Err(err
                    .context("Cannot fetch repository checksum; existing files were not changed"));
            }
        };
        let text = std::str::from_utf8(&data)?.trim();
        let h = text
            .split_ascii_whitespace()
            .next()
            .context("Empty checksum file")?;
        ensure!(hex(h, len), "Invalid published library checksum");
        return Ok(Record {
            source: source.into(),
            origin: "repository-sidecar".into(),
            sha1: (len == 40).then(|| h.to_ascii_lowercase()),
            sha512: (len == 128).then(|| h.to_ascii_lowercase()),
        });
    }
    // Only after explicit 404/410 for BOTH sidecars. Never enroll existing
    // unverified local bytes. Download a clean reference, streaming to disk.
    let sha512 = super::transfer::reference_digest(source, progress)?;
    Ok(Record {
        source: source.into(),
        origin: "https-content".into(),
        sha512: Some(sha512),
        sha1: None,
    })
}

pub(super) fn secure_spec(
    root: &Path,
    file: &Path,
    spec: &DownloadSpec,
    install: Option<&Progress>,
) -> Result<DownloadSpec> {
    if spec.sha1.is_some() || spec.sha512.is_some() {
        return Ok(spec.clone());
    }
    let origin = source(spec)?;
    let pin = fingerprint(root, file)?;
    match read_pin(root, file, &pin) {
        Ok(bytes) => {
            let record: Record =
                serde_json::from_slice(&bytes).context("Invalid local library checksum record")?;
            // A verified installer output is bound to this destination. Old
            // profiles sometimes also provide a derived official Maven URL for
            // the same artifact. This never relaxes the expected bytes.
            let expected = if record.origin == "verified-installer-output" {
                "verified-installer-output"
            } else {
                &origin
            };
            apply(spec, &record, expected)
        }
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            let progress=install.context("Library checksum not yet recorded; run Install online once to verify the existing files")?;
            let record = acquire(&origin, progress)?;
            let resolved = apply(spec, &record, &origin)?;
            ensure_missing_or_valid(file, &resolved)?;
            store_pin(root, file, &pin, &serde_json::to_vec(&record)?)?;
            Ok(resolved)
        }
        Err(e) => Err(e),
    }
}

/// Called only with independently verified installer/processor/embedded data,
/// never with the digest calculated from a pre-existing directory entry.
pub(super) fn record_generated(root: &Path, file: &Path, verified: &DownloadSpec) -> Result<()> {
    let origin = "verified-installer-output";
    let record = Record {
        source: origin.into(),
        origin: origin.into(),
        sha1: verified.sha1.clone(),
        sha512: verified.sha512.clone(),
    };
    let spec = apply(&DownloadSpec::default(), &record, origin)?;
    ensure!(
        ensure_missing_or_valid(file, &spec)?,
        "Missing verified installer output"
    );
    let pin = fingerprint(root, file)?;
    if pin.try_exists()? {
        let prior: Record = serde_json::from_slice(&read_pin(root, file, &pin)?)?;
        let prior = apply(&DownloadSpec::default(), &prior, &prior.source)?;
        ensure!(
            ensure_missing_or_valid(file, &prior)?,
            "Existing installer receipt mismatch"
        );
        return Ok(());
    }
    store_pin(root, file, &pin, &serde_json::to_vec(&record)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_receipt_is_not_an_offline_trust_decision() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let p = root.join("test.jar");
        std::fs::write(&p, b"local").unwrap();
        let spec = DownloadSpec::url("https://maven.fabricmc.net/x.jar");
        assert!(secure_spec(root, &p, &spec, None).is_err());
        assert!(!fingerprint(root, &p).unwrap().exists());
        let receipt = Record {
            source: spec.urls[0].clone(),
            origin: "repository-sidecar".into(),
            sha512: Some(digest_hex(&Sha512::digest(b"local"))),
            sha1: None,
        };
        store_pin(
            root,
            &p,
            &fingerprint(root, &p).unwrap(),
            &serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        let pinned = secure_spec(root, &p, &spec, None).unwrap();
        assert!(super::super::transfer::matches(&p, &pinned));
        std::fs::write(&p, b"other").unwrap();
        assert!(!super::super::transfer::matches(&p, &pinned));
        assert!(
            secure_spec(
                root,
                &p,
                &DownloadSpec::url("https://maven.quiltmc.org/x.jar"),
                None
            )
            .is_err()
        );
    }
    #[cfg(windows)]
    #[test]
    fn os_receipts_are_bound_to_the_destination_and_reject_manual_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let p = root.join("one.jar");
        let pin = fingerprint(root, &p).unwrap();
        store_pin(root, &p, &pin, b"test reference").unwrap();
        assert_eq!(read_pin(root, &p, &pin).unwrap(), b"test reference");
        assert!(read_pin(root, &root.join("two.jar"), &pin).is_err());
        std::fs::write(&pin, b"manually edited").unwrap();
        assert!(read_pin(root, &p, &pin).is_err());
        assert!(store_pin(root, &p, &pin, b"test reference").is_err());
    }
    #[test]
    fn generated_source_can_satisfy_explicit_legacy_repo_at_exact_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let p = root.join("legacy.jar");
        let archived = b"verified installer content";
        std::fs::write(&p, archived).unwrap();
        let digest = DownloadSpec {
            sha512: Some(digest_hex(&Sha512::digest(archived))),
            ..Default::default()
        };
        record_generated(root, &p, &digest).unwrap();
        let remote = DownloadSpec::url("https://maven.minecraftforge.net/x.jar");
        let spec = secure_spec(root, &p, &remote, None).unwrap();
        assert_eq!(spec.sha512, digest.sha512);
        std::fs::write(&p, b"other").unwrap();
        assert!(!super::super::transfer::matches(&p, &spec));
    }
    #[test]
    fn implicit_repository_trust_is_not_permitted() {
        for u in [
            "https://unrelated.invalid/x.jar",
            "https://maven.fabricmc.net:9000/x.jar",
            "http://maven.fabricmc.net/x.jar",
        ] {
            assert!(!approved_repository(&reqwest::Url::parse(u).unwrap()));
        }
    }
}
