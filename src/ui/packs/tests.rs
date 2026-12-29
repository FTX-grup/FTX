use super::import::import_error;
use super::*;

/// A fake App with no workers. Render the actual pack dialog through egui,
/// not a mock dialog or screenshot, and inspect its measured retained area.
use crate::ui::test_support::app as layout_app;

fn text_geometry(
    shapes: &[egui::epaint::ClippedShape],
    text: &str,
) -> Option<(egui::Rect, egui::Rect)> {
    fn find(shape: &egui::Shape, text: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(t) if t.galley.job.text == text => {
                Some(t.galley.rect.translate(t.pos.to_vec2()))
            }
            egui::Shape::Vec(items) => items.iter().find_map(|item| find(item, text)),
            _ => None,
        }
    }
    shapes
        .iter()
        .find_map(|s| find(&s.shape, text).map(|r| (r, s.clip_rect)))
}

fn archive_fixture(path: &Path) -> modpacks::Mrpack {
    use std::{fs::File, io::Write};
    let mut archive = zip::ZipWriter::new(File::create(path).unwrap());
    archive
        .start_file(
            "modrinth.index.json",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    archive.write_all(br#"{"formatVersion":1,"game":"minecraft","name":"Layout QA","dependencies":{"minecraft":"1.20.4","fabric-loader":"0.20.1"},"files":[]}"#).unwrap();
    archive.finish().unwrap();
    modpacks::read_mrpack(path, &Progress::new()).unwrap()
}

// A real create/import worker on isolated storage, without network or a running launcher.
fn submit_test_pack(state: &mut State, app: &mut App) -> Result<modpacks::PackEntry> {
    state.submit(app, &egui::Context::default());
    let Event::PackCreated(id, result) = app
        .rx
        .recv_timeout(std::time::Duration::from_secs(15))
        .expect("pack worker")
    else {
        panic!("unexpected event")
    };
    assert!(state.matches_job(id));
    result
}

#[test]
fn duplicate_name_in_create_and_import_keeps_editable_draft_and_accepts_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = archive_fixture(&tmp.path().join("test.mrpack"));
    for lang in ["ru", "en"] {
        let mut app = layout_app(Paths::new(tmp.path().join(lang)), lang);
        let root = app.paths.modpacks.clone();
        let original = modpacks::create(
            &root,
            &archive.pack,
            None,
            &[],
            None,
            false,
            &Progress::new(),
        )
        .unwrap();
        let original_metadata = std::fs::read(original.folder.join("pack.json")).unwrap();
        for importing in [false, true] {
            let mut state = State::new(&app);
            let duplicate = archive.pack.name.to_uppercase();
            if importing {
                state.archive = Some(archive.clone());
                state.archive_name = duplicate.clone();
            } else {
                state.loader = "vanilla".into();
                state.game = "1.20.4".into();
                state.name = duplicate.clone();
            }
            let err = submit_test_pack(&mut state, &mut app).unwrap_err();
            assert!(err.is::<modpacks::PackNameTaken>());
            state.create_error(err.context("create modpack"), lang);
            assert_eq!(state.error, app.tr("pack_error_name"));
            assert!(!state.busy());
            assert!(state.ready());
            let name = if importing {
                &mut state.archive_name
            } else {
                &mut state.name
            };
            assert_eq!(*name, duplicate);
            *name = if importing { "Imported" } else { "Manual" }.into();
            let expected = name.clone();
            let entry = submit_test_pack(&mut state, &mut app).unwrap();
            assert_eq!(entry.pack.unwrap().name, expected);
        }
        assert_eq!(
            std::fs::read(original.folder.join("pack.json")).unwrap(),
            original_metadata
        );
        assert_eq!(modpacks::list(&root, &Progress::new()).unwrap().len(), 3);
    }
}

#[test]
fn official_spaced_version_can_be_selected_created_and_reloaded_verbatim() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(tmp.path().to_owned()), "en");
    app.cfg.show_snapshots = true;
    let game = "1.14.2 Pre-Release 1";
    app.remote = ["NUL.txt", "../bad", game]
        .into_iter()
        .map(|id| {
            Row::remote(backend::VersionEntry {
                id: id.into(),
                kind: "snapshot".into(),
                installed: false,
                broken: false,
                release_time: String::new(),
            })
        })
        .collect();
    let choices = games(&app);
    assert_eq!(
        choices.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        [game]
    );
    let mut state = State::new(&app);
    assert_eq!(state.game, game);
    state.loader = "vanilla".into();
    assert!(state.ready());
    let saved = submit_test_pack(&mut state, &mut app).unwrap();
    let rows = modpacks::list(&app.paths.modpacks, &Progress::new()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, saved.id);
    assert!(!rows[0].broken);
    assert_eq!(rows[0].pack.as_ref().unwrap().game, game);
}

