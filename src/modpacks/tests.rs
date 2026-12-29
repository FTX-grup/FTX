use super::*;
use serde_json::{Value, json};
use tempfile::tempdir;
use zip::{ZipWriter, write::SimpleFileOptions};

fn pack(name: &str) -> Pack {
    Pack {
        name: name.to_owned(),
        game: "1.21.4".into(),
        loader: "fabric".into(),
        version: "0.16.10".into(),
    }
}
fn index() -> Value {
    json!({"formatVersion":1,"game":"minecraft","name":"Pack","dependencies":{"minecraft":"1.21.4","fabric-loader":"0.16.10"},"files":[]})
}
fn fixture(path: &Path, data: &Value, entries: &[(&str, &[u8])]) {
    let mut z = ZipWriter::new(File::create(path).unwrap());
    let opts = SimpleFileOptions::default();
    z.start_file("modrinth.index.json", opts).unwrap();
    z.write_all(data.to_string().as_bytes()).unwrap();
    for (name, content) in entries {
        z.start_file(*name, opts).unwrap();
        z.write_all(content).unwrap();
    }
    z.finish().unwrap();
}

#[test]
fn pack_game_ids_allow_internal_spaces_but_not_unsafe_names_or_spaced_loader_ids() {
    let mut p = pack("Game ID");
    for (version, count) in [("1.14", 5), ("1.14.1", 2), ("1.14.2", 4)] {
        for number in 1..=count {
            p.game = format!("{version} Pre-Release {number}");
            assert!(p.validate().is_ok());
        }
    }
    p.game = "3D Shareware v1.34".into();
    assert!(p.validate().is_ok());
    p.version = "0.16.10 beta".into();
    assert!(p.validate().is_err());
    p.version = "0.16.10".into();
    for bad in [
        "",
        ".",
        "..",
        "../escape",
        r"a\b",
        "a:b",
        "a;b",
        "1.2.",
        "1.2 ",
        " 1.2",
        "1.2\tpre",
        "CON",
        "cOm1.txt",
        "NUL .json",
        "a|b",
        "a?b",
        "a*b",
    ] {
        p.game = bad.into();
        assert!(p.validate().is_err(), "accepted {bad:?}");
    }
}

#[test]
fn paths_reject_windows_traversal_and_devices() {
    for path in [
        "../escape",
        "a/../../oops",
        "C:\\data",
        "/absolute",
        "a/.. /b",
        "aux.txt",
        "mods\\..\\..\\ops",
        "mods/m.jar:zone",
        "mods/COM¹.txt",
        "mods/NUL ",
        "a//b",
        "a/./b",
    ] {
        assert!(safe_relative(path).is_err(), "accepted {path}");
    }
    assert!(safe_relative("mods/cool.jar").is_ok());
}

#[test]
fn named_instances_and_duplicate_ids_never_overwrite_worlds() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("modpacks");
    let p = Progress::new();
    let a = create(&root, &pack("Nether:Sky"), None, &[], None, true, &p).unwrap();
    let b = create(&root, &pack("Nether/Sky"), None, &[], None, true, &p).unwrap();
    assert_eq!(a.folder.file_name().unwrap(), "Nether_Sky");
    assert_eq!(b.folder.file_name().unwrap(), "Nether_Sky (2)");
    assert_ne!(a.id, b.id);
    assert!(create(&root, &pack("nether:sky"), None, &[], None, true, &p).is_err());
    fs::write(a.game_dir().join("world.dat"), "world A").unwrap();
    fs::write(b.game_dir().join("world.dat"), "world B").unwrap();
    let same_id = fs::read(a.folder.join("pack.json")).unwrap();
    fs::write(b.folder.join("pack.json"), same_id).unwrap();
    let listed = list(&root, &p).unwrap();
    assert!(listed.iter().all(|e| e.broken));
    let duplicate = listed.iter().find(|e| e.folder == b.folder).unwrap();
    let before = fs::read(b.folder.join("pack.json")).unwrap();
    let cancelled = Progress::new();
    cancelled.cancel();
    assert!(reassign_id_with_progress(&root, duplicate, &cancelled).is_err());
    assert_eq!(fs::read(b.folder.join("pack.json")).unwrap(), before);
    let id = reassign_id(&root, duplicate).unwrap();
    assert_ne!(id, a.id);
    assert_eq!(
        fs::read_to_string(a.game_dir().join("world.dat")).unwrap(),
        "world A"
    );
    assert_eq!(
        fs::read_to_string(b.game_dir().join("world.dat")).unwrap(),
        "world B"
    );
    assert!(reassign_id(&root, &a).is_err());
}

