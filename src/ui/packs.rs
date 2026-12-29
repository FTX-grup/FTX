mod import;
mod versions;
use super::*;
use image::{Rgba, RgbaImage};
const LOADERS: [(&str, &str); 5] = [
    ("vanilla", "Vanilla"),
    ("fabric", "Fabric"),
    ("forge", "Forge"),
    ("neoforge", "NeoForge"),
    ("quilt", "Quilt"),
];
const CUBE_PALETTE: [[u8; 4]; 3] = [
    [196, 181, 253, 255],
    [139, 92, 246, 255],
    [91, 33, 182, 255],
];

fn polygon(img: &mut RgbaImage, pts: &[(i32, i32)], color: [u8; 4]) {
    for y in 0..img.height() as i32 {
        for x in 0..img.width() as i32 {
            let mut sign = 0;
            let mut inside = true;
            for i in 0..pts.len() {
                let (ax, ay) = pts[i];
                let (bx, by) = pts[(i + 1) % pts.len()];
                let edge = (bx - ax) * (y - ay) - (by - ay) * (x - ax);
                if edge != 0 {
                    if sign == 0 {
                        sign = edge.signum();
                    } else if sign != edge.signum() {
                        inside = false;
                        break;
                    }
                }
            }
            if inside {
                img.put_pixel(x as u32, y as u32, Rgba(color));
            }
        }
    }
}
fn cube() -> RgbaImage {
    let mut img = RgbaImage::from_pixel(96, 96, Rgba([0, 0, 0, 0]));
    let p = CUBE_PALETTE;
    polygon(&mut img, &[(8, 27), (48, 8), (88, 27), (48, 47)], p[0]);
    polygon(&mut img, &[(8, 27), (48, 47), (48, 88), (8, 65)], p[1]);
    polygon(&mut img, &[(48, 47), (88, 27), (88, 65), (48, 88)], p[2]);
    img
}

// Keep expensive local/remote decodes off egui and bound both the inflight work
// and its queue. A closed/replaced dialog cancels queued work and discards stale replies.
type IconWork = Box<dyn FnOnce() + Send + 'static>;
fn icon_queue() -> Option<&'static std::sync::mpsc::SyncSender<IconWork>> {
    static QUEUE: std::sync::OnceLock<Option<std::sync::mpsc::SyncSender<IconWork>>> =
        std::sync::OnceLock::new();
    QUEUE
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel::<IconWork>(2);
            std::thread::Builder::new()
                .name("ftx-pack-icons".into())
                .spawn(move || {
                    for task in rx {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
                    }
                })
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}

