//! Optional cover discovery for official Modrinth modpacks. No account, local path,
//! name, contents, or mod list leaves this process; only the exact archive hash.
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageReader, imageops::FilterType};
use reqwest::{blocking::Client, redirect::Policy};
use serde::Deserialize;
use std::{
    io::{Cursor, Read},
    time::{Duration, Instant},
};
use url::Url;

const API: &str = "https://api.modrinth.com/v2";
const JSON_LIMIT: u64 = 512 * 1024;
pub(crate) const ICON_LIMIT: u64 = 8 * 1024 * 1024;
pub(crate) const LOOKUP_BUDGET: Duration = Duration::from_secs(4);

#[derive(Deserialize)]
struct Version {
    project_id: String,
    files: Vec<VersionFile>,
}
#[derive(Deserialize)]
struct VersionFile {
    hashes: FileHashes,
}
#[derive(Deserialize)]
struct FileHashes {
    sha512: Option<String>,
}
#[derive(Deserialize)]
struct Project {
    id: String,
    project_type: String,
    icon_url: Option<String>,
}

fn bounded(mut reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "Cover data is too large");
    Ok(bytes)
}

fn get(client: &Client, url: Url, limit: u64, deadline: Instant) -> Result<Vec<u8>> {
    let left = deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .context("Cover lookup expired")?;
    let response = client.get(url).timeout(left).send()?;
    ensure!(response.status().is_success(), "Cover unavailable");
    ensure!(
        response.content_length().is_none_or(|size| size <= limit),
        "Cover data is too large"
    );
    bounded(response, limit)
}

// Use one immutable, bounded byte snapshot for header checks and decoding.
pub(crate) fn decode_icon(bytes: &[u8], pixels: u64) -> Result<DynamicImage> {
    ensure!(
        bytes.len() as u64 <= ICON_LIMIT,
        "Modpack icon is too large"
    );
    let reader = || ImageReader::new(Cursor::new(bytes)).with_guessed_format();
    let (w, h) = reader()?.into_dimensions()?;
    ensure!(
        w > 0 && h > 0 && u64::from(w) * u64::from(h) <= pixels,
        "Modpack icon is too large"
    );
    let mut src = reader()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    limits.max_alloc = Some(128 * 1024 * 1024);
    src.limits(limits);
    // Crop before resizing. The temporary image must not grow with the aspect
    // ratio of a narrow landscape/portrait source.
    let image = src.decode()?;
    let side = w.min(h);
    Ok(image
        .crop_imm((w - side) / 2, (h - side) / 2, side, side)
        .resize_exact(256, 256, FilterType::Lanczos3))
}

pub(crate) fn local_icon(path: &std::path::Path) -> Result<DynamicImage> {
    let source = std::fs::File::open(path)?;
    let info = source.metadata()?;
    ensure!(
        info.is_file() && info.len() <= ICON_LIMIT,
        "Modpack icon is too large"
    );
    decode_icon(&bounded(source, ICON_LIMIT)?, 24_000_000)
}

fn exact_project(version: Version, digest: &str) -> Result<String> {
    ensure!(
        version.files.iter().any(|file| file
            .hashes
            .sha512
            .as_deref()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(digest))),
        "No matching Modrinth archive"
    );
    ensure!(
        !version.project_id.is_empty()
            && version.project_id.len() <= 32
            && version
                .project_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric()),
        "Invalid Modrinth project ID"
    );
    Ok(version.project_id)
}

fn official_icon(project: Project, id: &str) -> Result<Url> {
    ensure!(
        project.id == id && project.project_type == "modpack",
        "Unexpected Modrinth project"
    );
    let url: Url = project.icon_url.context("No Modrinth cover")?.parse()?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.host_str() == Some("cdn.modrinth.com")
            && url.path().starts_with(&format!("/data/{id}/")),
        "Untrusted cover location"
    );
    Ok(url)
}

pub(crate) fn lookup(digest: &str) -> Result<DynamicImage> {
    ensure!(
        digest.len() == 128 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid archive digest"
    );
    let deadline = Instant::now() + LOOKUP_BUDGET;
    let client = Client::builder()
        .user_agent(crate::USER_AGENT)
        .https_only(true)
        .connect_timeout(Duration::from_secs(2))
        .redirect(Policy::none())
        .build()?;
    let version: Version = serde_json::from_slice(&get(
        &client,
        format!("{API}/version_file/{digest}?algorithm=sha512").parse()?,
        JSON_LIMIT,
        deadline,
    )?)?;
    let id = exact_project(version, digest)?;
    let project: Project = serde_json::from_slice(&get(
        &client,
        format!("{API}/project/{id}").parse()?,
        JSON_LIMIT,
        deadline,
    )?)?;
    let bytes = get(&client, official_icon(project, &id)?, ICON_LIMIT, deadline)?;
    decode_icon(&bytes, 4_194_304)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_exact_project_and_its_official_cover() {
        let digest = "a".repeat(128);
        let v = |hash: &str| Version {
            project_id: "PackId".into(),
            files: vec![VersionFile {
                hashes: FileHashes {
                    sha512: Some(hash.into()),
                },
            }],
        };
        assert_eq!(exact_project(v(&digest), &digest).unwrap(), "PackId");
        assert!(exact_project(v(&"0".repeat(128)), &digest).is_err());
        let icon = |url: &str| Project {
            id: "PackId".into(),
            project_type: "modpack".into(),
            icon_url: Some(url.into()),
        };
        let correct = "https://cdn.modrinth.com/data/PackId/icon.webp";
        assert!(official_icon(icon(correct), "PackId").is_ok());
        assert!(official_icon(icon(correct), "Different").is_err());
        for other in [
            "http://cdn.modrinth.com/data/PackId/icon.webp",
            "https://example.com/data/PackId/img",
            "https://cdn.modrinth.com/data/Other/img",
            "https://user@cdn.modrinth.com/data/PackId/icon",
        ] {
            assert!(official_icon(icon(other), "PackId").is_err());
        }
        assert!(bounded(Cursor::new(b"12345"), 4).is_err());
        assert!(decode_icon(b"not an image", 100).is_err());
    }

    #[test]
    #[ignore = "requires network and a specific public Modrinth pack"]
    fn minimcpack_real_official_cover() {
        let cover = lookup("3033453b3346ec3dd25531d335533c6820c1ad0dbece64cbdf5b9861098e5738312bff4ea24c757a6604ddbcbc1c043f9f5c77bef2c26d7ba5ee420370a5a048").unwrap();
        assert_eq!((cover.width(), cover.height()), (256, 256));
        // Bind this acceptance test to the exact publisher cover observed in the fixture;
        // a future legitimate icon change should be checked explicitly.
        if let Some(expected) = std::env::var_os("FTX_TEST_MODRINTH_COVER") {
            assert_eq!(
                cover.to_rgba8(),
                local_icon(std::path::Path::new(&expected))
                    .unwrap()
                    .to_rgba8()
            );
        }
    }
}
