//! One writer per window. The OS lock serializes other windows; the render thread never waits.
use super::*;
use crate::config::{SettingsBusy, SettingsConflict, lock_config};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

#[derive(Clone)]
pub(super) enum After {
    Apply,
    Select(String),
    Settings,
    Start(Row, Action),
    Login(auth::ElySession),
    Logout,
    Refresh(auth::ElySession),
    Expired,
}
#[derive(Clone)]
struct TokenChange {
    expected: Option<auth::ElySession>,
    next: Option<auth::ElySession>,
}
#[derive(Debug)]
struct AccountChanged;
impl std::fmt::Display for AccountChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The account changed in another window")
    }
}
impl std::error::Error for AccountChanged {}
struct Pending {
    rx: mpsc::Receiver<Result<(Config, Paths)>>,
    after: After,
    cancel: Arc<AtomicBool>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
#[derive(Default)]
pub(super) struct ConfigIo {
    pub(super) ctx: egui::Context,
    active: Option<Pending>,
    selection: Option<String>,
    account_events: VecDeque<After>,
    // Generation only: the UI never needs to retain a second launch credential.
    session_generation: u64,
}
impl ConfigIo {
    pub(super) fn new(ctx: &egui::Context) -> Self {
        Self {
            ctx: ctx.clone(),
            ..Default::default()
        }
    }
    pub(super) fn busy(&self) -> bool {
        self.active.is_some()
    }
}

pub(super) fn read_profile(paths: &Paths) -> Result<(Config, Result<Option<auth::ElySession>>)> {
    let parent = paths
        .config
        .parent()
        .context("Invalid configuration directory")?;
    // An untouched installation has neither configuration nor credentials.
    if !parent.try_exists()? {
        return Ok((Config::default(), Ok(None)));
    }
    let _lock = lock_config(paths)?;
    Ok((Config::load_locked(paths)?, auth::load_session(&paths.root)))
}

fn store_token(root: &Path, next: Option<&auth::ElySession>) -> Result<()> {
    match next {
        Some(s) => auth::save_session(root, s),
        None => auth::clear_session(root),
    }
}

fn commit(
    paths: Paths,
    mut cfg: Config,
    token: Option<TokenChange>,
    job_active: bool,
    session_only: bool,
    cancel: &AtomicBool,
) -> Result<(Config, Paths)> {
    let check_library = |c: &Config| -> Result<Paths> {
        let next = paths.with_install_root(c.install_root.as_deref())?;
        if next.install_root() != paths.install_root() {
            if job_active {
                bail!("Cannot change the game library during an active game operation");
            }
            next.check_chosen_directory()?;
        }
        Ok(next)
    };
    if session_only {
        return Ok((cfg.clone(), check_library(&cfg)?));
    }
    let deadline = Instant::now() + Duration::from_millis(550);
    let _lock = loop {
        if cancel.load(Ordering::Acquire) {
            bail!("Save cancelled");
        }
        match lock_config(&paths) {
            Ok(f) => break f,
            Err(e) if e.is::<SettingsBusy>() && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25))
            }
            Err(e) => return Err(e),
        }
    };
    if let Some(t) = &token {
        if auth::load_session(&paths.root)? != t.expected {
            return Err(AccountChanged.into());
        }
    }
    let mut changed_token = false;
    let mut merged_paths = None;
    let saved = cfg.save_checked_locked(&paths, |merged| {
        merged_paths = Some(check_library(merged)?);
        if cancel.load(Ordering::Acquire) {
            bail!("Save cancelled");
        }
        if let Some(t) = &token {
            store_token(&paths.root, t.next.as_ref())?;
            changed_token = true;
        }
        Ok(())
    });
    if let Err(e) = saved {
        if let Some(t) = token.filter(|_| changed_token) {
            store_token(&paths.root, t.expected.as_ref())
                .context("Could not restore the previous saved session")?;
        }
        return Err(e);
    }
    drop(_lock);
    let next = merged_paths.context("Missing effective library")?;
    if next.install_root() != paths.install_root() {
        java::record_library_change(&paths, &next);
    }
    Ok((cfg, next))
}

impl App {
    /// Only Play needs credentials. The one copy moved to the worker is consumed
    /// during validation; queued events carry an identity counter, not the old token.
    pub(super) fn launch_account(&self, action: Action) -> Option<(u64, auth::ElySession)> {
        if launches_game(action) && self.cfg.account_mode == "ely" {
            self.session
                .as_ref()
                .map(|s| (self.config_io.session_generation, s.clone()))
        } else {
            None
        }
    }

    pub(super) fn replace_account(
        &mut self,
        next: Option<auth::ElySession>,
    ) -> Option<auth::ElySession> {
        self.config_io.session_generation = self.config_io.session_generation.wrapping_add(1);
        self.config_io.account_events.clear();
        std::mem::replace(&mut self.session, next)
    }

