//! Opt-in on disposable prepared public-game fixtures only; never starts Java.
use anyhow::{Context, Result, ensure};
use ftx::{backend, progress::Progress};
use std::{fs, path::PathBuf};

#[test]
#[ignore = "requires an isolated FTX S04 QA copy of four completed 1.20.4 loaders"]
fn verified_transferred_profiles_prepare_and_become_ready() -> Result<()> {
    let qa = PathBuf::from(std::env::var_os("FTX_S04_QA_COPY").context("Missing QA fixture")?)
        .canonicalize()?;
    ensure!(
        fs::read_to_string(qa.join(".ftx-s04-qa-only"))?
            == "Disposable isolated FTX S04 acceptance",
        "This test only operates on a marked QA fixture"
    );
    let root = qa.join("minecraft_data");
    let game = "1.20.4";
    let task = Progress::new();
    for (loader, ver) in [
        ("fabric", "0.20.1"),
        ("quilt", "0.31.0-beta.9"),
        ("forge", "49.2.13"),
        ("neoforge", "20.4.253"),
    ] {
        let id = backend::loader_id(game, loader, ver);
        let dir = root.join("versions").join(&id);
        ensure!(
            dir.join(format!("{id}.json")).is_file(),
            "Fixture missing {id}"
        );
        if matches!(loader, "forge" | "neoforge") {
            ensure!(
                dir.join(format!("{id}.installed")).metadata()?.len() == 0,
                "No completed installer marker"
            );
        }
        // A deliberately absent executable makes any attempted installer/runtime
        // execution fail the test; migration needs only official metadata.
        let out = backend::install_loader(
            &root,
            game,
            loader,
            ver,
            &qa.join("must-not-launch-java.exe"),
            &task,
        )?;
        ensure!(
            out == id && backend::pack_ready(&root, game, loader, ver, &task)?,
            "Profile not ready: {id}"
        );
        println!("PASS: {id}");
    }
    Ok(())
}

// Run with HTTP/HTTPS/ALL_PROXY pointing at an unreachable local port from
// the test process. No network state of the user's PC is changed.
#[test]
#[ignore = "requires prepared attested S04 QA copy and denied network"]
fn already_prepared_profiles_work_without_network_or_mutation() -> Result<()> {
    let qa = PathBuf::from(std::env::var_os("FTX_S04_QA_COPY").context("Missing QA fixture")?)
        .canonicalize()?;
    ensure!(
        fs::read_to_string(qa.join(".ftx-s04-qa-only"))?
            == "Disposable isolated FTX S04 acceptance"
    );
    ensure!(std::env::var("HTTPS_PROXY")?.starts_with("http://127.0.0.1:9"));
    let root = qa.join("minecraft_data");
    let game = "1.20.4";
    let task = Progress::new();
    let markers = [
        ("vanilla", ""),
        ("fabric", "0.20.1"),
        ("quilt", "0.31.0-beta.9"),
        ("forge", "49.2.13"),
        ("neoforge", "20.4.253"),
    ];
    let files = markers.map(|(loader, version)| {
        let id = backend::loader_id(game, loader, version);
        root.join("versions").join(&id).join(format!("{id}.json"))
    });
    let before = files
        .iter()
        .map(|f| Ok((fs::read(f)?, fs::metadata(f)?.modified()?)))
        .collect::<Result<Vec<_>>>()?;
    let client = root.join("versions/1.20.4/1.20.4.jar");
    let client_mtime = fs::metadata(&client)?.modified()?;
    let mut ensures = 0;
    for (loader, version) in markers {
        let began = std::time::Instant::now();
        backend::prepare_pack_runtime(&root, game, loader, version, &task, || {
            ensures += 1;
            Ok(qa.join("must-not-launch-java.exe"))
        })?;
        println!(
            "OFFLINE {loader} {version}: {:.3}s",
            began.elapsed().as_secs_f64()
        );
    }
    ensure!(
        ensures == markers.len(),
        "Java ensuring was skipped for a ready game"
    );
    for (path, (bytes, mtime)) in files.iter().zip(before) {
        ensure!(
            fs::read(path)? == bytes && fs::metadata(path)?.modified()? == mtime,
            "Prepared manifest was rewritten"
        );
    }
    ensure!(
        fs::metadata(&client)?.modified()? == client_mtime,
        "Prepared client JAR was rewritten"
    );
    Ok(())
}