#[test]
fn cancelling_staged_create_or_import_preserves_existing_pack_and_removes_only_staging() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("modpacks");
    let existing = create(
        &root,
        &pack("Existing"),
        None,
        &[],
        None,
        true,
        &Progress::new(),
    )
    .unwrap();
    let world = existing.game_dir().join("world.dat");
    fs::write(&world, b"existing world").unwrap();
    let original = fs::read(existing.folder.join("pack.json")).unwrap();
    let source = dir.path().join("new.mrpack");
    fixture(
        &source,
        &index(),
        &[("overrides/config/example.txt", b"import data")],
    );
    let archive = read_mrpack(&source, &Progress::new()).unwrap();
    for draft in [None, Some(&archive)] {
        let task = Progress::new();
        let result = create_with_icon(&root, &archive.pack, &[], draft, true, &task, |stage| {
            assert!(stage.join("game").is_dir());
            if draft.is_some() {
                assert_eq!(
                    fs::read(stage.join("game/config/example.txt"))?,
                    b"import data"
                );
            }
            // Same token used by the native window, Escape and Cancel.
            assert!(task.cancel());
            Ok(())
        });
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(fs::read(&world).unwrap(), b"existing world");
        assert_eq!(
            fs::read(existing.folder.join("pack.json")).unwrap(),
            original
        );
        for item in fs::read_dir(&root).unwrap() {
            let path = item.unwrap().path();
            assert!(path == existing.folder || path == root.join(".lock"));
        }
    }
}

#[test]
fn legacy_ids_and_damaged_packs_remain_visible() {
    let dir = tempdir().unwrap();
    let uid = "983cb3dfa86949469f08da6e7ad7c337";
    let folder = dir.path().join(uid);
    fs::create_dir_all(folder.join("game/saves")).unwrap();
    fs::write(folder.join("game/saves/world"), b"world").unwrap();
    fs::write(
        folder.join("pack.json"),
        serde_json::to_vec(&pack("Legacy")).unwrap(),
    )
    .unwrap();
    let bad = dir.path().join("damaged");
    fs::create_dir_all(&bad).unwrap();
    fs::write(bad.join("pack.json"), b"{bad json").unwrap();
    let items = list(dir.path(), &Progress::new()).unwrap();
    assert_eq!(items.len(), 2);
    assert!(
        items
            .iter()
            .any(|e| e.id == format!("pack:{uid}") && !e.broken)
    );
    assert!(items.iter().any(|e| e.folder == bad && e.broken));
    assert_eq!(fs::read(folder.join("game/saves/world")).unwrap(), b"world");
}

#[test]
fn archive_client_overrides_and_managed_local_mods() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("client.mrpack");
    fixture(
        &path,
        &index(),
        &[
            ("client-overrides/config/test.txt", b"client"),
            ("overrides/config/test.txt", b"base"),
            ("overrides/mods/one.jar", b"local mod"),
            ("server-overrides/ops.json", b"secret"),
        ],
    );
    let p = Progress::new();
    let arc = read_mrpack(&path, &p).unwrap();
    let root = dir.path().join("modpacks");
    let entry = create(&root, &arc.pack, None, &[], Some(&arc), false, &p).unwrap();
    let game = entry.game_dir();
    assert_eq!(fs::read(game.join("config/test.txt")).unwrap(), b"client");
    assert_eq!(fs::read(game.join("mods/one.jar")).unwrap(), b"local mod");
    assert!(!game.join("ops.json").exists());
    assert!(verify_mods_strict(&root, &entry, &p).is_ok());
    fs::write(game.join("mods/one.jar"), b"modified local mod").unwrap();
    assert!(verify_mods_strict(&root, &entry, &p).is_err());
    assert_eq!(
        fs::read(game.join("mods/one.jar")).unwrap(),
        b"modified local mod"
    );
}

