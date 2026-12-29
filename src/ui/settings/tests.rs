use super::*;

#[test]
fn general_preferences_cannot_revert_live_player_account() {
    let mut original = Config::default();
    original.profiles.insert("1.20".into(), "shared".into());
    let mut draft = original.clone();
    draft.nickname = "StalePlayer".into();
    draft.account_mode = "offline".into();
    draft.language = "en".into();
    draft.show_snapshots = true;
    draft.profiles.insert("1.20".into(), "separate".into());

    let mut current = original.clone();
    current.nickname = "LivePlayer".into();
    current.account_mode = "ely".into();
    current.last_version = "1.21.4".into();
    current.profiles.insert("1.21.4".into(), "shared".into());

    let merged = merge_preferences(&current, &original, &draft);
    assert_eq!(merged.nickname, "LivePlayer");
    assert_eq!(merged.account_mode, "ely");
    assert_eq!(merged.last_version, "1.21.4");
    assert_eq!(merged.language, "en");
    assert!(merged.show_snapshots);
    assert_eq!(
        merged.profiles.get("1.20").map(String::as_str),
        Some("separate")
    );
    assert_eq!(
        merged.profiles.get("1.21.4").map(String::as_str),
        Some("shared")
    );
}

#[test]
fn root_change_is_saved_once_and_stale_preferences_cannot_revert_it() {
    let original = Config::default();
    let mut draft = original.clone();
    let root = PathBuf::from("D:/Game Library");
    draft.install_root = Some(root.clone());
    let merged = merge_preferences(&original, &original, &draft);
    assert_eq!(merged.install_root.as_deref(), Some(root.as_path()));
    let stale = merge_preferences(&merged, &original, &original);
    assert_eq!(stale.install_root, merged.install_root);
    let reset = merge_preferences(&merged, &merged, &original);
    assert!(reset.install_root.is_none());
}

#[test]
fn modal_rect_is_centered_and_form_actions_stay_visible() {
    for (width, height) in [(900.0, 560.0), (820.0, 405.0)] {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(width, height));
        for lang in ["ru", "en"] {
            for (id, tabs, login, has_error, pending) in [
                ("settings_test", true, false, true, false),
                ("profile_test", false, false, false, false),
                ("login_test", false, true, true, true),
            ] {
                let mut visible_frames = 0;
                for n in 0..4 {
                    let _ = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |ctx| {
                            let mut sizing_pass = true;
                            let mut footer = None;
                            let modal = settings_modal(ctx, id, n == 0, |ui| {
                                sizing_pass = ui.is_sizing_pass();
                                form_header(ui, "FTX".into(), !pending, t(lang, "cancel"));
                                if tabs {
                                    segments(
                                        ui,
                                        t(lang, "launcher_tab"),
                                        t(lang, "game_tab"),
                                        true,
                                    );
                                }
                                body_scroll(
                                    ui,
                                    "layout_test_scroll",
                                    body_budget(height, tabs, login, has_error, pending),
                                    |ui| {
                                        for _ in 0..30 {
                                            ui.label("FTX form row");
                                        }
                                    },
                                );
                                if has_error {
                                    inline_error(ui, "An error message");
                                }
                                if pending {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label("Checking");
                                    });
                                }
                                let footer_top = ui.cursor().top();
                                if login {
                                    sign_in_button(ui, t(lang, "sign_in"), !pending);
                                }
                                form_footer(
                                    ui,
                                    t(lang, "cancel"),
                                    (!login).then(|| t(lang, "save")),
                                    !pending,
                                );
                                let footer_rect = egui::Rect::from_min_max(
                                    egui::pos2(ui.min_rect().left(), footer_top),
                                    ui.min_rect().right_bottom(),
                                );
                                footer = Some((footer_rect, ui.clip_rect()));
                            });
                            // The initial Area measurement is deliberately invisible
                            // (see egui area.rs). The first painted frame must fit.
                            if !sizing_pass && !ctx.will_discard() {
                                visible_frames += 1;
                                let rect = modal.response.rect;
                                assert!(
                                    screen.shrink(8.0).contains_rect(rect),
                                    "{id}: {rect:?} in {screen:?}"
                                );
                                assert!(
                                    rect.center().distance(screen.center()) < 2.0,
                                    "{id}: {rect:?}"
                                );
                                let (footer, clip) = footer.expect("footer geometry");
                                assert!(
                                    rect.contains_rect(footer)
                                        && clip.contains_rect(footer)
                                        && screen.contains_rect(footer),
                                    "{id}: footer {footer:?}, clip {clip:?}"
                                );
                            }
                        },
                    );
                }
                assert!(visible_frames >= 2, "{id} never stabilized");
            }
        }
    }
}

