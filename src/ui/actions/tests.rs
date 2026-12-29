use super::*;
use std::cell::RefCell;
#[test]
fn close_phase_changes_during_layout_always_repaint() {
    use GameCloseState::*;
    assert_eq!(close_repaint_plan(Some(Idle), Some(Idle)), (false, false));
    for pending in [Pending, Sent] {
        assert_eq!(
            close_repaint_plan(Some(pending), Some(pending)),
            (false, true)
        );
        for terminal in [Unavailable, Unsupported, StillRunning] {
            assert_eq!(
                close_repaint_plan(Some(pending), Some(terminal)),
                (true, true)
            );
            assert_eq!(
                close_repaint_plan(Some(Idle), Some(terminal)),
                (true, false)
            );
            assert_eq!(
                close_repaint_plan(Some(terminal), Some(terminal)),
                (false, false)
            );
        }
    }
    assert_eq!(close_repaint_plan(Some(Idle), Some(Pending)), (true, true));
    assert_eq!(close_repaint_plan(Some(Sent), None), (true, true));
}

#[test]
fn installation_actions_prepare_verify_and_never_play() {
    for action in [Action::Download, Action::PreparePack, Action::InstallJava] {
        let calls = RefCell::new(Vec::new());
        let progress = Progress::new();
        run_primary_action(
            action,
            &progress,
            || {
                calls.borrow_mut().push("prepare");
                Ok(())
            },
            || {
                calls.borrow_mut().push("verify");
                Ok("pinned target")
            },
            |_| panic!("Installation must not start Minecraft"),
        )
        .unwrap();
        assert_eq!(*calls.borrow(), vec!["prepare", "verify"]);
    }
}
#[test]
fn ready_play_checks_before_start_without_a_second_click() {
    let progress = Progress::new();
    let calls = RefCell::new(Vec::new());
    run_primary_action(
        Action::Play,
        &progress,
        || panic!("Explicit Play may not download or install components"),
        || {
            calls.borrow_mut().push("verify");
            Ok(())
        },
        |_| {
            calls.borrow_mut().push("play");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(*calls.borrow(), vec!["verify", "play"]);
}
#[test]
fn preparation_error_and_cancellation_never_launch() {
    let progress = Progress::new();
    assert!(
        run_primary_action(
            Action::Download,
            &progress,
            || Err(anyhow::anyhow!("download failed")),
            || -> Result<()> { panic!("Failed preparation must not verify") },
            |_| panic!("Failed preparation must not launch")
        )
        .is_err()
    );
    let progress = Progress::new();
    assert!(
        run_primary_action(
            Action::PreparePack,
            &progress,
            || {
                assert!(progress.cancel());
                Ok(())
            },
            || -> Result<()> { panic!("Canceled preparation must not verify") },
            |_| panic!("Canceled preparation must not launch")
        )
        .is_err()
    );
}
#[test]
fn verification_error_or_cancellation_never_launch() {
    let progress = Progress::new();
    assert!(
        run_primary_action(
            Action::Play,
            &progress,
            || Ok(()),
            || Err::<(), _>(anyhow::anyhow!("damaged pack")),
            |_| panic!("Verification failure must not launch")
        )
        .is_err()
    );
    let progress = Progress::new();
    assert!(
        run_primary_action(
            Action::Play,
            &progress,
            || Ok(()),
            || {
                assert!(progress.cancel());
                Ok(())
            },
            |_| panic!("Canceled verification must not launch")
        )
        .is_err()
    );
}
#[test]
fn non_game_action_never_prepares_or_launches() {
    for action in [Action::ConfigureJava, Action::IntegrityBlocked] {
        let progress = Progress::new();
        assert!(
            run_primary_action(
                action,
                &progress,
                || panic!("Not a launch action"),
                || -> Result<()> { panic!("Not a launch action") },
                |_| panic!("Not a launch action")
            )
            .is_err()
        );
    }
}

#[test]
fn running_badge_matches_only_the_pinned_started_game() {
    let mut job = Job {
        progress: Progress::new(),
        running: false,
        cancelling: false,
        row_id: Some("pack:actual".into()),
    };
    assert!(!running_for(None, "pack:actual"));
    assert!(!running_for(Some(&job), "pack:actual"));
    job.running = true;
    assert!(running_for(Some(&job), "pack:actual"));
    assert!(!running_for(Some(&job), "pack:other"));
    assert!(!running_for(Some(&job), "1.20.4"));
    job.row_id = None;
    assert!(!running_for(Some(&job), "pack:actual"));
}

#[test]
fn immutable_failures_localize_without_exposing_paths_or_masking_ordinary_errors() {
    // Every strict backend subsystem uses the same prefix; wrapping in
    // higher-level installation context must not expose its private path.
    let cases = [
        (
            "Downloading Minecraft",
            "Automatic repair is disabled; existing file differs from expected data: C:/Users/private/client.jar",
        ),
        (
            "Installing Fabric profile",
            "Automatic repair is disabled; existing loader profile differs: C:/Users/private/profile.json",
        ),
        (
            "Preparing Forge installer",
            "Automatic repair is disabled; cannot verify existing installer artifact without a checksum: C:/Users/private/library.jar",
        ),
        (
            "Preparing Java runtime",
            "Automatic repair is disabled; existing Java runtime file differs: C:/Users/private/runtime/bin/java.exe",
        ),
        (
            "Checking Java inventory",
            "Automatic repair is disabled; existing Java inventory is invalid: C:/Users/private/runtime.sha1",
        ),
        (
            "Authenticating with Ely.by",
            "Automatic repair is disabled; existing Ely.by auth library checksum differs: C:/Users/private/authlib.jar",
        ),
        (
            "Preparing legacy resources",
            "Automatic repair is disabled; existing game resource differs: C:/Users/private/resources/sound.ogg",
        ),
    ];
    for (context, detail) in cases {
        let cause = anyhow::anyhow!(detail)
            .context(context)
            .context("Unable to start Minecraft");
        for lang in ["en", "ru"] {
            let message = launch_error_message(lang, &cause);
            assert_eq!(message, i18n::tr(lang, "launch_integrity_blocked"));
            assert!(!message.contains("private"));
            assert!(!message.contains("Automatic repair"));
        }
    }

    for ordinary in [
        "Could not connect to Minecraft downloads",
        "Authentication service unavailable",
        "Java executable is not compatible",
        "Unexpected server message: Automatic repair is disabled;",
    ] {
        let error = anyhow::anyhow!(ordinary);
        assert_eq!(launch_error_message("ru", &error), safe_error(&error));
    }
}

#[test]
fn stale_ready_pack_with_changed_or_missing_mod_never_installs_or_launches() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::new(temp.path().join("data"));
    let source = temp.path().join("local.jar");
    std::fs::write(&source, b"original mod").unwrap();
    let progress = Progress::new();
    let entry = modpacks::create(
        &paths.modpacks,
        &modpacks::Pack {
            name: "Immutable QA".into(),
            game: "1.20.4".into(),
            loader: "fabric".into(),
            version: "0.16.0".into(),
        },
        None,
        &[source],
        None,
        false,
        &progress,
    )
    .unwrap();
    let mod_path = entry.game_dir().join("mods/local.jar");
    let row = Row {
        id: entry.id.clone(),
        label: entry.label(),
        kind: "pack".into(),
        installed: true,
        broken: false,
        java_missing: false,
        java_invalid: false,
        pack: Some(entry),
        duplicate: false,
        readiness: Readiness::Known,
    };
    for changed in [true, false] {
        if changed {
            std::fs::write(&mod_path, b"edited locally").unwrap();
        } else {
            std::fs::remove_file(&mod_path).unwrap();
        }
        let result = run_primary_action(
            Action::Play,
            &progress,
            || -> Result<()> { panic!("Explicit Play may not reinstall components") },
            || verified_launch_target(&paths, &row, Action::Play, &progress),
            |_| panic!("Pack integrity failure must not launch"),
        );
        let error = result.unwrap_err();
        let failed = error
            .downcast_ref::<modpacks::ManagedFileMismatch>()
            .expect("must report the affected existing managed file");
        assert_eq!(failed.relative, "mods/local.jar");
        assert!(!paths.modpacks.join(".runtime").exists());
        if changed {
            assert_eq!(std::fs::read(&mod_path).unwrap(), b"edited locally");
        } else {
            assert!(!mod_path.exists());
        }
    }
}
