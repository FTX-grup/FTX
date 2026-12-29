//! Native Minecraft/Java installation and pinned mod-loader backend.
mod library_integrity;
mod loaders;
mod manifest_migration;
mod minecraft;
mod processors;
mod runtime;
mod transfer;

pub use loaders::{
    install_loader, loader_catalog, loader_id, loader_versions, pack_ready, prepare_pack_runtime,
};
pub(crate) use loaders::{pack_preflight_for_play, pack_ready_for_scan};
pub(crate) use minecraft::{ScanCache, local_version_metadata, remote_version_entries};
pub use minecraft::{
    VersionEntry, catalog, classpath, install, is_ready, load_manifest, natives_dir, rules_allow,
};
pub use runtime::{install_java, runtime_component_for};
pub use transfer::{
    DownloadSpec, atomic_write_missing, download_file, download_files, ensure_missing_or_valid,
    matches,
};

pub(crate) use transfer::{
    DownloadFailure, MODRINTH_GROWTH_BUDGET, ResponseLengthMismatch, download_modpack_files,
    no_link, read_file_limited, safe_destination,
};

#[cfg(test)]
pub(crate) fn attest_fixture(root: &std::path::Path, id: &str, expected: &serde_json::Value) {
    minecraft::pin_loader_profile(root, id, expected).unwrap();
}