#[test]
fn ely_sign_in_button_paints_centered_label_in_both_languages() {
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 560.0));
    for lang in ["ru", "en"] {
        let label = t(lang, "sign_in");
        for enabled in [true, false] {
            let mut button = egui::Rect::NOTHING;
            let mut output = egui::FullOutput::default();
            for _ in 0..4 {
                output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| {
                        settings_modal(ctx, "login_button_test", false, |ui| {
                            let response = sign_in_button(ui, label.clone(), enabled);
                            // Egui intentionally disables widgets during
                            // its invisible measurement pass.
                            if !ui.is_sizing_pass() {
                                assert_eq!(response.enabled(), enabled);
                            }
                            button = response.rect;
                        });
                    },
                );
            }
            let (painted, clip) =
                painted_text(&output.shapes, &label).expect("the button's native painted label");
            assert!(
                clip.contains_rect(painted),
                "label {painted:?}, clip {clip:?}"
            );
            assert!((button.width() - 430.0).abs() < 1.0, "{button:?}");
            assert!((button.height() - FOOTER_HEIGHT).abs() < 1.0, "{button:?}");
            assert!(
                button.center().distance(painted.center()) < 1.5,
                "{lang}, enabled={enabled}: button {button:?}, label {painted:?}"
            );
        }
    }
}

fn painted_text(
    shapes: &[egui::epaint::ClippedShape],
    text: &str,
) -> Option<(egui::Rect, egui::Rect)> {
    fn find(shape: &egui::Shape, text: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(t) if t.galley.job.text == text => {
                Some(t.galley.rect.translate(t.pos.to_vec2()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, text)),
            _ => None,
        }
    }
    shapes
        .iter()
        .find_map(|s| find(&s.shape, text).map(|r| (r, s.clip_rect)))
}

fn memory_frame(
    ctx: &egui::Context,
    screen: egui::Rect,
    draft: &mut Config,
    limits: crate::config::RamLimits,
    lang: &str,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, egui::Rect) {
    let mut slider = egui::Rect::NOTHING;
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        },
        |ctx| {
            settings_modal(ctx, "memory_layout_test", false, |ui| {
                slider = memory_section(ui, draft, limits, lang).rect;
            });
        },
    );
    (output, slider)
}

