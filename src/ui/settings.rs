mod account;
mod form;
mod java_probe;
use super::*;
use form::*;

const SETTINGS_WARNING: Color32 = Color32::from_rgb(251, 192, 137);
const SETTINGS_ERROR: Color32 = Color32::from_rgb(255, 157, 153);
const FOOTER_HEIGHT: f32 = 36.0;
const ERROR_TEXT_HEIGHT: f32 = 48.0;
const FORM_BODY_SPACING: f32 = 6.0;

/// Modal preferences and player accounts have deliberately disjoint ownership.
/// Copy editable general preferences to the current config, not a stale draft.

fn merge_preferences(current: &Config, original: &Config, draft: &Config) -> Config {
    let mut new = current.clone();
    if draft.language != original.language {
        new.language.clone_from(&draft.language);
    }
    if draft.show_snapshots != original.show_snapshots {
        new.show_snapshots = draft.show_snapshots;
    }
    if draft.show_installed_only != original.show_installed_only {
        new.show_installed_only = draft.show_installed_only;
    }
    if draft.java_mode != original.java_mode || draft.java_path != original.java_path {
        new.java_mode.clone_from(&draft.java_mode);
        new.java_path.clone_from(&draft.java_path);
    }
    if draft.ram_auto != original.ram_auto || draft.ram_mb != original.ram_mb {
        new.ram_auto = draft.ram_auto;
        new.ram_mb = draft.ram_mb;
    }
    if draft.install_root != original.install_root {
        new.install_root.clone_from(&draft.install_root);
    }
    // Only the explicitly changed game-folder choice(s) belong to this draft.
    for (version, mode) in &draft.profiles {
        if original.profiles.get(version) != Some(mode) {
            new.profiles.insert(version.clone(), mode.clone());
        }
    }
    new
}

/// Save only account choices; switching to Ely.by never replaces an offline
/// nickname with an unsaved draft (the original launcher preserves it too).
fn merge_account(current: &Config, draft: &Config) -> Config {
    let mut new = current.clone();
    new.account_mode = draft.account_mode.clone();
    if new.account_mode == "offline" {
        new.nickname = draft.nickname.clone();
    }
    new
}

/// Render the effective RAM value without a hidden or visible automatic-mode
/// control. Automatic defaults need not lie on a 512 MB step, so the native
/// slider must not quantize a value simply because a form was opened.
fn effective_ram_mb(draft: &Config, limits: crate::config::RamLimits) -> u32 {
    if draft.ram_auto || draft.ram_mb == 0 {
        limits.default_mb
    } else {
        limits.clamp(draft.ram_mb)
    }
}

fn memory_section(
    ui: &mut egui::Ui,
    draft: &mut Config,
    limits: crate::config::RamLimits,
    lang: &str,
) -> egui::Response {
    let mut mb = effective_ram_mb(draft, limits);
    let val = if let Some(total) = limits.total_mb {
        format!("{mb} / {total}")
    } else {
        mb.to_string()
    };
    let label = ui
        .horizontal(|ui| {
            let name = section_label(ui, t(lang, "memory"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(fmt(lang, "ram_value", &[("ram", &val)]));
            });
            name.id
        })
        .inner;
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().slider_width = ui.available_width();
            reveal_on_focus(
                ui.add_enabled(
                    limits.minimum_mb < limits.maximum_mb,
                    egui::Slider::new(&mut mb, limits.minimum_mb..=limits.maximum_mb)
                        .clamping(egui::SliderClamping::Edits)
                        .step_by(512.0)
                        .show_value(false),
                )
                .labelled_by(label),
            )
        })
        .inner;
    if response.changed() {
        draft.ram_auto = false;
        draft.ram_mb = limits.clamp(mb);
    }
    response
}

#[derive(Clone, PartialEq, Eq)]
struct JavaCheckKey {
    version: String,
    root: PathBuf,
    manual: Option<String>,
}

pub(super) struct State {
    draft: Config,
    original: Config,
    profile_dialog: bool,
    game_tab: bool,
    login: bool,
    login_name: String,
    password: String,
    code: String,
    needs_code: bool,
    pending: Option<u64>,
    java_id: u64,
    java_pending: bool,
    java_ok: bool,
    java_label: String,
    checked: Option<JavaCheckKey>,
    probe: Option<Progress>,
    error: String,
    layout_stamp: Option<egui::Id>,
}
impl State {
    pub(super) fn new(cfg: Config, game_tab: bool, login: bool) -> Self {
        let mut draft = cfg.clone();
        if login {
            draft.account_mode = "ely".into();
        }
        Self {
            draft,
            original: cfg,
            profile_dialog: login,
            game_tab,
            login,
            login_name: String::new(),
            password: String::new(),
            code: String::new(),
            needs_code: false,
            pending: None,
            java_id: 0,
            java_pending: false,
            java_ok: false,
            java_label: String::new(),
            checked: None,
            probe: None,
            error: String::new(),
            layout_stamp: None,
        }
    }
    /// Dedicated player-account dialog. Login opens its existing credential form
    /// directly, and returns to the profile instead of general settings.
    pub(super) fn profile(cfg: Config, login: bool) -> Self {
        let mut state = Self::new(cfg, false, login);
        state.profile_dialog = true;
        state
    }