    pub(super) fn launch_account_event(&mut self, generation: Option<u64>, after: After) {
        if generation == Some(self.config_io.session_generation) && self.session.is_some() {
            // commit() still compares this expected session with storage under the OS lock.
            self.submit_config(self.cfg.clone(), after, self.session.clone());
        }
    }

    pub(super) fn submit_config(
        &mut self,
        cfg: Config,
        after: After,
        expected: Option<auth::ElySession>,
    ) -> bool {
        if self.config_read_only && !self.session_only {
            self.error = Some(self.tr("session_settings"));
            return false;
        }
        if self.config_io.busy() {
            match after {
                After::Select(id) => {
                    self.config_io.selection = Some(id);
                }
                After::Refresh(_) | After::Expired => {
                    self.config_io.account_events.push_back(after);
                }
                _ => {
                    self.error = Some(self.tr("config_busy_retry"));
                }
            }
            return false;
        }
        let token = if cfg!(windows) && !self.session_only {
            match &after {
                After::Login(s) | After::Refresh(s) => Some(TokenChange {
                    expected,
                    next: Some(s.clone()),
                }),
                After::Logout | After::Expired => Some(TokenChange {
                    expected,
                    next: None,
                }),
                _ => None,
            }
        } else {
            None
        };
        let paths = self.paths.clone();
        let job_active = self.job.is_some();
        let session_only = self.session_only;
        // With persistence explicitly disabled and the same library, applying preferences is pure memory.
        if session_only && cfg.install_root == self.cfg.install_root {
            self.apply_config(cfg, paths, after);
            return true;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = self.config_io.ctx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        match thread::Builder::new()
            .name("ftx-settings".into())
            .spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    commit(paths, cfg, token, job_active, session_only, &stop)
                }))
                .unwrap_or_else(|_| Err(worker_failed()));
                let _ = tx.send(r);
                ctx.request_repaint();
            }) {
            Ok(_) => {
                self.config_io.active = Some(Pending { rx, after, cancel });
                true
            }
            Err(_) => {
                self.error = Some(self.tr("config_busy_retry"));
                false
            }
        }
    }
    fn apply_config(&mut self, cfg: Config, paths: Paths, after: After) {
        self.path_hint = false;
        let library_changed = paths.install_root() != self.paths.install_root();
        let java_changed =
            cfg.java_path != self.cfg.java_path || cfg.java_mode != self.cfg.java_mode;
        if library_changed {
            self.stop_catalog_scan();
            self.local.clear();
            self.remote.clear();
            self.rows.clear();
            self.selected.clear();
            self.picker.reset_catalog();
        }
        self.paths = paths;
        self.cfg = cfg;
        self.rerender();
        let ctx = self.config_io.ctx.clone();
        if library_changed || java_changed {
            self.refresh(&ctx);
        }
        match after {
            After::Apply => {}
            After::Select(id) => {
                if self.rows.iter().any(|r| r.id == id) {
                    self.selected = id;
                    self.prioritize_selected();
                }
            }
            After::Settings => {
                self.settings = None;
            }
            After::Start(row, action) => {
                if !library_changed
                    && !java_changed
                    && self.current().is_some_and(|r| r.id == row.id)
                {
                    self.start_job(&ctx, row, action);
                }
            }
            After::Login(s) => {
                let previous = self.replace_account(Some(s));
                self.remembered = cfg!(windows);
                if let Some(st) = &mut self.settings {
                    st.account_committed(true);
                }
                if let Some(old) = previous.filter(|s| self.session.as_ref() != Some(s)) {
                    self.revoke(&ctx, old);
                }
            }
            After::Logout => {
                let previous = self.replace_account(None);
                self.remembered = false;
                if let Some(st) = &mut self.settings {
                    st.account_committed(false);
                }
                if let Some(old) = previous {
                    self.revoke(&ctx, old);
                }
            }
            After::Refresh(s) => {
                // A no-op refresh must not discard a newer queued result for the
                // same credential. Explicit sign-in and sign-out always invalidate.
                if self.session.as_ref() != Some(&s) {
                    self.replace_account(Some(s));
                }
                self.remembered = cfg!(windows) && !self.session_only;
            }
            After::Expired => {
                self.replace_account(None);
                self.remembered = false;
                self.error = Some(self.tr("ely_expired"));
            }
        }
    }
    pub(super) fn revoke(&self, ctx: &egui::Context, s: auth::ElySession) {
        #[cfg(test)]
        if s.access_token().starts_with("synthetic-") {
            return;
        }
        self.worker(
            ctx,
            || Event::Logout(Err(worker_failed())),
            move || Event::Logout(auth::invalidate(&s)),
        );
    }
    pub(super) fn poll_config(&mut self) {
        let Some(active) = &self.config_io.active else {
            return;
        };
        let outcome = match active.rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(worker_failed()),
        };
        let Some(active) = self.config_io.active.take() else {
            return;
        };
        let after = active.after.clone();
        match outcome {
            Ok((cfg, paths)) => self.apply_config(cfg, paths, after),
            Err(e) => {
                let text = if e.is::<SettingsBusy>() {
                    self.tr("config_busy_retry")
                } else if e.is::<SettingsConflict>() {
                    self.tr("config_stale_retry")
                } else if e.is::<AccountChanged>() {
                    self.tr("ely_session_changed")
                } else if e.is::<background::BackgroundFailed>() {
                    self.tr("background_operation_failed")
                } else {
                    match &after {
                        After::Login(_) => self.tr("ely_persist_login_failed"),
                        After::Logout => self.tr("ely_delete_failed"),
                        After::Refresh(_) => self.tr("ely_save_failed"),
                        After::Expired => self.tr("ely_expired_delete_failed"),
                        _ => safe_error(&e),
                    }
                };
                if let After::Login(s) = after {
                    self.revoke(&self.config_io.ctx, s);
                }
                if let Some(st) = &mut self.settings {
                    st.save_error(text);
                } else {
                    self.error = Some(text);
                }
                self.config_io.selection = None;
            }
        }
        if let Some(after) = self.config_io.account_events.pop_front() {
            self.submit_config(self.cfg.clone(), after, self.session.clone());
        } else if let Some(id) = self.config_io.selection.take() {
            self.select(id);
        }
    }
}