#[test]
fn memory_uses_full_width_and_preserves_auto_until_real_slider_edit() {
    // Odd total RAM is intentional; merely drawing must not round it.
    let limits = crate::config::RamLimits::new(Some(15_999));
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 560.0));
    for lang in ["ru", "en"] {
        let mut draft = Config::default();
        draft.ram_auto = true;
        draft.ram_mb = limits.default_mb;
        let original = draft.clone();
        let mut output = egui::FullOutput::default();
        let mut slider = egui::Rect::NOTHING;
        for _ in 0..4 {
            (output, slider) = memory_frame(&ctx, screen, &mut draft, limits, lang, vec![]);
        }
        let name = t(lang, "memory");
        let value = fmt(
            lang,
            "ram_value",
            &[(
                "ram",
                &format!("{} / {}", limits.default_mb, limits.total_mb.unwrap()),
            )],
        );
        let (name_rect, name_clip) = painted_text(&output.shapes, &name).unwrap();
        let (value_rect, value_clip) = painted_text(&output.shapes, &value).unwrap();
        assert!(
            name_clip.contains_rect(name_rect) && value_clip.contains_rect(value_rect),
            "name {name_rect:?} clip {name_clip:?}, value {value_rect:?} clip {value_clip:?}"
        );
        assert!((name_rect.center().y - value_rect.center().y).abs() < 1.5);
        assert!(name_rect.left() < value_rect.left());
        assert!(painted_text(&output.shapes, &t(lang, "ram_auto")).is_none());
        assert!(painted_text(&output.shapes, &t(lang, "ram_reset")).is_none());
        assert!((slider.width() - 430.0).abs() < 2.0, "{slider:?}");
        assert!(slider.top() >= name_rect.bottom());
        assert!((slider.left() - name_rect.left()).abs() < 2.0);
        assert!(
            (slider.right() - value_rect.right()).abs() < 2.0,
            "slider {slider:?}, value {value_rect:?}"
        );
        assert!(draft.ram_auto);
        assert_eq!(draft.ram_mb, limits.default_mb);

        let target = egui::pos2(slider.left() + slider.width() * 0.85, slider.center().y);
        for pressed in [true, false] {
            let _ = memory_frame(
                &ctx,
                screen,
                &mut draft,
                limits,
                lang,
                vec![
                    egui::Event::PointerMoved(target),
                    egui::Event::PointerButton {
                        pos: target,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(
            !draft.ram_auto,
            "explicit slider edit must persist manual mode"
        );
        assert_ne!(draft.ram_mb, limits.default_mb);
        let merged = merge_preferences(&original, &original, &draft);
        assert!(!merged.ram_auto);
        assert_eq!(merged.ram_mb, draft.ram_mb);
        // Opening again must not rewrite an already saved manual value.
        let manual_mb = merged.ram_mb;
        let _ = memory_frame(&ctx, screen, &mut draft, limits, lang, vec![]);
        assert!(!draft.ram_auto);
        assert_eq!(draft.ram_mb, manual_mb);
    }
}

// A no-worker App fixture renders the actual settings State and backend
// model. It never reads the user's library or contacts a service.
fn layout_app(paths: Paths, lang: &str) -> App {
    let row = Row {
        id: "1.20.4".into(),
        label: "1.20.4".into(),
        kind: "release".into(),
        installed: true,
        broken: false,
        java_missing: false,
        java_invalid: false,
        pack: None,
        duplicate: false,
        readiness: Readiness::Known,
    };
    let mut app = crate::ui::test_support::app(paths, lang);
    app.selected = row.id.clone();
    app.rows.push(row);
    app
}

fn game_state(app: &App) -> State {
    let mut state = State::new(app.cfg.clone(), true, false);
    state.checked = Some(state.java_check_key(app));
    state.java_ok = true;
    state.java_label = "C:/Java17/bin/javaw.exe".into();
    state
}

fn assert_visible(shapes: &[egui::epaint::ClippedShape], text: &str, screen: egui::Rect) {
    let (rect, clip) = painted_text(shapes, text).unwrap_or_else(|| panic!("missing {text}"));
    assert!(
        clip.contains_rect(rect) && screen.contains_rect(rect),
        "clipped {text}: {rect:?} clip {clip:?}"
    );
}

#[test]
fn ely_login_form_has_no_remember_checkbox_in_both_languages() {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 560.0));
    for (lang, removed_label) in [
        ("ru", "Запомнить вход на этом ПК"),
        ("en", "Remember me on this PC"),
    ] {
        for needs_code in [false, true] {
            let ctx = egui::Context::default();
            apply_theme(&ctx);
            let dir = tempfile::tempdir().unwrap();
            let mut app = layout_app(Paths::new(dir.path().to_owned()), lang);
            let mut state = State::profile(app.cfg.clone(), true);
            state.needs_code = needs_code;
            let mut output = egui::FullOutput::default();
            for _ in 0..3 {
                output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| assert!(state.show(&mut app, ctx)),
                );
            }
            assert_visible(&output.shapes, &t(lang, "ely_username"), screen);
            assert_visible(&output.shapes, &t(lang, "password"), screen);
            assert_visible(&output.shapes, &t(lang, "sign_in"), screen);
            if needs_code {
                assert_visible(&output.shapes, &t(lang, "auth_code"), screen);
            }
            assert!(painted_text(&output.shapes, removed_label).is_none());
        }
    }
}