fn launcher_frame(
    app: &mut App,
    ctx: &egui::Context,
    close: bool,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            Vec2::from(WINDOW_SIZE),
        )),
        events,
        ..Default::default()
    };
    if close {
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
    }
    ctx.run(input, |ctx| {
        eframe::App::update(app, ctx, &mut eframe::Frame::_new_kittest())
    })
}

#[test]
fn native_close_waits_for_correct_pack_worker_and_exits_on_success_or_error() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cases = vec![
        Event::ArchiveReady(7, Ok(archive_fixture(&tmp.path().join("preview.mrpack")))),
        Event::ArchiveReady(7, Err(worker_failed())),
        Event::PackCreated(
            7,
            Ok(modpacks::PackEntry {
                id: "completed".into(),
                folder: tmp.path().into(),
                pack: None,
                broken: false,
                problem: None,
            }),
        ),
        Event::PackCreated(7, Err(worker_failed())),
        Event::PackResolved(Ok("completed".into())),
        Event::PackResolved(Err(worker_failed())),
    ];
    for done in cases.drain(..) {
        let ctx = egui::Context::default();
        let mut app = layout_app(Paths::new(tmp.path().into()), "en");
        let task = Progress::new();
        if matches!(&done, Event::PackResolved(_)) {
            app.job = Some(Job {
                progress: task.clone(),
                running: false,
                cancelling: false,
                row_id: None,
            });
        } else {
            let mut pack = State::new(&app);
            pack.job = Some((7, task.clone()));
            app.packs = Some(pack);
        }
        for _ in 0..2 {
            let out = launcher_frame(&mut app, &ctx, true, vec![]);
            let cmd = &out.viewport_output[&egui::ViewportId::ROOT].commands;
            assert!(cmd.contains(&egui::ViewportCommand::CancelClose));
            assert!(!cmd.contains(&egui::ViewportCommand::Close));
            assert!(app.closing && task.check().is_err());
        }
        app.tx
            .send(Event::ArchiveReady(5, Err(worker_failed())))
            .unwrap();
        let stale = launcher_frame(&mut app, &ctx, false, vec![]);
        assert!(
            !stale.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::Close)
        );
        app.tx.send(done).unwrap();
        let finished = launcher_frame(&mut app, &ctx, false, vec![]);
        assert!(
            finished.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::Close)
        );
        assert!(app.packs.is_none() && app.job.is_none() && app.error.is_none());
        assert_eq!(
            app.generation, 0,
            "do not refresh or start work during shutdown"
        );
    }
}