#[test]
fn strict_managed_mod_validation_never_restores_or_overwrites() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("strict.mrpack");
    fixture(
        &path,
        &index(),
        &[
            ("overrides/mods/remote.jar", b"original"),
            ("overrides/mods/local.jar", b"local jar"),
        ],
    );
    let p = Progress::new();
    let arc = read_mrpack(&path, &p).unwrap();
    let root = dir.path().join("modpacks");
    let entry = create(&root, &arc.pack, None, &[], Some(&arc), false, &p).unwrap();
    // Give the managed fixture a trusted remote mirror as well as its real
    // checksum; neither mismatch nor absence is permitted to fetch it.
    let mut metadata = read_metadata(&entry.folder).unwrap();
    metadata.managed.get_mut("mods/remote.jar").unwrap().mirrors =
        vec!["https://cdn.modrinth.com/data/fixture/remote.jar".into()];
    write_metadata(&entry.folder, &metadata).unwrap();
    let game = entry.game_dir();
    let remote = game.join("mods/remote.jar");
    let local = game.join("mods/local.jar");
    let manifest = entry.folder.join("pack.json");
    let manifest_before = fs::read(&manifest).unwrap();
    fs::create_dir_all(game.join("saves")).unwrap();
    let world = game.join("saves/world.dat");
    fs::write(&world, b"untouched world").unwrap();
    let root_names = || {
        fs::read_dir(&root)
            .unwrap()
            .map(|item| item.unwrap().file_name())
            .collect::<BTreeSet<_>>()
    };
    let names_before = root_names();

    assert!(verify_mods_strict(&root, &entry, &p).is_ok());
    fs::write(&remote, b"modified").unwrap(); // Same length, different checksum.
    let error = verify_mods_strict(&root, &entry, &p).unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<ManagedFileMismatch>()
            .unwrap()
            .relative,
        "mods/remote.jar"
    );
    let error = error.to_string();
    assert!(error.contains("changed") && error.contains("mods/remote.jar"));
    assert_eq!(fs::read(&remote).unwrap(), b"modified");

    fs::remove_file(&remote).unwrap();
    let error = verify_mods_strict(&root, &entry, &p).unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<ManagedFileMismatch>()
            .unwrap()
            .relative,
        "mods/remote.jar"
    );
    let error = error.to_string();
    assert!(error.contains("missing") && error.contains("mods/remote.jar"));
    assert!(!remote.exists());
    let rows = list(&root, &p).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].broken);
    assert_eq!(
        rows[0].problem.as_deref(),
        Some("missing_mod:mods/remote.jar")
    );
    assert_eq!(fs::read(&local).unwrap(), b"local jar");
    assert_eq!(fs::read(&manifest).unwrap(), manifest_before);
    assert_eq!(fs::read(&world).unwrap(), b"untouched world");
    assert_eq!(root_names(), names_before);
}

#[test]
fn selected_metadata_does_not_hash_mods_but_strict_preflight_still_blocks_damage() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("modpacks");
    let source = dir.path().join("local.jar");
    fs::write(&source, b"original").unwrap();
    let p = Progress::new();
    let selected = create(
        &root,
        &pack("Selected"),
        None,
        std::slice::from_ref(&source),
        None,
        true,
        &p,
    )
    .unwrap();
    let other = create(&root, &pack("Other"), None, &[source], None, true, &p).unwrap();

    fs::write(other.game_dir().join("mods/local.jar"), b"modified").unwrap();
    let resolved = selected_metadata(&root, &selected, &p).unwrap();
    assert_eq!(resolved.folder, selected.folder);
    assert!(verify_mods_strict(&root, &resolved, &p).is_ok());
    assert!(verify_mods_strict(&root, &other, &p).is_err());

    let selected_jar = selected.game_dir().join("mods/local.jar");
    fs::write(&selected_jar, b"modified").unwrap();
    let resolved = selected_metadata(&root, &selected, &p).unwrap();
    assert!(verify_mods_strict(&root, &resolved, &p).is_err());
    assert_eq!(fs::read(&selected_jar).unwrap(), b"modified");
}

