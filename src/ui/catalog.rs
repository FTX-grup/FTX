use super::*;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Check,
    ShowAll,
    Choose,
    Retry,
    Download,
    InstallJava,
    ConfigureJava,
    PreparePack,
    SignIn,
    Play,
    Resolve,
    OpenFolder,
    IntegrityBlocked,
}
impl Action {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Check => "checking",
            Self::ShowAll => "show_all",
            Self::Choose => "choose_version",
            Self::Retry => "retry",
            Self::Download => "action_install",
            Self::InstallJava => "java_setup",
            Self::ConfigureJava => "java_configure",
            Self::PreparePack => "prepare_pack",
            Self::SignIn => "ely_login",
            Self::Play => "play",
            Self::Resolve => "pack_resolve",
            Self::OpenFolder => "pack_open_folder",
            Self::IntegrityBlocked => "launch_blocked",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Readiness {
    #[default]
    Known,
    Pending,
    Failed,
}

#[derive(Clone)]
pub(super) struct Row {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub installed: bool,
    pub broken: bool,
    pub java_missing: bool,
    pub java_invalid: bool,
    pub pack: Option<modpacks::PackEntry>,
    pub duplicate: bool,
    pub readiness: Readiness,
}
impl Row {
    pub fn remote(v: backend::VersionEntry) -> Self {
        Self {
            id: v.id.clone(),
            label: v.id,
            kind: v.kind,
            installed: v.installed,
            broken: v.broken,
            java_missing: false,
            java_invalid: false,
            pack: None,
            duplicate: false,
            readiness: Readiness::Known,
        }
    }
    fn pack(entry: modpacks::PackEntry) -> Self {
        Self {
            id: entry.id.clone(),
            label: entry.label().to_string(),
            kind: "pack".into(),
            installed: false,
            broken: entry.broken,
            java_missing: false,
            java_invalid: false,
            pack: Some(entry),
            duplicate: false,
            readiness: Readiness::Known,
        }
    }
    pub fn action(&self, needs_login: bool) -> Action {
        if self.duplicate {
            return Action::Resolve;
        }
        if self.pack.as_ref().is_some_and(|e| e.pack.is_none()) {
            return Action::OpenFolder;
        }
        match self.readiness {
            Readiness::Pending => return Action::Check,
            Readiness::Failed => return Action::Retry,
            Readiness::Known => {}
        }
        if self.broken {
            return if self.pack.is_some() {
                // Existing managed pack files are immutable from the launcher.
                // The user must provide their originals before the next launch.
                Action::IntegrityBlocked
            } else {
                // Minecraft's incomplete flag includes first-time missing files;
                // the strict installer independently rejects existing mismatches.
                Action::Download
            };
        }
        if self.java_invalid {
            return Action::ConfigureJava;
        }
        if self.java_missing {
            return Action::InstallJava;
        }
        if self.installed {
            return if needs_login {
                Action::SignIn
            } else {
                Action::Play
            };
        }
        if self.pack.is_some() {
            Action::PreparePack
        } else {
            Action::Download
        }
    }
    pub fn version(&self) -> String {
        self.pack
            .as_ref()
            .and_then(|e| e.pack.as_ref())
            .map(|p| p.game.clone())
            .unwrap_or_else(|| self.id.clone())
    }
}
pub(super) fn matching_ids(rows: &[Row], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    let mut result: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            q.is_empty() || r.id.to_lowercase().contains(&q) || r.label.to_lowercase().contains(&q)
        })
        .map(|(i, _)| i)
        .collect();
    if !q.is_empty() {
        result
            .sort_by_key(|&i| rows[i].id.to_lowercase() != q && rows[i].label.to_lowercase() != q);
    }
    result
}
pub(super) fn choose_id(rows: &[Row], preferred: &str, current: &str) -> String {
    if rows.iter().any(|r| {
        r.id == current && (r.duplicate || r.pack.as_ref().is_some_and(|p| p.pack.is_none()))
    }) {
        return current.into();
    }
    if rows.iter().any(|r| r.id == preferred) {
        return preferred.into();
    }
    if preferred.starts_with("pack:") {
        return String::new();
    }
    if rows.iter().any(|r| r.id == current) {
        return current.into();
    }
    rows.iter()
        .find(|r| r.installed && r.kind == "release" && !r.broken)
        .or_else(|| {
            rows.iter()
                .find(|r| r.readiness == Readiness::Pending && r.kind == "release")
        })
        .or_else(|| rows.iter().find(|r| r.kind == "release" && !r.broken))
        .or_else(|| rows.first())
        .map(|r| r.id.clone())
        .unwrap_or_default()
}
pub(super) fn merge_rows(local: &[Row], remote: &[Row], cfg: &Config) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut local_by_id = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for r in local {
        local_by_id.entry(r.id.as_str()).or_insert(r);
        if r.kind == "pack" {
            seen.insert(r.id.as_str());
            rows.push(r.clone());
        }
    }
    if !cfg.show_installed_only {
        for r in remote {
            seen.insert(r.id.as_str());
            if let Some(&local) = local_by_id.get(r.id.as_str()) {
                let mut row = local.clone();
                if row.kind.is_empty() {
                    row.kind = r.kind.clone();
                }
                rows.push(row);
            } else {
                rows.push(r.clone());
            }
        }
    }
    for r in local.iter().filter(|r| r.kind != "pack") {
        if seen.insert(r.id.as_str()) {
            rows.push(r.clone());
        }
    }
    rows.retain(|r| {
        (cfg.show_snapshots || r.kind != "snapshot")
            && (!cfg.show_installed_only || r.installed || r.readiness == Readiness::Pending)
    });
    rows
}
// Within a single scan the roots and preferences are fixed. Java discovery
// validates managed inventories and reads release metadata without executing
// Java. Launch always probes the actual executable independently.
#[derive(Clone, Copy, PartialEq, Eq)]
enum JavaStatus {
    Ready,
    Prepare,
    Configure,
}
type JavaScan<T = JavaStatus> = HashMap<(PathBuf, u32, Option<String>), T>;

