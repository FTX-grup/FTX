//! Read, validate, and unpack Modrinth archives without trusting a prior preview.
use super::*;
use std::io::{Seek, SeekFrom};
use zip::ZipArchive;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    format_version: u32,
    game: String,
    name: String,
    dependencies: BTreeMap<String, String>,
    files: Vec<IndexFile>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexFile {
    path: String,
    file_size: u64,
    hashes: Hashes,
    downloads: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}
#[derive(Deserialize)]
struct Hashes {
    #[serde(default)]
    sha1: String,
    #[serde(default)]
    sha512: String,
}

fn parse_archive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    path: &Path,
    digest: String,
    task: &Progress,
) -> Result<Mrpack> {
    ensure!(
        archive.len() <= MAX_ENTRIES,
        "Modpack archive has too many entries"
    );
    archive
        .validate_header_consistency()
        .context("Inconsistent Modrinth archive headers")?;
    let mut index = None;
    let mut layers = [BTreeMap::new(), BTreeMap::new()];
    let mut total = 0u64;
    for n in 0..archive.len() {
        task.check()?;
        let file = archive.by_index_raw(n)?;
        let name = file.name()?;
        if name == "modrinth.index.json" {
            ensure!(
                index.is_none() && !file.encrypted() && !file.is_symlink() && !file.is_dir(),
                "Invalid Modrinth index"
            );
            ensure!(file.size() <= MAX_INDEX, "Modrinth index is too large");
            index = Some(n);
        }
        let (layer, relative) = if let Some(p) = name.strip_prefix("overrides/") {
            (0, p)
        } else if let Some(p) = name.strip_prefix("client-overrides/") {
            (1, p)
        } else {
            continue;
        };
        ensure!(
            !file.encrypted() && !file.is_symlink(),
            "Encrypted or linked modpack contents are not allowed"
        );
        if file.is_dir() {
            continue;
        }
        let relative = safe_relative(relative)?;
        let key = path_key(&relative);
        add_size(&mut total, file.size())?;
        ensure!(
            layers[layer]
                .insert(
                    key,
                    OverrideFile {
                        path: relative,
                        zip_index: n,
                        size: file.size()
                    }
                )
                .is_none(),
            "Duplicate override path"
        );
    }
    let index = index.context("Missing Modrinth index")?;
    let data = {
        let file = archive.by_index(index)?;
        let mut data = Vec::new();
        file.take(MAX_INDEX + 1).read_to_end(&mut data)?;
        ensure!(
            data.len() as u64 <= MAX_INDEX,
            "Modrinth index is too large"
        );
        serde_json::from_slice::<Index>(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&data))
            .context("Invalid Modrinth index")?
    };
    ensure!(
        data.format_version == 1 && data.game == "minecraft",
        "Unsupported Modrinth format"
    );
    let mut dependencies = data.dependencies;
    let game = dependencies
        .remove("minecraft")
        .context("Missing Minecraft dependency")?;
    ensure!(
        dependencies.len() <= 1,
        "Multiple mod loaders are not supported"
    );
    let (loader, version) = match dependencies.into_iter().next() {
        None => ("vanilla", String::new()),
        Some((key, version)) => (
            match key.as_str() {
                "fabric-loader" => "fabric",
                "quilt-loader" => "quilt",
                "forge" => "forge",
                "neoforge" => "neoforge",
                _ => bail!("Unsupported mod loader"),
            },
            version,
        ),
    };
    let pack = Pack {
        name: data.name.trim().to_owned(),
        game,
        loader: loader.to_owned(),
        version,
    };
    pack.validate()?;
    ensure!(
        data.files.len() <= MAX_ENTRIES,
        "Too many modpack file entries"
    );
    let mut files: BTreeMap<String, ArchiveFile> = BTreeMap::new();
    for item in data.files {
        task.check()?;
        let optional = match item
            .env
            .get("client")
            .map(String::as_str)
            .unwrap_or("required")
        {
            "unsupported" => continue,
            "optional" => true,
            "required" => false,
            _ => bail!("Invalid client environment"),
        };
        let path = safe_relative(&item.path)?;
        let spec = StoredSpec {
            optional,
            size: item.file_size,
            sha1: item.hashes.sha1,
            sha512: item.hashes.sha512,
            mirrors: item.downloads,
        }
        .validate(false)?;
        add_size(&mut total, spec.size)?;
        let key = path_key(&path);
        if let Some(existing) = files.get(&key) {
            return Err(ArchivePathConflict {
                relative: rel_text(&path),
                first_size: existing.spec.size,
                second_size: spec.size,
            }
            .into());
        }
        files.insert(
            key,
            ArchiveFile {
                path,
                spec,
                optional,
            },
        );
    }
    let [mut overrides, client] = layers;
    overrides.extend(client);
    for key in overrides.keys() {
        files.remove(key);
    }
    check_file_tree(
        files
            .values()
            .map(|f| f.path.as_path())
            .chain(overrides.values().map(|o| o.path.as_path())),
    )?;
    let optional_count = files.values().filter(|f| f.optional).count();
    Ok(Mrpack {
        pack,
        optional_count,
        path: path.to_owned(),
        digest,
        files,
        overrides,
    })
}