#[test]
fn escape_and_cancel_button_stop_pack_job_but_do_not_close_launcher() {
    for escape in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let mut app = layout_app(Paths::new(tmp.path().into()), "en");
        let task = Progress::new();
        let mut pack = State::new(&app);
        pack.job = Some((7, task.clone()));
        app.packs = Some(pack);
        let mut out = launcher_frame(&mut app, &ctx, false, vec![]);
        for _ in 0..4 {
            out = launcher_frame(&mut app, &ctx, false, vec![]);
        }
        if escape {
            launcher_frame(
                &mut app,
                &ctx,
                false,
                vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        } else {
            let pos = text_geometry(&out.shapes, &app.tr("cancel"))
                .expect("visible Cancel button")
                .0
                .center();
            for pressed in [true, false] {
                launcher_frame(
                    &mut app,
                    &ctx,
                    false,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
        }
        assert!(task.check().is_err());
        assert!(!app.closing);
        app.tx
            .send(Event::ArchiveReady(7, Err(worker_failed())))
            .unwrap();
        let done = launcher_frame(&mut app, &ctx, false, vec![]);
        assert!(
            !done.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::Close)
        );
        let state = app.packs.as_ref().expect("draft remains open");
        assert!(!state.busy() && state.error.is_empty());
    }
}

#[test]
fn catalog_states_are_contextual_and_preserve_the_draft() {
    for lang in ["ru", "en"] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = layout_app(Paths::new(tmp.path().into()), lang);
        let mut state = State::new(&app);
        state.name = "My pack".into();
        for (loading, failed, key, retry) in [
            (true, false, "versions_loading", false),
            (false, true, "pack_catalog_offline", true),
            (false, false, "versions_empty", false),
        ] {
            let ctx = egui::Context::default();
            apply_theme(&ctx);
            app.loading_remote = loading;
            app.remote_error = failed;
            let mut output = Vec::new();
            for frame in 0..4 {
                if frame == 1 {
                    let (_, id) = ctx
                        .data(|d| {
                            d.get_temp::<(egui::Rect, egui::Id)>(egui::Id::new("pack_game_button"))
                        })
                        .unwrap();
                    egui::Popup::open_id(&ctx, id);
                }
                output = ctx
                    .run(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                Vec2::new(900.0, 560.0),
                            )),
                            ..Default::default()
                        },
                        |ctx| {
                            state.show(&mut app, ctx);
                        },
                    )
                    .shapes;
            }
            assert!(
                text_geometry(&output, &app.tr(key)).is_some(),
                "{lang}/{key}"
            );
            assert_eq!(text_geometry(&output, &app.tr("retry")).is_some(), retry);
            assert!(text_geometry(&output, &app.tr("no_results")).is_none());
            assert_eq!(state.name, "My pack");
        }
    }
}