fn java_for_scan<T: Copy>(
    cache: &mut JavaScan<T>,
    root: &Path,
    (major, component): (u32, Option<String>),
    check: impl FnOnce() -> T,
) -> T {
    *cache
        .entry((root.to_owned(), major, component))
        .or_insert_with(check)
}

fn determine_java(
    paths: &Paths,
    root: &Path,
    version: &str,
    cfg: &Config,
    row: &mut Row,
    progress: &Progress,
    cache: &mut JavaScan,
) {
    if !row.installed {
        return;
    }
    let status = java_for_scan(cache, root, java::requirements(root, version), || {
        match java::available_for_scan(paths, root, version, manual(cfg), progress) {
            Ok(true) => JavaStatus::Ready,
            Err(_) if manual(cfg).is_some() => JavaStatus::Configure,
            _ => JavaStatus::Prepare,
        }
    });
    if status != JavaStatus::Ready {
        row.installed = false;
        row.java_invalid = status == JavaStatus::Configure;
        row.java_missing = status == JavaStatus::Prepare;
    }
}
/// Publish the local identities first, without hashing any installed game,
/// assets, mod JAR, or Java inventory. All valid candidates are Pending.
pub(super) fn local_inventory(paths: &Paths, progress: &Progress) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    let pack_entries = modpacks::list_metadata(&paths.modpacks, progress)?;
    let counts = pack_entries.iter().fold(HashMap::new(), |mut m, e| {
        *m.entry(e.id.clone()).or_insert(0usize) += 1;
        m
    });
    for entry in pack_entries {
        progress.check()?;
        let mut row = Row::pack(entry);
        let entry = row.pack.as_ref().unwrap();
        if counts.get(&entry.id).copied().unwrap_or(0) > 1 {
            row.duplicate = true;
            row.id = format!(
                "{}:{}",
                entry.id,
                entry
                    .folder
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            );
        } else if entry.pack.is_some() && !row.broken {
            row.readiness = Readiness::Pending;
        }
        rows.push(row);
    }
    for entry in backend::local_version_metadata(&paths.minecraft, progress)? {
        progress.check()?;
        let mut row = Row::remote(entry);
        row.readiness = Readiness::Pending;
        rows.push(row);
    }
    Ok(rows)
}

