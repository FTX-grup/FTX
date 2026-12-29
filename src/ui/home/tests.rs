use super::*;

fn app(rows: Vec<Row>) -> App {
    let mut app = crate::ui::test_support::app(
        Paths::new("headless-fixture".into()),
        &Config::default().language,
    );
    app.selected = rows.first().map(|row| row.id.clone()).unwrap_or_default();
    app.local = rows.clone();
    app.rows = rows;
    app
}

fn run_frame(ctx: &egui::Context, screen: Rect, f: impl FnMut(&egui::Context)) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        f,
    )
}

fn screen() -> Rect {
    Rect::from_min_size(Pos2::ZERO, vec2(900.0, 560.0))
}

#[test]
fn catalog_metadata_inventory_blocks_controls_but_not_settings() {
    fn frame(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen()),
                events,
                ..Default::default()
            },
            |ctx| app.main_view(ctx),
        );
    }
    fn click(app: &mut App, ctx: &egui::Context, target: Rect) {
        let pos = target.center();
        frame(app, ctx, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(
                app,
                ctx,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
    }
    let g = HomeGeometry::new(screen());
    for (local, remote) in [(true, true), (true, false)] {
        let ctx = egui::Context::default();
        let mut app = picker_fixture();
        app.loading_local = local;
        app.loading_remote = remote;
        frame(&mut app, &ctx, vec![]);
        assert_eq!(app.action(), Action::Check);
        assert_eq!(app.caption(), app.tr("versions_loading"));
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen()),
                events: vec![egui::Event::Key {
                    key: egui::Key::F5,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ctx| eframe::App::update(&mut app, ctx, &mut eframe::Frame::_new_kittest()),
        );
        assert_eq!(app.generation, 0, "F5 restarted an in-flight scan");
        for target in [g.version, g.create, g.account, g.action] {
            click(&mut app, &ctx, target);
            assert!(
                !app.picker.open
                    && app.packs.is_none()
                    && app.settings.is_none()
                    && app.job.is_none()
            );
        }
        // Enter on a control that still held focus when a scan started.
        ctx.memory_mut(|m| m.request_focus(Id::new("home_profile")));
        frame(
            &mut app,
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(app.settings.is_none());
        click(&mut app, &ctx, g.settings);
        assert!(app.settings.is_some(), "settings gear must still respond");
    }
}

#[test]
fn f5_is_inert_in_ready_catalog_and_in_temporary_settings_mode() {
    for lang in ["ru", "en"] {
        for temporary in [false, true] {
            let ctx = egui::Context::default();
            let mut app = picker_fixture();
            app.cfg.language = lang.into();
            app.config_read_only = temporary;
            app.session_only = temporary;
            let before = app.generation;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen()),
                    events: vec![egui::Event::Key {
                        key: egui::Key::F5,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ctx| eframe::App::update(&mut app, ctx, &mut eframe::Frame::_new_kittest()),
            );
            assert_eq!(app.generation, before);
            assert_eq!(app.session_only, temporary);
            assert!(!app.tr("session_only").contains("F5"));
            assert!(!app.tr("catalog_local_error").contains("F5"));
        }
    }
}

#[test]
fn config_watch_failure_does_not_overwrite_or_duplicate_existing_error() {
    let mut app = app(vec![]);
    app.session_only = false;
    app.error = Some("Existing error".into());
    app.tx.send(Event::ConfigWatchFailed).unwrap();
    app.tx.send(Event::ConfigWatchFailed).unwrap();
    app.events(&egui::Context::default());
    let warning = app.tr("config_watch_failed");
    let error = app.error.as_deref().unwrap();
    assert!(error.starts_with("Existing error"));
    assert_eq!(error.matches(&warning).count(), 1);
}

#[test]
fn home_drops_are_discarded_before_create_dialog_can_open() {
    let mut app = app(vec![]);
    let ctx = egui::Context::default();
    let input = || egui::RawInput {
        dropped_files: vec![egui::DroppedFile {
            path: Some(PathBuf::from("example.mrpack")),
            ..Default::default()
        }],
        hovered_files: vec![egui::HoveredFile {
            path: Some(PathBuf::from("example.mrpack")),
            ..Default::default()
        }],
        ..Default::default()
    };
    let _ = ctx.run(input(), |ctx| {
        app.restrict_pack_drops(ctx);
        assert!(ctx.input(|i| i.raw.dropped_files.is_empty() && i.raw.hovered_files.is_empty()));
        app.packs = Some(packs::State::new(&app));
        // Opening the modal later in this same pass cannot recover the
        // dropped content that belonged to the Home window.
        assert!(ctx.input(|i| i.raw.dropped_files.is_empty()));
    });
    let _ = ctx.run(input(), |ctx| {
        app.restrict_pack_drops(ctx);
        assert_eq!(ctx.input(|i| i.raw.dropped_files.len()), 1);
        app.error = Some("error".into());
        app.restrict_pack_drops(ctx);
        assert!(ctx.input(|i| i.raw.dropped_files.is_empty()));
    });
}

#[test]
fn actual_controls_unlock_after_metadata_with_pending_pack() {
    let pack = Row {
        id: "pack:fixture".into(),
        label: "Fixture".into(),
        kind: "pack".into(),
        installed: false,
        broken: false,
        java_missing: false,
        java_invalid: false,
        pack: Some(modpacks::PackEntry {
            id: "pack:fixture".into(),
            folder: PathBuf::from("headless-fixture/pack"),
            pack: Some(modpacks::Pack {
                name: "Fixture".into(),
                game: "1.16.5".into(),
                loader: "fabric".into(),
                version: "0.20.1".into(),
            }),
            broken: false,
            problem: None,
        }),
        duplicate: false,
        readiness: Readiness::Pending,
    };
    let mut app = app(vec![pack]);
    app.loading_remote = true;
    app.verification.active = true;
    let ctx = egui::Context::default();
    let g = HomeGeometry::new(screen());
    let click = |app: &mut App, target: Rect| {
        let pos = target.center();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen()),
                events: vec![egui::Event::PointerMoved(pos)],
                ..Default::default()
            },
            |ctx| app.main_view(ctx),
        );
        for pressed in [true, false] {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen()),
                    events: vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ctx| app.main_view(ctx),
            );
        }
    };
    assert_eq!(app.action(), Action::Check);
    click(&mut app, g.action);
    assert!(app.job.is_none());
    click(&mut app, g.version);
    assert!(app.picker.open);
    app.picker.open = false;
    click(&mut app, g.account);
    assert!(app.settings.is_some());
    app.settings = None;
    // No ordinary version rows: the create modal can appear without
    // spawning a network loader request in this headless test.
    click(&mut app, g.create);
    assert!(app.packs.is_some());
    assert!(app.job.is_none());
}