#[test]
fn reference_pack_dialog_centers_and_fits_all_loader_choices() {
    let temp = tempfile::tempdir().unwrap();
    let mut archive = archive_fixture(&temp.path().join("layout-only.mrpack"));
    // UI-only optional component case. The fixture is never submitted.
    archive.optional_count = 3;
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 560.0));
    for language in ["ru", "en"] {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let mut app = layout_app(Paths::new(temp.path().to_owned()), language);
        let mut state = State::new(&app);
        state.game = "1.20.4".into();
        state.name = "W".repeat(80);
        state.archive_name = "W".repeat(80);
        state.icon.uploaded = true;
        let mut heights = Vec::new();
        for (loader, importing) in [
            ("fabric", false),
            ("fabric", true),
            ("fabric", false),
            ("vanilla", false),
            ("forge", false),
            ("neoforge", false),
            ("quilt", false),
        ] {
            state.loader = loader.into();
            state.version = if loader == "vanilla" {
                String::new()
            } else {
                "0.20.1".into()
            };
            state.archive = importing.then(|| archive.clone());
            let mut shapes = Vec::new();
            for _ in 0..5 {
                shapes = ctx
                    .run(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |ctx| {
                            state.show(&mut app, ctx);
                        },
                    )
                    .shapes;
            }
            let rect = ctx
                .memory(|m| m.area_rect(egui::Id::new("pack_window")))
                .unwrap();
            assert!(
                screen.shrink(12.0).contains_rect(rect),
                "outer frame {language}, loader={loader}, importing={importing}: {rect:?}"
            );
            assert!(
                rect.center().distance(screen.center()) <= 1.0,
                "miscentered: {rect:?}"
            );
            assert!(
                (rect.width() - 472.0).abs() <= 3.0,
                "wrong reference width: {rect:?}"
            );
            if !importing {
                let name = ctx
                    .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("pack_name_field")))
                    .unwrap();
                let (game, _) = ctx
                    .data(|d| {
                        d.get_temp::<(egui::Rect, egui::Id)>(egui::Id::new("pack_game_button"))
                    })
                    .unwrap();
                let (label, _) = text_geometry(&shapes, &app.tr("name")).expect("name label");
                assert!(
                    label.right() < name.left()
                        && (label.center().y - name.center().y).abs() <= 2.0,
                    "name label must be beside the editable field: {label:?}, {name:?}"
                );
                assert!(
                    (game.left() - name.left()).abs() <= 1.0
                        && (game.right() - name.right()).abs() <= 1.0,
                    "form columns mismatch: {name:?} {game:?}"
                );
                assert!(
                    (name.height() - 32.0).abs() <= 1.0
                        && (game.height() - name.height()).abs() <= 1.0
                );
            }
            let footer_label = app.tr("cancel");
            let (footer, footer_clip) =
                text_geometry(&shapes, &footer_label).expect("footer label");
            assert!(
                footer_clip.contains_rect(footer) && rect.contains_rect(footer),
                "clipped footer"
            );
            let action = app.tr(if importing {
                "pack_import_plain"
            } else {
                "pack_create_plain"
            });
            let (cta, cta_clip) = text_geometry(&shapes, &action).expect("primary label");
            assert!(cta_clip.contains_rect(cta) && rect.contains_rect(cta));
            if importing {
                let (change, change_clip) =
                    text_geometry(&shapes, &app.tr("change_file")).expect("change file");
                assert!(change_clip.contains_rect(change) && rect.contains_rect(change));
            }
            let mut body_labels = vec![
                app.tr("pack_icon"),
                app.tr("pack_icon_upload"),
                app.tr("pack_icon_default"),
                app.tr("name"),
            ];
            if importing {
                body_labels.push(app.tr("change_file"));
            } else {
                body_labels.push(app.tr("game_version"));
                body_labels.extend(LOADERS.iter().map(|(_, name)| (*name).to_owned()));
            }
            for label in body_labels {
                let (control, clip) = text_geometry(&shapes, &label)
                    .unwrap_or_else(|| panic!("missing form control {label}"));
                assert!(
                    clip.contains_rect(control) && rect.contains_rect(control),
                    "clipped form control {label}: {control:?}, clip={clip:?}"
                );
            }
            let last_label = if importing {
                app.tr("trusted_packs")
            } else if loader == "vanilla" {
                "Quilt".into()
            } else {
                format!("{}: {}", app.tr("loader_version"), state.version)
            };
            let (control, clip) =
                text_geometry(&shapes, &last_label).expect("last relevant control");
            assert!(
                clip.contains_rect(control),
                "clipped editor control {last_label}: {control:?}, clip={clip:?}"
            );
            // Check the actual final caption (including the loader value,
            // or the import safety hint), not the preceding field.
            let text_gap = footer.top() - control.bottom();
            assert!(
                (0.0..=40.0).contains(&text_gap),
                "excess blank space between editor and footer: {control:?} {footer:?}, gap={text_gap}"
            );
            let (gap, body_height) = ctx
                .data(|data| data.get_temp::<(f32, f32)>(egui::Id::new("pack_footer_gap")))
                .unwrap();
            assert!(
                (8.0..=17.0).contains(&gap),
                "body/footer layout gap: {gap}, body height: {body_height}"
            );
            heights.push(rect.height());
            println!("{language}, loader={loader}, importing={importing}: panel {rect:?}");
        }
        assert!(
            (heights[0] - heights[2]).abs() < 2.0,
            "creation height retained from import: {heights:?}"
        );
    }
}