#[cfg(windows)]
fn await_config(app: &mut App) {
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while app.config_io.busy() && std::time::Instant::now() < deadline {
        app.poll_config();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!app.config_io.busy());
}

#[cfg(windows)]
fn synthetic_ely_session() -> auth::ElySession {
    serde_json::from_value(serde_json::json!({
        "username": "TestPlayer",
        "uuid": "a01e3843e5213998958af459800e4d11",
        "access_token": "synthetic-access-never-a-real-credential",
        "client_token": "synthetic-client-never-a-real-credential",
    }))
    .unwrap()
}

#[cfg(windows)]
#[test]
fn ely_first_login_is_saved_restored_and_local_logout_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(dir.path().to_owned()), "ru");
    app.session_only = false;
    let ctx = egui::Context::default();
    let mut state = State::profile(app.cfg.clone(), true);
    assert!(auth::load_session(dir.path()).unwrap().is_none());
    // A rejected first attempt does not create a local session or change the mode.
    let mut rejected = State::profile(app.cfg.clone(), true);
    rejected.pending = Some(0);
    rejected.password = "synthetic-wrong-password".into();
    rejected.login_result(
        &mut app,
        &ctx,
        0,
        Err(anyhow::anyhow!("synthetic rejection")),
    );
    assert!(rejected.login);
    assert!(rejected.password.is_empty());
    assert!(app.session.is_none());
    assert!(!app.remembered);
    assert_eq!(app.cfg.account_mode, "offline");
    assert!(auth::load_session(dir.path()).unwrap().is_none());
    // Deliver an artificial successful server response; no real authentication.
    state.pending = Some(1);
    state.password = "synthetic-password-not-a-real-credential".into();
    state.login_result(&mut app, &ctx, 1, Ok(synthetic_ely_session()));
    app.settings = Some(state);
    await_config(&mut app);
    let mut state = app.settings.take().unwrap();
    assert!(state.password.is_empty());
    assert!(!state.login);
    assert!(app.remembered);
    assert_eq!(app.cfg.account_mode, "ely");
    assert_eq!(app.session.as_ref().unwrap().nickname(), "TestPlayer");

    // The exact two inputs used by App::new; no remote catalog worker.
    let startup_config = Config::load(&app.paths).unwrap();
    let restored = auth::load_session(dir.path()).unwrap().unwrap();
    assert_eq!(startup_config.account_mode, "ely");
    assert_eq!(restored.nickname(), "TestPlayer");
    assert_eq!(
        restored.access_token(),
        synthetic_ely_session().access_token()
    );
    let raw = std::fs::read(dir.path().join("config/ely-session.dat")).unwrap();
    for secret in [
        b"synthetic-access-never-a-real-credential".as_slice(),
        b"synthetic-client-never-a-real-credential".as_slice(),
        b"synthetic-password-not-a-real-credential".as_slice(),
    ] {
        assert!(!raw.windows(secret.len()).any(|v| v == secret));
    }

    // A later artificial failed sign-in must not overwrite valid storage.
    let mut failed = State::profile(app.cfg.clone(), true);
    failed.pending = Some(2);
    failed.password = "synthetic-wrong-password".into();
    failed.login_result(
        &mut app,
        &ctx,
        2,
        Err(anyhow::anyhow!("synthetic rejection")),
    );
    assert!(failed.login);
    assert!(failed.password.is_empty());
    assert!(!failed.error.is_empty());
    assert_eq!(app.session.as_ref().unwrap().nickname(), "TestPlayer");
    assert_eq!(
        std::fs::read(dir.path().join("config/ely-session.dat")).unwrap(),
        raw
    );

    // Local half of the real sign-out path; no synthetic token is sent
    // to the external revoke endpoint.
    state.sign_out(&mut app, &ctx);
    await_config(&mut app);
    assert!(app.session.is_none());
    assert!(!app.remembered);
    assert_eq!(Config::load(&app.paths).unwrap().account_mode, "offline");
    assert!(auth::load_session(dir.path()).unwrap().is_none());
}