#[test]
fn remote_arrival_preserves_picker_cursor_and_visible_anchor_by_id() {
    let mut app = picker_fixture();
    app.open_picker(LibraryFilter::All);
    app.picker.reset = false;
    app.picker.cursor = 3;
    let cursor_id = app.rows[3].id.clone();
    let anchor_id = app.rows[2].id.clone();
    app.picker.anchor = Some((anchor_id.clone(), 5.0));
    let selected = app.selected.clone();
    let extra = Row::remote(backend::VersionEntry {
        id: "new-version".into(),
        kind: "release".into(),
        ..Default::default()
    });
    app.loading_remote = true;
    app.tx
        .send(Event::Remote(app.generation, Ok((vec![extra], false))))
        .unwrap();
    app.events(&egui::Context::default());
    assert!(app.picker.open);
    assert_eq!(app.selected, selected);
    assert_eq!(
        app.rows[app.picker_indices()[app.picker.cursor]].id,
        cursor_id
    );
    let anchor = app
        .picker_indices()
        .iter()
        .position(|&i| app.rows[i].id == anchor_id)
        .unwrap();
    assert_eq!(
        app.picker.restore_scroll,
        Some(anchor as f32 * (ROW_HEIGHT + ROW_GAP) + 5.0)
    );
}

#[test]
fn unavailable_pack_is_reported_only_after_a_successful_local_scan() {
    let mut app = app(vec![]);
    app.session_only = false;
    app.cfg.last_version = "pack:missing".into();
    for (local, remote) in [(true, true), (false, true), (true, false)] {
        app.loading_local = local;
        app.loading_remote = remote;
        assert!(
            app.status().is_empty(),
            "missing pack while catalog is still loading"
        );
    }
    app.loading_local = false;
    app.loading_remote = false;
    assert_eq!(app.status(), app.tr("pack_missing"));
    app.local_error = true;
    assert_eq!(app.status(), app.tr("catalog_local_error"));
    app.local_error = false;
    // A pack which was verified but is excluded by the installed-only
    // filter still exists: do not claim that the selected pack is absent.
    app.cfg.show_installed_only = true;
    app.local = vec![Row {
        id: "pack:missing".into(),
        label: "Existing".into(),
        kind: "pack".into(),
        installed: false,
        broken: false,
        java_missing: false,
        java_invalid: false,
        pack: Some(modpacks::PackEntry {
            id: "pack:missing".into(),
            folder: PathBuf::from("existing"),
            pack: Some(modpacks::Pack {
                name: "Existing".into(),
                game: "1.16.5".into(),
                loader: "vanilla".into(),
                version: String::new(),
            }),
            broken: false,
            problem: None,
        }),
        duplicate: false,
        readiness: Readiness::Known,
    }];
    app.rerender();
    assert!(app.current().is_none());
    assert!(app.status().is_empty());
}

