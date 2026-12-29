//! Headless test fixture. Never starts catalogue watchers, touches live profiles or launches games.
use super::*;

pub(super) fn app(paths: Paths, language: &str) -> App {
    let (tx, rx) = mpsc::channel();
    let cfg = Config {
        language: language.into(),
        ..Default::default()
    };
    App {
        paths,
        cfg,
        session: None,
        remembered: false,
        local: vec![],
        remote: vec![],
        rows: vec![],
        selected: String::new(),
        search: String::new(),
        library_filter: LibraryFilter::All,
        picker: home::Picker::default(),
        native_drop: native_drop::Bridge::default(),
        logo: None,
        grass: None,
        keyboard_focus: false,
        generation: 0,
        scan: Progress::new(),
        verification: CatalogVerification::default(),
        _config_watch: None,
        loading_local: false,
        loading_remote: false,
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
        error: None,
        config_read_only: false,
        session_only: true,
        path_hint: false,
        config_io: ConfigIo::default(),
    }
}
