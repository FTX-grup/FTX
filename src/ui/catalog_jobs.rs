//! Coordinate local inventory, strict readiness and remote catalogue work.
use super::*;

impl App {
    pub(super) fn refresh(&mut self, ctx: &egui::Context) {
        self.refresh_catalog(ctx, false);
    }

    pub(super) fn refresh_catalog(&mut self, ctx: &egui::Context, force_remote: bool) {
        if self.job.is_some() {
            return;
        }
        self.picker.reset_catalog();
        self.scan.cancel();
        self.scan = Progress::new();
        self.generation += 1;
        self.loading_local = true;
        self.loading_remote = true;
        self.verification.active = true;
        let preferred = if self.cfg.last_version.is_empty() {
            self.selected.clone()
        } else {
            self.cfg.last_version.clone()
        };
        self.verification.priority = Arc::new(Mutex::new(preferred));
        self.local_error = false;
        self.remote_error = false;
        let generation = self.generation;
        let p = self.paths.clone();
        let cfg = self.cfg.clone();
        let progress = self.scan.clone();
        let priority = self.verification.priority.clone();
        let tx = self.tx.clone();
        let repaint = ctx.clone();
        let fail_tx = tx.clone();
        let fail_repaint = repaint.clone();
        self.verification.local.submit(
            move || {
                let notify = |event| -> Result<()> {
                    tx.send(event)
                        .map_err(|_| anyhow::anyhow!("Catalog receiver closed"))?;
                    repaint.request_repaint();
                    Ok(())
                };
                let result = (|| -> Result<()> {
                    progress.check()?;
                    let rows = local_inventory(&p, &progress)?;
                    progress.check()?;
                    notify(Event::Local(generation, Ok(rows.clone())))?;
                    verify_local_rows(&p, &cfg, rows, &progress, &priority, |row| {
                        notify(Event::LocalReady(generation, row))
                    })
                })();
                let _ = notify(Event::LocalDone(generation, result));
            },
            move || {
                let _ = fail_tx.send(Event::LocalDone(generation, Err(worker_failed())));
                fail_repaint.request_repaint();
            },
        );
        let cache_root = self.paths.root.clone();
        let progress = self.scan.clone();
        let tx = self.tx.clone();
        let repaint = ctx.clone();
        let fail_tx = tx.clone();
        let fail_repaint = repaint.clone();
        self.verification.remote.submit(
            move || {
                let result = progress.check().and_then(|_| {
                    backend::remote_version_entries(&cache_root, force_remote, &progress).map(
                        |(versions, stale)| {
                            (versions.into_iter().map(Row::remote).collect(), stale)
                        },
                    )
                });
                let _ = tx.send(Event::Remote(generation, result));
                repaint.request_repaint();
            },
            move || {
                let _ = fail_tx.send(Event::Remote(generation, Err(worker_failed())));
                fail_repaint.request_repaint();
            },
        );
    }
    pub(super) fn prioritize_selected(&self) {
        *self
            .verification
            .priority
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = self.selected.clone();
    }

    pub(super) fn rerender(&mut self) {
        self.rows = merge_rows(&self.local, &self.remote, &self.cfg);
        self.selected = choose_id(&self.rows, &self.cfg.last_version, &self.selected);
        self.prioritize_selected();
    }

    pub(super) fn rerender_incremental(&mut self) {
        let picker_position = self.picker_position();
        let was_empty = self.rows.is_empty();
        self.rows = merge_rows(&self.local, &self.remote, &self.cfg);
        if was_empty {
            self.selected = choose_id(&self.rows, &self.cfg.last_version, &self.selected);
        } else if !self.rows.iter().any(|r| r.id == self.selected) {
            // A selected pending row may be filtered out after verification.
            // Do not silently switch to another game beneath the user's cursor.
            self.selected.clear();
        }
        self.prioritize_selected();
        self.restore_picker_position(picker_position);
    }

    pub(super) fn catalog_scan_active(&self) -> bool {
        self.loading_local || self.loading_remote || self.verification.active
    }

    /// Cancel both workers and invalidate their results before mutating game
    /// data. The next post-operation refresh creates a clean generation.
    pub(super) fn stop_catalog_scan(&mut self) {
        if self.catalog_scan_active() {
            self.scan.cancel();
            self.generation += 1;
            self.loading_local = false;
            self.loading_remote = false;
            self.verification.active = false;
        }
    }
}