#[test]
fn inventory_unlocks_picker_before_remote_and_integrity_but_not_play() {
    let mut app = picker_fixture();
    let ctx = egui::Context::default();
    app.loading_local = true;
    app.loading_remote = true;
    app.verification.active = true;
    app.generation = 2;
    let mut local = app.local.clone();
    for row in &mut local {
        row.installed = false;
        row.readiness = Readiness::Pending;
    }
    let selected_id = local[0].id.clone();
    app.tx.send(Event::Remote(1, Ok((vec![], false)))).unwrap();
    app.events(&ctx);
    app.open_picker(LibraryFilter::All);
    assert!(!app.picker.open);
    app.tx.send(Event::Local(2, Ok(local.clone()))).unwrap();
    app.events(&ctx);
    assert!(!app.catalog_loading());
    assert!(app.catalog_scan_active());
    assert_eq!(app.caption(), local[0].label);
    assert_eq!(app.action(), Action::Check);
    app.open_picker(LibraryFilter::All);
    assert!(app.picker.open);
    app.search = "Minecraft".into();
    app.select(local[1].id.clone());
    assert_eq!(*app.verification.priority.lock().unwrap(), local[1].id);
    app.select(selected_id.clone());
    let mut ready = local[0].clone();
    ready.installed = true;
    ready.readiness = Readiness::Known;
    app.tx.send(Event::LocalReady(1, ready.clone())).unwrap();
    app.events(&ctx);
    assert_eq!(app.action(), Action::Check);
    app.tx.send(Event::LocalReady(2, ready)).unwrap();
    app.events(&ctx);
    assert_eq!(app.action(), Action::Play);
    assert_eq!(app.selected, selected_id);
    assert_eq!(app.search, "Minecraft");
    assert!(app.picker.open);
    app.tx
        .send(Event::Remote(2, Err(anyhow::anyhow!("offline"))))
        .unwrap();
    app.events(&ctx);
    assert!(app.remote_error);
    assert_eq!(app.action(), Action::Play);
}

#[test]
fn remote_arriving_first_cannot_expose_install_for_unknown_local_version() {
    let mut app = app(vec![]);
    let ctx = egui::Context::default();
    app.loading_local = true;
    app.loading_remote = true;
    let remote = Row::remote(backend::VersionEntry {
        id: "1.16.5".into(),
        kind: "release".into(),
        ..Default::default()
    });
    app.tx
        .send(Event::Remote(
            app.generation,
            Ok((vec![remote.clone()], false)),
        ))
        .unwrap();
    app.events(&ctx);
    assert_eq!(app.action(), Action::Check);
    assert!(app.rows.is_empty());
    let mut pending = remote;
    pending.readiness = Readiness::Pending;
    app.tx
        .send(Event::Local(app.generation, Ok(vec![pending])))
        .unwrap();
    app.events(&ctx);
    assert!(!app.catalog_loading());
    assert_eq!(app.rows.len(), 1);
    assert_eq!(app.rows[0].action(false), Action::Check);
    let old = app.generation;
    app.verification.active = true;
    let task = app.scan.clone();
    app.stop_catalog_scan();
    assert!(task.check().is_err());
    assert_ne!(app.generation, old);
    app.tx.send(Event::LocalDone(old, Ok(()))).unwrap();
    app.events(&ctx);
    assert_eq!(app.rows[0].readiness, Readiness::Pending);
}

#[test]
fn late_remote_restores_remembered_version_but_not_overrides_explicit_choice() {
    for explicit in [false, true] {
        let mut app = picker_fixture();
        let ctx = egui::Context::default();
        let local = app.local.clone();
        let first = local[0].id.clone();
        app.cfg.last_version = "remembered-remote".into();
        app.loading_local = true;
        app.loading_remote = true;
        app.tx
            .send(Event::Local(app.generation, Ok(local)))
            .unwrap();
        app.events(&ctx);
        if explicit {
            app.select(first.clone());
        }
        let remote = Row::remote(backend::VersionEntry {
            id: "remembered-remote".into(),
            kind: "release".into(),
            ..Default::default()
        });
        app.tx
            .send(Event::Remote(app.generation, Ok((vec![remote], false))))
            .unwrap();
        app.events(&ctx);
        assert_eq!(
            app.selected,
            if explicit {
                first
            } else {
                "remembered-remote".into()
            }
        );
    }
}