#[test]
fn selected_metadata_rejects_duplicate_stale_and_invalid_metadata() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("modpacks");
    let p = Progress::new();
    let selected = create(&root, &pack("Selected"), None, &[], None, true, &p).unwrap();
    let other = create(&root, &pack("Other"), None, &[], None, true, &p).unwrap();
    let selected_file = selected.folder.join("pack.json");
    let original = fs::read(&selected_file).unwrap();
    let other_file = other.folder.join("pack.json");
    fs::write(&other_file, &original).unwrap();
    assert!(selected_metadata(&root, &selected, &p).is_err());

    fs::write(&other_file, b"invalid").unwrap();
    assert!(selected_metadata(&root, &selected, &p).is_ok());
    let mut changed = read_metadata(&selected.folder).unwrap();
    changed.pack.name = "Renamed".into();
    write_metadata(&selected.folder, &changed).unwrap();
    assert!(selected_metadata(&root, &selected, &p).is_err());

    fs::write(&selected_file, b"invalid").unwrap();
    assert!(selected_metadata(&root, &selected, &p).is_err());
    fs::write(&selected_file, original).unwrap();
    let cancelled = Progress::new();
    cancelled.cancel();
    assert!(selected_metadata(&root, &selected, &cancelled).is_err());
}

#[test]
fn optional_components_can_be_excluded_without_network() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("optional.mrpack");
    let digest = lowercase_hex(&Sha512::digest(b"opt"));
    let mut data = index();
    data["files"] = json!([
        {"path":"mods/optional.jar", "fileSize":3, "hashes":{"sha512":digest},
         "env":{"client":"optional"}, "downloads":["https://cdn.modrinth.com/optional.jar"]},
        {"path":"mods/server.jar", "fileSize":3, "hashes":{"sha512":"0".repeat(128)},
         "env":{"client":"unsupported"}, "downloads":["https://cdn.modrinth.com/server.jar"]}
    ]);
    fixture(&path, &data, &[("overrides/options.txt", b"settings")]);
    let progress = Progress::new();
    let archive = read_mrpack(&path, &progress).unwrap();
    assert_eq!(archive.optional_count, 1);
    assert_eq!(archive.file_count(), 2);
    let (excluded, growth) = import_space_needed(&archive, false, &[]).unwrap();
    assert_eq!(growth, MODRINTH_GROWTH_BUDGET);
    assert_eq!(
        excluded,
        IMPORT_DISK_RESERVE + MODRINTH_GROWTH_BUDGET + fs::metadata(&path).unwrap().len() + 8
    );
    assert_eq!(
        import_space_needed(&archive, true, &[]).unwrap(),
        (excluded + 3, growth)
    );
    let root = dir.path().join("modpacks");
    let pack = create(
        &root,
        &archive.pack,
        None,
        &[],
        Some(&archive),
        false,
        &progress,
    )
    .unwrap();
    assert!(!pack.game_dir().join("mods/optional.jar").exists());
    assert!(!pack.game_dir().join("mods/server.jar").exists());
    assert!(pack.game_dir().join("options.txt").is_file());
    assert!(verify_mods_strict(&root, &pack, &progress).is_ok());
}
#[test]
fn selected_optional_is_managed_and_checked_before_play() {
    let t = tempdir().unwrap();
    let input = t.path().join("example.mrpack");
    let mut idx = index();
    idx["files"] = json!([{"path":"mods/optional.jar","fileSize":3,
        "hashes":{"sha512":lowercase_hex(&Sha512::digest(b"abc"))},
        "env":{"client":"optional"},"downloads":["https://cdn.modrinth.com/test.jar"]}]);
    fixture(&input, &idx, &[]);
    let p = Progress::new();
    let archive = read_mrpack(&input, &p).unwrap();
    let root = t.path().join("modpacks");
    let entry = create(&root, &archive.pack, None, &[], None, false, &p).unwrap();
    // Existing matching fixture exercises the normal download verifier without a network dependency.
    let game = entry.game_dir();
    let optional = game.join("mods/optional.jar");
    fs::write(&optional, b"abc").unwrap();
    let (managed, _) = import_archive(&archive, &game, true, &p, 0).unwrap();
    assert!(managed["mods/optional.jar"].optional);
    let mut meta = read_metadata(&entry.folder).unwrap();
    meta.managed = managed;
    write_metadata(&entry.folder, &meta).unwrap();
    verify_mods_strict(&root, &entry, &p).unwrap();
    fs::write(&optional, b"abx").unwrap();
    assert!(verify_mods_strict(&root, &entry, &p).is_err());
    assert_eq!(fs::read(&optional).unwrap(), b"abx");
    fs::remove_file(&optional).unwrap();
    assert!(verify_mods_strict(&root, &entry, &p).is_err());
    assert!(!optional.exists());
}

