//! Manual network QA: run this binary with --ignored --nocapture. Requests only
//! publisher metadata and writes pack manifests into an isolated temporary directory.
//! No loader, game, Java runtime or mod JAR is installed or executed.
use anyhow::{Context, Result, ensure};
use ftx::{backend, modpacks, progress::Progress};

#[test]
#[ignore = "live official loader metadata; run separately from the offline regression suite"]
fn latest_resolved_version_survives_pack_creation_for_every_loader() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let task = Progress::new();
    let game = "1.20.4";
    for loader in ["fabric", "forge", "neoforge", "quilt", "vanilla"] {
        let supported = backend::loader_versions(loader, game, &task)?;
        ensure!(supported.len() <= 1);
        let version = if loader == "vanilla" {
            ensure!(supported.is_empty());
            String::new()
        } else {
            let Some(version) = supported.first() else {
                println!("{game} {loader}: no stable compatible release");
                continue;
            };
            version.clone()
        };
        let expected = modpacks::Pack {
            name: format!("QA {loader}"),
            game: game.into(),
            loader: loader.into(),
            version,
        };
        let created = modpacks::create(root, &expected, None, &[], None, false, &task)?;
        let reread = modpacks::list(root, &task)?
            .into_iter()
            .find(|entry| entry.id == created.id)
            .context("Missing saved entry")?;
        ensure!(reread.pack.as_ref() == Some(&expected) && !reread.broken);
        println!(
            "{game} {loader}: {} compatible, stored={:?}",
            supported.len(),
            expected.version
        );
    }
    Ok(())
}

#[test]
#[ignore = "live official metadata; only retrieves compatibility listings"]
fn official_legacy_compatibility_is_not_a_network_error() -> Result<()> {
    let task = Progress::new();
    for loader in ["fabric", "quilt", "neoforge"] {
        let legacy = backend::loader_versions(loader, "1.12.2", &task)?;
        ensure!(
            legacy.is_empty(),
            "{loader} unexpectedly lists official 1.12.2 builds"
        );
        // A successful catalog of a supported game establishes that the API is
        // actually reachable, not that a broad HTTP error was hidden.
        ensure!(!backend::loader_versions(loader, "1.20.4", &task)?.is_empty());
        println!("{loader}: Minecraft 1.12.2 unsupported; 1.20.4 stable compatible");
    }
    let forge = backend::loader_versions("forge", "1.12.2", &task)?;
    ensure!(!forge.is_empty(), "Missing official Forge 1.12.2 versions");
    println!(
        "forge: Minecraft 1.12.2 compatible ({} versions, newest {})",
        forge.len(),
        forge[0]
    );
    Ok(())
}

#[test]
fn imported_existing_beta_loader_keeps_its_exact_version() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let progress = Progress::new();
    use std::{fs::File, io::Write};
    use zip::{ZipWriter, write::SimpleFileOptions};
    let path = dir.path().join("old-beta.mrpack");
    let mut zip = ZipWriter::new(File::create(&path)?);
    zip.start_file("modrinth.index.json", SimpleFileOptions::default())?;
    zip.write_all(br#"{"formatVersion":1,"game":"minecraft","name":"Imported Quilt beta","dependencies":{"minecraft":"1.20.4","quilt-loader":"0.31.0-beta.9"},"files":[]}"#)?;
    zip.finish()?;
    let imported = modpacks::read_mrpack(&path, &progress)?;
    let pack = imported.pack.clone();
    ensure!(pack.loader == "quilt" && pack.version == "0.31.0-beta.9");
    let packs = dir.path().join("packs");
    let actual = modpacks::create(&packs, &pack, None, &[], Some(&imported), false, &progress)?;
    let reread = modpacks::list(&packs, &progress)?
        .into_iter()
        .find(|x| x.id == actual.id)
        .context("Missing saved pack")?;
    ensure!(reread.pack.as_ref() == Some(&pack) && !reread.broken);
    Ok(())
}