struct PendingIcon {
    automatic: bool,
    rx: std::sync::mpsc::Receiver<Result<IconChoice>>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    deadline: std::time::Instant,
}
impl PendingIcon {
    fn new(
        ctx: &egui::Context,
        automatic: bool,
        work: impl FnOnce() -> Result<IconChoice> + Send + 'static,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = cancelled.clone();
        let paint = ctx.clone();
        let deadline = std::time::Instant::now() + modpacks::cover::LOOKUP_BUDGET;
        let work: IconWork = Box::new(move || {
            if flag.load(std::sync::atomic::Ordering::Acquire)
                || (automatic && std::time::Instant::now() >= deadline)
            {
                drop(tx);
                paint.request_repaint();
                return;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Icon worker stopped")));
            let _ = tx.send(result);
            paint.request_repaint();
        });
        if let Some(queue) = icon_queue() {
            let _ = queue.try_send(work);
        }
        ctx.request_repaint();
        Self {
            automatic,
            rx,
            cancelled,
            deadline,
        }
    }

    // Called only by the import worker, after downloads/extraction finished.
    // Optional metadata cannot make installation fail or block the UI.
    fn finish(&self) -> Option<IconChoice> {
        let left = self
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        self.rx.recv_timeout(left).ok().and_then(Result::ok)
    }
}
impl Drop for PendingIcon {
    fn drop(&mut self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

#[derive(Clone)]
struct IconChoice {
    picture: RgbaImage,
    uploaded: bool,
    automatic: bool,
}

impl Default for IconChoice {
    fn default() -> Self {
        Self {
            picture: cube(),
            uploaded: false,
            automatic: false,
        }
    }
}

impl IconChoice {
    fn from_path(path: &Path) -> Result<Self> {
        Ok(Self {
            picture: modpacks::cover::local_icon(path)?.to_rgba8(),
            uploaded: true,
            automatic: false,
        })
    }
}

fn texture(ctx: &egui::Context, img: &RgbaImage) -> egui::TextureHandle {
    ctx.load_texture(
        "pack_icon",
        egui::ColorImage::from_rgba_unmultiplied(
            [img.width() as usize, img.height() as usize],
            img.as_raw(),
        ),
        egui::TextureOptions::LINEAR,
    )
}
fn games(app: &App) -> Vec<Row> {
    let mut cfg = app.cfg.clone();
    cfg.show_installed_only = false;
    merge_rows(&app.local, &app.remote, &cfg)
        .into_iter()
        .filter(|r| {
            matches!(r.kind.as_str(), "release" | "snapshot") && modpacks::valid_game_version(&r.id)
        })
        .collect()
}

// Match the reference's flat, matte dialog and rectangular controls.
// Use its shared palette instead of a separate glass/card theme.
fn small_action(label: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label.into()).size(15.0).color(TEXT))
        .corner_radius(7)
        .truncate()
}

fn choice(label: impl Into<String>, selected: bool) -> egui::Button<'static> {
    let button =
        egui::Button::selectable(selected, RichText::new(label.into()).size(15.0).color(TEXT))
            .corner_radius(7)
            .truncate();
    if selected {
        // Selection is visible without competing with the sole purple CTA.
        button
            .fill(SURFACE)
            .stroke(egui::Stroke::new(1.0_f32, FOCUS))
    } else {
        button
    }
}

const PACK_OUTER_INSET: f32 = 16.0;
const PACK_MODAL_MARGIN: f32 = 20.0;
const PACK_TITLE_HEIGHT: f32 = 36.0;
const PACK_FOOTER_HEIGHT: f32 = 36.0;
const PACK_ERROR_HEIGHT: f32 = 116.0;
const GAME_ROW_HEIGHT: f32 = 28.0;
const GAME_ROW_GAP: f32 = 2.0;
const GAME_POPUP_GAP: f32 = 4.0;
const GAME_SEARCH_HEIGHT: f32 = 30.0;
const GAME_POPUP_MARGIN: f32 = 6.0;
const GAME_MAX_ROWS: usize = 7;

fn hidden_scroll() -> egui::ScrollArea {
    egui::ScrollArea::vertical()
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
}

// A popup is strictly below its anchor. Reserve the search, frame, and a
// small bottom safety margin, then fit whole rows without reversing direction.
fn game_popup_rows(screen: egui::Rect, anchor: egui::Rect) -> usize {
    let available = screen.bottom()
        - anchor.bottom()
        - GAME_POPUP_GAP
        - 2.0 * (GAME_POPUP_MARGIN + 1.0)
        - GAME_SEARCH_HEIGHT
        - GAME_ROW_GAP
        - 8.0;
    (((available + GAME_ROW_GAP) / (GAME_ROW_HEIGHT + GAME_ROW_GAP)).floor() as usize)
        .clamp(1, GAME_MAX_ROWS)
}

fn is_mrpack_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("mrpack"))
}

fn single_mrpack_path(files: &[egui::DroppedFile]) -> Option<PathBuf> {
    let [file] = files else {
        return None;
    };
    file.path
        .as_ref()
        .filter(|path| is_mrpack_path(path))
        .cloned()
}

fn pack_modal<R>(
    ctx: &egui::Context,
    drop_hover: bool,
    render: impl FnOnce(&mut egui::Ui, f32) -> R,
) -> egui::ModalResponse<R> {
    let screen = ctx.content_rect();
    let width = 430.0_f32
        .min((screen.width() - 2.0 * (PACK_OUTER_INSET + PACK_MODAL_MARGIN + 1.0)).max(180.0));
    // Reserve the frame's two margins and an actual perimeter around the
    // modal. The body alone may scroll; toolbar, error and actions stay fixed.
    let height = (screen.height() - 2.0 * (PACK_OUTER_INSET + PACK_MODAL_MARGIN + 1.0)).max(80.0);
    egui::Modal::new(egui::Id::new("pack_window"))
        .frame(
            egui::Frame::new()
                .fill(BG)
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    if drop_hover { FOCUS } else { BORDER },
                ))
                .inner_margin(PACK_MODAL_MARGIN as i8)
                .corner_radius(14),
        )
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 9.0);
            ui.spacing_mut().interact_size.y = 30.0;
            render(ui, height)
        })
}