#[test]
fn archive_invalid_metadata_case_collisions_and_changed_archive_roll_back() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("client.mrpack");
    let p = Progress::new();
    fixture(&path, &index(), &[("overrides/../escape", b"no")]);
    assert!(read_mrpack(&path, &p).is_err());
    fixture(
        &path,
        &index(),
        &[
            ("overrides/mods/Mod.jar", b"first"),
            ("overrides/mods/mod.jar", b"second"),
        ],
    );
    assert!(read_mrpack(&path, &p).is_err());
    let mut data = index();
    data["files"] = json!([{"path":"mods/mod.jar","fileSize":3,"hashes":{"sha1":"0123456789012345678901234567890123456789"},"downloads":["https://localhost/x"]}]);
    fixture(&path, &data, &[]);
    assert!(read_mrpack(&path, &p).is_err());
    fixture(&path, &index(), &[]);
    let archive = read_mrpack(&path, &p).unwrap();
    fixture(&path, &index(), &[("overrides/test.txt", b"changed")]);
    let root = dir.path().join("modpacks");
    assert!(create(&root, &archive.pack, None, &[], Some(&archive), true, &p).is_err());
    assert!(list(&root, &p).unwrap().is_empty());
}

#[test]
fn adding_jars_is_separate_from_creation_and_preserves_existing_files() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("packs");
    let mut data = pack("Existing modded pack");
    let task = Progress::new();
    let pack = create(&root, &data, None, &[], None, false, &task).unwrap();
    let jar = dir.path().join("test.jar");
    fs::write(&jar, b"fixture only").unwrap();
    add_local_mods(&root, &pack, std::slice::from_ref(&jar), &task).unwrap();
    verify_mods_strict(&root, &pack, &task).unwrap();
    let meta = read_metadata(&pack.folder).unwrap();
    assert!(meta.managed.contains_key("mods/test.jar"));
    let another = dir.path().join("another.jar");
    fs::write(&another, b"new file").unwrap();
    fs::write(&jar, b"should not replace").unwrap();
    assert!(add_local_mods(&root, &pack, &[another.clone(), jar.clone()], &task).is_err());
    assert!(!pack.game_dir().join("mods/another.jar").exists());
    assert_eq!(
        fs::read(pack.game_dir().join("mods/test.jar")).unwrap(),
        b"fixture only"
    );
    assert_eq!(read_metadata(&pack.folder).unwrap(), meta);
    data.name = "Vanilla pack".into();
    data.loader = "vanilla".into();
    data.version.clear();
    let vanilla = create(&root, &data, None, &[], None, false, &task).unwrap();
    assert!(add_local_mods(&root, &vanilla, &[another], &task).is_err());
    assert!(!vanilla.game_dir().join("mods/another.jar").exists());
}

#[test]
fn local_copy_cancellation_and_name_collision_are_transactional() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("modpacks");
    let local = dir.path().join("local.jar");
    fs::write(&local, b"local").unwrap();
    let p = Progress::new();
    assert!(
        create(
            &root,
            &pack("Duplicate"),
            None,
            &[local.clone(), local.clone()],
            None,
            true,
            &p
        )
        .is_err()
    );
    assert!(list(&root, &p).unwrap().is_empty());
    let cancelled = Progress::new();
    cancelled.cancel();
    assert!(
        create(
            &root,
            &pack("Cancel"),
            None,
            std::slice::from_ref(&local),
            None,
            true,
            &cancelled
        )
        .is_err()
    );
    let entry = create(
        &root,
        &pack("Success"),
        None,
        std::slice::from_ref(&local),
        None,
        true,
        &p,
    )
    .unwrap();
    assert_eq!(
        fs::read(entry.game_dir().join("mods/local.jar")).unwrap(),
        b"local"
    );
    assert_eq!(fs::read(local).unwrap(), b"local");
    assert!(verify_mods_strict(&root, &entry, &p).is_ok());
}