#[cfg(windows)]
#[test]
fn stale_signout_cannot_remove_another_windows_session() {
    let d = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(d.path().into()), "en");
    app.session_only = false;
    let ctx = egui::Context::default();
    let mut st = State::profile(app.cfg.clone(), true);
    assert!(st.accept_login(&mut app, synthetic_ely_session()));
    await_config(&mut app);
    assert!(app.remembered);
    let newer: auth::ElySession = serde_json::from_value(serde_json::json!({
        "username": "TestPlayer",
        "uuid": "a01e3843e5213998958af459800e4d11",
        "access_token": "synthetic-rotated-access-never-a-real-credential",
        "client_token": "synthetic-client-never-a-real-credential",
    }))
    .unwrap();
    auth::save_session(d.path(), &newer).unwrap();
    st.sign_out(&mut app, &ctx);
    await_config(&mut app);
    assert!(app.remembered);
    assert_eq!(Config::load(&app.paths).unwrap().account_mode, "ely");
    assert!(app.error.is_some());
    assert!(auth::load_session(d.path()).unwrap().as_ref() == Some(&newer));
}

#[cfg(windows)]
#[test]
fn occupied_lock_does_not_block_form_or_claim_save_and_retry_succeeds() {
    let d = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(d.path().into()), "ru");
    app.session_only = false;
    app.cfg.save(&app.paths).unwrap();
    let guard = crate::config::lock_config(&app.paths).unwrap();
    let mut st = State::new(app.cfg.clone(), false, false);
    st.draft.language = "en".into();
    let ctx = egui::Context::default();
    let start = std::time::Instant::now();
    assert!(!st.save(&mut app, &ctx));
    assert!(app.config_io.busy());
    assert!(start.elapsed() < Duration::from_millis(250));
    app.settings = Some(st);
    await_config(&mut app);
    let mut st = app.settings.take().unwrap();
    assert!(!st.error.is_empty());
    assert_eq!(app.cfg.language, "ru");
    assert_eq!(st.draft.language, "en");
    drop(guard);
    assert!(!st.save(&mut app, &ctx));
    app.settings = Some(st);
    await_config(&mut app);
    assert!(app.settings.is_none());
    assert_eq!(Config::load(&app.paths).unwrap().language, "en");
}

#[cfg(windows)]
#[test]
fn ely_storage_failure_does_not_claim_successful_login() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(dir.path().to_owned()), "en");
    app.session_only = false;
    app.cfg.save(&app.paths).unwrap();
    // Force a storage failure without touching any real credentials.
    std::fs::create_dir(dir.path().join("config/ely-session.dat")).unwrap();
    let mut state = State::profile(app.cfg.clone(), true);
    assert!(state.accept_login(&mut app, synthetic_ely_session()));
    app.settings = Some(state);
    await_config(&mut app);
    let state = app.settings.take().unwrap();
    assert!(state.login);
    assert!(!state.error.is_empty());
    assert!(!app.remembered);
    assert!(app.session.is_none());
    assert_eq!(Config::load(&app.paths).unwrap().account_mode, "offline");
}

#[test]
fn settings_first_presented_frame_is_opaque_on_open_reopen_and_remeasure() {
    let ctx = egui::Context::default();
    apply_theme(&ctx);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 560.0));
    let input = || egui::RawInput {
        screen_rect: Some(screen),
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(dir.path().to_owned()), "ru");
    for _ in 0..2 {
        let mut state = game_state(&app);
        state.game_tab = false;
        for transition in 0..4 {
            match transition {
                1 => state.game_tab = true,
                2 => state.java_label = "C:/updated/bin/javaw.exe".into(),
                _ => {}
            }
            let mut passes = 0;
            let out = ctx.run(input(), |ctx| {
                passes += 1;
                app.main_view(ctx);
                assert!(state.show(&mut app, ctx));
            });
            // Only the last pass returned by Context::run is presented.
            // The home and panel share BG: match the framed, centered
            // surface in addition to requiring its title and footer.
            let panel = ctx
                .memory(|m| m.area_rect(egui::Id::new("settings_window")))
                .unwrap();
            assert_visible(&out.shapes, &t("ru", "settings"), screen);
            assert_visible(&out.shapes, &t("ru", "save"), screen);
            assert!(panel.center().distance(screen.center()) < 2.0);
            assert!(
                out.shapes.iter().any(|s| matches!(&s.shape,
                    egui::Shape::Rect(r) if r.fill == BG && r.rect == panel
                )),
                "missing opaque panel on transition {transition}"
            );
            if transition == 3 {
                assert_eq!(passes, 1, "stable state must not keep discarding frames");
            }
        }
        let _ = ctx.run(input(), |ctx| app.main_view(ctx));
    }
}