#[test]
fn pending_selected_failure_is_terminal_and_filtered_selection_does_not_jump() {
    let mut app = picker_fixture();
    let ctx = egui::Context::default();
    app.cfg.show_installed_only = true;
    let selected = app.selected.clone();
    app.cfg.last_version = selected.clone();
    let index = app.local.iter().position(|r| r.id == selected).unwrap();
    app.local[index].installed = false;
    app.local[index].readiness = Readiness::Pending;
    app.rerender();
    assert_eq!(app.action(), Action::Check);
    let mut bad = app.local[index].clone();
    bad.readiness = Readiness::Known;
    app.tx.send(Event::LocalReady(app.generation, bad)).unwrap();
    app.events(&ctx);
    assert!(
        app.selected.is_empty(),
        "filtered pending selection must not silently jump"
    );
    app.cfg.show_installed_only = false;
    app.rerender();
    app.local[index].readiness = Readiness::Pending;
    app.verification.active = true;
    app.rerender();
    app.tx
        .send(Event::LocalDone(
            app.generation,
            Err(anyhow::anyhow!("worker stopped")),
        ))
        .unwrap();
    app.events(&ctx);
    assert_eq!(app.action(), Action::Retry);
    assert!(!app.catalog_scan_active());
}

#[test]
fn stale_catalog_keeps_rows_available_without_a_bottom_warning() {
    let mut app = app(vec![]);
    app.session_only = false;
    app.loading_remote = true;
    let row = Row::remote(backend::VersionEntry {
        id: "1.20.4".into(),
        kind: "release".into(),
        ..Default::default()
    });
    app.tx
        .send(Event::Remote(app.generation, Ok((vec![row], true))))
        .unwrap();
    app.events(&egui::Context::default());
    assert!(!app.catalog_loading());
    assert!(app.remote_error);
    assert_eq!(app.rows.len(), 1);
    assert_eq!(app.action(), Action::Download);
    assert!(app.status().is_empty());
    assert!(
        app.selection_hint(app.current().as_ref())
            .contains(&app.tr("catalog_cached_error"))
    );
}

#[test]
fn network_failure_only_shows_context_hint_and_retains_retry_or_play() {
    for lang in ["ru", "en"] {
        let ready = Row::remote(backend::VersionEntry {
            id: "1.20.4".into(),
            kind: "release".into(),
            installed: true,
            ..Default::default()
        });
        for local in [vec![], vec![ready.clone()]] {
            let has_local = !local.is_empty();
            let mut app = app(local);
            app.cfg.language = lang.into();
            app.session_only = false;
            app.loading_remote = true;
            app.tx
                .send(Event::Remote(
                    app.generation,
                    Err(anyhow::anyhow!("offline")),
                ))
                .unwrap();
            app.events(&egui::Context::default());
            assert!(app.remote_error);
            assert!(app.status().is_empty());
            assert!(
                app.selection_hint(app.current().as_ref())
                    .contains(&app.tr("catalog_remote_error"))
            );
            if has_local {
                assert_eq!(app.action(), Action::Play);
                assert_eq!(app.caption(), "1.20.4");
            } else {
                assert_eq!(app.action(), Action::Retry);
                assert_eq!(app.caption(), app.tr("versions_unavailable"));
            }
        }
    }
}

#[test]
fn version_hover_never_covers_create_or_primary_action() {
    let mut app = picker_fixture();
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    ctx.style_mut(|s| s.interaction.tooltip_delay = 0.0);
    let g = HomeGeometry::new(screen());
    for i in 0..16 {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen()),
                time: Some(i as f64 * 0.2),
                events: vec![egui::Event::PointerMoved(g.version.center())],
                ..Default::default()
            },
            |ctx| app.main_view(ctx),
        );
    }
    let rect = ctx
        .data(|d| d.get_temp::<Rect>(Id::new("version_hover_bounds")))
        .expect("visible tooltip");
    assert!(screen().contains_rect(rect));
    assert!(
        !rect.intersects(g.action) && !rect.intersects(g.create) && !rect.intersects(g.version)
    );
    assert!(!app.selection_hint(app.current().as_ref()).contains("F5"));
}

#[test]
fn reference_home_geometry_is_exact_and_non_overlapping() {
    let screen = screen();
    let g = HomeGeometry::new(screen);
    assert_eq!(g.title, pos2(450.0, 215.0));
    assert_eq!(
        g.version,
        Rect::from_min_size(pos2(310.0, 257.0), vec2(220.0, 42.0))
    );
    assert_eq!(
        g.create,
        Rect::from_min_size(pos2(544.0, 257.0), vec2(46.0, 42.0))
    );
    assert_eq!(
        g.action,
        Rect::from_min_size(pos2(310.0, 313.0), vec2(280.0, 52.0))
    );
    assert_eq!(
        g.settings,
        Rect::from_min_size(pos2(834.0, 500.0), vec2(46.0, 40.0))
    );
    for r in [
        g.version, g.create, g.action, g.account, g.settings, g.status, g.progress,
    ] {
        assert!(screen.contains_rect(r));
    }
    assert!(!g.version.intersects(g.create));
    assert!(!g.version.intersects(g.action));
    assert!(!g.action.intersects(g.status));
    assert!(!g.progress.intersects(g.account));
    assert!(!g.progress.intersects(g.settings));
    assert_eq!(picker_width(screen), 237.0);
    assert_eq!(picker_height(screen, 30), 264.0);
}