#[test]
fn game_popup_stays_below_anchor_and_caps_whole_rows() {
    let temp = tempfile::tempdir().unwrap();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 560.0));
    for scale in [1.0, 1.5] {
        for count in [1_usize, 3, 7, 14] {
            let ctx = egui::Context::default();
            apply_theme(&ctx);
            let mut app = layout_app(Paths::new(temp.path().to_owned()), "ru");
            app.remote = (0..count)
                .map(|i| {
                    let id = format!("1.20.{}", i + 1);
                    Row {
                        label: id.clone(),
                        id,
                        kind: "release".into(),
                        installed: false,
                        broken: false,
                        java_missing: false,
                        java_invalid: false,
                        pack: None,
                        duplicate: false,
                        readiness: Readiness::Known,
                    }
                })
                .collect();
            let mut state = State::new(&app);
            state.loader = "vanilla".into();
            state.game = app.remote[0].id.clone();
            let input = |events| {
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                };
                raw.viewports
                    .get_mut(&egui::ViewportId::ROOT)
                    .unwrap()
                    .native_pixels_per_point = Some(scale);
                raw
            };
            for _ in 0..5 {
                let _ = ctx.run(input(vec![]), |ctx| {
                    assert!(state.show(&mut app, ctx));
                });
            }
            let (anchor, popup_id) = ctx
                .data(|d| d.get_temp::<(egui::Rect, egui::Id)>(egui::Id::new("pack_game_button")))
                .unwrap();
            egui::Popup::open_id(&ctx, popup_id);
            for _ in 0..5 {
                let _ = ctx.run(input(vec![]), |ctx| {
                    assert!(state.show(&mut app, ctx));
                });
            }
            let popup_rect = ctx.memory(|m| m.area_rect(popup_id)).unwrap();
            let (list_rect, list_height, rows, width) = ctx
                .data(|d| {
                    d.get_temp::<(egui::Rect, f32, usize, f32)>(egui::Id::new("pack_game_viewport"))
                })
                .unwrap();
            assert!(
                screen.contains_rect(popup_rect)
                    && popup_rect.top() >= anchor.bottom() + GAME_POPUP_GAP - 1.1,
                "scale={scale}, count={count}: anchor={anchor:?}, popup={popup_rect:?}"
            );
            assert!(
                (popup_rect.left() - anchor.left()).abs() < 2.0,
                "popup is offset sideways: {popup_rect:?} {anchor:?}"
            );
            assert_eq!(rows, count.min(game_popup_rows(screen, anchor)));
            assert!((1..=GAME_MAX_ROWS).contains(&rows));
            assert!((list_rect.height() - list_height).abs() < 2.0);
            // Hidden scrollbars leave the complete inner width to rows.
            assert!((list_rect.width() - width).abs() < 2.0);
            if count > rows {
                let key = |key| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                };
                let _ = ctx.run(input(vec![key(egui::Key::PageDown)]), |ctx| {
                    assert!(state.show(&mut app, ctx));
                });
                assert_eq!(state.game_cursor, rows);
                assert!(state.game_scroll > 0.0);
                let _ = ctx.run(input(vec![key(egui::Key::Enter)]), |ctx| {
                    assert!(state.show(&mut app, ctx));
                });
                assert_eq!(state.game, app.remote[rows].id);
            }
            println!(
                "pack game popup scale={scale}, count={count}, rows={rows}, popup={popup_rect:?}"
            );
        }
    }
}

#[test]
fn compact_name_accepts_keyboard_input_without_moving_version_field() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    let mut app = layout_app(Paths::new(temp.path().to_owned()), "ru");
    let mut state = State::new(&app);
    let mut frame = |events| {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(900.0, 560.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                assert!(state.show(&mut app, ctx));
            },
        );
    };
    for _ in 0..4 {
        frame(vec![]);
    }
    let field = || {
        ctx.data(|d| d.get_temp::<egui::Rect>(egui::Id::new("pack_name_field")))
            .unwrap()
    };
    let before = field();
    let pos = before.center();
    let click = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame(vec![egui::Event::PointerMoved(pos), click(true)]);
    frame(vec![click(false)]);
    let typed = "Моя сборка ".repeat(10);
    frame(vec![egui::Event::Text(typed.clone())]);
    assert_eq!(field(), before, "long input expanded the control");
    assert_eq!(state.name, typed.chars().take(80).collect::<String>());
}