#[test]
fn game_settings_all_controls_visible_and_no_scrollbar_at_normal_size() {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 560.0));
    for lang in ["ru", "en"] {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut app = layout_app(Paths::new(dir.path().to_owned()), lang);
        let mut state = game_state(&app);
        let mut output = egui::FullOutput::default();
        for _ in 0..4 {
            output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| {
                    assert!(state.show(&mut app, ctx));
                },
            );
        }
        for key in [
            "memory",
            "browse",
            "install_root_label",
            "install_root_pick",
            "install_root_reset",
            "game_folder",
            "open_folder",
            "save",
        ] {
            assert_visible(&output.shapes, &t(lang, key), screen);
        }
        assert!(painted_text(&output.shapes, &t(lang, "java_auto")).is_none());
        assert!(painted_text(&output.shapes, &t(lang, "java_reset_auto")).is_none());
        assert_visible(&output.shapes, "Java", screen);
        assert!(painted_text(&output.shapes, &t(lang, "ram_auto")).is_none());
        let panel = ctx
            .memory(|m| m.area_rect(egui::Id::new("settings_window")))
            .unwrap();
        assert!(screen.shrink(8.0).contains_rect(panel), "{panel:?}");
        assert!(panel.center().distance(screen.center()) < 2.0, "{panel:?}");
        // A painted vertical scrollbar would be a narrow tall rect near
        // the right edge of the body. Ignore panel/button frames and text.
        fn scrollbar_rect(shape: &egui::Shape, body_right: f32) -> bool {
            match shape {
                egui::Shape::Rect(r) => {
                    let rect = r.rect;
                    rect.width() > 0.0
                        && rect.width() <= 14.0
                        && rect.height() > 30.0
                        && rect.right() > body_right - 20.0
                        && rect.right() <= body_right + 1.0
                }
                egui::Shape::Vec(shapes) => shapes.iter().any(|s| scrollbar_rect(s, body_right)),
                _ => false,
            }
        }
        assert!(
            !output
                .shapes
                .iter()
                .any(|s| scrollbar_rect(&s.shape, panel.right() - 21.0))
        );
    }
}

