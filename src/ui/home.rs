//! Reference geometry and quiet visual hierarchy from FTX-main.
//!
//! This module draws controls only. Selection, jobs, launching, settings, and
//! filesystem mutations continue to go through the current App handlers.
mod picker;
use super::*;
use egui::{FontId, Id, Pos2, Rect, Response, Sense, Stroke, WidgetInfo, WidgetType, pos2, vec2};

const ROW_HEIGHT: f32 = 36.0;
const ROW_GAP: f32 = 2.0;
const SEARCH_HEIGHT: f32 = 34.0;
const PICKER_MAX_ROWS: usize = 7;
const PICKER_FRAME_MARGIN: f32 = 11.0; // 10pt inner margin + 1pt border
// The owner's narrower picker is 70% of its old 370pt exterior. Keep
// the frame margin, row height, fonts and search field height unchanged.
const PICKER_OUTER_WIDTH: f32 = 259.0;
const PICKER_SEARCH_GAP: f32 = 9.0;

#[derive(Default)]
pub(super) struct Picker {
    open: bool,
    focus: bool,
    reset: bool,
    remeasure: bool,
    open_rows: usize,
    cursor: usize,
    anchor: Option<(String, f32)>,
    restore_scroll: Option<f32>,
    icons: background::ThumbnailCache,
    #[cfg(test)]
    rendered: PickerRender,
}

#[cfg(test)]
#[derive(Default)]
struct PickerRender {
    sizing_pass: bool,
    count: usize,
    search: Option<Rect>,
    list: Option<Rect>,
    row_rects: Vec<(Rect, Rect)>,
    offset: f32,
}

impl Picker {
    pub(super) fn reset_catalog(&mut self) {
        self.reset = true;
        self.anchor = None;
        self.restore_scroll = None;
        self.icons.reset();
    }
}

pub(super) struct PickerPosition {
    cursor: Option<String>,
    anchor: Option<(String, usize, f32)>,
}

#[derive(Debug)]
struct HomeGeometry {
    title: Pos2,
    version: Rect,
    create: Rect,
    action: Rect,
    account: Rect,
    settings: Rect,
    status: Rect,
    progress: Rect,
}

impl HomeGeometry {
    fn new(screen: Rect) -> Self {
        let c = screen.center();
        let rect = |x, y, w, h| Rect::from_min_size(c + vec2(x, y), vec2(w, h));
        let w = (screen.width() - 48.0).min(630.0);
        Self {
            title: c + vec2(0.0, -65.0),
            version: rect(-140.0, -23.0, 220.0, 42.0),
            create: rect(94.0, -23.0, 46.0, 42.0),
            action: rect(-140.0, 33.0, 280.0, 52.0),
            account: Rect::from_min_size(
                screen.left_bottom() + vec2(24.0, -60.0),
                vec2((screen.width() * 0.5 - 48.0).min(280.0), 40.0),
            ),
            settings: Rect::from_min_size(
                screen.right_bottom() - vec2(66.0, 60.0),
                vec2(46.0, 40.0),
            ),
            status: rect(-w / 2.0, 95.0, w, 42.0),
            progress: Rect::from_center_size(
                screen.center_bottom() - vec2(0.0, 91.0),
                vec2(w, 36.0),
            ),
        }
    }
}

fn picker_width(screen: Rect) -> f32 {
    (PICKER_OUTER_WIDTH - 2.0 * PICKER_FRAME_MARGIN)
        .min(screen.width() - 58.0)
        .max(80.0)
}

fn picker_visible_rows(screen: Rect, count: usize) -> usize {
    // Fit complete rows, with an 8pt minimum outside gap on smaller logical screens.
    let chrome = PICKER_FRAME_MARGIN * 2.0 + SEARCH_HEIGHT + PICKER_SEARCH_GAP + 16.0;
    let fit = ((screen.height() - chrome + ROW_GAP) / (ROW_HEIGHT + ROW_GAP))
        .floor()
        .max(1.0) as usize;
    count.min(PICKER_MAX_ROWS).min(fit)
}

