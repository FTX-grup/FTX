use super::*;
use tempfile::tempdir;

// Drive the same stage/commit code used by add_local_mods, with an isolated
// instance. No Minecraft runtime, JAR execution, network or real worlds.
fn transaction(test: impl FnOnce(&[Pending], &Path, &Progress)) {
    let dir = tempdir().unwrap();
    let root = dir.path().join("packs");
    let task = Progress::new();
    let pack = Pack {
        name: "Transactions".into(),
        game: "1.21.4".into(),
        loader: "fabric".into(),
        version: "0.16.10".into(),
    };
    let entry = create(&root, &pack, None, &[], None, false, &task).unwrap();
    let mut meta = read_metadata(&entry.folder).unwrap();
    let old = fs::read(entry.folder.join("pack.json")).unwrap();
    let files: Vec<_> = ["one.jar", "two.jar"]
        .into_iter()
        .map(|name| {
            let path = dir.path().join(name);
            fs::write(&path, b"fixture").unwrap();
            path
        })
        .collect();
    let stage_dir = tempdir().unwrap();
    let pending = stage(&stage_dir, &files, &mut BTreeSet::new(), &mut meta, &task).unwrap();
    test(&pending, &entry.game_dir(), &task);
    assert_eq!(fs::read(entry.folder.join("pack.json")).unwrap(), old);
}

#[test]
fn late_conflict_rolls_back_only_files_this_batch_created() {
    transaction(|pending, game, task| {
        let second = game.join("mods/two.jar");
        fs::write(&second, b"existing local mod").unwrap();
        assert!(commit(pending, game, task, || panic!("unexpected metadata write")).is_err());
        assert!(!game.join("mods/one.jar").exists());
        assert_eq!(fs::read(second).unwrap(), b"existing local mod");
    });
}

#[test]
fn metadata_save_failure_preserves_new_identity_even_with_identical_contents() {
    transaction(|pending, game, task| {
        let first = game.join("mods/one.jar");
        let original = game.join("saved-original");
        let outcome = commit(pending, game, task, || {
            fs::rename(&first, &original)?;
            fs::write(&first, b"fixture")?; // new, user-owned file at old name
            bail!("metadata save unavailable")
        });
        assert!(outcome.is_err());
        assert!(!game.join("mods/two.jar").exists());
        assert_eq!(fs::read(first).unwrap(), b"fixture");
        assert_eq!(fs::read(original).unwrap(), b"fixture");
    });
}

#[test]
fn cancellation_does_not_remove_edited_files_or_interrupt_rollback() {
    transaction(|pending, game, task| {
        let first = game.join("mods/one.jar");
        let outcome = commit(pending, game, task, || {
            fs::write(&first, b"changed")?; // same length, different digest
            task.cancel();
            task.check()
        });
        assert!(outcome.is_err());
        assert!(!game.join("mods/two.jar").exists());
        assert_eq!(fs::read(first).unwrap(), b"changed");
    });
}

#[test]
fn mismatched_staging_digest_cannot_publish_metadata() {
    transaction(|pending, game, task| {
        fs::write(&pending[1].source, b"changed").unwrap();
        assert!(commit(pending, game, task, || panic!("unexpected metadata write")).is_err());
        assert!(!game.join("mods/one.jar").exists());
        assert!(!game.join("mods/two.jar").exists());
    });
}
