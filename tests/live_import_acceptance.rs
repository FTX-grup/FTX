//! Opt-in, networked acceptance check. The archive is read-only; no mods run.
//! Invoke this test binary with --ignored after setting FTX_QA_ARCHIVE and
//! FTX_QA_IMPORT_ROOT (a new path under this checkout's QA directory).
use ftx::{modpacks, progress::Progress};
use sha2::{Digest, Sha512};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
};

fn archive_fingerprint(path: &Path) -> (u64, String) {
    let mut file = fs::File::open(path).unwrap();
    let mut hash = Sha512::new();
    let mut buffer = [0u8; 65536];
    let mut size = 0u64;
    loop {
        let count = file.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        size = size.checked_add(count as u64).unwrap();
        hash.update(&buffer[..count]);
    }
    (
        size,
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    )
}

#[test]
#[ignore = "downloads an explicitly supplied .mrpack into a fresh QA directory"]
fn import_supplied_real_archive_without_launching_mods() {
    let archive_path = PathBuf::from(env::var_os("FTX_QA_ARCHIVE").expect("FTX_QA_ARCHIVE"));
    let target = PathBuf::from(env::var_os("FTX_QA_IMPORT_ROOT").expect("FTX_QA_IMPORT_ROOT"));
    let qa = fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("qa")).unwrap();
    let parent = fs::canonicalize(target.parent().unwrap()).unwrap();
    assert!(parent.starts_with(&qa) && target.file_name().is_some());
    fs::create_dir(&target).expect("a new QA library, no existing data");
    let baseline = archive_fingerprint(&archive_path);
    let include_optional = env::var("FTX_QA_INCLUDE_OPTIONAL").is_ok_and(|value| value == "1");
    let progress = Progress::new();
    let parsed = modpacks::read_mrpack(&archive_path, &progress).expect("read input .mrpack");
    let entry = modpacks::create(
        &target,
        &parsed.pack,
        None,
        &[],
        Some(&parsed),
        include_optional,
        &progress,
    )
    .expect("import and verify mandatory files");
    let found = modpacks::list(&target, &progress).unwrap();
    assert!(found.iter().any(|r| !r.broken && r.id == entry.id));
    let recorded = entry.pack.as_ref().unwrap();
    assert_eq!(
        (&recorded.game, &recorded.loader, &recorded.version),
        (&parsed.pack.game, &parsed.pack.loader, &parsed.pack.version)
    );
    modpacks::verify_mods_strict(&target, &entry, &progress).expect("verify saved files");
    assert_eq!(archive_fingerprint(&archive_path), baseline);
    println!(
        "Imported: {}; game {}; loader {} {}; entries including overrides: {}; folder: {}",
        recorded.name,
        recorded.game,
        recorded.loader,
        recorded.version,
        parsed.file_count(),
        entry.folder.display()
    );
    println!(
        "Optional included: {}. Source SHA512 unchanged: {}",
        include_optional, baseline.1
    );
}
