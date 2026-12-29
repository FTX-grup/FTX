//! Validated archive previews, user-visible import errors and asynchronous results.
use super::*;

pub(super) fn import_error(lang: &str, error: &anyhow::Error) -> String {
    let file = |s: &str| {
        s.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(260)
            .collect::<String>()
    };
    let reason = |error: &anyhow::Error| {
        if let Some(mismatch) = error
            .chain()
            .find_map(|e| e.downcast_ref::<backend::ResponseLengthMismatch>())
            && let Some(expected) = mismatch.expected
        {
            return fmt(
                lang,
                "pack_error_size_mismatch",
                &[
                    ("expected", &expected.to_string()),
                    ("actual", &mismatch.actual.to_string()),
                ],
            );
        }
        if let Some(http) = error
            .chain()
            .find_map(|e| e.downcast_ref::<reqwest::Error>())
        {
            if let Some(status) = http.status() {
                return fmt(
                    lang,
                    "pack_error_http",
                    &[("status", &status.as_u16().to_string())],
                );
            }
            return t(
                lang,
                if http.is_timeout() {
                    "pack_error_timeout"
                } else if http.is_redirect() {
                    "pack_error_redirect"
                } else {
                    "pack_error_network"
                },
            );
        }
        for cause in error.chain() {
            let value = cause.to_string();
            if matches!(
                value.as_str(),
                "SHA-1 mismatch"
                    | "SHA-512 mismatch"
                    | "Incorrect download size"
                    | "Unexpected response length"
                    | "Oversize download"
                    | "Empty download"
            ) || value.starts_with("Automatic repair is disabled;")
            {
                return t(lang, "pack_error_integrity");
            }
            if value.starts_with("Not enough free space for modpack import") {
                return t(lang, "pack_error_space");
            }
            if let Some(io) = cause.downcast_ref::<std::io::Error>() {
                if io.raw_os_error() == Some(112) {
                    return t(lang, "pack_error_space");
                }
                return t(lang, "pack_error_disk");
            }
        }
        t(lang, "pack_error_unknown")
    };
    if let Some(failed) = error.downcast_ref::<backend::DownloadFailure>() {
        return format!(
            "{}\n{}",
            fmt(lang, "pack_error_file", &[("file", &file(&failed.file))]),
            reason(&failed.cause)
        );
    }
    if let Some(conflict) = error.downcast_ref::<modpacks::ArchivePathConflict>() {
        return fmt(
            lang,
            "pack_error_duplicate",
            &[("file", &file(&conflict.relative))],
        );
    }
    if error.chain().any(|cause| {
        matches!(
            cause.to_string().as_str(),
            "Invalid Modrinth index"
                | "Invalid Modrinth format"
                | "Unsupported Modrinth format"
                | "Missing Minecraft dependency"
                | "Invalid client environment"
                | "Unsupported mod loader"
                | "Multiple mod loaders are not supported"
                | "Inconsistent Modrinth archive headers"
        )
    }) {
        return t(lang, "pack_error_archive");
    }
    reason(error)
}

impl State {
    pub(super) fn read_archive(&mut self, app: &mut App, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        if let Some(file) = rfd::FileDialog::new()
            .set_title(app.tr("import_pack"))
            .add_filter("Modrinth", &["mrpack"])
            .pick_file()
        {
            self.begin_archive(app, ctx, file);
        }
    }

    // Picker and drop both enter the existing validated, cancellable preview.
    // Reading does not install anything; submit remains an explicit action.
    pub(super) fn begin_archive(&mut self, app: &mut App, ctx: &egui::Context, file: PathBuf) {
        if crate::paths::check_java_classpath_path(&app.paths.modpacks).is_err() {
            self.error = app.tr("classpath_separator");
            return;
        }
        if self.busy() {
            return;
        }
        let id = app.next();
        let progress = Progress::new();
        progress.status(&app.tr("reading_pack"));
        self.job = Some((id, progress.clone()));
        self.cancelled = false;
        self.error.clear();
        app.worker(
            ctx,
            move || Event::ArchiveReady(id, Err(worker_failed())),
            move || Event::ArchiveReady(id, modpacks::read_mrpack(&file, &progress)),
        );
    }
    pub(in crate::ui) fn archive_result(
        &mut self,
        id: u64,
        result: Result<modpacks::Mrpack>,
        lang: &str,
    ) {
        if !self.matches_job(id) {
            return;
        }
        self.job = None;
        if self.cancelled {
            return;
        }
        match result {
            Ok(archive) => {
                if self.archive.is_none() {
                    self.draft_icon = Some(self.icon.clone());
                }
                let manual_pending = self.pending_icon.as_ref().is_some_and(|j| !j.automatic);
                if !manual_pending {
                    self.pending_icon = None;
                }
                if self.icon.automatic {
                    self.icon = IconChoice::default();
                    self.texture = None;
                }
                // A manual picture takes precedence, including a decode still in flight.
                self.auto_digest = (!self.icon.uploaded && !manual_pending)
                    .then(|| archive.archive_digest().to_owned());
                self.archive_name = archive.pack.name.clone();
                self.archive = Some(archive);
                self.include_optional = true;
            }
            Err(e) => {
                self.error = import_error(lang, &e);
            }
        }
    }
    pub(in crate::ui) fn create_error(&mut self, error: anyhow::Error, lang: &str) {
        self.job = None;
        if !self.cancelled {
            self.error = if error.is::<modpacks::PackNameTaken>() {
                t(lang, "pack_error_name")
            } else if self.archive.is_some() {
                import_error(lang, &error)
            } else {
                safe_error(&error)
            };
        }
    }
}
