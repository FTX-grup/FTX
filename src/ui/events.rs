//! Dispatch asynchronous work back to the owning UI state and generation.
use super::*;

impl App {
    /// An OS close waits for the owning worker to finish cleanup/commit, not for
    /// an unrelated (or stale) reply. Do not start another scan while exiting.
    fn finish_deferred_pack_close(&mut self, ctx: &egui::Context, event: &Event) -> bool {
        if !self.closing {
            return false;
        }
        match event {
            Event::PackCreated(id, _) | Event::ArchiveReady(id, _)
                if self.packs.as_ref().is_some_and(|p| p.matches_job(*id)) =>
            {
                self.packs = None;
            }
            Event::PackResolved(_) if self.job.is_some() => {
                self.job = None;
            }
            _ => return false,
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        true
    }

    pub(super) fn events(&mut self, ctx: &egui::Context) {
        self.poll_config();
        while let Ok(e) = self.rx.try_recv() {
            if self.finish_deferred_pack_close(ctx, &e) {
                return;
            }
            match e {
                Event::Local(id, r) if id == self.generation => {
                    self.loading_local = false;
                    self.local_error = r.is_err();
                    self.local = r.unwrap_or_default();
                    self.rerender();
                }
                Event::LocalReady(id, row) if id == self.generation => {
                    if let Some(current) = self
                        .local
                        .iter_mut()
                        .find(|r| r.id == row.id && r.readiness == Readiness::Pending)
                    {
                        *current = row.clone();
                        if self.cfg.show_installed_only && !row.installed {
                            // Only membership-changing results require rebuilding
                            // the catalog. Preserve the picker position by ID.
                            self.rerender_incremental();
                        } else if let Some(displayed) =
                            self.rows.iter_mut().find(|r| r.id == row.id)
                        {
                            let kind = displayed.kind.clone();
                            *displayed = row;
                            if displayed.kind.is_empty() {
                                displayed.kind = kind;
                            }
                        }
                    }
                }
                Event::LocalDone(id, result) if id == self.generation => {
                    let inventory_failed = self.loading_local;
                    self.loading_local = false;
                    self.verification.active = false;
                    if inventory_failed {
                        self.local.clear();
                        self.local_error = true;
                    }
                    // A fault or unexpected worker termination must leave a
                    // terminal Retry state rather than an eternal Checking.
                    let mut incomplete = false;
                    for row in &mut self.local {
                        if row.readiness == Readiness::Pending {
                            row.readiness = Readiness::Failed;
                            incomplete = true;
                        }
                    }
                    if inventory_failed || result.is_err() || incomplete {
                        self.rerender_incremental();
                    }
                }
                Event::Remote(id, r) if id == self.generation => {
                    self.loading_remote = false;
                    self.remote_error = r.as_ref().map(|(_, stale)| *stale).unwrap_or(true);
                    if let Ok((v, _)) = r {
                        self.remote = v;
                    }
                    if !self.loading_local {
                        let preferred = self.cfg.last_version.clone();
                        let exceptional = self.current().is_some_and(|r| {
                            r.duplicate || r.pack.as_ref().is_some_and(|p| p.pack.is_none())
                        });
                        self.rerender_incremental();
                        // A remembered publisher-only version may arrive after
                        // local inventory. Normal explicit selections update
                        // cfg.last_version; exceptional local selections do not.
                        if !exceptional
                            && !preferred.is_empty()
                            && self.rows.iter().any(|r| r.id == preferred)
                        {
                            self.selected = preferred;
                            self.prioritize_selected();
                        }
                    }
                    if let Some(mut p) = self.packs.take() {
                        p.update_games(self, ctx);
                        self.packs = Some(p);
                    }
                }
                Event::ConfigWatchFailed => self.show_config_watch_failure(),
                Event::Started => {
                    if let Some(job) = &mut self.job {
                        job.running = true;
                        job.cancelling = false;
                    }
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                Event::Session(generation, s) => {
                    self.launch_account_event(Some(generation), After::Refresh(s));
                }
                Event::JobDone(account_generation, r) => {
                    let job = self.job.take();
                    if job.as_ref().is_some_and(|j| j.running) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    }
                    if self.closing {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else {
                        if let Err(e) = r {
                            if e.downcast_ref::<auth::SessionExpired>().is_some() {
                                self.launch_account_event(account_generation, After::Expired);
                            } else if !job.as_ref().is_some_and(|j| j.cancelling) {
                                self.error = Some(launch_error_message(&self.cfg.language, &e));
                            }
                        }
                        self.refresh(ctx);
                    }
                }
                Event::JavaCheck(id, r) => {
                    if let Some(s) = &mut self.settings {
                        s.java_result(id, r);
                    }
                }
                Event::Login(id, r) => {
                    if let Some(mut s) = self.settings.take() {
                        s.login_result(self, ctx, id, r);
                        self.settings = Some(s);
                    }
                }
                Event::Logout(r) => {
                    if r.is_err() {
                        self.error = Some(self.tr("ely_revoke_failed"));
                    }
                }
                Event::LoaderList(id, r) => {
                    if let Some(p) = &mut self.packs {
                        p.loader_result(id, r);
                    }
                }
                Event::ArchiveReady(id, r) => {
                    if let Some(p) = &mut self.packs {
                        p.archive_result(id, r, &self.cfg.language);
                    }
                }
                Event::PackCreated(id, r) => {
                    if self.packs.as_ref().is_some_and(|p| p.matches_job(id)) {
                        match r {
                            Ok(entry) => {
                                self.packs = None;
                                self.library_filter = LibraryFilter::Packs;
                                self.search.clear();
                                let mut cfg = self.cfg.clone();
                                cfg.last_version = entry.id;
                                cfg.show_installed_only = false;
                                self.save(cfg);
                                self.refresh(ctx);
                            }
                            Err(e) => {
                                if let Some(p) = &mut self.packs {
                                    p.create_error(e, &self.cfg.language);
                                }
                                self.refresh(ctx);
                            }
                        }
                    }
                }
                Event::PackResolved(r) => {
                    let cancelled = self.job.take().is_some_and(|job| job.cancelling);
                    match r {
                        Ok(id) => {
                            let mut cfg = self.cfg.clone();
                            cfg.last_version = id;
                            cfg.show_installed_only = false;
                            self.save(cfg);
                            self.refresh(ctx);
                        }
                        Err(e) => {
                            if !cancelled {
                                self.error = Some(safe_error(&e));
                            }
                            self.refresh(ctx);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