fn picker_height(screen: Rect, count: usize) -> f32 {
    let visible = picker_visible_rows(screen, count);
    if visible == 0 {
        0.0
    } else {
        visible as f32 * (ROW_HEIGHT + ROW_GAP) - ROW_GAP
    }
}
fn at(ui: &mut egui::Ui, id: &'static str, rect: Rect, enabled: bool) -> egui::Ui {
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(rect).layout(
        egui::Layout::centered_and_justified(egui::Direction::TopDown),
    ));
    if !enabled {
        child.disable();
    }
    child
}
/// A text Button sizes itself from glyph metrics and vertical padding; a 24pt
/// '+' thus grew the 42pt slot to 44pt on Windows. Keep hit target, frame and
/// drawn cross tied to the same rectangle instead, including hover/focus.
fn create_button(ui: &mut egui::Ui, rect: Rect, enabled: bool, label: String) -> Response {
    let child = at(ui, "home_create", rect, enabled);
    let response = child.interact(rect, child.id().with("button"), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, &label));
    let visuals = child.style().interact(&response);
    let painter = child.painter();
    let hovered = response.hovered() || response.is_pointer_button_down_on();
    painter.rect(
        rect,
        8,
        if hovered {
            visuals.weak_bg_fill
        } else {
            SURFACE
        },
        if hovered || response.has_focus() {
            visuals.bg_stroke
        } else {
            Stroke::new(1.0_f32, BORDER)
        },
        egui::StrokeKind::Inside,
    );
    let center = rect.center();
    let cross = Stroke::new(1.7_f32, TEXT);
    painter.line_segment([center - vec2(7.0, 0.0), center + vec2(7.0, 0.0)], cross);
    painter.line_segment([center - vec2(0.0, 7.0), center + vec2(0.0, 7.0)], cross);
    response.on_hover_text(label)
}
fn secondary(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.into()).size(15.0).color(TEXT))
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(7)
        .truncate()
}

fn primary_button(label: String, allowed: bool) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label).size(17.0).strong())
        .fill(if allowed { ACCENT } else { BORDER })
        .sense(if allowed {
            Sense::click()
        } else {
            Sense::hover()
        })
        .corner_radius(6)
        .truncate()
}

enum VersionIcon {
    Grass(egui::TextureId),
    Image(egui::TextureId),
}