struct PendingRows {
    order: std::collections::VecDeque<String>,
    by_id: HashMap<String, Row>,
}
impl PendingRows {
    fn new(rows: Vec<Row>) -> Self {
        let order = rows.iter().map(|r| r.id.clone()).collect();
        let by_id = rows.into_iter().map(|r| (r.id.clone(), r)).collect();
        Self { order, by_id }
    }
    fn take(&mut self, preferred: &str) -> Option<Row> {
        if let Some(row) = self.by_id.remove(preferred) {
            return Some(row);
        }
        while let Some(id) = self.order.pop_front() {
            if let Some(row) = self.by_id.remove(&id) {
                return Some(row);
            }
        }
        None
    }
}

/// Strict readiness is calculated once per row in the scan, in a single
/// worker. Prioritize the current selection between checks. All cached results
/// are scan-scoped and never replace the independent launch/install preflight.
pub(super) fn verify_local_rows(
    paths: &Paths,
    cfg: &Config,
    rows: Vec<Row>,
    progress: &Progress,
    preferred: &std::sync::Mutex<String>,
    mut emit: impl FnMut(Row) -> Result<()>,
) -> Result<()> {
    let mut waiting = PendingRows::new(
        rows.into_iter()
            .filter(|r| r.readiness == Readiness::Pending)
            .collect(),
    );
    let mut pack_scan = backend::ScanCache::default();
    let mut vanilla_scan = backend::ScanCache::default();
    let mut java_scan = JavaScan::new();
    let mut pack_runtime = HashMap::<(String, String, String), bool>::new();
    loop {
        progress.check()?;
        let selected = preferred
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let Some(mut row) = waiting.take(&selected) else {
            return Ok(());
        };
        // No optimistic Play state. Every expected integrity failure becomes
        // a known blocked/incomplete row, unexpected failures explicitly Retry.
        row.readiness = Readiness::Known;
        if let Some(entry) = row.pack.as_ref() {
            let Some(pack) = &entry.pack else {
                row.readiness = Readiness::Failed;
                emit(row)?;
                continue;
            };
            let (game, loader, version) =
                (pack.game.clone(), pack.loader.clone(), pack.version.clone());
            if let Err(error) = modpacks::verify_catalog_mods(&paths.modpacks, entry, progress) {
                progress.check()?;
                if let Some(mismatch) = error.downcast_ref::<modpacks::ManagedFileMismatch>() {
                    row.broken = true;
                    let entry = row.pack.as_mut().unwrap();
                    entry.broken = true;
                    entry.problem = Some(format!("missing_mod:{}", mismatch.relative));
                } else {
                    row.readiness = Readiness::Failed;
                }
                emit(row)?;
                continue;
            }
            let runtime = paths.modpacks.join(".runtime");
            let key = (game.clone(), loader.clone(), version.clone());
            let ready = if let Some(&ready) = pack_runtime.get(&key) {
                Ok(ready)
            } else {
                let result = backend::pack_ready_for_scan(
                    &runtime,
                    &game,
                    &loader,
                    &version,
                    progress,
                    &mut pack_scan,
                );
                if let Ok(ready) = &result {
                    pack_runtime.insert(key, *ready);
                }
                result
            };
            match ready {
                Ok(ready) => {
                    row.installed = ready;
                    determine_java(
                        paths,
                        &runtime,
                        &game,
                        cfg,
                        &mut row,
                        progress,
                        &mut java_scan,
                    );
                }
                Err(_) => row.readiness = Readiness::Failed,
            }
        } else {
            let id = row.id.clone();
            match vanilla_scan.ready(&paths.minecraft, &id, progress) {
                Ok(ready) => {
                    row.installed = ready;
                    row.broken = !ready;
                    determine_java(
                        paths,
                        &paths.minecraft,
                        &id,
                        cfg,
                        &mut row,
                        progress,
                        &mut java_scan,
                    );
                }
                Err(_) => row.readiness = Readiness::Failed,
            }
        }
        progress.check()?;
        emit(row)?;
    }
}

