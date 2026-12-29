use anyhow::{Result, bail};
use std::sync::{Arc, Mutex, MutexGuard};

/// Graceful close status for the one game process owned by this launch job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GameCloseState {
    #[default]
    Idle,
    Pending,
    Sent,
    Unavailable,
    StillRunning,
    Unsupported,
}

/// A thread-safe snapshot shared by worker operations and the UI.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    state: Arc<Mutex<State>>,
}

#[derive(Debug)]
struct State {
    cancelled: bool,
    launching: bool,
    game_running: bool,
    game_close: GameCloseState,
    status: String,
    total: u64,
    value: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            cancelled: false,
            launching: false,
            game_running: false,
            game_close: GameCloseState::Idle,
            status: "Preparing…".into(),
            total: 0,
            value: 0,
        }
    }
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cancel(&self) -> bool {
        let mut s = self.state();
        if s.launching {
            return false;
        }
        s.cancelled = true;
        true
    }

    pub fn check(&self) -> Result<()> {
        if self.state().cancelled {
            bail!("Operation cancelled");
        }
        Ok(())
    }

    /// Serialize cancellation against process creation. Once launch has
    /// commenced, the launcher must not tell the user it was canceled.
    pub fn begin_launch(&self) -> Result<()> {
        let mut s = self.state();
        if s.cancelled {
            bail!("Operation cancelled");
        }
        s.launching = true;
        s.status = "Launching…".into();
        s.total = 0;
        s.value = 0;
        Ok(())
    }

    /// Accept an asynchronous, graceful-close request only while this job's
    /// actual game child is running. A failed window lookup can be retried.
    pub fn request_game_close(&self) -> bool {
        let mut s = self.state();
        if !s.game_running
            || !matches!(
                s.game_close,
                GameCloseState::Idle | GameCloseState::Unavailable | GameCloseState::StillRunning
            )
        {
            return false;
        }
        s.game_close = GameCloseState::Pending;
        true
    }

    pub fn game_close_state(&self) -> GameCloseState {
        self.state().game_close
    }

    pub(crate) fn mark_game_started(&self) {
        let mut s = self.state();
        s.launching = true;
        s.game_running = true;
        s.game_close = GameCloseState::Idle;
    }

    pub(crate) fn finish_game_close_request(&self, outcome: GameCloseState) {
        let mut s = self.state();
        if s.game_running
            && matches!(
                (s.game_close, outcome),
                (
                    GameCloseState::Pending,
                    GameCloseState::Sent
                        | GameCloseState::Unavailable
                        | GameCloseState::Unsupported,
                ) | (GameCloseState::Sent, GameCloseState::StillRunning)
            )
        {
            s.game_close = outcome;
        }
    }

    pub(crate) fn mark_game_exited(&self) {
        let mut s = self.state();
        s.game_running = false;
        s.game_close = GameCloseState::Idle;
    }

    /// An untotalled phase has no percentage, even immediately after a completed phase.
    pub fn status(&self, label: &str) {
        self.stage(label, 0);
    }

    /// Publish the label, total and starting value as one coherent transition.
    pub(crate) fn stage(&self, label: &str, total: u64) {
        let mut s = self.state();
        label.clone_into(&mut s.status);
        s.total = total;
        s.value = 0;
    }

    pub fn maximum(&self, value: u64) {
        let mut s = self.state();
        s.total = value;
        s.value = 0;
    }

    pub fn progress(&self, value: u64) {
        self.state().value = value;
    }

    /// Render known worker progress stages in the current UI language.
    /// Unknown strings (including paths and technical diagnostics) stay untouched.
    pub(crate) fn stage_snapshot(&self, lang: &str) -> (String, Option<u32>) {
        let s = self.state();
        if s.cancelled {
            return (localized_status(lang, "Cancelling…"), None);
        }
        let status = localized_status(lang, &s.status);
        if s.total == 0 {
            return (status, None);
        }
        let percent = (u128::from(s.value.min(s.total)) * 100 / u128::from(s.total)) as u32;
        let label = if lang == "en" {
            status.as_str()
        } else {
            status.trim_end_matches([':', '\u{2026}'])
        };
        (format!("{label}: {percent}%"), Some(percent))
    }

    pub fn localized_snapshot(&self, lang: &str) -> (String, u32) {
        let (status, percent) = self.stage_snapshot(lang);
        (status, percent.unwrap_or_default())
    }

    pub fn snapshot(&self) -> (String, u32) {
        self.localized_snapshot("en")
    }
}