fn paint_icon(ui: &egui::Ui, rect: Rect, icon: &VersionIcon) {
    match icon {
        VersionIcon::Grass(id) => visuals::paint_grass_icon(ui, rect, *id),
        VersionIcon::Image(id) => {
            ui.painter_at(rect).image(
                *id,
                rect,
                Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }
}

fn paint_version_label(ui: &egui::Ui, rect: Rect, title: &str, icon: Option<&VersionIcon>) {
    let font = FontId::proportional(15.0);
    let title = short_label(
        ui,
        title,
        font.clone(),
        rect.width() - 24.0 - if icon.is_some() { 30.0 } else { 0.0 },
    );
    let text_width = ui.fonts_mut(|f| f.layout_no_wrap(title.clone(), font.clone(), TEXT).size().x);
    let width = text_width + if icon.is_some() { 30.0 } else { 0.0 };
    let x = rect.center().x - width * 0.5;
    if let Some(icon) = icon {
        paint_icon(
            ui,
            Rect::from_center_size(pos2(x + 11.0, rect.center().y), Vec2::splat(22.0)),
            icon,
        );
    }
    ui.painter_at(rect.shrink(3.0)).text(
        pos2(x + if icon.is_some() { 30.0 } else { 0.0 }, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        font,
        TEXT,
    );
}

enum RowMenu {
    OpenFolder(PathBuf),
    AddMods(modpacks::PackEntry),
    Refresh,
    Filter(LibraryFilter),
    ToggleInstalled,
}

impl App {
    fn other_modal(&self) -> bool {
        self.settings.is_some()
            || self.packs.is_some()
            || self.conflict.is_some()
            || self.error.is_some()
            || (self.config_read_only && !self.session_only)
    }

    fn open_picker(&mut self, filter: LibraryFilter) {
        if self.job.is_none() && !self.catalog_loading() {
            self.search.clear();
            self.library_filter = filter;
            // Fix the search anchor at opening without reserving any blank rows.
            self.picker.open_rows = if self.loading_remote {
                PICKER_MAX_ROWS
            } else {
                self.picker_indices().len()
            };
            self.picker.open = true;
            self.picker.focus = true;
            self.picker.reset = true;
            self.picker.remeasure = true;
            self.picker.anchor = None;
            self.picker.restore_scroll = None;
        }
    }

    fn version_icon(
        &mut self,
        ctx: &egui::Context,
        row: &Row,
        _picker: bool,
    ) -> Option<VersionIcon> {
        let Some(pack) = row.pack.as_ref() else {
            return self.grass.as_ref().map(|t| VersionIcon::Grass(t.id()));
        };
        let tex = self.picker.icons.texture(ctx, &pack.folder);
        tex.or_else(|| self.logo.as_ref().map(|t| t.id()))
            .map(VersionIcon::Image)
    }

    fn selection_hint(&self, row: Option<&Row>) -> String {
        let mut hint = row.map_or_else(
            || self.caption(),
            |row| {
                let (status, _) = self.row_status(row);
                format!(
                    "{}\n{} · {}\n{}\n{}",
                    row.label,
                    self.kind_label(row),
                    status,
                    self.tr("version_context_hint"),
                    self.tr("design_refresh"),
                )
            },
        );
        if self.remote_error && !self.catalog_loading() {
            hint.push('\n');
            hint.push_str(&self.tr(if self.remote.is_empty() {
                "catalog_remote_error"
            } else {
                "catalog_cached_error"
            }));
        }
        hint
    }
    fn context_controls(&self, response: &Response, row: Option<&Row>) -> Option<RowMenu> {
        let mut chosen = None;
        response.context_menu(|ui| {
            if let Some(row) = row {
                let folder = self
                    .game_folder(row, &self.cfg)
                    .filter(|p| p.is_dir())
                    .or_else(|| {
                        row.pack
                            .as_ref()
                            .map(|p| p.folder.clone())
                            .filter(|p| p.is_dir())
                    });
                if ui
                    .add_enabled(
                        folder.is_some(),
                        egui::Button::new(self.tr("design_open_folder")),
                    )
                    .clicked()
                {
                    if let Some(path) = folder {
                        chosen = Some(RowMenu::OpenFolder(path));
                    }
                    ui.close();
                }
                if let Some(pack) = row.pack.as_ref().filter(|p| {
                    !row.duplicate
                        && row.readiness == Readiness::Known
                        && !p.broken
                        && p.pack.as_ref().is_some_and(|data| data.loader != "vanilla")
                }) {
                    if ui.button(self.tr("pack_add_mods")).clicked() {
                        chosen = Some(RowMenu::AddMods(pack.clone()));
                        ui.close();
                    }
                }
                ui.separator();
            }
            if ui
                .add_enabled(
                    !self.catalog_scan_active(),
                    egui::Button::new(self.tr("design_refresh")),
                )
                .clicked()
            {
                chosen = Some(RowMenu::Refresh);
                ui.close();
            }
            for (filter, key) in [
                (LibraryFilter::All, "design_all"),
                (LibraryFilter::Versions, "design_versions"),
                (LibraryFilter::Packs, "design_my_packs"),
            ] {
                if ui
                    .selectable_label(
                        self.picker.open && self.library_filter == filter,
                        self.tr(key),
                    )
                    .clicked()
                {
                    chosen = Some(RowMenu::Filter(filter));
                    ui.close();
                }
            }
            let mut checked = self.cfg.show_installed_only;
            if reference_theme::checkbox(ui, &mut checked, self.tr("design_installed_only"))
                .changed()
            {
                chosen = Some(RowMenu::ToggleInstalled);
                ui.close();
            }
        });
        chosen
    }

    fn menu_action(&mut self, ctx: &egui::Context, action: RowMenu) {
        if self.job.is_some() || self.loading_local {
            return;
        }
        match action {
            RowMenu::OpenFolder(path) => {
                if let Err(e) = open_folder(&path, false) {
                    self.error = Some(safe_error(&e));
                    self.picker.open = false;
                }
            }
            RowMenu::AddMods(entry) => {
                self.picker.open = false;
                // Identical target checks, file picker, and background handler
                // as the earlier library context menu. Never run a chosen JAR.
                self.select(entry.id.clone());
                if let Some(files) = rfd::FileDialog::new()
                    .set_title(self.tr("pack_add_mods"))
                    .add_filter("Java", &["jar"])
                    .pick_files()
                    .filter(|f| !f.is_empty())
                {
                    let progress = Progress::new();
                    progress.status(&self.tr("pack_adding_mods"));
                    let root = self.paths.modpacks.clone();
                    self.stop_catalog_scan();
                    self.job = Some(Job {
                        progress: progress.clone(),
                        running: false,
                        cancelling: false,
                        row_id: Some(entry.id.clone()),
                    });
                    self.worker(
                        ctx,
                        || Event::JobDone(None, Err(worker_failed())),
                        move || {
                            Event::JobDone(
                                None,
                                modpacks::add_local_mods(&root, &entry, &files, &progress),
                            )
                        },
                    );
                }
            }
            RowMenu::Refresh => {
                if !self.catalog_scan_active() {
                    self.refresh_catalog(ctx, true);
                }
            }
            RowMenu::Filter(filter) => {
                if self.picker.open {
                    self.library_filter = filter;
                    self.picker.reset = true;
                } else {
                    self.open_picker(filter);
                }
            }
            RowMenu::ToggleInstalled => {
                let mut cfg = self.cfg.clone();
                cfg.show_installed_only = !cfg.show_installed_only;
                self.save(cfg);
                self.picker.reset = true;
            }
        }
    }

    pub(super) fn main_view(&mut self, ctx: &egui::Context) {
        if self.picker.open && (self.other_modal() || self.job.is_some() || self.loading_local) {
            self.picker.open = false;
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG))
            .show(ctx, |ui| self.home(ui, ctx));
        // Modal uses its own backdrop. There is no second manual dimmer.
        if self.picker.open {
            self.show_picker(ctx);
        }
    }

    fn home(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let geometry = HomeGeometry::new(ui.max_rect());
        let modal = self.other_modal() || self.picker.open;
        let idle = self.job.is_none();
        let allow = idle && !modal && !self.catalog_loading();
        let create_allowed = idle && !modal && !self.loading_local;
        let selected = self.current();
        ui.painter().text(
            geometry.title,
            Align2::CENTER_CENTER,
            "FTX",
            FontId::proportional(36.0),
            TEXT,
        );

        let label = self.caption();
        let icon = selected
            .as_ref()
            .and_then(|row| self.version_icon(ctx, row, false));
        let mut version_ui = at(ui, "home_version", geometry.version, allow);
        let version = version_ui.add(secondary(""));
        version.widget_info(|| WidgetInfo::labeled(WidgetType::Button, allow, &label));
        paint_version_label(&version_ui, version.rect, &label, icon.as_ref());
        let mut tip = egui::Tooltip::for_enabled(&version);
        tip.popup = tip
            .popup
            .align(egui::RectAlign::TOP_START)
            .align_alternatives(&[])
            .gap(8.0)
            .width(230.0);
        let _shown = tip.show(|ui| ui.label(self.selection_hint(selected.as_ref())));
        #[cfg(test)]
        if let Some(shown) = _shown {
            ctx.data_mut(|d| d.insert_temp(Id::new("version_hover_bounds"), shown.response.rect));
        }
        if allow {
            let menu = self.context_controls(&version, selected.as_ref());
            if version.clicked() {
                self.open_picker(LibraryFilter::All);
            } else if let Some(action) = menu {
                self.menu_action(ctx, action);
            }
        }

        let plus = create_button(
            ui,
            geometry.create,
            create_allowed,
            self.tr("pack_add_hint"),
        );
        if create_allowed && plus.clicked() {
            self.picker.open = false;
            self.new_pack(ctx);
        }

        let action = self.action();
        let (button, allowed, status, progress) = match &self.job {
            Some(j) if j.running => {
                let (key, status, allowed) = game_close_presentation(j.progress.game_close_state());
                (self.tr(key), allowed, self.tr(status), None)
            }
            Some(j) => {
                let (status, pc) = j.progress.stage_snapshot(&self.cfg.language);
                let key = if j.cancelling { "cancelling" } else { "cancel" };
                (self.tr(key), !j.cancelling, status, pc)
            }
            None => (
                self.tr(action.key()),
                !matches!(action, Action::Check | Action::IntegrityBlocked),
                self.status(),
                None,
            ),
        };
        // Re-evaluate blocking state after the version/new-pack action.
        let modal = self.other_modal() || self.picker.open;
        let response = at(ui, "home_action", geometry.action, !modal && allowed)
            .add(primary_button(button, allowed));
        if !modal && allowed && response.clicked() {
            if idle && action == Action::Choose {
                self.open_picker(LibraryFilter::All);
            } else {
                self.start_primary(ctx);
            }
        }
        if !status.is_empty() {
            if self.job.is_some() {
                ui.place(
                    geometry.progress,
                    egui::Label::new(RichText::new(&status).size(15.0).color(TEXT)).wrap(),
                )
                .on_hover_text(&status);
                if let Some(pc) = progress {
                    // Real preparation progress only; never a fake running-game bar.
                    let rect = Rect::from_center_size(
                        geometry.progress.center() + vec2(0.0, 24.0),
                        vec2(280.0, 4.0),
                    );
                    ui.place(
                        rect,
                        egui::ProgressBar::new(pc as f32 / 100.0)
                            .desired_height(4.0)
                            .fill(ACCENT),
                    );
                }
            } else {
                ui.place(
                    geometry.status,
                    egui::Label::new(RichText::new(&status).size(14.0).color(MUTED)).wrap(),
                )
                .on_hover_text(&status);
            }
        }

        let account = if self.cfg.account_mode == "ely" {
            format!(
                "Ely.by  ·  {}",
                self.session
                    .as_ref()
                    .map(|s| s.nickname().to_owned())
                    .unwrap_or_else(|| self.tr("sign_in_needed"))
            )
        } else {
            format!("{}  ·  {}", self.tr("offline"), self.cfg.nickname)
        };
        let controls_enabled = self.job.is_none() && !self.other_modal() && !self.picker.open;
        let account_enabled = controls_enabled && !self.loading_local;
        let account_ui = at(ui, "home_account", geometry.account, account_enabled);
        let account_response =
            account_ui.interact(geometry.account, Id::new("home_profile"), Sense::click());
        account_response.widget_info(|| {
            WidgetInfo::labeled(
                WidgetType::Button,
                account_enabled,
                format!("{} · {}", self.tr("profile"), account),
            )
        });
        let label = short_label(
            &account_ui,
            &account,
            FontId::proportional(13.0),
            geometry.account.width(),
        );
        let color = if account_response.hovered() || account_response.has_focus() {
            TEXT
        } else {
            MUTED
        };
        account_ui.painter_at(geometry.account).text(
            geometry.account.left_center(),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(13.0),
            color,
        );
        let account_response =
            account_response.on_hover_text(format!("{} — {}", self.tr("profile"), account));
        if account_enabled && account_response.clicked() {
            self.open_profile(ctx, false);
        }

        let response = at(ui, "home_settings", geometry.settings, controls_enabled)
            .add(
                egui::Button::new(RichText::new("⚙").size(24.0).color(MUTED))
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .corner_radius(9),
            )
            .on_hover_text(self.tr("settings"));
        response.widget_info(|| {
            WidgetInfo::labeled(WidgetType::Button, controls_enabled, self.tr("settings"))
        });
        if controls_enabled && response.clicked() {
            self.open_settings(ctx, false);
        }
    }
}

#[cfg(test)]
mod tests;