fn dropped_file(path: PathBuf) -> egui::DroppedFile {
    egui::DroppedFile {
        path: Some(path),
        ..Default::default()
    }
}

fn pack_drop_frame(
    app: &mut App,
    state: &mut State,
    ctx: &egui::Context,
    files: Vec<egui::DroppedFile>,
) {
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(900.0, 560.0),
            )),
            dropped_files: files,
            ..Default::default()
        },
        |ctx| assert!(state.show(app, ctx)),
    );
    assert!(!output.shapes.is_empty());
}

#[test]
fn dropped_mrpack_must_be_one_native_path_with_the_correct_extension() {
    let file = dropped_file(PathBuf::from("example.MrPaCk"));
    assert_eq!(
        single_mrpack_path(std::slice::from_ref(&file)).as_deref(),
        file.path.as_deref()
    );
    assert!(single_mrpack_path(&[]).is_none());
    assert!(single_mrpack_path(&[file.clone(), file]).is_none());
    assert!(single_mrpack_path(&[dropped_file("example.zip".into())]).is_none());
    assert!(
        single_mrpack_path(&[egui::DroppedFile {
            name: "example.mrpack".into(),
            ..Default::default()
        }])
        .is_none()
    );
}

#[test]
fn dropping_valid_archive_in_pack_dialog_only_reads_preview() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("dropped.mrpack");
    let _ = archive_fixture(&file);
    let mut app = layout_app(Paths::new(temp.path().join("launcher")), "en");
    let mut state = State::new(&app);
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    pack_drop_frame(&mut app, &mut state, &ctx, vec![]);
    pack_drop_frame(&mut app, &mut state, &ctx, vec![dropped_file(file)]);
    assert!(ctx.input(|input| input.raw.dropped_files.is_empty()));
    let (job, _) = state.job.as_ref().expect("one preview worker");
    let job = *job;
    assert!(state.archive.is_none());
    let event = app
        .rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("local archive preview completed");
    match event {
        Event::ArchiveReady(id, result) => {
            assert_eq!(id, job);
            state.archive_result(id, result, "en");
        }
        _ => panic!("drop must not create or download a modpack"),
    }
    assert!(!state.busy());
    assert!(state.archive.is_some());
    assert_eq!(state.archive_name, "Layout QA");
    // This unit test checks drop dispatch only. Never send a synthetic
    // fixture's digest to the live service during the regular test suite.
    assert!(state.auto_digest.take().is_some());
    assert!(state.ready());
    assert!(app.rx.try_recv().is_err());
    assert!(
        !app.paths.modpacks.exists(),
        "preview must not install anything"
    );
    pack_drop_frame(&mut app, &mut state, &ctx, vec![]);
    assert!(!state.busy(), "the drop event is not replayed");
}

#[test]
fn drop_rejects_multiple_files_and_does_not_interrupt_busy_dialog() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(temp.path().join("launcher")), "ru");
    let mut state = State::new(&app);
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    pack_drop_frame(&mut app, &mut state, &ctx, vec![]);
    let file = dropped_file(temp.path().join("a.mrpack"));
    pack_drop_frame(
        &mut app,
        &mut state,
        &ctx,
        vec![file.clone(), dropped_file(temp.path().join("b.mrpack"))],
    );
    assert!(!state.busy());
    assert_eq!(state.error, app.tr("pack_drop_one"));
    assert!(app.rx.try_recv().is_err());

    state.job = Some((42, Progress::new()));
    pack_drop_frame(&mut app, &mut state, &ctx, vec![file]);
    assert!(state.matches_job(42));
    assert!(state.archive.is_none());
    assert!(app.rx.try_recv().is_err());
    assert!(ctx.input(|input| input.raw.dropped_files.is_empty()));
}