#[test]
fn actual_home_and_picker_render_in_reference_window() {
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    let rows = (0..30)
        .map(|i| Row {
            id: format!("1.20.{i}"),
            label: format!("Minecraft 1.20.{i}"),
            kind: "release".into(),
            installed: i == 0,
            broken: false,
            java_missing: false,
            java_invalid: false,
            pack: None,
            duplicate: false,
            readiness: Readiness::Known,
        })
        .collect();
    let mut app = app(rows);
    let screen = screen();
    let frame = run_frame(&ctx, screen, |ctx| app.main_view(ctx));
    assert!(
        frame
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "FTX"))
    );
    app.open_picker(LibraryFilter::All);
    let mut measured = Rect::NOTHING;
    for _ in 0..3 {
        let _ = run_frame(&ctx, screen, |ctx| {
            measured = app.show_picker(ctx);
        });
    }
    assert!(screen.contains_rect(measured), "{measured:?}");
    assert!(
        (measured.width() - 370.0 * 0.70).abs() <= 2.0,
        "{measured:?}"
    );
    assert!(
        (measured.center() - screen.center()).length() <= 2.0,
        "{measured:?}"
    );
    assert!(
        measured.height() >= 320.0 && measured.height() <= 335.0,
        "{measured:?}"
    );
    assert!(app.picker.open);
    assert!(app.job.is_none());
}

fn picker_fixture() -> App {
    let rows = (0..15)
        .map(|i| Row {
            id: format!("1.20.{i}"),
            label: format!(
                "all {} {} {} Minecraft {i}",
                if i == 0 { "solo" } else { "" },
                if i < 3 { "three" } else { "" },
                if i < 7 { "seven" } else { "" },
            ),
            kind: "release".into(),
            installed: true,
            broken: false,
            java_missing: false,
            java_invalid: false,
            pack: None,
            duplicate: false,
            readiness: Readiness::Known,
        })
        .collect();
    app(rows)
}

