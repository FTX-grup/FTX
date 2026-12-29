//! Account selection, sign-in, sign-out and profile-only persistence.
use super::*;

impl State {
    pub(super) fn sign_in(&mut self, app: &mut App, ctx: &egui::Context) {
        if self.pending.is_some() {
            return;
        }
        if cfg!(windows) && app.session_only {
            self.error = app.tr("ely_persist_login_failed");
            return;
        }
        if self.login_name.trim().is_empty() || self.password.is_empty() {
            self.error = app.tr("credentials_missing");
            return;
        }
        if self.needs_code
            && (self.code.len() != 6 || !self.code.bytes().all(|c| c.is_ascii_digit()))
        {
            self.error = app.tr("ely_digits");
            return;
        }
        let id = app.next();
        self.pending = Some(id);
        self.error.clear();
        let name = self.login_name.clone();
        let password = self.password.clone();
        let code = self.code.clone();
        app.worker(
            ctx,
            move || Event::Login(id, Err(worker_failed())),
            move || {
                Event::Login(
                    id,
                    auth::authenticate(
                        &name,
                        &password,
                        (!code.is_empty()).then_some(code.as_str()),
                    ),
                )
            },
        );
    }
    pub(in crate::ui) fn login_result(
        &mut self,
        app: &mut App,
        ctx: &egui::Context,
        id: u64,
        result: Result<auth::ElySession>,
    ) {
        if self.pending != Some(id) {
            if let Ok(s) = result {
                app.worker(
                    ctx,
                    || Event::Logout(Err(worker_failed())),
                    move || Event::Logout(auth::invalidate(&s)),
                );
            }
            return;
        }
        self.pending = None;
        self.code.clear();
        match result {
            Err(e) if e.downcast_ref::<auth::TwoFactorRequired>().is_some() => {
                self.needs_code = true;
                self.error = app.tr("ely_two_factor");
            }
            Err(e) => {
                self.error = app.tr(match e.downcast_ref::<auth::LoginFailure>() {
                    Some(auth::LoginFailure::Credentials) => "ely_credentials",
                    Some(auth::LoginFailure::Timeout) => "ely_timeout",
                    Some(auth::LoginFailure::Network) => "ely_network",
                    Some(auth::LoginFailure::RateLimited) => "ely_rate_limited",
                    _ => "ely_service_unavailable",
                });
                self.password.clear();
            }
            Ok(s) => {
                self.password.clear();
                if !self.accept_login(app, s.clone()) {
                    app.revoke(ctx, s);
                }
            }
        }
    }

    pub(super) fn accept_login(&mut self, app: &mut App, s: auth::ElySession) -> bool {
        if cfg!(windows) && app.session_only {
            self.error = app.tr("ely_persist_login_failed");
            return false;
        }
        let mut cfg = app.cfg.clone();
        cfg.account_mode = "ely".into();
        let expected = app.session.clone().filter(|_| app.remembered);
        app.submit_config(cfg, After::Login(s), expected)
    }

    pub(in crate::ui) fn account_committed(&mut self, signed_in: bool) {
        let mode = if signed_in { "ely" } else { "offline" };
        self.original.account_mode = mode.into();
        self.draft.account_mode = mode.into();
        self.login = false;
        self.error.clear();
    }

    pub(in crate::ui) fn save_error(&mut self, text: String) {
        self.error = text;
    }

    pub(super) fn sign_out(&mut self, app: &mut App, _ctx: &egui::Context) {
        let mut cfg = app.cfg.clone();
        cfg.account_mode = "offline".into();
        let expected = app.session.clone().filter(|_| app.remembered);
        app.submit_config(cfg, After::Logout, expected);
    }
    pub(super) fn login_form(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, lang: &str) {
        ui.add_enabled_ui(self.pending.is_none(), |ui| {
            if field(
                ui,
                t(lang, "ely_username"),
                egui::TextEdit::singleline(&mut self.login_name),
            )
            .changed()
            {
                self.needs_code = false;
                self.code.clear();
                self.error.clear();
            }
            ui.add_space(4.0);
            field(
                ui,
                t(lang, "password"),
                egui::TextEdit::singleline(&mut self.password).password(true),
            );
            if self.needs_code {
                ui.add_space(4.0);
                field(
                    ui,
                    t(lang, "auth_code"),
                    egui::TextEdit::singleline(&mut self.code),
                );
            }
            if ui.link(t(lang, "register")).clicked() {
                ctx.open_url(egui::OpenUrl::new_tab("https://account.ely.by/register"));
            }
        });
    }