// Do not show a transient staging path, remote URL, response body or token
// in the error panel. Use the actual failed filename and a short translated reason.
pub(super) struct State {
    game: String,
    loader: String,
    version: String,
    search_game: String,
    game_cursor: usize,
    game_scroll: f32,
    loader_id: u64,
    loading: bool,
    loader_error: bool,
    loader_progress: Progress,
    loader_queue: background::LatestQueue,
    name: String,
    icon: IconChoice,
    texture: Option<egui::TextureHandle>,
    draft_icon: Option<IconChoice>,
    auto_digest: Option<String>,
    pending_icon: Option<PendingIcon>,
    archive: Option<modpacks::Mrpack>,
    archive_name: String,
    include_optional: bool,
    job: Option<(u64, Progress)>,
    cancelled: bool,
    error: String,
}
impl State {
    pub(super) fn new(app: &App) -> Self {
        let current = app.current().map(|r| r.version()).unwrap_or_default();
        let games = games(app);
        let game = if games.iter().any(|r| r.id == current) {
            current
        } else {
            games
                .iter()
                .find(|r| r.kind == "release")
                .or_else(|| games.first())
                .map(|r| r.id.clone())
                .unwrap_or_default()
        };
        Self {
            game,
            loader: "fabric".into(),
            version: String::new(),
            search_game: String::new(),
            game_cursor: 0,
            game_scroll: 0.0,
            loader_id: 0,
            loading: false,
            loader_error: false,
            loader_progress: Progress::new(),
            loader_queue: background::LatestQueue::default(),
            name: String::new(),
            icon: IconChoice::default(),
            texture: None,
            draft_icon: None,
            auto_digest: None,
            pending_icon: None,
            archive: None,
            archive_name: String::new(),
            include_optional: true,
            job: None,
            cancelled: false,
            error: String::new(),
        }
    }
    pub(super) fn fetch(&mut self, app: &mut App, ctx: &egui::Context) {
        self.loader_progress.cancel();
        self.loader_progress = Progress::new();
        self.loader_id = app.next();
        self.version.clear();
        self.loading = false;
        self.loader_error = false;
        if self.loader == "vanilla" || self.game.is_empty() {
            return;
        }
        self.loading = true;
        let id = self.loader_id;
        let game = self.game.clone();
        let loader = self.loader.clone();
        let progress = self.loader_progress.clone();
        let send = app.tx.clone();
        let fail = send.clone();
        let paint = ctx.clone();
        let failed_paint = ctx.clone();
        self.loader_queue.submit(
            move || {
                let result = progress
                    .check()
                    .and_then(|_| backend::loader_versions(&loader, &game, &progress));
                let _ = send.send(Event::LoaderList(id, result));
                paint.request_repaint();
            },
            move || {
                let _ = fail.send(Event::LoaderList(id, Err(worker_failed())));
                failed_paint.request_repaint();
            },
        );
    }
    pub(super) fn update_games(&mut self, app: &mut App, ctx: &egui::Context) {
        if self.game.is_empty() && self.archive.is_none() {
            if let Some(r) = games(app).into_iter().find(|r| r.kind == "release") {
                self.game = r.id;
                self.fetch(app, ctx);
            }
        }
    }
    pub(super) fn loader_result(&mut self, id: u64, result: Result<Vec<String>>) {
        // Rapid changes of game/loader must never apply a stale publisher response.
        if id != self.loader_id {
            return;
        }
        self.loading = false;
        self.loader_error = result.is_err();
        self.version = result
            .ok()
            .and_then(|v| v.into_iter().next())
            .unwrap_or_default();
    }
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub(super) fn matches_job(&self, id: u64) -> bool {
        self.job.as_ref().is_some_and(|(key, _)| *key == id)
    }
    pub(super) fn cancel_job(&mut self) -> bool {
        if let Some((_, p)) = &self.job {
            if p.cancel() {
                self.cancelled = true;
            }
            true
        } else {
            false
        }
    }
    fn submit(&mut self, app: &mut App, ctx: &egui::Context) {
        if crate::paths::check_java_classpath_path(&app.paths.modpacks).is_err() {
            self.error = app.tr("classpath_separator");
            return;
        }
        let archive = self.archive.clone();
        let pack = if let Some(a) = &archive {
            let mut p = a.pack.clone();
            if !self.archive_name.trim().is_empty() {
                p.name = self.archive_name.trim().to_owned();
            }
            p
        } else {
            let name = if self.name.trim().is_empty() {
                format!("{} {}", loader_label(&self.loader), self.game)
            } else {
                self.name.trim().to_owned()
            };
            modpacks::Pack {
                name,
                game: self.game.clone(),
                loader: self.loader.clone(),
                version: self.version.clone(),
            }
        };
        let fallback = self.icon.clone();
        let pending_icon = self.pending_icon.take();
        let id = app.next();
        let progress = Progress::new();
        progress.status(&app.tr("pack_create_title"));
        app.stop_catalog_scan();
        self.job = Some((id, progress.clone()));
        self.cancelled = false;
        self.error.clear();
        let include = self.include_optional;
        let root = app.paths.modpacks.clone();
        app.worker(
            ctx,
            move || Event::PackCreated(id, Err(worker_failed())),
            move || {
                Event::PackCreated(
                    id,
                    modpacks::create_with_icon(
                        &root,
                        &pack,
                        &[],
                        archive.as_ref(),
                        include,
                        &progress,
                        move |folder| {
                            let icon = pending_icon
                                .as_ref()
                                .and_then(PendingIcon::finish)
                                .unwrap_or(fallback);
                            image::DynamicImage::ImageRgba8(icon.picture)
                                .resize_to_fill(256, 256, image::imageops::FilterType::Lanczos3)
                                .save(folder.join("icon.png"))?;
                            Ok(())
                        },
                    ),
                )
            },
        );
    }
    fn return_to_create(&mut self) {
        self.archive = None;
        self.archive_name.clear();
        self.pending_icon = None;
        self.auto_digest = None;
        self.error.clear();
        if let Some(icon) = self.draft_icon.take() {
            self.icon = icon;
            self.texture = None;
        }
    }