#[test]
fn narrow_picker_keeps_text_status_icons_and_full_hover_hint_inside_rows() {
    // This checks actual galley positions and clips in the rendered picker,
    // not only a hardcoded width function. Include the long pack label with
    // a right-hand status alongside normal version numbers in both locales.
    fn pack_row(id: &str, label: &str, duplicate: bool) -> Row {
        Row {
            id: format!("pack:{id}"),
            label: label.into(),
            kind: "pack".into(),
            installed: false,
            broken: false,
            java_missing: false,
            java_invalid: false,
            pack: Some(modpacks::PackEntry {
                id: format!("pack:{id}"),
                folder: PathBuf::from(format!("headless-fixture/{id}")),
                pack: Some(modpacks::Pack {
                    name: label.into(),
                    game: "1.20.4".into(),
                    loader: "fabric".into(),
                    version: "0.20.1".into(),
                }),
                broken: false,
                problem: None,
            }),
            duplicate,
            readiness: Readiness::Known,
        }
    }
    fn text_shapes<'a>(shape: &'a egui::Shape, lines: &mut Vec<&'a egui::epaint::TextShape>) {
        match shape {
            egui::Shape::Text(text) => lines.push(text),
            egui::Shape::Vec(children) => {
                for child in children {
                    text_shapes(child, lines);
                }
            }
            _ => {}
        }
    }
    let long_title = "Vanilla Perfected • Fabric 1.20.4 – An exceptionally long name";
    for lang in ["ru", "en"] {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        ctx.style_mut(|s| s.interaction.tooltip_delay = 0.0);
        let mut vanilla = Row::remote(backend::VersionEntry {
            id: "1.20.4".into(),
            kind: "release".into(),
            ..Default::default()
        });
        vanilla.installed = true;
        let mut app = app(vec![
            vanilla,
            pack_row("long", long_title, false),
            pack_row("short", "Fabric", true),
        ]);
        app.cfg.language = lang.into();
        // Preserve production icon offsets in this headless fixture.
        let icon = ctx.load_texture(
            "picker-fixture-icon",
            egui::ColorImage::filled([2, 2], Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );
        app.grass = Some(icon.clone());
        app.logo = Some(icon);
        app.open_picker(LibraryFilter::All);
        let display = screen();
        let mut frame = egui::FullOutput::default();
        let mut outer = Rect::NOTHING;
        for _ in 0..4 {
            frame = run_frame(&ctx, display, |ctx| outer = app.show_picker(ctx));
        }
        assert!(
            (outer.width() - 370.0 * 0.7).abs() < 1.5,
            "{lang}: {outer:?}"
        );
        assert!((outer.center().x - display.center().x).abs() < 1.0);
        let rows = app.picker.rendered.row_rects.clone();
        assert_eq!(rows.len(), 3);
        let mut texts_by_row = vec![Vec::<(String, Rect)>::new(); rows.len()];
        for shape in &frame.shapes {
            let mut lines = Vec::new();
            text_shapes(&shape.shape, &mut lines);
            for line in lines {
                if line.galley.job.text.is_empty() {
                    continue;
                }
                let rect = line.galley.rect.translate(line.pos.to_vec2());
                if let Some(i) = rows
                    .iter()
                    .position(|(r, _)| (rect.center().y - r.center().y).abs() <= 2.0)
                {
                    let row = rows[i].0;
                    assert!(
                        row.shrink(1.0).contains_rect(rect),
                        "{lang}: '{}' overflows {row:?}, {rect:?}",
                        line.galley.job.text
                    );
                    assert!(
                        shape.clip_rect.expand(0.75).contains_rect(rect),
                        "text clipped"
                    );
                    assert!(
                        rect.left() >= row.left() + 38.0,
                        "{lang}: '{}' overlaps icon: {rect:?} row={row:?}",
                        line.galley.job.text
                    );
                    texts_by_row[i].push((line.galley.job.text.clone(), rect));
                }
            }
        }
        assert_eq!(texts_by_row[0].len(), 1);
        assert_eq!(texts_by_row[0][0].0, "1.20.4");
        for i in [1, 2] {
            assert_eq!(texts_by_row[i].len(), 2, "{lang}: missing title or status");
            texts_by_row[i].sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
            let (title, title_rect) = &texts_by_row[i][0];
            let (status, status_rect) = &texts_by_row[i][1];
            if i == 1 {
                assert!(
                    title.starts_with("Vanilla") && title.ends_with('…'),
                    "{title}"
                );
                assert_eq!(status, &app.tr("design_not_installed"));
            } else {
                assert_eq!(title, "Fabric");
                assert!(!status.is_empty());
                assert!(
                    app.tr("design_attention_required")
                        .starts_with(status.trim_end_matches('…'))
                );
            }
            assert!(
                title_rect.right() + 1.0 < status_rect.left(),
                "{title_rect:?} intersects {status_rect:?}"
            );
        }

        // Production tooltip still supplies the complete long label and status.
        let long_row = rows[1].0;
        let expected = app.selection_hint(Some(&app.rows[1]));
        assert!(
            expected.contains(long_title) && expected.contains(&app.tr("design_not_installed"))
        );
        let mut tooltip_seen = false;
        for i in 1..=18 {
            let out = ctx.run(
                egui::RawInput {
                    screen_rect: Some(display),
                    time: Some(1.0 + i as f64 * 0.2),
                    events: vec![egui::Event::PointerMoved(long_row.center())],
                    ..Default::default()
                },
                |ctx| {
                    app.show_picker(ctx);
                },
            );
            for shape in &out.shapes {
                let mut lines = Vec::new();
                text_shapes(&shape.shape, &mut lines);
                tooltip_seen |= lines.iter().any(|t| {
                    t.galley.job.text.contains(long_title)
                        && t.galley.job.text.contains(&app.tr("design_not_installed"))
                });
            }
            if tooltip_seen {
                break;
            }
        }
        assert!(
            tooltip_seen,
            "{lang}: full row tooltip not shown after narrowing"
        );
    }
}