    pub(super) fn login_ui(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) {
        let lang = app.cfg.language.clone();
        let body_height = body_budget(
            ctx.content_rect().height(),
            false,
            true,
            !self.error.is_empty(),
            self.pending.is_some(),
        );
        body_scroll(ui, "ely_login_scroll", body_height, |ui| {
            hint(ui, t(&lang, "ely_description"));
            self.login_form(ctx, ui, &lang);
            hint(ui, t(&lang, "login_immediate"));
        });
        inline_error(ui, &self.error);
        if self.pending.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                hint(ui, t(&lang, "signing_in"));
            });
        }

        let enabled = self.pending.is_none();
        // As in the reference, sign-in spans the form; Back is a quiet,
        // separate action. Keep both outside the scroll body.
        let login_click = sign_in_button(ui, t(&lang, "sign_in"), enabled).clicked();
        let (go_back, _) = form_footer(ui, t(&lang, "back_arrow"), None, enabled);
        if go_back {
            self.login = false;
            self.password.clear();
            self.code.clear();
            self.error.clear();
        } else if enabled && (login_click || ui.input(|i| i.key_pressed(egui::Key::Enter))) {
            self.sign_in(app, ctx);
        }
    }

    pub(super) fn profile_page(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) {
        let lang = app.cfg.language.clone();

        let mode_at_frame_start = self.draft.account_mode.clone();
        hint(ui, t(&lang, "profile_account_hint"));
        ui.horizontal(|ui| {
            for (mode, label) in [("offline", t(&lang, "offline")), ("ely", "Ely.by".into())] {
                if ui
                    .selectable_label(self.draft.account_mode == mode, label)
                    .clicked()
                {
                    self.draft.account_mode = mode.into();
                }
            }
        });
        ui.separator();
        if mode_at_frame_start == "ely" {
            if let Some(session) = &app.session {
                ui.add(
                    egui::Label::new(RichText::new(format!("Ely.by  ·  {}", session.nickname())))
                        .truncate(),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui.add(form_button(t(&lang, "sign_out"), false)).clicked() {
                        self.sign_out(app, ctx);
                    }
                    if ui.link(t(&lang, "skins")).clicked() {
                        ctx.open_url(egui::OpenUrl::new_tab("https://ely.by/skins"));
                    }
                });
            } else if ui.add(form_button(t(&lang, "use_ely"), false)).clicked() {
                self.login = true;
                self.error.clear();
            }
            hint(ui, t(&lang, "login_immediate"));
        } else {
            field(
                ui,
                t(&lang, "nickname"),
                egui::TextEdit::singleline(&mut self.draft.nickname).char_limit(16),
            );
        }
    }

    pub(super) fn save_profile(&mut self, app: &mut App) -> bool {
        if self.draft.account_mode == "ely"
            && app.session.is_none()
            && app.cfg.account_mode != "ely"
        {
            self.login = true;
            self.error.clear();
            return false;
        }
        if self.draft.account_mode == "offline"
            && Config::validate_nickname(&self.draft.nickname).is_err()
        {
            self.error = app.tr("invalid_nickname");
            return false;
        }
        let mut new = merge_account(&app.cfg, &self.draft);
        if self.draft.account_mode == self.original.account_mode {
            new.account_mode.clone_from(&app.cfg.account_mode);
        }
        if self.draft.nickname == self.original.nickname {
            new.nickname.clone_from(&app.cfg.nickname);
        }
        app.submit_config(new, After::Settings, None) && !app.config_io.busy()
    }
}