pub(super) fn verify_pack(
    paths: &Paths,
    entry: &modpacks::PackEntry,
    progress: &Progress,
) -> Result<modpacks::PackEntry> {
    modpacks::selected_metadata(&paths.modpacks, entry, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id: &str, kind: &str, installed: bool) -> Row {
        Row {
            id: id.into(),
            label: id.into(),
            kind: kind.into(),
            installed,
            broken: false,
            java_missing: false,
            java_invalid: false,
            pack: None,
            duplicate: false,
            readiness: Readiness::Known,
        }
    }
    #[test]
    fn metadata_inventory_exposes_pending_local_rows_without_hashing_payload() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().to_path_buf());
        let folder = paths.modpacks.join("Existing pack");
        std::fs::create_dir_all(folder.join("game/mods")).unwrap();
        std::fs::write(folder.join("game/mods/local.jar"), b"changed").unwrap();
        std::fs::write(folder.join("pack.json"), serde_json::to_vec(&serde_json::json!({
            "id": "11111111111111111111111111111111", "name": "Existing pack",
            "game": "1.16.5", "loader": "fabric", "version": "0.20.1",
            "managed_mods": {"mods/local.jar": {"size": 7, "sha1": "0000000000000000000000000000000000000000"}}
        })).unwrap()).unwrap();
        let version = paths.minecraft.join("versions/1.16.5");
        std::fs::create_dir_all(&version).unwrap();
        std::fs::write(
            version.join("1.16.5.json"),
            br#"{"id":"1.16.5","type":"release","libraries":[],"mainClass":"Game"}"#,
        )
        .unwrap();
        let progress = Progress::new();
        let rows = local_inventory(&paths, &progress).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|r| r.readiness == Readiness::Pending && r.action(false) == Action::Check)
        );
        let mut emitted = Vec::new();
        let priority = std::sync::Mutex::new("pack:11111111111111111111111111111111".to_owned());
        verify_local_rows(
            &paths,
            &Config::default(),
            rows,
            &progress,
            &priority,
            |row| {
                emitted.push(row);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[0].action(false), Action::IntegrityBlocked);
        assert_eq!(
            emitted[0].pack.as_ref().unwrap().problem.as_deref(),
            Some("missing_mod:mods/local.jar")
        );
        assert_eq!(emitted[1].action(false), Action::Download);
        assert_eq!(
            std::fs::read(folder.join("game/mods/local.jar")).unwrap(),
            b"changed"
        );
    }

    #[test]
    fn pending_local_metadata_overrides_remote_and_survives_installed_filter() {
        let mut pending = row("1.16.5", "release", false);
        pending.readiness = Readiness::Pending;
        let remote = [
            row("1.16.5", "release", false),
            row("1.20.4", "release", false),
        ];
        let mut cfg = Config::default();
        let all = merge_rows(&[pending.clone()], &remote, &cfg);
        assert_eq!(all[0].action(false), Action::Check);
        assert_eq!(all[1].action(false), Action::Download);
        cfg.show_installed_only = true;
        assert_eq!(merge_rows(&[pending.clone()], &remote, &cfg).len(), 1);
        pending.readiness = Readiness::Known;
        assert!(merge_rows(&[pending], &remote, &cfg).is_empty());
    }

    #[test]
    fn verification_prioritizes_changed_selection_without_repeating_a_row() {
        let mut rows = PendingRows::new(vec![
            row("one", "release", false),
            row("two", "release", false),
            row("three", "release", false),
        ]);
        assert_eq!(rows.take("three").unwrap().id, "three");
        assert_eq!(rows.take("two").unwrap().id, "two");
        assert_eq!(rows.take("missing").unwrap().id, "one");
        assert!(rows.take("one").is_none());
    }

    #[test]
    fn missing_pack_never_falls_back() {
        assert_eq!(
            choose_id(&[row("1.21", "release", true)], "pack:absent", "1.21"),
            ""
        );
    }
    #[test]
    fn fresh_version_offers_install_only_and_ready_version_offers_play() {
        assert_eq!(row("a", "release", false).action(false), Action::Download);
        assert_eq!(Action::Download.key(), "action_install");
        assert_eq!(Action::PreparePack.key(), "prepare_pack");
        assert_eq!(Action::InstallJava.key(), "java_setup");
        let mut incomplete = row("a", "release", false);
        incomplete.broken = true;
        assert_eq!(incomplete.action(false), Action::Download);
        assert_eq!(row("a", "release", true).action(false), Action::Play);
        assert_eq!(row("a", "release", true).action(true), Action::SignIn);
    }
    #[test]
    fn damaged_existing_pack_is_blocked_not_prepared() {
        let mut damaged = Row::pack(modpacks::PackEntry {
            id: "pack:test".into(),
            folder: PathBuf::from("test"),
            pack: Some(modpacks::Pack {
                name: "Test".into(),
                game: "1.20.4".into(),
                loader: "fabric".into(),
                version: "0.16.0".into(),
            }),
            broken: true,
            problem: Some("missing_mod".into()),
        });
        assert_eq!(damaged.action(false), Action::IntegrityBlocked);
        assert_eq!(damaged.action(true), Action::IntegrityBlocked);
        damaged.duplicate = true;
        assert_eq!(damaged.action(false), Action::Resolve);
        damaged.duplicate = false;
        damaged.pack.as_mut().unwrap().pack = None;
        assert_eq!(damaged.action(false), Action::OpenFolder);
    }
    #[test]
    fn filter_search_and_exact() {
        let mut cfg = Config::default();
        cfg.show_snapshots = false;
        cfg.show_installed_only = true;
        let local = [
            row("1.21.1", "release", true),
            row("1.21", "release", true),
            row("w1", "snapshot", true),
        ];
        let merged = merge_rows(&local, &[row("1.22", "release", false)], &cfg);
        assert_eq!(merged.len(), 2);
        assert_eq!(matching_ids(&merged, "1.21"), vec![1, 0]);
    }
    #[test]
    fn ui08_incomplete_manual_never_traps_a_ready_game_in_configure_java() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().join("ftx"));
        let version = "1.20.4";
        let java =
            temp.path()
                .join("external/bin")
                .join(if cfg!(windows) { "java.exe" } else { "java" });
        std::fs::create_dir_all(java.parent().unwrap()).unwrap();
        std::fs::write(&java, b"external").unwrap();
        let cfg = Config {
            java_mode: "manual".into(),
            java_path: java.display().to_string(),
            ..Config::default()
        };
        let mut selected = row(version, "release", true);
        determine_java(
            &paths,
            &paths.minecraft,
            version,
            &cfg,
            &mut selected,
            &Progress::new(),
            &mut JavaScan::new(),
        );
        // A trusted system peer may already be present. If not, the primary
        // action must prepare Java automatically instead of opening Settings.
        let has_peer =
            java::available_for_scan(&paths, &paths.minecraft, version, None, &Progress::new())
                .unwrap();
        assert_eq!(
            selected.action(false),
            if has_peer {
                Action::Play
            } else {
                Action::InstallJava
            }
        );
        assert!(!paths.minecraft.join("runtime").exists());
        assert_eq!(std::fs::read(&java).unwrap(), b"external");
    }

    #[test]
    fn java_scan_reuses_only_equal_root_and_requirements() {
        let mut cache = JavaScan::new();
        let root = Path::new("library");
        assert!(java_for_scan(
            &mut cache,
            root,
            (17, Some("gamma".into())),
            || true
        ));
        assert!(java_for_scan(
            &mut cache,
            root,
            (17, Some("gamma".into())),
            || panic!("duplicate Java probe")
        ));
        assert!(!java_for_scan(
            &mut cache,
            root,
            (17, Some("other".into())),
            || false
        ));
        assert!(!java_for_scan(
            &mut cache,
            Path::new("other-library"),
            (17, Some("gamma".into())),
            || false
        ));
        assert!(!java_for_scan(
            &mut cache,
            root,
            (21, Some("gamma".into())),
            || false
        ));
    }

    #[test]
    fn remote_version_rows_keep_publisher_order_and_local_readiness() {
        let cfg = Config::default();
        let local = [
            row("2.0", "release", true),
            row("local-only", "release", true),
        ];
        let remote = [row("3.0", "release", false), row("2.0", "release", false)];
        let rows = merge_rows(&local, &remote, &cfg);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["3.0", "2.0", "local-only"]
        );
        assert!(rows[1].installed);
        assert!(!rows[0].installed);
    }

    #[test]
    fn validate_version_paths() {
        assert!(safe_id("1.21.1"));
        assert!(!safe_id("../saves"));
        assert!(!safe_id("x:y"));
    }
}