    fn launcher_page(&mut self, _app: &App, ui: &mut egui::Ui) {
        let lang = self.draft.language.clone();

        section_label(ui, t(&lang, "language"));
        ui.horizontal(|ui| {
            for (code, label) in [("ru", "Русский"), ("en", "English")] {
                if ui
                    .selectable_label(self.draft.language == code, label)
                    .clicked()
                {
                    self.draft.language = code.into();
                }
            }
        });

        ui.separator();
        section_label(ui, t(&lang, "version_list"));
        reference_theme::checkbox(
            ui,
            &mut self.draft.show_snapshots,
            t(&lang, "show_snapshots"),
        );
        reference_theme::checkbox(
            ui,
            &mut self.draft.show_installed_only,
            t(&lang, "show_installed"),
        );
    }

    fn choose_root(&mut self, app: &App, choice: Option<PathBuf>) {
        if crate::paths::check_java_classpath_path(choice.as_deref().unwrap_or(&app.paths.root))
            .is_err()
        {
            self.error = t(&self.draft.language, "classpath_separator");
        } else {
            self.draft.install_root = choice;
            self.error.clear();
        }
    }

    fn game_page(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) {
        // The four distinct sections fit at 560pt without consuming the
        // outer dialog's breathing room or its sticky action footer.
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.spacing_mut().interact_size.y = 28.0;
        ui.spacing_mut().button_padding.y = 5.0;
        let lang = self.draft.language.clone();
        let limits = crate::config::ram_limits();

        memory_section(ui, &mut self.draft, limits, &lang);

        ui.separator();
        // Automatic discovery is normal operation, not a success notification.
        // A missing auto runtime can be installed when preparing Minecraft.
        ui.horizontal(|ui| {
            section_label(ui, "Java");
            if !self.java_pending && !self.java_ok {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let status = t(&lang, "java_failed");
                    ui.add(
                        egui::Label::new(RichText::new(&status).size(13.0).color(SETTINGS_WARNING))
                            .truncate(),
                    )
                    .on_hover_text(status);
                });
            }
        });
        // The existing chooser selects a manual runtime; automatic discovery
        // remains the default. Offer a reset only when an override exists.
        ui.horizontal_wrapped(|ui| {
            if form_control(ui, t(&lang, "browse"), true).clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title(t(&lang, "select_java"))
                    .add_filter("Java", &["exe"])
                    .pick_file()
                {
                    self.draft.java_mode = "manual".into();
                    self.draft.java_path = path.display().to_string();
                    self.check_java(app, ctx);
                }
            }
            if manual(&self.draft).is_some()
                && form_control(ui, t(&lang, "java_reset_auto"), true).clicked()
            {
                self.draft.java_mode = "auto".into();
                self.draft.java_path.clear();
                self.check_java(app, ctx);
            }
        });
        if !self.java_pending && !self.java_label.is_empty() {
            if self.java_ok {
                path_line(ui, &self.java_label);
            } else {
                hint(ui, self.java_label.clone());
            }
        }

        ui.separator();
        let selected = self
            .draft
            .install_root
            .as_deref()
            .unwrap_or(&app.paths.root)
            .to_owned();
        section_label(ui, t(&lang, "install_root_label")).on_hover_text(
            if self.draft.install_root != self.original.install_root {
                t(&lang, "profile_hint")
            } else {
                t(&lang, "install_root_hint")
            },
        );
        path_line(ui, &selected.display().to_string());
        ui.horizontal_wrapped(|ui| {
            let editable = app.job.is_none();
            if form_control(ui, t(&lang, "install_root_pick"), editable).clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title(t(&lang, "install_root_label"))
                    .set_directory(&selected)
                    .pick_folder()
                {
                    self.choose_root(app, Some(path));
                }
            }
            if form_control(
                ui,
                t(&lang, "install_root_reset"),
                editable && self.draft.install_root.is_some(),
            )
            .clicked()
            {
                self.choose_root(app, None);
            }
        });

        ui.separator();
        section_label(ui, t(&lang, "game_folder"));
        // This path is the actual selected game's directory under the saved
        // configuration, never a request to pick shared/separate per version.
        if let Some(path) = app
            .current()
            .as_ref()
            .and_then(|row| app.game_folder(row, &app.cfg))
        {
            path_line(ui, &path.display().to_string());
            if form_control(ui, t(&lang, "open_folder"), path.is_dir()).clicked() {
                if let Err(e) = open_folder(&path, false) {
                    self.error = safe_error(&e);
                }
            }
        } else {
            hint(ui, t(&lang, "profile_unavailable"));
        }
    }

    fn save(&mut self, app: &mut App, _ctx: &egui::Context) -> bool {
        if self.profile_dialog {
            return self.save_profile(app);
        }
        if self.draft.java_path != self.original.java_path
            && manual(&self.draft).is_some()
            && (self.java_pending || !self.java_ok)
        {
            self.error = app.tr("java_invalid");
            self.game_tab = true;
            return false;
        }
        if self.original.install_root != self.draft.install_root
            && crate::paths::check_java_classpath_path(
                self.draft
                    .install_root
                    .as_deref()
                    .unwrap_or(&app.paths.root),
            )
            .is_err()
        {
            self.error = t(&self.draft.language, "classpath_separator");
            self.game_tab = true;
            return false;
        }
        let new = merge_preferences(&app.cfg, &self.original, &self.draft);
        app.submit_config(new, After::Settings, None) && !app.config_io.busy()
    }

    pub(super) fn show(&mut self, app: &mut App, ctx: &egui::Context) -> bool {
        let mut cancelled = false;
        let mut finish = false;
        let lang = if self.profile_dialog {
            app.cfg.language.clone()
        } else {
            self.draft.language.clone()
        };
        self.check_java(app, ctx);

        let (title_key, id) = if self.login {
            ("ely_heading", "settings_ely_window")
        } else if self.profile_dialog {
            ("profile", "player_profile_window")
        } else {
            ("settings", "settings_window")
        };

        // When visible content changes height, remeasure before showing it
        // at the new center rather than drawing it at the previous origin.
        let size = ctx.content_rect().size();
        let layout_stamp = egui::Id::new((
            (
                id,
                &lang,
                self.game_tab,
                &self.draft.account_mode,
                &self.draft.java_mode,
                self.needs_code,
            ),
            (
                self.pending.is_some(),
                &self.error,
                self.java_pending,
                &self.java_label,
            ),
            (
                self.draft.install_root != self.original.install_root,
                size.x.to_bits(),
                size.y.to_bits(),
            ),
        ));
        let remeasure = self.layout_stamp != Some(layout_stamp);
        self.layout_stamp = Some(layout_stamp);
        let game_tab = self.game_tab;
        let visible_error = self.error.clone();

        let modal = settings_modal(ctx, id, remeasure, |ui| {
            if app.config_io.busy() {
                ui.disable();
                ui.label(t(&lang, "config_saving"));
            }
            if form_header(
                ui,
                t(&lang, title_key),
                self.pending.is_none(),
                t(&lang, "cancel"),
            ) {
                cancelled = true;
                return;
            }
            if self.login {
                self.login_ui(app, ctx, ui);
                return;
            }

            if !self.profile_dialog {
                if let Some(game_tab) =
                    segments(ui, t(&lang, "launcher_tab"), t(&lang, "game_tab"), game_tab)
                {
                    self.game_tab = game_tab;
                    self.check_java(app, ctx);
                }
            }
            let body_height = body_budget(
                ctx.content_rect().height(),
                !self.profile_dialog,
                false,
                !visible_error.is_empty(),
                false,
            );
            let scroll_id = if self.profile_dialog {
                "profile_account_scroll"
            } else if game_tab {
                "game_settings_scroll"
            } else {
                "launcher_settings_scroll"
            };
            body_scroll(ui, scroll_id, body_height, |ui| {
                if self.profile_dialog {
                    self.profile_page(app, ctx, ui);
                } else if game_tab {
                    self.game_page(app, ctx, ui);
                } else {
                    self.launcher_page(app, ui);
                }
            });
            inline_error(ui, &visible_error);
            let (cancel, save) = form_footer(ui, t(&lang, "cancel"), Some(t(&lang, "save")), true);
            cancelled |= cancel;
            if save {
                finish = self.save(app, ctx);
            }
        });

        if self.pending.is_some() || app.config_io.busy() {
            return true;
        }
        if cancelled || modal.should_close() {
            self.password.clear();
            self.code.clear();
            return false;
        }
        !finish
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.cancel_probe();
    }
}

#[cfg(test)]
mod tests;
