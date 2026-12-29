//! Prepare and verify explicit launcher actions; installation never starts Minecraft.
use super::*;

pub(super) fn launches_game(action: Action) -> bool {
    matches!(action, Action::Play)
}
/// Installation never starts a game; a separate explicit Play never installs.
/// Both paths validate the selected target and honor cancellation.
pub(super) fn run_primary_action<T>(
    action: Action,
    progress: &Progress,
    prepare: impl FnOnce() -> Result<()>,
    verify: impl FnOnce() -> Result<T>,
    play: impl FnOnce(T) -> Result<()>,
) -> Result<()> {
    progress.check()?;
    match action {
        Action::Download | Action::InstallJava | Action::PreparePack => {
            prepare()?;
            progress.check()?;
            verify()?;
            progress.check()
        }
        Action::Play => {
            let target = verify()?;
            progress.check()?;
            play(target)
        }
        _ => bail!("Not an install or play action"),
    }
}
pub(super) fn prepare_instance(
    paths: &Paths,
    row: &Row,
    cfg: &Config,
    progress: &Progress,
) -> Result<()> {
    progress.check()?;
    if let Some(pack) = &row.pack {
        let entry = verify_pack(paths, pack, progress)?;
        let data = entry.pack.as_ref().context("Invalid modpack metadata")?;
        let runtime = paths.modpacks.join(".runtime");
        // Existing managed pack files must match before ANY game or Java installation.
        // Never restore, replace, or re-download missing/changed pack files.
        modpacks::verify_mods_strict(&paths.modpacks, &entry, progress)?;
        backend::prepare_pack_runtime(
            &runtime,
            &data.game,
            &data.loader,
            &data.version,
            progress,
            || java::ensure(paths, &runtime, &data.game, manual(cfg), progress),
        )?;
    } else {
        backend::install(&paths.minecraft, &row.id, progress)?;
        java::ensure(paths, &paths.minecraft, &row.id, manual(cfg), progress)?;
    }
    progress.check()
}
pub(super) fn verified_launch_target(
    paths: &Paths,
    row: &Row,
    action: Action,
    progress: &Progress,
) -> Result<(PathBuf, String)> {
    if let Some(pack) = &row.pack {
        // Verify the exact selected pack after installation too: no changed folder,
        // duplicate ID, or missing/altered managed mod can reach process launch.
        let entry = verify_pack(paths, pack, progress)?;
        let data = entry.pack.as_ref().context("Invalid modpack metadata")?;
        let runtime = paths.modpacks.join(".runtime");
        modpacks::verify_mods_strict(&paths.modpacks, &entry, progress)?;
        // Explicit Play validates the exact target in launch::play immediately
        // after this. Avoid only that duplicate target hash; retain pack mods,
        // loader metadata/completion, and distinct parent runtime checks.
        if launches_game(action)
            && !backend::pack_preflight_for_play(
                &runtime,
                &data.game,
                &data.loader,
                &data.version,
                progress,
            )?
        {
            bail!("Modpack components are not ready. Try starting the modpack again.")
        }
        Ok((
            runtime,
            backend::loader_id(&data.game, &data.loader, &data.version),
        ))
    } else {
        Ok((paths.minecraft.clone(), row.id.clone()))
    }
}

impl App {
    pub(super) fn start_primary(&mut self, ctx: &egui::Context) {
        if let Some(j) = &mut self.job {
            if j.running {
                if j.progress.request_game_close() {
                    ctx.request_repaint();
                }
            } else if j.progress.cancel() {
                j.cancelling = true;
            }
            return;
        }
        let action = self.action();
        match action {
            Action::Check | Action::Choose | Action::IntegrityBlocked => return,
            Action::Retry => {
                self.refresh_catalog(ctx, true);
                return;
            }
            Action::ShowAll => {
                let mut c = self.cfg.clone();
                c.show_installed_only = false;
                self.save(c);
                return;
            }
            Action::SignIn => {
                self.open_profile(ctx, true);
                return;
            }
            Action::ConfigureJava => {
                self.open_settings(ctx, true);
                return;
            }
            _ => {}
        }
        let Some(row) = self.current() else { return };
        match action {
            Action::OpenFolder => {
                if let Some(p) = row.pack {
                    if let Err(e) = open_folder(&p.folder, false) {
                        self.error = Some(safe_error(&e));
                    }
                }
                return;
            }
            Action::Resolve => {
                self.conflict = Some(row);
                return;
            }
            _ => {}
        }
        if crate::paths::check_java_classpath_path(self.paths.install_root()).is_err() {
            self.path_hint = true;
            return;
        }
        if launches_game(action)
            && self.cfg.account_mode != "ely"
            && Config::validate_nickname(&self.cfg.nickname).is_err()
        {
            self.error = Some(self.tr("invalid_nickname"));
            return;
        }
        self.start_job(ctx, row, action);
    }
    pub(super) fn start_job(&mut self, ctx: &egui::Context, row: Row, action: Action) {
        if self.job.is_some() {
            return;
        }
        if row.pack.is_none() && !safe_id(&row.id) {
            self.error = Some(self.tr("invalid_version"));
            return;
        }
        if launches_game(action)
            && self.cfg.account_mode != "ely"
            && Config::validate_nickname(&self.cfg.nickname).is_err()
        {
            self.error = Some(self.tr("invalid_nickname"));
            return;
        }
        if self.cfg.last_version != row.id && !row.duplicate {
            let mut cfg = self.cfg.clone();
            cfg.last_version = row.id.clone();
            self.submit_config(cfg, After::Start(row, action), None);
            return;
        }
        let Some(folder) = self.game_folder(&row, &self.cfg) else {
            self.error = Some(self.tr("invalid_version"));
            return;
        };
        let p = self.paths.clone();
        let cfg = self.cfg.clone();
        let (account_generation, session) = self.launch_account(action).unzip();
        if launches_game(action) && cfg.account_mode == "ely" && session.is_none() {
            self.open_profile(ctx, true);
            return;
        }
        self.stop_catalog_scan();
        let progress = Progress::new();
        self.job = Some(Job {
            progress: progress.clone(),
            running: false,
            cancelling: false,
            row_id: Some(row.id.clone()),
        });
        let tx = self.tx.clone();
        let ctx2 = ctx.clone();
        self.worker(
            ctx,
            move || Event::JobDone(account_generation, Err(worker_failed())),
            move || {
                Event::JobDone(
                    account_generation,
                    run_primary_action(
                        action,
                        &progress,
                        || prepare_instance(&p, &row, &cfg, &progress),
                        || verified_launch_target(&p, &row, action, &progress),
                        |(root, version)| {
                            let tx2 = tx.clone();
                            let ctx3 = ctx2.clone();
                            launch::play(
                                &p,
                                &root,
                                &version,
                                &folder,
                                &cfg,
                                session,
                                &progress,
                                move |s| {
                                    if let Some(generation) = account_generation {
                                        let _ = tx2.send(Event::Session(generation, s));
                                        ctx3.request_repaint();
                                    }
                                },
                                move || {
                                    let _ = tx.send(Event::Started);
                                    ctx2.request_repaint();
                                },
                            )
                        },
                    ),
                )
            },
        );
    }
}

#[cfg(test)]
mod tests;