#[cfg(test)]
mod launch_account_tests {
    use super::*;

    fn session(tag: &str) -> auth::ElySession {
        serde_json::from_value(serde_json::json!({
            "username": "Test", "uuid": "a01e3843e5213998958af459800e4d11",
            "access_token": format!("synthetic-{tag}"), "client_token": "synthetic-client"
        }))
        .unwrap()
    }

    #[test]
    fn only_authenticated_play_receives_credentials() {
        let d = tempfile::tempdir().unwrap();
        let mut app = super::super::test_support::app(Paths::new(d.path().into()), "en");
        app.replace_account(Some(session("a")));
        assert!(app.launch_account(Action::Play).is_none()); // offline mode
        app.cfg.account_mode = "ely".into();
        for action in [Action::Download, Action::InstallJava, Action::PreparePack] {
            assert!(app.launch_account(action).is_none());
        }
        assert!(app.launch_account(Action::Play).is_some());
        app.replace_account(None);
        assert!(app.launch_account(Action::Play).is_none());
    }

    #[test]
    fn logout_discards_queued_refresh_and_late_events_cannot_replace_a_new_login() {
        let d = tempfile::tempdir().unwrap();
        let mut app = super::super::test_support::app(Paths::new(d.path().into()), "en");
        app.cfg.account_mode = "ely".into();
        app.replace_account(Some(session("a")));
        let (generation, _) = app.launch_account(Action::Play).unwrap();
        // A worker refresh arrives while an asynchronous logout is committing.
        let (done, rx) = mpsc::channel();
        app.config_io.active = Some(Pending {
            rx,
            after: After::Logout,
            cancel: Arc::new(AtomicBool::new(false)),
        });
        app.launch_account_event(Some(generation), After::Refresh(session("obsolete")));
        assert_eq!(app.config_io.account_events.len(), 1);
        done.send(Ok((app.cfg.clone(), app.paths.clone()))).unwrap();
        app.poll_config();
        assert!(app.session.is_none());
        assert!(app.config_io.account_events.is_empty());
        // Even an identical credential string on a later sign-in is a distinct login.
        app.submit_config(app.cfg.clone(), After::Login(session("a")), None);
        let (new_generation, _) = app.launch_account(Action::Play).unwrap();
        assert_ne!(generation, new_generation);
        let ctx = egui::Context::default();
        app.tx
            .send(Event::Session(generation, session("obsolete")))
            .unwrap();
        app.events(&ctx);
        app.launch_account_event(Some(generation), After::Expired);
        assert!(app.session == Some(session("a")));
        assert!(app.error.is_none());
    }

    #[test]
    fn current_launch_refresh_and_expiry_apply_once() {
        let d = tempfile::tempdir().unwrap();
        let mut app = super::super::test_support::app(Paths::new(d.path().into()), "en");
        app.cfg.account_mode = "ely".into();
        app.replace_account(Some(session("a")));
        let (generation, _) = app.launch_account(Action::Play).unwrap();
        app.launch_account_event(Some(generation), After::Refresh(session("a")));
        assert_eq!(app.config_io.session_generation, generation);
        app.tx
            .send(Event::Session(generation, session("renewed")))
            .unwrap();
        app.events(&egui::Context::default());
        assert!(app.session == Some(session("renewed")));
        let (renewed, _) = app.launch_account(Action::Play).unwrap();
        assert_ne!(generation, renewed);
        app.launch_account_event(Some(generation), After::Expired);
        assert!(app.session.is_some());
        app.launch_account_event(Some(renewed), After::Expired);
        assert!(app.session.is_none());
        assert!(!app.remembered);
        assert_eq!(app.error, Some(app.tr("ely_expired")));
        app.launch_account_event(Some(renewed), After::Refresh(session("obsolete")));
        assert!(app.session.is_none());
    }
}
