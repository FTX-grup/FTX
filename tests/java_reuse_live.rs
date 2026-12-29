//! Opt-in read-only check against an already installed QA Java runtime.
//! All launcher preferences and mock game libraries are isolated in a tempdir.
use ftx::{java, paths::Paths, progress::Progress};
use std::{env, fs, path::PathBuf};

#[test]
#[ignore = "requires an existing Java 17 runtime in an isolated FTX QA pack library"]
fn actual_runtime_survives_restart_and_library_change_without_download() {
    let old_packs = fs::canonicalize(PathBuf::from(
        env::var_os("FTX_QA_JAVA_MODPACKS").expect("set FTX_QA_JAVA_MODPACKS"),
    ))
    .unwrap();
    assert!(old_packs.join(".runtime/runtime").is_dir());
    let q = tempfile::tempdir().unwrap();
    let old = Paths {
        modpacks: old_packs.clone(),
        minecraft: q.path().join("first/minecraft_data"),
        ..Paths::new(q.path().join("state"))
    };
    let p = Progress::new();
    let first = java::find(&old, &old.minecraft, "1.20.4", None, &p)
        .unwrap()
        .expect("Java 17 must already exist, this test must never download a runtime");
    let candidate = fs::canonicalize(&first).unwrap();
    assert!(candidate.starts_with(old_packs.join(".runtime/runtime")));
    let updated = fs::metadata(&candidate).unwrap().modified().unwrap();

    let next = Paths {
        modpacks: q.path().join("second/modpacks"),
        minecraft: q.path().join("second/minecraft_data"),
        ..old.clone()
    };
    java::record_library_change(&old, &next);
    for action_root in [&next.minecraft, &next.modpacks.join(".runtime")] {
        let found = java::find(&next, action_root, "1.20.4", None, &p)
            .unwrap()
            .unwrap();
        assert_eq!(fs::canonicalize(found).unwrap(), candidate);
        let ensured = java::ensure(&next, action_root, "1.20.4", None, &p).unwrap();
        assert_eq!(fs::canonicalize(ensured).unwrap(), candidate);
        assert!(!action_root.join("runtime").exists());
    }
    assert_eq!(
        fs::metadata(&candidate).unwrap().modified().unwrap(),
        updated
    );
    println!(
        "Existing legacy Java 17 was verified and reused for vanilla and pack after the library changed; no new runtime tree was created."
    );
}
