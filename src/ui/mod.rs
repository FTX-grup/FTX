mod actions;
mod catalog_jobs;
mod dialogs;
mod events;
#[cfg(test)]
mod test_support;
use actions::launches_game;
mod background;
use background::worker_failed;
mod catalog;
mod config_io;
use config_io::{After, ConfigIo};
mod home;
mod native_drop;
mod reference_theme;
use reference_theme::{apply_theme, modal, primary};
mod packs;
mod settings;
mod visuals;
use crate::{
    auth, backend,
    config::Config,
    i18n, java, launch, modpacks,
    paths::Paths,
    progress::{GameCloseState, Progress},
};
use anyhow::{Context as _, Result, bail};
use catalog::*;
use eframe::egui::{self, Align2, Color32, RichText, Vec2};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

const BG: Color32 = Color32::from_rgb(14, 14, 17);
const SURFACE: Color32 = Color32::from_rgb(24, 24, 29);
const SUCCESS: Color32 = Color32::from_rgb(110, 212, 162);
const WARN: Color32 = Color32::from_rgb(242, 179, 111);
const HOVER: Color32 = Color32::from_rgb(37, 37, 45);
const BORDER: Color32 = Color32::from_rgb(39, 39, 47);
const CONTROL_BORDER: Color32 = Color32::from_rgb(105, 105, 116);
const TEXT: Color32 = Color32::from_rgb(244, 244, 246);
const MUTED: Color32 = Color32::from_rgb(160, 160, 175);
const ACCENT: Color32 = Color32::from_rgb(124, 58, 237);
const FOCUS: Color32 = Color32::from_rgb(196, 181, 253);
const POINTER_FOCUS: Color32 = Color32::from_rgb(196, 181, 253);
const WINDOW_SIZE: [f32; 2] = [900.0, 560.0];
const BRAND_LOGO: &[u8] = include_bytes!("../../assets/logo.png");

fn launcher_viewport(icon: Option<egui::IconData>) -> egui::ViewportBuilder {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(WINDOW_SIZE)
        .with_min_inner_size(WINDOW_SIZE)
        .with_max_inner_size(WINDOW_SIZE)
        .with_resizable(false)
        .with_decorations(true)
        .with_transparent(false)
        .with_maximized(false)
        .with_maximize_button(false)
        .with_fullscreen(false)
        .with_minimize_button(true)
        .with_title("FTX");
    // Winit registers CF_HDROP as COPY for the entire native window.
    // Replace that unconditional Windows target with our modal-scoped one.
    #[cfg(windows)]
    {
        viewport = viewport.with_drag_and_drop(false);
    }
    if let Some(icon) = icon {
        viewport = viewport.with_icon(icon);
    }
    viewport
}