#[test]
fn newest_loader_result_and_import_draft_remain_independent() {
    let temp = tempfile::tempdir().unwrap();
    let app = layout_app(Paths::new(temp.path().to_owned()), "en");
    let mut state = State::new(&app);
    state.game = "1.20.4".into();
    state.loader = "quilt".into();
    state.loader_id = 21;
    state.loading = true;
    state.loader_result(20, Ok(vec!["stale".into()]));
    assert!(state.loading);
    assert!(state.version.is_empty());
    state.loader_result(21, Ok(vec!["latest".into(), "older".into()]));
    assert_eq!(state.version, "latest");
    assert!(state.ready());
    state.loader_id = 23;
    state.loader_result(23, Ok(vec![]));
    assert!(
        !state.loader_error,
        "incompatibility is not a network error"
    );
    assert!(!state.ready(), "incompatible selection cannot be created");
    state.loader_result(22, Ok(vec!["stale".into()]));
    assert!(state.version.is_empty());
    state.loader_result(23, Err(anyhow::anyhow!("network")));
    assert!(state.loader_error);
    assert!(!state.ready());
    state.loader_result(23, Ok(vec!["latest".into()]));
    assert!(state.ready());

    let mut uploaded = IconChoice::default();
    uploaded.uploaded = true;
    uploaded.picture.put_pixel(0, 0, Rgba([70, 80, 90, 255]));
    state.icon = uploaded.clone();
    state.job = Some((22, Progress::new()));
    state.archive_result(
        22,
        Ok(archive_fixture(&temp.path().join("import-draft.mrpack"))),
        "en",
    );
    assert!(
        state.auto_digest.is_none(),
        "manual cover must never be replaced by metadata"
    );
    assert_eq!(state.archive.as_ref().unwrap().pack.version, "0.20.1");
    assert!(state.ready());
    state.icon = IconChoice::default();
    state.return_to_create();
    assert!(state.archive.is_none());
    assert!(state.icon.uploaded);
    assert_eq!(state.icon.picture, uploaded.picture);
    assert_eq!(state.loader, "quilt");
    assert_eq!(state.version, "latest");
}

#[test]
fn import_preview_preserves_inflight_manual_cover_and_ignores_cosmetic_failures() {
    let temp = tempfile::tempdir().unwrap();
    let app = layout_app(Paths::new(temp.path().join("launcher")), "en");
    let mut state = State::new(&app);
    let ctx = egui::Context::default();
    let (tx, rx) = std::sync::mpsc::channel();
    state.pending_icon = Some(PendingIcon {
        automatic: false,
        rx,
        cancelled: Default::default(),
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(4),
    });
    state.job = Some((4, Progress::new()));
    state.archive_result(
        4,
        Ok(archive_fixture(&temp.path().join("preview.mrpack"))),
        "en",
    );
    assert!(!state.ready());
    assert!(state.auto_digest.is_none());
    let manual = IconChoice {
        picture: RgbaImage::from_pixel(256, 256, Rgba([42, 8, 3, 255])),
        uploaded: true,
        automatic: false,
    };
    tx.send(Ok(manual.clone())).unwrap();
    state.poll_icon(&app, &ctx);
    assert!(state.ready());
    assert_eq!(state.icon.picture, manual.picture);
    let (tx, rx) = std::sync::mpsc::channel();
    state.pending_icon = Some(PendingIcon {
        automatic: true,
        rx,
        cancelled: Default::default(),
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(4),
    });
    state.error = "Independent issue".into();
    tx.send(Err(anyhow::anyhow!("No cover available"))).unwrap();
    state.poll_icon(&app, &ctx);
    assert_eq!(state.error, "Independent issue");
    assert!(state.ready());
}