#[test]
fn version_picker_filters_below_a_stationary_search_field() {
    for (width, height, dpi) in [
        (900.0, 560.0, 1.0),
        (750.0, 480.0, 1.25),
        (600.0, 373.0, 1.5),
    ] {
        for language in ["ru", "en"] {
            let ctx = egui::Context::default();
            apply_theme(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            let mut app = picker_fixture();
            app.cfg.language = language.into();
            app.open_picker(LibraryFilter::All);
            // Change the result count on the same open modal, including
            // growing again after a short/empty search result.
            let mut initial_search_top = None::<f32>;
            for (query, count) in [
                ("all", 15),
                ("solo", 1),
                ("three", 3),
                ("seven", 7),
                ("missing", 0),
                ("all", 15),
                ("solo", 1),
            ] {
                app.search = query.into();
                app.picker.reset = true;
                let mut visible_frames = 0;
                for _ in 0..3 {
                    let mut raw = egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    };
                    raw.viewports
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(dpi);
                    let _ = ctx.run(raw, |ctx| {
                        let outer = app.show_picker(ctx);
                        let render = &app.picker.rendered;
                        if render.sizing_pass || ctx.will_discard() {
                            return;
                        }
                        visible_frames += 1;
                        assert_eq!(render.count, count);
                        assert!((outer.width() - 370.0 * 0.70).abs() <= 1.5, "{language}/{dpi}/{query}: {outer:?}");
                        assert!(screen.shrink(7.0).contains_rect(outer), "{outer:?} in {screen:?}");
                        assert!(
                            (outer.center().x - screen.center().x).abs() < 1.5,
                            "{language}/{dpi}/{query}: {outer:?} not centered"
                        );
                        let field = render.search.expect("search shown above rows");
                        let top = initial_search_top.get_or_insert(field.top());
                        assert!((field.top() - *top).abs() < 1.5, "search moved while filtering: {query}");
                        assert!(outer.contains_rect(field));
                        assert!((field.height() - SEARCH_HEIGHT).abs() < 1.5, "{field:?}");
                        if count == 0 {
                            assert!(render.list.is_none());
                            assert!(render.row_rects.is_empty());
                            assert!(
                                outer.height() < 110.0,
                                "empty result must not retain the old list height: {outer:?}"
                            );
                            return;
                        }
                        let list = render.list.expect("list shown");
                        let expected_rows = picker_visible_rows(screen, count);
                        let list_height = picker_height(screen, count);
                        assert_eq!(expected_rows, count.min(7));
                        assert!((list.height() - list_height).abs() <= 1.5, "{query}: {list:?}");
                        assert!((list.top() - field.bottom() - PICKER_SEARCH_GAP).abs() < 1.5);
                        assert!(
                            (outer.bottom() - list.bottom() - PICKER_FRAME_MARGIN).abs() < 1.5,
                            "{query}: blank tail after last visible row, outer={outer:?}, list={list:?}"
                        );
                        assert!(
                            (field.width() - list.width()).abs() <= 1.5,
                            "hidden scrollbar must reserve no right-hand column"
                        );
                        assert!(list.top() >= field.bottom());
                        assert!(outer.contains_rect(list));
                        assert!(render.offset.abs() < 1.0, "{query}: stale scroll offset");
                        let rows = render.row_rects.iter()
                            .filter(|(r, _)| list.expand(0.75).contains_rect(*r))
                            .collect::<Vec<_>>();
                        assert_eq!(rows.len(), expected_rows, "{query}: {list:?}");
                        for (rect, clip) in rows {
                            assert!((rect.height() - ROW_HEIGHT).abs() < 1.0, "{rect:?}");
                            assert!((rect.width() - list.width()).abs() < 1.5, "row narrower than list");
                            assert!(clip.expand(0.75).contains_rect(*rect), "row clipped: {rect:?} by {clip:?}");
                        }
                    });
                }
                assert!(
                    visible_frames >= 2,
                    "{language}/{dpi}/{query}: picker never stabilized"
                );
            }
        }
    }
}