fn localized_status(lang: &str, status: &str) -> String {
    if lang == "en" {
        return status.to_owned();
    }
    let key = match status {
        "Preparing…" => "preparing",
        "Launching…" => "launching",
        "Cancelling…" => "cancelling",
        "Checking Java" => "checking_java",
        "Checking Ely.by session" => "ely_checking",
        "Downloading game" => "download_game",
        "Downloading assets" => "download_assets",
        "Extracting modpack" => "pack_extracting",
        "Adding local mods" => "pack_adding_mods",
        "Installing Java" => "runtime_installing",
        "Checking Minecraft" => "progress_checking_minecraft",
        "Checking manifest" => "progress_checking_manifest",
        "Checking legacy game resources" => "progress_checking_legacy_resources",
        "Installing missing legacy game resources" => "progress_installing_legacy_resources",
        "Preparing Ely.by auth library" => "progress_preparing_ely_library",
        "Downloading modpack" => "progress_downloading_modpack",
        "Downloading loader libraries" => "progress_downloading_loader_libraries",
        "Running loader client installer" => "progress_running_loader_installer",
        "Downloading loader installer" => "progress_downloading_loader_installer",
        "Downloading loader processor libraries" => {
            "progress_downloading_loader_processor_libraries"
        }
        "Preparing loader processors" => "progress_preparing_loader_processors",
        "Reading Java runtime catalog" => "progress_reading_java_catalog",
        _ => {
            if let Some(required) = status.strip_prefix("Downloading Java ")
                && required.parse::<u32>().is_ok()
                && required.bytes().all(|b| b.is_ascii_digit())
            {
                return crate::i18n::tr_with(lang, "java_download", &[("required", required)]);
            }
            return status.to_owned();
        }
    };
    crate::i18n::tr(lang, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_progress_is_localized_without_changing_english_or_raw_paths() {
        let task = Progress::new();
        assert_eq!(task.localized_snapshot("ru").0, "Подготовка…");
        let cases = [
            ("Preparing…", "Подготовка…"),
            ("Launching…", "Запуск игры"),
            ("Cancelling…", "Отмена…"),
            ("Checking Java", "Проверка Java"),
            ("Checking Ely.by session", "Проверка входа в Ely.by"),
            ("Downloading game", "Загрузка игры и библиотек"),
            ("Downloading assets", "Загрузка ресурсов"),
            ("Extracting modpack", "Распаковка сборки"),
            ("Adding local mods", "Добавление модов"),
            ("Installing Java", "Установка Java"),
            ("Checking Minecraft", "Проверка Minecraft"),
            ("Checking manifest", "Проверка манифеста"),
            (
                "Checking legacy game resources",
                "Проверка ресурсов старой версии",
            ),
            (
                "Installing missing legacy game resources",
                "Установка недостающих ресурсов",
            ),
            (
                "Preparing Ely.by auth library",
                "Подготовка библиотеки Ely.by",
            ),
            ("Downloading modpack", "Загрузка сборки"),
            (
                "Downloading loader libraries",
                "Загрузка библиотек загрузчика",
            ),
            (
                "Running loader client installer",
                "Запуск установщика загрузчика",
            ),
            (
                "Downloading loader installer",
                "Загрузка установщика загрузчика",
            ),
            (
                "Downloading loader processor libraries",
                "Загрузка библиотек установщика",
            ),
            ("Preparing loader processors", "Подготовка загрузчика"),
            ("Reading Java runtime catalog", "Чтение каталога Java"),
            ("Downloading Java 21", "Загрузка Java 21…"),
        ];
        for (stage, translated) in cases {
            task.maximum(0);
            task.status(stage);
            assert_eq!(task.localized_snapshot("ru"), (translated.into(), 0));
            assert_eq!(task.localized_snapshot("en"), (stage.into(), 0));
            task.maximum(4);
            task.progress(1);
            assert_eq!(
                task.localized_snapshot("ru"),
                (
                    format!("{}: 25%", translated.trim_end_matches([':', '\u{2026}'])),
                    25
                )
            );
            assert_eq!(task.snapshot(), (format!("{stage}: 25%"), 25));
        }
        task.maximum(0);
        let path = r"C:\Minecraft\Checking Minecraft.jar";
        task.status(path);
        assert_eq!(task.localized_snapshot("ru"), (path.into(), 0));
        assert!(task.cancel());
        assert_eq!(task.localized_snapshot("ru"), ("Отмена…".into(), 0));
        assert_eq!(task.snapshot(), ("Cancelling…".into(), 0));
        let launched = Progress::new();
        launched.begin_launch().unwrap();
        assert_eq!(launched.localized_snapshot("ru"), ("Запуск игры".into(), 0));
        assert_eq!(launched.snapshot(), ("Launching…".into(), 0));
    }

    #[test]
    fn cancellation_prevents_launch_and_is_shared() {
        let worker = Progress::new();
        let ui = worker.clone();
        assert!(ui.cancel());
        assert!(worker.check().is_err());
        assert!(worker.begin_launch().is_err());
    }

    #[test]
    fn launch_prevents_late_cancel() {
        let task = Progress::new();
        task.begin_launch().unwrap();
        assert!(!task.cancel());
        assert!(task.check().is_ok());
    }

    #[test]
    fn stage_change_never_shows_the_previous_percentage() {
        let task = Progress::new();
        let ui = task.clone();
        task.stage("Downloading game", 17);
        task.progress(17);
        assert_eq!(ui.stage_snapshot("ru").1, Some(100));
        task.status("Reading Java runtime catalog");
        for lang in ["ru", "en"] {
            let (label, percent) = ui.stage_snapshot(lang);
            assert_eq!(
                label,
                localized_status(lang, "Reading Java runtime catalog")
            );
            assert_eq!(percent, None);
        }
        task.stage("Downloading Java 21", 4);
        assert_eq!(ui.stage_snapshot("en").1, Some(0));
        task.progress(1);
        assert_eq!(ui.stage_snapshot("en").1, Some(25));
        task.cancel();
        assert_eq!(ui.stage_snapshot("en").1, None);
    }

    #[test]
    fn progress_is_clamped_and_overflow_safe() {
        let task = Progress::new();
        task.maximum(u64::MAX);
        task.progress(u64::MAX);
        assert_eq!(task.snapshot().1, 100);
        task.maximum(10);
        task.progress(2);
        assert_eq!(task.snapshot().1, 20);
        task.progress(50);
        assert_eq!(task.snapshot().1, 100);
        task.maximum(0);
        assert_eq!(task.snapshot().1, 0);
    }

    #[test]
    fn close_request_requires_actual_running_child_and_allows_retry() {
        let task = Progress::new();
        assert!(!task.request_game_close());
        task.begin_launch().unwrap();
        assert!(!task.request_game_close()); // Java has not been spawned yet.
        task.mark_game_started();
        assert_eq!(task.game_close_state(), GameCloseState::Idle);
        let ui = task.clone();
        assert!(ui.request_game_close());
        assert_eq!(task.game_close_state(), GameCloseState::Pending);
        assert!(!ui.request_game_close()); // no duplicate pending request
        task.finish_game_close_request(GameCloseState::Unavailable);
        assert!(ui.request_game_close()); // recoverable lookup failure
        task.finish_game_close_request(GameCloseState::Sent);
        assert_eq!(ui.game_close_state(), GameCloseState::Sent);
        assert!(!ui.request_game_close()); // already delivered, wait for exit
        task.finish_game_close_request(GameCloseState::StillRunning);
        assert_eq!(ui.game_close_state(), GameCloseState::StillRunning);
        assert!(ui.request_game_close()); // user explicitly retries; no auto-repost
        task.finish_game_close_request(GameCloseState::Sent);
        assert!(!task.cancel()); // graceful close is distinct from cancellation
        task.mark_game_exited();
        assert_eq!(ui.game_close_state(), GameCloseState::Idle);
        assert!(!ui.request_game_close());
    }

    #[test]
    fn natural_exit_clears_pending_close_and_ignores_late_result() {
        let task = Progress::new();
        task.begin_launch().unwrap();
        task.mark_game_started();
        assert!(task.request_game_close());
        task.mark_game_exited();
        task.finish_game_close_request(GameCloseState::Sent);
        assert_eq!(task.game_close_state(), GameCloseState::Idle);
        assert!(!task.request_game_close());
    }

    #[test]
    fn unsupported_graceful_close_is_reported_without_requeue() {
        let task = Progress::new();
        task.begin_launch().unwrap();
        task.mark_game_started();
        assert!(task.request_game_close());
        task.finish_game_close_request(GameCloseState::Unsupported);
        assert_eq!(task.game_close_state(), GameCloseState::Unsupported);
        assert!(!task.request_game_close());
    }
}