    fn title_row(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) -> bool {
        let mut exit = false;
        let title = app.tr("packs_title");
        // The reference puts the import action in the header, rather than
        // requiring two oversized tab controls above every form.
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), PACK_TITLE_HEIGHT),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.heading(title);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.busy(),
                            small_action("×").min_size(Vec2::new(36.0, 32.0)),
                        )
                        .on_hover_text(app.tr("design_close_window"))
                        .clicked()
                    {
                        exit = true;
                    }
                    if self.archive.is_none()
                        && ui
                            .add_enabled(!self.busy(), small_action(app.tr("import_mrpack")))
                            .on_hover_text(app.tr("pack_drop_one"))
                            .clicked()
                    {
                        self.read_archive(app, ctx);
                    }
                });
            },
        );
        exit
    }

    fn icon_tools(&mut self, app: &App, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(small_action(app.tr("pack_icon_upload")))
                .on_hover_text(app.tr("pack_icon_desc"))
                .clicked()
            {
                if let Some(file) = rfd::FileDialog::new()
                    .set_title(app.tr("pack_icon"))
                    .add_filter(app.tr("images"), &["png", "jpg", "jpeg", "webp", "ico"])
                    .pick_file()
                {
                    self.auto_digest = None;
                    self.pending_icon = Some(PendingIcon::new(ui.ctx(), false, move || {
                        IconChoice::from_path(&file)
                    }));
                }
            }
            // No random palettes or decorations: a chosen photo can simply be
            // cleared to restore the automatic fixed violet cube.
            if self.icon.uploaded && ui.add(small_action(app.tr("pack_icon_default"))).clicked() {
                self.pending_icon = None;
                self.auto_digest = None;
                self.icon = IconChoice::default();
                self.texture = None;
            }
        });
    }

    // Both editable-name and version controls align to the widest translated label.
    fn create_field(
        ui: &mut egui::Ui,
        app: &App,
        label: &str,
        widget: impl egui::Widget,
    ) -> egui::Response {
        let font = egui::TextStyle::Body.resolve(ui.style());
        let label_width = ["name", "game_version"]
            .into_iter()
            .map(|key| {
                ui.painter()
                    .layout_no_wrap(app.tr(key), font.clone(), ui.visuals().text_color())
                    .size()
                    .x
            })
            .fold(0.0_f32, f32::max)
            .ceil();
        ui.horizontal(|ui| {
            let label_id = ui
                .allocate_ui_with_layout(
                    Vec2::new(label_width, 32.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_width(label_width);
                        ui.label(app.tr(label)).id
                    },
                )
                .inner;
            ui.add_sized([ui.available_width(), 32.0], widget)
                .labelled_by(label_id)
        })
        .inner
    }

    fn identity(&mut self, app: &App, ctx: &egui::Context, ui: &mut egui::Ui) {
        if self.texture.is_none() {
            self.texture = Some(texture(ctx, &self.icon.picture));
        }
        // The reference icon sits beside its compact file controls, directly
        // on the background.
        ui.horizontal(|ui| {
            if let Some(tex) = &self.texture {
                ui.add(egui::Image::new(tex).fit_to_exact_size(Vec2::splat(82.0)))
                    .on_hover_text(app.tr("pack_icon_desc"));
            }
            ui.vertical(|ui| {
                ui.label(app.tr("pack_icon"));
                self.icon_tools(app, ui);
            });
        });
        if self.archive.is_some() {
            let label = ui.label(app.tr("name")).id;
            ui.add_sized(
                [ui.available_width(), 34.0],
                egui::TextEdit::singleline(&mut self.archive_name)
                    .char_limit(80)
                    .margin(Vec2::new(9.0, 7.0)),
            )
            .labelled_by(label);
            return;
        }
        let hint = format!("{} {}", loader_label(&self.loader), self.game);
        let _name = Self::create_field(
            ui,
            app,
            "name",
            egui::TextEdit::singleline(&mut self.name)
                .hint_text(hint.trim())
                .char_limit(80)
                .desired_width(f32::INFINITY)
                .min_size(Vec2::new(0.0, 32.0))
                .margin(Vec2::new(9.0, 0.0))
                .vertical_align(egui::Align::Center),
        );
        #[cfg(test)]
        ctx.data_mut(|d| d.insert_temp(egui::Id::new("pack_name_field"), _name.rect));
    }

    fn import_summary(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) {
        let Some(archive) = &self.archive else {
            return;
        };
        let game = archive.pack.game.clone();
        let loader = loader_label(&archive.pack.loader).to_owned();
        let version = archive.pack.version.clone();
        let count = archive.file_count();
        let optional_count = archive.optional_count;
        let pinned = if version.is_empty() {
            format!("Minecraft {game} · {loader}")
        } else {
            format!("Minecraft {game} · {loader} {version}")
        };
        ui.label(pinned);
        ui.label(fmt(
            &app.cfg.language,
            "pack_file_count",
            &[("count", &count.to_string())],
        ));
        if optional_count > 0 {
            reference_theme::checkbox(
                ui,
                &mut self.include_optional,
                fmt(
                    &app.cfg.language,
                    "include_optional",
                    &[("count", &optional_count.to_string())],
                ),
            );
        }
        if ui
            .add(small_action(app.tr("change_file")))
            .on_hover_text(app.tr("pack_drop_one"))
            .clicked()
        {
            self.read_archive(app, ctx);
        }
        notice(ui, app.tr("trusted_packs"));
    }

    fn editor(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) {
        if self.archive.is_some() {
            self.identity(app, ctx, ui);
            self.import_summary(app, ctx, ui);
        } else {
            // Preserve the reference order on the normal canvas. At shorter
            // logical viewports the version moves first, reserving room below.
            if ctx.content_rect().height() < 480.0 {
                self.game_menu(app, ctx, ui);
                self.identity(app, ctx, ui);
            } else {
                self.identity(app, ctx, ui);
                self.game_menu(app, ctx, ui);
            }
            self.game_setup(app, ctx, ui);
        }
    }

    fn ready(&self) -> bool {
        if self.pending_icon.as_ref().is_some_and(|j| !j.automatic) {
            return false;
        }
        self.archive.is_some()
            || (!self.game.is_empty()
                && (self.loader == "vanilla" || (!self.loading && !self.version.is_empty())))
    }

    fn footer(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) -> bool {
        let importing = self.archive.is_some();
        let action = app.tr(if importing {
            "pack_import_plain"
        } else {
            "pack_create_plain"
        });
        let mut exit = false;
        let width = ui.available_width();
        let mut submit = false;
        let mut back = false;
        if width >= 345.0 {
            // A real fixed-height row keeps the modal sized to its contents.
            // Cancel/back sit left; only the main action uses the accent color.
            ui.allocate_ui_with_layout(
                Vec2::new(width, PACK_FOOTER_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    exit = ui.add(small_action(app.tr("cancel"))).clicked();
                    if importing {
                        back = ui.add(small_action(app.tr("back"))).clicked();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        submit = ui
                            .add_enabled(self.ready(), primary(action, 178.0, PACK_FOOTER_HEIGHT))
                            .clicked();
                    });
                },
            );
        } else {
            ui.horizontal_wrapped(|ui| {
                exit = ui.add(small_action(app.tr("cancel"))).clicked();
                if importing {
                    back = ui.add(small_action(app.tr("back"))).clicked();
                }
            });
            submit = ui
                .add_enabled(self.ready(), primary(action, width, PACK_FOOTER_HEIGHT))
                .clicked();
        }
        if back {
            self.return_to_create();
        }
        if submit {
            self.submit(app, ctx);
        }
        exit
    }

    fn task_footer(&mut self, app: &App, ui: &mut egui::Ui) {
        let Some((_, job)) = &self.job else {
            return;
        };
        let (status, percent) = job.stage_snapshot(&app.cfg.language);
        if let Some(percent) = percent {
            ui.add(
                egui::ProgressBar::new(percent as f32 / 100.0)
                    .desired_width(ui.available_width())
                    .fill(ACCENT),
            );
        }
        let action = app.tr(if self.cancelled {
            "cancelling"
        } else {
            "cancel"
        });
        let mut cancel = false;
        let width = ui.available_width();
        ui.allocate_ui_with_layout(
            Vec2::new(width, PACK_FOOTER_HEIGHT),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let action_width = 140.0_f32.min(width * 0.45);
                ui.add_sized(
                    [(width - action_width - 8.0).max(10.0), PACK_FOOTER_HEIGHT],
                    egui::Label::new(status.clone()).truncate(),
                )
                .on_hover_text(status);
                cancel = ui
                    .add_enabled(
                        !self.cancelled,
                        small_action(action).min_size(Vec2::new(action_width, PACK_FOOTER_HEIGHT)),
                    )
                    .clicked();
            },
        );
        if cancel {
            self.cancel_job();
        }
    }

    fn poll_icon(&mut self, app: &App, ctx: &egui::Context) {
        if let Some(digest) = self.auto_digest.take() {
            self.pending_icon = Some(PendingIcon::new(ctx, true, move || {
                Ok(IconChoice {
                    picture: modpacks::cover::lookup(&digest)?.to_rgba8(),
                    uploaded: true,
                    automatic: true,
                })
            }));
        }
        let Some(job) = &self.pending_icon else {
            return;
        };
        match job.rx.try_recv() {
            Ok(Ok(icon)) => {
                self.icon = icon;
                self.texture = None;
                if !job.automatic {
                    self.error.clear();
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            _ if !job.automatic => self.error = app.tr("icon_failed"),
            _ => {}
        }
        self.pending_icon = None;
    }
    pub(super) fn show(&mut self, app: &mut App, ctx: &egui::Context) -> bool {
        self.poll_icon(app, ctx);
        let mut exit = false;
        // Native Windows acceptance is scoped by our native drop bridge;
        // the egui highlight reflects only a currently valid .mrpack hover.
        let drop_hover = !self.busy()
            && !egui::Popup::is_any_open(ctx)
            && ctx.input(|input| {
                matches!(input.raw.hovered_files.as_slice(), [file]
                    if file.path.as_deref().is_some_and(is_mrpack_path))
            });
        let modal = pack_modal(ctx, drop_hover, |ui, height| {
            exit = self.title_row(app, ctx, ui);
            if exit {
                return;
            }
            let busy = self.busy();
            let footer_height = (PACK_FOOTER_HEIGHT + 38.0).max(if ui.available_width() < 345.0 {
                2.0 * PACK_FOOTER_HEIGHT + 9.0
            } else {
                PACK_FOOTER_HEIGHT
            });
            let error_content_height = if self.error.is_empty() || busy {
                0.0
            } else {
                let font = egui::TextStyle::Body.resolve(ui.style());
                let wrap = (ui.available_width() - 14.0).max(80.0);
                ui.fonts_mut(|fonts| {
                    fonts
                        .layout(
                            self.error.clone(),
                            font,
                            Color32::from_rgb(255, 157, 153),
                            wrap,
                        )
                        .size()
                        .y
                        + 4.0
                })
                .min(PACK_ERROR_HEIGHT)
            };
            let error_height = if error_content_height == 0.0 {
                0.0
            } else {
                error_content_height + 9.0
            };
            // Title, body, footer and separator each have normal reference
            // spacing. Avoid retaining an old, taller import/editor size.
            let body_height =
                (height - PACK_TITLE_HEIGHT - footer_height - error_height - 44.0).max(32.0);
            // The form keeps the reference's 9pt vertical rhythm internally.
            // The body/footer boundary has a deliberate 6 + 1 + 6pt gap.
            ui.spacing_mut().item_spacing.y = 6.0;
            let _body = hidden_scroll()
                .id_salt(("pack_modal_body", self.archive.is_some()))
                .min_scrolled_height(0.0)
                .max_height(body_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 9.0;
                    if busy {
                        ui.disable();
                    }
                    self.editor(app, ctx, ui);
                    ui.min_rect().bottom()
                });
            if !self.error.is_empty() && !busy {
                egui::ScrollArea::vertical()
                    .id_salt("pack_error")
                    .max_height(error_content_height)
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&self.error).color(Color32::from_rgb(255, 157, 153)),
                            )
                            .wrap()
                            .selectable(true),
                        );
                    });
            }
            ui.add(egui::Separator::default().spacing(1.0));
            #[cfg(test)]
            ctx.data_mut(|data| {
                data.insert_temp(
                    egui::Id::new("pack_footer_gap"),
                    (
                        ui.next_widget_position().y - _body.inner,
                        _body.content_size.y,
                    ),
                );
            });
            // Preview may start a job while the editor renders.
            if self.busy() {
                self.task_footer(app, ui);
            } else {
                exit = self.footer(app, ctx, ui);
            }
        });
        // Consume native file events once, including when busy, closing, or a
        // popup/overlay prevents acceptance. Never queue a surprise import.
        let dropped = ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
        if self.busy() {
            // An accidental click outside the modal must not cancel a download
            // or commit. Keep the explicit cancel button and Escape semantics.
            if modal.is_top_modal
                && !modal.any_popup_open
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                self.cancel_job();
            }
            return true;
        }
        exit |= modal.should_close();
        if exit {
            self.loader_progress.cancel();
        } else if !dropped.is_empty()
            && modal.is_top_modal
            && !modal.any_popup_open
            && !egui::Popup::is_any_open(ctx)
        {
            if let Some(file) = single_mrpack_path(&dropped) {
                self.begin_archive(app, ctx, file);
            } else {
                self.error = app.tr("pack_drop_one");
            }
            ctx.request_repaint();
        }
        !exit
    }
}

fn loader_label(loader: &str) -> &str {
    LOADERS
        .iter()
        .find(|(id, _)| *id == loader)
        .map(|(_, label)| *label)
        .unwrap_or(loader)
}

#[cfg(test)]
mod tests;