pub fn run(paths: Paths) -> Result<()> {
    let icon = image::load_from_memory(BRAND_LOGO).ok().map(|img| {
        let rgba = img
            .resize(64, 64, image::imageops::FilterType::Lanczos3)
            .to_rgba8();
        egui::IconData {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        }
    });
    let viewport = launcher_viewport(icon);
    eframe::run_native(
        "FTX",
        eframe::NativeOptions {
            viewport,
            persist_window: false,
            centered: true,
            ..Default::default()
        },
        Box::new(move |cc| {
            apply_theme(&cc.egui_ctx);
            let app = App::new(paths, &cc.egui_ctx);
            #[cfg(windows)]
            let app = {
                let mut app = app;
                // If native registration fails, remain fail-closed (no false
                // Copy cursor) and retain the validated file-picker route.
                match native_drop::Bridge::install(cc) {
                    Ok(bridge) => app.native_drop = bridge,
                    Err(_) if app.error.is_none() => {
                        app.error = Some(app.tr("native_drop_unavailable"));
                    }
                    Err(_) => {}
                }
                app
            };
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Could not open FTX window: {e}"))
}

fn keyboard_modality(previous: bool, events: &[egui::Event]) -> bool {
    let mut keyboard = previous;
    for event in events {
        match event {
            egui::Event::PointerButton { pressed: true, .. } => keyboard = false,
            egui::Event::Key {
                pressed: true, key, ..
            } if matches!(
                key,
                egui::Key::Tab
                    | egui::Key::ArrowUp
                    | egui::Key::ArrowDown
                    | egui::Key::ArrowLeft
                    | egui::Key::ArrowRight
                    | egui::Key::Enter
                    | egui::Key::Space
                    | egui::Key::Escape
                    | egui::Key::Home
                    | egui::Key::End
                    | egui::Key::PageUp
                    | egui::Key::PageDown
            ) =>
            {
                keyboard = true
            }
            _ => {}
        }
    }
    keyboard
}
fn apply_focus_modality(ctx: &egui::Context, keyboard: bool) {
    let stroke = if keyboard {
        egui::Stroke::new(2.0_f32, FOCUS)
    } else {
        egui::Stroke::new(1.0_f32, POINTER_FOCUS)
    };
    ctx.style_mut(|style| {
        style.visuals.widgets.active.bg_stroke = stroke;
        style.visuals.widgets.open.bg_stroke = stroke;
        style.visuals.selection.stroke = stroke;
    });
}
fn game_close_presentation(state: GameCloseState) -> (&'static str, &'static str, bool) {
    match state {
        GameCloseState::Idle => ("close_game", "minecraft_running", true),
        GameCloseState::Pending => ("game_closing", "game_close_waiting_window", false),
        GameCloseState::Sent => ("game_closing", "game_close_waiting_exit", false),
        GameCloseState::Unavailable => ("close_game", "game_close_unavailable", true),
        GameCloseState::StillRunning => ("close_game", "game_close_still_running", true),
        GameCloseState::Unsupported => ("close_game", "game_close_unsupported", false),
    }
}
#[cfg(test)]
mod ui_interaction_tests {
    use super::*;
    #[test]
    fn native_window_keeps_the_fixed_reference_size_and_os_chrome() {
        let view = launcher_viewport(None);
        let size = Some(Vec2::from(WINDOW_SIZE));
        assert_eq!(view.decorations, Some(true));
        assert_eq!(view.inner_size, size);
        assert_eq!(view.min_inner_size, size);
        assert_eq!(view.max_inner_size, size);
        assert_eq!(view.resizable, Some(false));
        #[cfg(windows)]
        assert_eq!(view.drag_and_drop, Some(false));
    }
    #[test]
    fn closing_is_disabled_while_requested_and_retry_only_when_available() {
        assert!(game_close_presentation(GameCloseState::Idle).2);
        assert!(!game_close_presentation(GameCloseState::Pending).2);
        assert!(!game_close_presentation(GameCloseState::Sent).2);
        assert_eq!(
            game_close_presentation(GameCloseState::Pending).0,
            "game_closing"
        );
        assert_ne!(
            game_close_presentation(GameCloseState::Pending).1,
            game_close_presentation(GameCloseState::Sent).1
        );
        assert!(game_close_presentation(GameCloseState::Unavailable).2);
        assert!(game_close_presentation(GameCloseState::StillRunning).2);
        assert!(!game_close_presentation(GameCloseState::Unsupported).2);
    }
    #[test]
    fn pointer_move_does_not_erase_keyboard_focus_mode() {
        let movement = egui::Event::PointerMoved(egui::pos2(40.0, 50.0));
        assert!(keyboard_modality(true, &[movement]));
        let click = egui::Event::PointerButton {
            pos: egui::pos2(40.0, 50.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(!keyboard_modality(true, &[click]));
    }
}
fn logo_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(BRAND_LOGO).ok()?;
    let rgba = img
        .resize(96, 96, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    Some(ctx.load_texture(
        "ftx-logo",
        egui::ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize],
            rgba.as_raw(),
        ),
        egui::TextureOptions::LINEAR,
    ))
}
fn t(lang: &str, key: &str) -> String {
    i18n::tr(lang, key)
}
fn fmt(lang: &str, key: &str, args: &[(&str, &str)]) -> String {
    args.iter()
        .fold(t(lang, key), |s, (k, v)| s.replace(&format!("{{{k}}}"), v))
}
fn notice(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).color(MUTED).size(13.0));
}
fn loader_caption(loader: &str) -> &str {
    match loader {
        "vanilla" => "Vanilla",
        "fabric" => "Fabric",
        "forge" => "Forge",
        "neoforge" => "NeoForge",
        "quilt" => "Quilt",
        other => other,
    }
}
fn short_label(ui: &egui::Ui, text: &str, font: egui::FontId, width: f32) -> String {
    let width = width.max(8.0);
    let measure =
        |s: &str| ui.fonts_mut(|f| f.layout_no_wrap(s.to_owned(), font.clone(), TEXT).size().x);
    if measure(text) <= width {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate = chars.iter().collect::<String>() + "…";
        if measure(&candidate) <= width {
            return candidate;
        }
    }
    String::from("…")
}
fn safe_id(id: &str) -> bool {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.ends_with('.')
        || id.ends_with(' ')
        || id.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '|' | '?' | '*' | '"')
        })
    {
        return false;
    }
    // Preserve this gate's ASCII device-name policy; filesystem validation is stricter.
    let stem = id.split('.').next().unwrap_or("");
    !(stem.is_ascii() && crate::windows_names::reserved_stem(stem))
}
fn manual(cfg: &Config) -> Option<&str> {
    (cfg.java_mode == "manual" && !cfg.java_path.trim().is_empty())
        .then_some(cfg.java_path.as_str())
}
fn safe_error(error: &anyhow::Error) -> String {
    let text = error.to_string();
    let lower = text.to_ascii_lowercase();
    if [
        "token",
        "password",
        "authorization",
        "credential",
        "http body",
        "access_token",
    ]
    .iter()
    .any(|w| lower.contains(w))
    {
        "The operation failed. Check the selected account and try again.".into()
    } else {
        text.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(420)
            .collect()
    }
}
fn launch_error_message(lang: &str, error: &anyhow::Error) -> String {
    if error.is::<crate::paths::ClasspathSeparator>() {
        return i18n::tr(lang, "classpath_separator");
    }
    if error.is::<background::BackgroundFailed>() {
        return i18n::tr(lang, "background_operation_failed");
    }
    if let Some(failed) = error.downcast_ref::<modpacks::ManagedFileMismatch>() {
        let file: String = failed
            .relative
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(240)
            .collect();
        return fmt(lang, "pack_restore_mod", &[("file", &file)]);
    }
    // The backend's strict immutable-file rejection may be wrapped in download
    // context. Do not expose its raw absolute destination or internal wording.
    if error.chain().any(|cause| {
        cause
            .to_string()
            .starts_with("Automatic repair is disabled;")
    }) {
        return i18n::tr(lang, "launch_integrity_blocked");
    }
    safe_error(error)
}
fn open_folder(path: &Path, create: bool) -> Result<()> {
    if create {
        std::fs::create_dir_all(path)?;
    }
    if !path.is_dir() {
        bail!("Folder does not exist");
    }
    #[cfg(target_os = "windows")]
    std::process::Command::new("explorer.exe")
        .arg(path)
        .spawn()?;
    #[cfg(target_os = "macos")]
    std::process::Command::new("open").arg(path).spawn()?;
    #[cfg(all(unix, not(target_os = "macos")))]
    std::process::Command::new("xdg-open").arg(path).spawn()?;
    Ok(())
}
enum Event {
    Local(u64, Result<Vec<Row>>),
    LocalReady(u64, Row),
    LocalDone(u64, Result<()>),
    Remote(u64, Result<(Vec<Row>, bool)>),
    ConfigWatchFailed,
    Started,
    Session(u64, auth::ElySession),
    JobDone(Option<u64>, Result<()>),
    JavaCheck(u64, Result<Option<PathBuf>>),
    Login(u64, Result<auth::ElySession>),
    Logout(Result<()>),
    LoaderList(u64, Result<Vec<String>>),
    ArchiveReady(u64, Result<modpacks::Mrpack>),
    PackCreated(u64, Result<modpacks::PackEntry>),
    PackResolved(Result<String>),
}
#[derive(Default)]
struct CatalogVerification {
    active: bool,
    priority: Arc<Mutex<String>>,
    // One active and one newest waiting generation for each independent lane.
    local: background::LatestQueue,
    remote: background::LatestQueue,
}

