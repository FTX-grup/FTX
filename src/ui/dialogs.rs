//! Modal routing and user feedback, separate from catalogue and launcher operations.
use super::*;

impl App {
    pub(super) fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(mut state) = self.settings.take() {
            if state.show(self, ctx) {
                self.settings = Some(state);
            }
        }
        if let Some(mut state) = self.packs.take() {
            if state.show(self, ctx) {
                self.packs = Some(state);
            }
        }
        if let Some(row) = self.conflict.clone() {
            let mut open = true;
            let mut resolve = false;
            let mut cancel = false;
            let mut dirs = String::new();
            if let Some(p) = &row.pack {
                for r in &self.local {
                    if let Some(other) = &r.pack {
                        if p.id == other.id {
                            dirs.push_str(&format!("{}\n", other.folder.display()));
                        }
                    }
                }
            }
            modal(
                ctx,
                self.tr("pack_resolve"),
                "pack_conflict",
                440.0,
                &mut open,
                |ui| {
                    egui::ScrollArea::vertical()
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .min_scrolled_height(0.0)
                        .auto_shrink([false, true])
                        .max_height((ctx.content_rect().height() - 170.0).clamp(80.0, 390.0))
                        .show(ui, |ui| {
                            ui.label(fmt(
                                &self.cfg.language,
                                "pack_copy_prompt",
                                &[("folders", &dirs), ("name", &row.label)],
                            ));
                        });
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(self.tr("cancel")).clicked() {
                            cancel = true;
                        }
                        if ui
                            .add(primary(self.tr("pack_resolve"), 150.0, 36.0))
                            .clicked()
                        {
                            resolve = true;
                        }
                    });
                },
            );
            if resolve {
                self.conflict = None;
                if let Some(p) = row.pack {
                    let root = self.paths.modpacks.clone();
                    self.stop_catalog_scan();
                    let progress = Progress::new();
                    self.job = Some(Job {
                        progress: progress.clone(),
                        running: false,
                        cancelling: false,
                        row_id: None,
                    });
                    self.worker(
                        ctx,
                        || Event::PackResolved(Err(worker_failed())),
                        move || {
                            Event::PackResolved(modpacks::reassign_id_with_progress(
                                &root, &p, &progress,
                            ))
                        },
                    );
                }
            } else if cancel || !open {
                self.conflict = None;
            }
        }
        if let Some(error) = self.error.clone() {
            let mut open = true;
            let mut dismiss = false;
            modal(ctx, "FTX".into(), "feedback", 400.0, &mut open, |ui| {
                egui::ScrollArea::vertical()
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, true])
                    .max_height((ctx.content_rect().height() - 170.0).clamp(80.0, 390.0))
                    .show(ui, |ui| {
                        ui.label(error);
                    });
                if ui.button(self.tr("profile_ok")).clicked() {
                    dismiss = true;
                }
            });
            if !open || dismiss {
                self.error = None;
            }
        }
        if self.config_read_only && !self.session_only && self.error.is_none() {
            let mut open = true;
            let mut retry = false;
            let mut temporary = false;
            modal(
                ctx,
                self.tr("retry_settings"),
                "config_read",
                400.0,
                &mut open,
                |ui| {
                    ui.label(self.tr("session_settings"));
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(self.tr("retry")).clicked() {
                            retry = true;
                        }
                        if ui
                            .add(primary(self.tr("profile_ok"), 110.0, 36.0))
                            .clicked()
                        {
                            temporary = true;
                        }
                    });
                },
            );
            if temporary {
                self.session_only = true;
            }
            if retry {
                match config_io::read_profile(&self.paths) {
                    Ok((c, session)) => {
                        match session {
                            Ok(s) => {
                                self.remembered = s.is_some();
                                self.replace_account(s);
                            }
                            Err(_) => {
                                self.remembered = false;
                                self.replace_account(None);
                                self.error = Some(self.tr("ely_restore_failed"));
                            }
                        }
                        self.paths = self
                            .paths
                            .with_install_root(c.install_root.as_deref())
                            .expect("validated library location");
                        self.cfg = c;
                        self.config_read_only = false;
                        self.start_config_watch(ctx);
                        self.refresh(ctx);
                    }
                    Err(e) => self.error = Some(safe_error(&e)),
                }
            }
        }
    }
}