#[test]
#[ignore = "requires two official MiniMCPack fixtures and Modrinth network access"]
fn minimcpack_real_import_persists_publisher_cover() {
    let archive_path = PathBuf::from(
        std::env::var_os("FTX_TEST_MODRINTH_ARCHIVE").expect("public .mrpack fixture"),
    );
    let expected_path =
        PathBuf::from(std::env::var_os("FTX_TEST_MODRINTH_COVER").expect("official cover fixture"));
    let temp = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(temp.path().join("launcher")), "en");
    let mut state = State::new(&app);
    let ctx = egui::Context::default();
    let timeout = std::time::Duration::from_secs(90);
    state.begin_archive(&mut app, &ctx, archive_path);
    let Event::ArchiveReady(id, archive) = app.rx.recv_timeout(timeout).unwrap() else {
        panic!("expected archive preview");
    };
    state.archive_result(id, archive, "en");
    assert!(state.auto_digest.is_some());
    state.poll_icon(&app, &ctx);
    assert!(state.ready(), "metadata must not block the import button");
    state.submit(&mut app, &ctx);
    let Event::PackCreated(_, result) = app.rx.recv_timeout(timeout).unwrap() else {
        panic!("expected finished import");
    };
    let entry = result.unwrap();
    assert!(entry.folder.starts_with(&app.paths.modpacks));
    let icon = image::open(entry.folder.join("icon.png"))
        .unwrap()
        .to_rgba8();
    let expected = modpacks::cover::local_icon(&expected_path)
        .unwrap()
        .to_rgba8();
    assert_eq!(icon.dimensions(), expected.dimensions());
    assert!(
        icon == expected,
        "published pixels must match the publisher's cover"
    );
}

#[test]
fn import_error_shows_failed_filename_and_localized_cause_without_private_path() {
    let temp = tempfile::tempdir().unwrap();
    let archive = archive_fixture(&temp.path().join("preview.mrpack"));
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 560.0));
    for lang in ["ru", "en"] {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let mut app = layout_app(Paths::new(temp.path().join(lang)), lang);
        let mut state = State::new(&app);
        state.archive = Some(archive.clone());
        state.archive_name = "Better MC [FORGE] BMC4".into();
        let filename = "aether-redux-2.0.19-1.20.1-neoforge.jar";
        let e = backend::DownloadFailure {
            file: filename.to_owned(),
            cause: anyhow::anyhow!("SHA-512 mismatch").context("private_path/.creating-12345"),
        };
        let error = anyhow::Error::new(e);
        let expected = import_error(lang, &error);
        state.create_error(error, lang);
        assert_eq!(state.error, expected);
        assert!(expected.contains(filename));
        assert!(expected.contains(&t(lang, "pack_error_integrity")));
        assert!(!expected.contains("private_path"));
        assert!(!expected.contains(".creating-"));
        let mut shapes = Vec::new();
        for _ in 0..5 {
            shapes = ctx
                .run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| {
                        assert!(state.show(&mut app, ctx));
                    },
                )
                .shapes;
        }
        let (text, clip) =
            text_geometry(&shapes, &expected).expect("wrapped import error rendered");
        assert!(
            clip.expand(2.0).contains_rect(text),
            "complete error is visible: {text:?}; {clip:?}"
        );
    }
}

#[test]
fn pack_icon_is_a_fixed_purple_cube_unless_uploaded() {
    let default = IconChoice::default();
    let another = IconChoice::default();
    assert!(!default.uploaded);
    assert_eq!(default.picture, another.picture);
    assert_eq!(default.picture.get_pixel(48, 20).0, CUBE_PALETTE[0]);
    assert_eq!(default.picture.get_pixel(20, 54).0, CUBE_PALETTE[1]);
    assert_eq!(default.picture.get_pixel(76, 54).0, CUBE_PALETTE[2]);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("uploaded.png");
    let red = Rgba([210, 30, 50, 255]);
    RgbaImage::from_pixel(96, 96, red).save(&path).unwrap();
    let uploaded = IconChoice::from_path(&path).unwrap();
    assert!(uploaded.uploaded);
    assert_eq!(*uploaded.picture.get_pixel(48, 48), red);
    assert_ne!(uploaded.picture, default.picture);
    assert_eq!(IconChoice::default().picture, default.picture);
}
