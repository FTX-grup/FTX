//! Cross-layer acceptance checks for the reference UI migration. No GUI, network,
//! real account, game install, or Java process is required.
use anyhow::{Result, ensure};
use ftx::{modpacks, progress::Progress};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path, process::Command};

fn executable_sha256(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hash.update(&buf[..read]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .concat())
}

#[test]
fn standalone_exe_refuses_unprepared_play_without_touching_worlds_or_installing() -> Result<()> {
    let q = tempfile::tempdir()?;
    let portable = q.path().join("isolated executable");
    let roaming = q.path().join("fake roaming");
    let user_home = q.path().join("fake home");
    let library = q.path().join("QA library");
    fs::create_dir(&portable)?;
    let exe = portable.join(format!("FTX{}", std::env::consts::EXE_SUFFIX));
    // Cargo sets this to the binary target built alongside this integration test,
    // not a binary found on PATH or installed on the user's Desktop.
    let built = Path::new(env!("CARGO_BIN_EXE_ftx"));
    fs::copy(built, &exe)?;
    let copied = fs::canonicalize(&exe)?;
    let tmp = fs::canonicalize(q.path())?;
    ensure!(copied.starts_with(&tmp) && copied != fs::canonicalize(built)?);
    ensure!(roaming.starts_with(q.path()) && library.starts_with(q.path()));
    let sha = executable_sha256(&copied)?;
    ensure!(sha == executable_sha256(built)?);
    // Set after release build (Get-FileHash). This checks the actual candidate
    // bytes, even when running the acceptance binary directly with --nocapture.
    if let Some(expected) = std::env::var_os("FTX_QA_CANDIDATE_SHA256") {
        ensure!(
            sha.eq_ignore_ascii_case(&expected.to_string_lossy()),
            "tested EXE differs from the release candidate"
        );
    }
    println!("Tested isolated standalone FTX SHA256: {sha}");
    let command = || {
        let mut cli = Command::new(&exe);
        cli.current_dir(&portable)
            .env("APPDATA", &roaming)
            .env("LOCALAPPDATA", &roaming)
            .env("XDG_DATA_HOME", &roaming)
            .env("USERPROFILE", &user_home)
            .env("HOME", &user_home);
        cli
    };

    let version = command().arg("--version").output()?;
    ensure!(version.status.success());
    ensure!(
        String::from_utf8(version.stdout)?.trim() == concat!("FTX ", env!("CARGO_PKG_VERSION"))
    );

    // Ask the actual process to use the synthetic per-user FTX location.
    // The guard must reject it, rather than attempting a launch there.
    let fake_default = roaming.join("FTX");
    let refused = command()
        .arg("--data-dir")
        .arg(&fake_default)
        .args(["--play", "1.20.4"])
        .output()?;
    ensure!(!refused.status.success());
    ensure!(String::from_utf8(refused.stderr)?.contains("default FTX user data directory"));
    ensure!(!fake_default.exists());

    // Do not run Minecraft. The unprepared local library must fail before
    // installing anything, resolving Java, opening a GUI, or modifying the world.
    let fake_version = "1.20.4";
    let root = library.join("minecraft_data");
    let version_dir = root.join("versions").join(fake_version);
    let save = root
        .join("profiles")
        .join(fake_version)
        .join("saves")
        .join("QA")
        .join("level.dat");
    fs::create_dir_all(&version_dir)?;
    fs::create_dir_all(save.parent().unwrap())?;
    let manifest = version_dir.join("1.20.4.json");
    fs::write(&manifest, b"intentionally damaged QA fixture")?;
    fs::write(&save, b"synthetic world marker")?;
    let play = command()
        .arg("--data-dir")
        .arg(&library)
        .args(["--play", fake_version])
        .output()?;
    ensure!(!play.status.success());
    ensure!(String::from_utf8(play.stderr)?.contains("Installation incomplete"));
    ensure!(fs::read(&manifest)? == b"intentionally damaged QA fixture");
    ensure!(fs::read(&save)? == b"synthetic world marker");
    ensure!(fs::read_dir(&version_dir)?.count() == 1);
    ensure!(!root.join("runtime").exists() && !root.join("libraries").exists());
    ensure!(!portable.join("data").exists() && fs::read_dir(&portable)?.count() == 1);
    ensure!(!roaming.join("FTX").exists() && !library.join("config").exists());
    Ok(())
}

#[test]
fn chosen_image_survives_save_and_catalog_reload_for_created_and_imported_packs() -> Result<()> {
    use image::{Rgba, RgbaImage};
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};
    let q = tempfile::tempdir()?;
    let packs = q.path().join("user-selected library").join("modpacks");
    let icon = q.path().join("fixture.png");
    let pattern = RgbaImage::from_fn(256, 256, |x, y| {
        if x < 128 && y < 128 {
            Rgba([20, 170, 100, 255])
        } else {
            Rgba([130, 30, 80, 255])
        }
    });
    pattern.save(&icon)?;
    let archive_path = q.path().join("fixture.mrpack");
    let mut archive = ZipWriter::new(fs::File::create(&archive_path)?);
    archive.start_file("modrinth.index.json", SimpleFileOptions::default())?;
    archive.write_all(br#"{"formatVersion":1,"game":"minecraft","name":"Pinned import","dependencies":{"minecraft":"1.20.4","fabric-loader":"0.16.10"},"files":[]}"#)?;
    archive.finish()?;
    let original_icon = fs::read(&icon)?;
    let task = Progress::new();
    let package = modpacks::read_mrpack(&archive_path, &task)?;
    let fresh = modpacks::Pack {
        name: "New pack".into(),
        ..package.pack.clone()
    };
    let first = modpacks::create(&packs, &fresh, Some(&icon), &[], None, false, &task)?;
    let second = modpacks::create(
        &packs,
        &package.pack,
        Some(&icon),
        &[],
        Some(&package),
        false,
        &task,
    )?;
    ensure!(first.id != second.id);
    let reloaded = modpacks::list(&packs, &task)?;
    ensure!(reloaded.len() == 2);
    for expected in [&first, &second] {
        let exact = reloaded.iter().find(|p| p.id == expected.id).unwrap();
        ensure!(!exact.broken && exact.folder == expected.folder);
        ensure!(exact.folder.parent() == Some(Path::new(&packs)));
        ensure!(exact.pack.as_ref() == expected.pack.as_ref());
        ensure!(exact.game_dir().is_dir());
        let saved = image::open(exact.folder.join("icon.png"))?.to_rgba8();
        ensure!(saved.dimensions() == pattern.dimensions());
        for (x, y) in [(32, 32), (192, 192)] {
            ensure!(saved.get_pixel(x, y) == pattern.get_pixel(x, y));
        }
    }
    ensure!(fs::read(icon)? == original_icon);
    Ok(())
}