#[test]
fn java_section_is_quiet_in_auto_and_reset_only_for_manual_override() {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 560.0));
    for lang in ["ru", "en"] {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut app = layout_app(Paths::new(dir.path().to_owned()), lang);
        let mut state = game_state(&app);
        let path = "C:/Java17/bin/javaw.exe";
        let sequence_before = app.sequence;
        for (is_manual, pending, ok, details, expected_error) in [
            (false, false, true, path, false),
            (false, false, true, "", false),
            (false, true, false, "", false),
            (false, false, false, "Synthetic Java error", true),
            (true, false, true, path, false),
            (true, true, false, "", false),
            (true, false, false, "Synthetic Java error", true),
        ] {
            state.draft.java_mode = if is_manual { "manual" } else { "auto" }.into();
            state.draft.java_path = if is_manual { path } else { "" }.into();
            // Bypass real system probing; inspect the real dialog with synthetic
            // completed or in-flight status, preserving its actual rendering path.
            state.checked = Some(state.java_check_key(&app));
            state.java_pending = pending;
            state.java_ok = ok;
            state.java_label = details.into();

            let mut output = egui::FullOutput::default();
            for _ in 0..4 {
                output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| assert!(state.show(&mut app, ctx)),
                );
            }
            assert_visible(&output.shapes, "Java", screen);
            assert_visible(&output.shapes, &t(lang, "browse"), screen);
            assert!(painted_text(&output.shapes, &t(lang, "java_auto")).is_none());
            let reset = painted_text(&output.shapes, &t(lang, "java_reset_auto"));
            assert_eq!(reset.is_some(), is_manual);
            if is_manual {
                assert_visible(&output.shapes, &t(lang, "java_reset_auto"), screen);
            }
            for mode in ["settings_java_auto", "settings_java_manual"] {
                let success = format!("{} · {}", t(lang, mode), t(lang, "settings_java_ready"));
                assert!(painted_text(&output.shapes, &success).is_none());
            }
            assert_eq!(
                painted_text(&output.shapes, &t(lang, "java_failed")).is_some(),
                expected_error
            );
            assert!(painted_text(&output.shapes, &t(lang, "java_not_found")).is_none());
            if ok && !details.is_empty() {
                assert_visible(&output.shapes, path, screen);
            }
            if expected_error {
                assert_visible(&output.shapes, details, screen);
            }
            assert_visible(&output.shapes, &t(lang, "save"), screen);
        }
        assert_eq!(
            app.sequence, sequence_before,
            "fixture must not start workers"
        );
    }
}

#[test]
fn small_game_settings_page_down_reaches_folder_without_hiding_footer() {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(820.0, 405.0));
    for lang in ["ru", "en"] {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut app = layout_app(Paths::new(dir.path().to_owned()), lang);
        let mut state = game_state(&app);
        let mut output = egui::FullOutput::default();
        for _ in 0..4 {
            output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| {
                    assert!(state.show(&mut app, ctx));
                },
            );
        }
        assert_visible(&output.shapes, &t(lang, "save"), screen);
        for _ in 0..3 {
            for pressed in [true, false] {
                output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events: vec![egui::Event::Key {
                            key: egui::Key::PageDown,
                            physical_key: Some(egui::Key::PageDown),
                            pressed,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        }],
                        ..Default::default()
                    },
                    |ctx| {
                        assert!(state.show(&mut app, ctx));
                    },
                );
                assert_visible(&output.shapes, &t(lang, "save"), screen);
            }
        }
        assert_visible(&output.shapes, &t(lang, "game_folder"), screen);
        assert_visible(&output.shapes, &t(lang, "open_folder"), screen);
    }
}

#[test]
fn player_account_save_does_not_revert_preferences() {
    let mut draft = Config::default();
    draft.nickname = "MyPlayer".into();
    draft.account_mode = "offline".into();

    let mut current = Config::default();
    current.language = "en".into();
    current.last_version = "1.21.4".into();
    current.account_mode = "ely".into();
    current.show_installed_only = true;
    current.java_mode = "manual".into();
    current.java_path = "chosen-java.exe".into();

    let merged = merge_account(&current, &draft);
    assert_eq!(merged.account_mode, "offline");
    assert_eq!(merged.nickname, "MyPlayer");
    assert_eq!(merged.language, "en");
    assert_eq!(merged.last_version, "1.21.4");
    assert_eq!(merged.java_path, "chosen-java.exe");
    assert!(merged.show_installed_only);
}

#[test]
fn ely_selection_preserves_saved_offline_nickname() {
    let mut current = Config::default();
    current.nickname = "SavedPlayer".into();
    let mut draft = current.clone();
    draft.account_mode = "ely".into();
    draft.nickname.clear();

    let merged = merge_account(&current, &draft);
    assert_eq!(merged.account_mode, "ely");
    assert_eq!(merged.nickname, "SavedPlayer");
}

#[test]
fn profile_and_general_routes_are_distinct() {
    let cfg = Config::default();
    let settings = State::new(cfg.clone(), true, false);
    assert!(!settings.profile_dialog);
    assert!(settings.game_tab);
    assert!(!settings.login);

    let profile = State::profile(cfg.clone(), false);
    assert!(profile.profile_dialog);
    assert!(!profile.login);

    let login = State::profile(cfg.clone(), true);
    assert!(login.profile_dialog);
    assert!(login.login);
    assert_eq!(login.draft.account_mode, "ely");
    assert_eq!(login.original.account_mode, cfg.account_mode);
}