#[test]
fn hidden_picker_scrollbar_still_allows_wheel_and_keyboard_scrolling() {
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    let mut app = picker_fixture();
    app.open_picker(LibraryFilter::All);
    for _ in 0..3 {
        let _ = run_frame(&ctx, screen(), |ctx| {
            app.show_picker(ctx);
        });
    }
    let list = app.picker.rendered.list.unwrap();
    let width = list.width();
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen()),
            events: vec![
                egui::Event::PointerMoved(list.center()),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -190.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        },
        |ctx| {
            app.show_picker(ctx);
        },
    );
    for _ in 0..4 {
        let _ = run_frame(&ctx, screen(), |ctx| {
            app.show_picker(ctx);
        });
    }
    assert!(
        app.picker.rendered.offset > 0.0,
        "wheel did not scroll the hidden-bar list"
    );
    assert!((app.picker.rendered.list.unwrap().width() - width).abs() < 1.0);
    // Page navigation must scroll the selected row into the viewport, even
    // though no scrollbar is painted and wheel scrolling changed the offset.
    let key_event = || egui::Event::Key {
        key: egui::Key::PageDown,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    for _ in 0..2 {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen()),
                events: vec![key_event()],
                ..Default::default()
            },
            |ctx| {
                app.show_picker(ctx);
            },
        );
    }
    assert_eq!(app.picker.cursor, 10);
    assert!(app.picker.rendered.offset >= 2.0 * (ROW_HEIGHT + ROW_GAP));
    // An Enter selects exactly the highlighted item through the existing
    // persistence/selection handler; the fake App uses session-only config.
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen()),
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ctx| {
            app.show_picker(ctx);
        },
    );
    assert!(!app.picker.open);
    assert_eq!(app.selected, "1.20.10");
}
#[test]
fn painted_create_frame_and_cross_align_with_the_real_version_button() {
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    let mut app = app(vec![]);
    let g = HomeGeometry::new(screen());
    let frame = run_frame(&ctx, screen(), |ctx| app.main_view(ctx));

    fn visit<'a>(shape: &'a egui::Shape, flat: &mut Vec<&'a egui::Shape>) {
        if let egui::Shape::Vec(items) = shape {
            for item in items {
                visit(item, flat);
            }
        } else {
            flat.push(shape);
        }
    }
    let mut shapes = Vec::new();
    for item in &frame.shapes {
        visit(&item.shape, &mut shapes);
    }
    // Measure the emitted frames, not the declared HomeGeometry or
    // allocation request. The earlier 44pt '+' would fail here.
    let actual_button = |expected: Rect| {
        shapes
            .iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r)
                    if (r.rect.center().x - expected.center().x).abs() < 0.5
                        && (r.rect.width() - expected.width()).abs() < 1.5
                        && (30.0..=65.0).contains(&r.rect.height()) =>
                {
                    Some(r.rect)
                }
                _ => None,
            })
            .expect("painted button frame")
    };
    let version = actual_button(g.version);
    let plus = actual_button(g.create);
    assert_eq!(plus, g.create, "actual '+' rectangle");
    assert_eq!(plus.size(), vec2(46.0, 42.0));
    assert!(
        (version.top() - plus.top()).abs() < 0.5,
        "{version:?} ≠ {plus:?}"
    );
    assert!(
        (version.bottom() - plus.bottom()).abs() < 0.5,
        "{version:?} ≠ {plus:?}"
    );
    assert!((version.center().y - plus.center().y).abs() < 0.25);

    let mut arms = Vec::new();
    for shape in shapes {
        if let egui::Shape::LineSegment { points, stroke } = shape {
            if points.iter().all(|p| plus.shrink(3.0).contains(*p)) {
                assert_eq!(stroke.width, 1.7);
                arms.push(*points);
            }
        }
    }
    let c = plus.center();
    assert_eq!(arms.len(), 2, "two visible plus arms");
    assert!(arms.contains(&[c - vec2(7.0, 0.0), c + vec2(7.0, 0.0)]));
    assert!(arms.contains(&[c - vec2(0.0, 7.0), c + vec2(0.0, 7.0)]));
}

#[test]
fn fixed_create_button_retains_keyboard_click_and_exact_hit_target() {
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    let g = HomeGeometry::new(screen());
    let mut id = Id::NULL;
    let _ = run_frame(&ctx, screen(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let r = create_button(ui, g.create, true, "Create or import".into());
            id = r.id;
            assert_eq!(r.rect, g.create);
        });
    });
    ctx.memory_mut(|m| m.request_focus(id));
    let mut clicked = false;
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen()),
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let r = create_button(ui, g.create, true, "Create or import".into());
                assert_eq!(r.rect, g.create);
                clicked |= r.clicked();
            });
        },
    );
    assert!(clicked);
}
#[test]
fn picker_keyboard_selection_respects_search_and_stays_in_bounds() {
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    let rows = (0..15)
        .map(|i| Row {
            id: format!("1.20.{i}"),
            label: format!("Minecraft 1.20.{i}"),
            kind: "release".into(),
            installed: true,
            broken: false,
            java_missing: false,
            java_invalid: false,
            pack: None,
            duplicate: false,
            readiness: Readiness::Known,
        })
        .collect();
    let mut app = app(rows);
    app.open_picker(LibraryFilter::All);
    for _ in 0..3 {
        let _ = run_frame(&ctx, screen(), |ctx| {
            app.show_picker(ctx);
        });
    }
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen()),
            events: vec![key(egui::Key::PageDown)],
            ..Default::default()
        },
        |ctx| {
            app.show_picker(ctx);
        },
    );
    assert_eq!(app.picker.cursor, 5);
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen()),
            events: vec![egui::Event::Text("1.20.3".into())],
            ..Default::default()
        },
        |ctx| {
            app.show_picker(ctx);
        },
    );
    assert_eq!(app.search, "1.20.3");
    assert_eq!(app.picker.cursor, 0);
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen()),
            events: vec![key(egui::Key::Enter)],
            ..Default::default()
        },
        |ctx| {
            app.show_picker(ctx);
        },
    );
    assert!(!app.picker.open);
    assert_eq!(app.selected, "1.20.3");
    let small_screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 360.0));
    assert!(picker_height(small_screen, 30) + SEARCH_HEIGHT + 31.0 < small_screen.height());
}
