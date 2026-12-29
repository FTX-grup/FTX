/// The product version is Cargo package metadata, not a network protocol version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const USER_AGENT: &str = concat!("FTX/", env!("CARGO_PKG_VERSION"));

pub mod auth;
pub mod backend;
pub mod config;
pub mod i18n;
pub mod java;
pub mod launch;
pub mod modpacks;
pub mod paths;
pub mod progress;
pub mod ui;
mod windows_names;