#[test]
fn same_probe_is_coalesced_and_leaving_game_tab_cancels_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(tmp.path().into()), "ru");
    let mut state = State::new(app.cfg.clone(), true, false);
    // A known-invalid explicit choice keeps this test away from system Java.
    state.draft.java_mode = "manual".into();
    state.draft.java_path = tmp.path().join("absent.exe").display().to_string();
    let ctx = egui::Context::default();
    state.check_java(&mut app, &ctx);
    let id = state.java_id;
    let p = state.probe.as_ref().unwrap().clone();
    state.check_java(&mut app, &ctx);
    assert_eq!(id, state.java_id);
    state.game_tab = false;
    state.check_java(&mut app, &ctx);
    assert!(p.check().is_err() && !state.java_pending);
    state.java_result(id, Ok(Some("late".into())));
    assert_ne!(state.java_label, "late");
    state.game_tab = true;
    state.check_java(&mut app, &ctx);
    assert_ne!(id, state.java_id);
    let p = state.probe.as_ref().unwrap().clone();
    drop(state);
    assert!(p.check().is_err());
}

#[test]
fn invalid_library_hint_is_localized_and_preserves_the_previous_choice() {
    for lang in ["ru", "en"] {
        let tmp = tempfile::tempdir().unwrap();
        let app = layout_app(Paths::new(tmp.path().into()), lang);
        let mut state = State::new(app.cfg.clone(), true, false);
        let previous = tmp.path().join("valid library");
        state.choose_root(&app, Some(previous.clone()));
        state.choose_root(&app, Some(tmp.path().join("invalid;library")));
        assert_eq!(state.draft.install_root, Some(previous));
        assert_eq!(state.error, app.tr("classpath_separator"));
        state.choose_root(&app, None);
        assert!(state.error.is_empty() && state.draft.install_root.is_none());
    }
}

#[test]
fn launcher_and_profile_tabs_do_not_start_java_workers() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = layout_app(Paths::new(tmp.path().into()), "ru");
    let ctx = egui::Context::default();
    let sequence = app.sequence;
    app.open_settings(&ctx, false);
    assert_eq!(app.sequence, sequence);
    assert!(!app.settings.as_ref().unwrap().java_pending);
    app.open_profile(&ctx, false);
    assert_eq!(app.sequence, sequence);
}

#[test]
fn ui08_settings_does_not_save_rejected_manual_as_verified() {
    let tmp = tempfile::tempdir().unwrap();
    let bad = tmp.path().join("incomplete/java.exe");
    let good = tmp.path().join("managed/java.exe");
    for resolved in [Some(good.clone()), None, Some(bad.clone())] {
        let cfg = Config {
            java_mode: "manual".into(),
            java_path: bad.display().to_string(),
            ..Config::default()
        };
        let mut state = State::new(cfg, true, false);
        state.java_id = 31;
        state.java_pending = true;
        state.java_result(31, Ok(resolved.clone()));
        assert!(state.java_ok);
        if resolved.as_ref() == Some(&bad) {
            assert_eq!(
                state.draft.java_mode, "manual",
                "preserve a verified selection"
            );
        } else {
            assert_eq!(state.draft.java_mode, "auto");
            assert!(state.draft.java_path.is_empty());
        }
        assert_eq!(
            state.java_label,
            resolved
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
    }
}

#[test]
fn java_check_localizes_strict_integrity_failure() {
    let mut cfg = Config::default();
    cfg.language = "ru".into();
    let mut state = State::new(cfg, true, false);
    state.java_id = 7;
    state.java_pending = true;
    state.java_result(
        7,
        Err(anyhow::anyhow!(
            "Automatic repair is disabled; synthetic internal path"
        )),
    );
    assert!(!state.java_pending);
    assert!(!state.java_ok);
    assert_eq!(state.java_label, t("ru", "launch_integrity_blocked"));
    assert!(!state.java_label.contains("synthetic internal path"));
}
