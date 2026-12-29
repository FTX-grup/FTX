//! Lazy, cancellable runtime status; results belong to exactly one selected runtime and generation.
use super::*;

impl State {
    pub(super) fn java_check_key(&self, app: &App) -> JavaCheckKey {
        let row = app.current();
        JavaCheckKey {
            version: row.as_ref().map(Row::version).unwrap_or_default(),
            root: if row.as_ref().is_some_and(|row| row.pack.is_some()) {
                app.paths.modpacks.join(".runtime")
            } else {
                app.paths.minecraft.clone()
            },
            manual: manual(&self.draft).map(str::to_owned),
        }
    }

    pub(super) fn cancel_probe(&mut self) {
        if let Some(p) = self.probe.take() {
            p.cancel();
            self.java_pending = false;
            self.checked = None;
            self.java_id = 0;
        }
    }

    pub(in crate::ui) fn check_java(&mut self, app: &mut App, ctx: &egui::Context) {
        if self.profile_dialog || !self.game_tab {
            self.cancel_probe();
            return;
        }
        let key = self.java_check_key(app);
        if self.checked.as_ref() == Some(&key) {
            return;
        }
        self.cancel_probe();
        self.checked = Some(key.clone());
        self.java_pending = true;
        self.java_ok = false;
        self.java_label = app.tr("java_search");
        let id = app.next();
        self.java_id = id;
        let paths = app.paths.clone();
        let p = Progress::new();
        self.probe = Some(p.clone());
        let tx = app.tx.clone();
        let tx_fail = tx.clone();
        let paint = ctx.clone();
        let fail_paint = ctx.clone();
        app.java_checks.submit(
            move || {
                let result = java::find(&paths, &key.root, &key.version, key.manual.as_deref(), &p);
                if p.check().is_ok() {
                    let _ = tx.send(Event::JavaCheck(id, result));
                    paint.request_repaint();
                }
            },
            move || {
                let _ = tx_fail.send(Event::JavaCheck(id, Err(worker_failed())));
                fail_paint.request_repaint();
            },
        );
    }
    pub(in crate::ui) fn java_result(&mut self, id: u64, result: Result<Option<PathBuf>>) {
        if self.profile_dialog || !self.game_tab || !self.java_pending || id != self.java_id {
            return;
        }
        self.probe = None;
        self.java_pending = false;
        if let Ok(found) = &result
            && let Some(selected) = manual(&self.draft)
            && std::path::absolute(selected).ok().as_deref() != found.as_deref()
        {
            // Discovery discarded the incomplete override. Do not save it as
            // validated; no Java download or game launch is done in Settings.
            self.draft.java_mode = "auto".into();
            self.draft.java_path.clear();
        }
        match result {
            Ok(Some(path)) => {
                self.java_ok = true;
                self.java_label = path.display().to_string();
            }
            Ok(None) => {
                self.java_ok = manual(&self.draft).is_none();
                self.java_label.clear();
            }
            Err(e) => {
                self.java_ok = false;
                self.java_label = launch_error_message(&self.draft.language, &e);
            }
        }
    }
}