struct Job {
    progress: Progress,
    running: bool,
    cancelling: bool,
    // The row chosen when launching; never infer the live game from selection.
    row_id: Option<String>,
}
fn running_for(job: Option<&Job>, row_id: &str) -> bool {
    job.is_some_and(|j| j.running && j.row_id.as_deref() == Some(row_id))
}

// A close worker can change phase while the frame is being laid out. Observe
// both sides so a drawn Pending/Sent state always gets a subsequent repaint.
fn close_repaint_plan(
    before: Option<GameCloseState>,
    after: Option<GameCloseState>,
) -> (bool, bool) {
    let polling = [before, after]
        .into_iter()
        .flatten()
        .any(|phase| matches!(phase, GameCloseState::Pending | GameCloseState::Sent));
    (before != after, polling)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryFilter {
    All,
    Versions,
    Packs,
}
struct App {
    paths: Paths,
    cfg: Config,
    session: Option<auth::ElySession>,
    remembered: bool,
    local: Vec<Row>,
    remote: Vec<Row>,
    rows: Vec<Row>,
    selected: String,
    search: String,
    library_filter: LibraryFilter,
    picker: home::Picker,
    native_drop: native_drop::Bridge,
    logo: Option<egui::TextureHandle>,
    grass: Option<egui::TextureHandle>,
    keyboard_focus: bool,
    generation: u64,
    scan: Progress,
    verification: CatalogVerification,
    _config_watch: Option<crate::config::ConfigWatcher>,
    loading_local: bool,
    loading_remote: bool,
    local_error: bool,
    remote_error: bool,
    java_checks: background::LatestQueue,
    sequence: u64,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    job: Option<Job>,
    closing: bool,
    settings: Option<settings::State>,
    packs: Option<packs::State>,
    conflict: Option<Row>,
    error: Option<String>,
    config_io: ConfigIo,
    config_read_only: bool,
    session_only: bool,
    path_hint: bool,
}
impl App {
    fn new(paths: Paths, ctx: &egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        let (cfg, restored, read_error) = match config_io::read_profile(&paths) {
            Ok((cfg, session)) => (cfg, session, None),
            Err(e) => (Config::default(), Ok(None), Some(safe_error(&e))),
        };
        let paths = paths
            .with_install_root(cfg.install_root.as_deref())
            .expect("validated library location");
        let (session, session_error) = match restored {
            Ok(v) => (v, None),
            Err(_) => (None, Some(t(&cfg.language, "ely_restore_failed"))),
        };
        let remembered = session.is_some();
        let error = read_error.clone().or(session_error);
        let mut app = Self {
            paths,
            cfg,
            session,
            remembered,
            local: Vec::new(),
            remote: Vec::new(),
            rows: Vec::new(),
            selected: String::new(),
            search: String::new(),
            library_filter: LibraryFilter::All,
            picker: home::Picker::default(),
            native_drop: native_drop::Bridge::default(),
            logo: logo_texture(ctx),
            grass: visuals::grass_texture(ctx),
            keyboard_focus: false,
            generation: 0,
            scan: Progress::new(),
            verification: CatalogVerification::default(),
            _config_watch: None,
            loading_local: true,
            loading_remote: true,
            local_error: false,
            remote_error: false,
            java_checks: background::LatestQueue::default(),
            sequence: 0,
            tx,
            rx,
            job: None,
            closing: false,
            settings: None,
            packs: None,
            conflict: None,
            error,
            config_read_only: read_error.is_some(),
            session_only: false,
            path_hint: false,
            config_io: ConfigIo::new(ctx),
        };
        app.start_config_watch(ctx);
        app.refresh(ctx);
        app
    }

    fn start_config_watch(&mut self, ctx: &egui::Context) {
        if self._config_watch.is_some() || self.config_read_only || self.session_only {
            return;
        }
        let tx = self.tx.clone();
        let repaint = ctx.clone();
        match Config::watch(&self.paths, move || {
            let _ = tx.send(Event::ConfigWatchFailed);
            repaint.request_repaint();
        }) {
            Ok(watch) => self._config_watch = Some(watch),
            Err(_) => self.show_config_watch_failure(),
        }
    }

    fn show_config_watch_failure(&mut self) {
        if self.session_only {
            return;
        }
        let warning = self.tr("config_watch_failed");
        if let Some(error) = &mut self.error {
            if !error.contains(&warning) {
                error.push_str("\n\n");
                error.push_str(&warning);
            }
        } else {
            self.error = Some(warning);
        }
    }

    fn tr(&self, key: &str) -> String {
        t(&self.cfg.language, key)
    }
    fn next(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }
    fn worker(
        &self,
        ctx: &egui::Context,
        failure: impl Fn() -> Event + Send + Sync + 'static,
        work: impl FnOnce() -> Event + Send + 'static,
    ) {
        background::spawn_event(&self.tx, ctx, failure, work);
    }
    fn current(&self) -> Option<Row> {
        self.rows.iter().find(|r| r.id == self.selected).cloned()
    }
    fn save(&mut self, cfg: Config) -> bool {
        self.submit_config(cfg, After::Apply, None)
    }
    fn select(&mut self, id: String) {
        self.path_hint = false;
        let exceptional = self.rows.iter().any(|r| {
            r.id == id && (r.duplicate || r.pack.as_ref().is_some_and(|e| e.pack.is_none()))
        });
        if exceptional {
            self.selected = id;
            self.prioritize_selected();
            return;
        }
        let mut cfg = self.cfg.clone();
        cfg.last_version = id.clone();
        self.submit_config(cfg, After::Select(id), None);
    }
    fn needs_login(&self) -> bool {
        self.cfg.account_mode == "ely" && self.session.is_none()
    }
    fn catalog_loading(&self) -> bool {
        // Identity inventory must complete before any version can be acted on.
        // Remote metadata and strict local readiness run independently after it.
        self.loading_local
            || (self.rows.is_empty() && self.loading_remote && !self.cfg.show_installed_only)
    }
    fn action(&self) -> Action {
        if self.catalog_loading() || self.config_io.busy() {
            return Action::Check;
        }
        if self.local_error {
            return Action::Retry;
        }
        if let Some(r) = self.current() {
            let action = r.action(self.needs_login());
            if self.needs_login() && launches_game(action) {
                return Action::SignIn;
            }
            return action;
        }
        if self.cfg.show_installed_only {
            return Action::ShowAll;
        }
        if !self.rows.is_empty() {
            return Action::Choose;
        }
        Action::Retry
    }
    fn caption(&self) -> String {
        if self.catalog_loading() {
            return self.tr("versions_loading");
        }
        self.current().map(|r| r.label).unwrap_or_else(|| {
            if !self.rows.is_empty() {
                self.tr("choose_version")
            } else if self.cfg.show_installed_only {
                self.tr("versions_not_installed")
            } else if self.remote_error || self.local_error {
                self.tr("versions_unavailable")
            } else {
                self.tr("versions_empty")
            }
        })
    }
    fn status(&self) -> String {
        if self.path_hint {
            return self.tr("classpath_separator");
        }
        if self.session_only {
            return self.tr("session_only");
        }
        // An unfinished scan cannot establish that the remembered pack is
        // absent (or that old rows still describe the currently chosen library).
        if self.catalog_loading() {
            return String::new();
        }
        if let Some(r) = self.current() {
            if r.duplicate {
                return self.tr("pack_conflict");
            }
            if r.pack.as_ref().is_some_and(|p| p.pack.is_none()) {
                return self.tr("pack_invalid_metadata");
            }
            if let Some(problem) = r.pack.as_ref().and_then(|p| p.problem.as_ref()) {
                if let Some(file) = problem.strip_prefix("missing_mod:") {
                    return fmt(&self.cfg.language, "pack_restore_mod", &[("file", file)]);
                }
                if problem == "missing_mod" {
                    return self.tr("launch_managed_check_hint");
                }
                return fmt(&self.cfg.language, "pack_problem", &[("file", problem)]);
            }
            // The button and badge already describe a fresh install.
            // Keep this status area free unless there is an actual issue.
        }
        if self.local_error {
            return self.tr("catalog_local_error");
        }
        if self.cfg.last_version.starts_with("pack:")
            && self.current().is_none()
            && !self.local.iter().any(|row| {
                row.id == self.cfg.last_version
                    || row
                        .pack
                        .as_ref()
                        .is_some_and(|p| p.id == self.cfg.last_version)
            })
        {
            return self.tr("pack_missing");
        }
        // Remote refresh failures are contextual hints, not a second line
        // under the primary action. Empty catalogs already have a short caption
        // and Retry; installed/cached entries remain selectable and usable.
        String::new()
    }
    fn game_folder(&self, row: &Row, cfg: &Config) -> Option<PathBuf> {
        if let Some(p) = &row.pack {
            return p.pack.as_ref().map(|_| p.game_dir());
        }
        if !safe_id(&row.id) {
            return None;
        }
        Some(
            self.paths
                .vanilla_game_dir(&row.id, cfg.profiles.get(&row.id).map(String::as_str)),
        )
    }
    fn open_settings(&mut self, ctx: &egui::Context, game: bool) {
        if self.job.is_some() {
            return;
        }
        let mut s = settings::State::new(self.cfg.clone(), game, false);
        if game {
            s.check_java(self, ctx);
        }
        self.settings = Some(s);
    }
    fn open_profile(&mut self, ctx: &egui::Context, login: bool) {
        if self.job.is_some() {
            return;
        }
        self.settings = Some(settings::State::profile(self.cfg.clone(), login));
        ctx.request_repaint();
    }

    fn kind_label(&self, row: &Row) -> String {
        if let Some(pack) = row.pack.as_ref().and_then(|p| p.pack.as_ref()) {
            let loader = loader_caption(&pack.loader);
            return format!("{loader}  ·  {}", pack.game);
        }
        if row.pack.is_some() {
            return self.tr("design_modpack");
        }
        self.tr(if row.kind == "snapshot" {
            "design_snapshot"
        } else {
            "design_release"
        })
    }
    fn row_status(&self, row: &Row) -> (String, Color32) {
        if running_for(self.job.as_ref(), &row.id) {
            return (self.tr("game_running"), SUCCESS);
        }
        if self.local_error {
            return (self.tr("retry"), MUTED);
        }
        match row.action(false) {
            Action::Check => (self.tr("checking"), MUTED),
            Action::Retry => (self.tr("retry"), WARN),
            Action::Play => (self.tr("design_installed"), SUCCESS),
            Action::Resolve | Action::OpenFolder | Action::IntegrityBlocked => {
                (self.tr("design_attention_required"), WARN)
            }
            Action::Download | Action::PreparePack if row.broken => {
                (self.tr("design_preparation_needed"), MUTED)
            }
            Action::InstallJava | Action::ConfigureJava => (self.tr("java_setup"), WARN),
            _ => (self.tr("design_not_installed"), MUTED),
        }
    }
    fn new_pack(&mut self, ctx: &egui::Context) {
        if self.job.is_none() {
            let mut state = packs::State::new(self);
            state.fetch(self, ctx);
            self.packs = Some(state);
        }
    }
    // Native window close requests respect the active job cancellation gate.
    fn defer_close(&mut self) -> bool {
        if let Some(job) = &mut self.job {
            if !job.running && job.progress.cancel() {
                self.closing = true;
                job.cancelling = true;
                return true;
            }
        } else if let Some(packs) = &mut self.packs {
            if packs.cancel_job() {
                self.closing = true;
                return true;
            }
        }
        false
    }
    // A drop is meaningful only if Create/Import was already the active
    // dialog when the frame began. Never carry a Home drop into a dialog
    // that opens later in the same input pass; overlays/jobs are also blocked.
    fn accepts_pack_drop(&self, ctx: &egui::Context) -> bool {
        self.packs.as_ref().is_some_and(|pack| !pack.busy())
            && self.settings.is_none()
            && self.conflict.is_none()
            && self.error.is_none()
            && self.job.is_none()
            && (!self.config_read_only || self.session_only)
            && !egui::Popup::is_any_open(ctx)
    }

    fn restrict_pack_drops(&self, ctx: &egui::Context) {
        if !self.accepts_pack_drop(ctx) {
            ctx.input_mut(|input| {
                input.raw.dropped_files.clear();
                input.raw.hovered_files.clear();
            });
        }
    }
}
impl eframe::App for App {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [14.0 / 255.0, 14.0 / 255.0, 17.0 / 255.0, 1.0]
    }
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.events(ctx);
        if self.closing && self.job.is_none() && !self.packs.as_ref().is_some_and(|p| p.busy()) {
            // A terminal worker event already sent Close. Ignore any further input.
            return;
        }
        self.native_drop
            .sync_input(ctx, self.accepts_pack_drop(ctx));
        self.restrict_pack_drops(ctx);
        // Preserve the fixed native window geometry from the reference.
        if ctx.input(|i| i.viewport().fullscreen == Some(true)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        if ctx.input(|i| i.viewport().maximized == Some(true)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
        }
        let keyboard = ctx.input(|i| keyboard_modality(self.keyboard_focus, &i.events));
        if keyboard != self.keyboard_focus {
            self.keyboard_focus = keyboard;
            apply_focus_modality(ctx, keyboard);
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.defer_close() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        let close_state = |job: Option<&Job>| {
            job.filter(|j| j.running)
                .map(|j| j.progress.game_close_state())
        };
        let close_before = close_state(self.job.as_ref());
        self.main_view(ctx);
        self.dialogs(ctx);
        self.native_drop.gate(self.accepts_pack_drop(ctx));
        let (close_changed, close_polling) =
            close_repaint_plan(close_before, close_state(self.job.as_ref()));
        if close_changed {
            ctx.request_repaint();
        }
        // Running idle game states are static; workers and input already wake
        // the UI. Preparation and graceful-close progress keep a regular poll.
        if close_polling
            || self.job.as_ref().is_some_and(|j| !j.running)
            || self.packs.as_ref().is_some_and(|p| p.busy())
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}
impl Drop for App {
    fn drop(&mut self) {
        self.scan.cancel();
        if let Some(job) = self.job.as_ref() {
            if !job.running {
                job.progress.cancel();
            }
        }
    }
}