pub fn read_mrpack(path: &Path, progress: &Progress) -> Result<Mrpack> {
    ensure!(
        path.extension()
            .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("mrpack")),
        "Choose a Modrinth .mrpack file"
    );
    let mut source = File::open(path).context("Cannot open Modrinth archive")?;
    let (digest, _) = stream_hash(
        &mut source,
        &mut io::sink(),
        progress,
        MAX_CONTENT + MAX_INDEX,
    )?;
    source.seek(SeekFrom::Start(0))?;
    let mut archive = ZipArchive::new(source).context("Invalid Modrinth archive")?;
    parse_archive(&mut archive, path, digest, progress)
}

pub(super) fn import_archive(
    archive: &Mrpack,
    game: &Path,
    include_optional: bool,
    progress: &Progress,
    growth: u64,
) -> Result<(BTreeMap<String, StoredSpec>, BTreeSet<String>)> {
    let mut source = File::open(&archive.path)?;
    let mut snapshot =
        tempfile::tempfile_in(game.parent().context("Invalid modpack staging directory")?)?;
    let (digest, _) = stream_hash(
        &mut source,
        &mut snapshot,
        progress,
        MAX_CONTENT + MAX_INDEX,
    )?;
    ensure!(
        digest == archive.digest,
        "The Modrinth archive changed; select it again"
    );
    snapshot.seek(SeekFrom::Start(0))?;
    let mut opened = ZipArchive::new(snapshot)?;
    ensure!(
        parse_archive(&mut opened, &archive.path, digest, progress)? == *archive,
        "The Modrinth archive changed; select it again"
    );
    let mut managed = BTreeMap::new();
    let mut occupied = BTreeSet::new();
    let mut downloads = Vec::new();
    for (key, file) in &archive.files {
        progress.check()?;
        if file.optional && !include_optional {
            continue;
        }
        let path = checked_path(game, &file.path)?;
        downloads.push((path, file.spec.download()));
        occupied.insert(key.clone());
        if is_mod(&file.path) {
            managed.insert(rel_text(&file.path), file.spec.clone());
        }
    }
    let corrected = download_modpack_files(downloads, "Downloading modpack", progress, growth)?;
    // Only verified publisher-confirmed size corrections are returned.
    // The archive (and both pinned digests) remain untouched; before Play
    // verify the actual authoritative byte count alongside the original hashes.
    for (path, size) in corrected {
        let relative = rel_text(path.strip_prefix(game)?);
        if let Some(spec) = managed.get_mut(&relative) {
            spec.size = size;
        }
    }
    progress.stage("Extracting modpack", archive.overrides.len() as u64);
    for (i, (key, file)) in archive.overrides.iter().enumerate() {
        progress.check()?;
        let mut source = opened.by_index(file.zip_index)?;
        let spec = copy_file(&mut source, game, &file.path, progress, file.size)?;
        ensure!(
            spec.size == file.size,
            "Override file differs from declared size"
        );
        occupied.insert(key.clone());
        if is_mod(&file.path) {
            managed.insert(rel_text(&file.path), spec);
        }
        progress.progress(i as u64 + 1);
    }
    Ok((managed, occupied))
}
