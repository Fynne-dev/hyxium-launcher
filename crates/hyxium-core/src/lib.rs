//! Core business logic for Hyxium Launcher.
//!
//! This crate intentionally contains zero UI code so all instance, mod,
//! modpack, and platform operations can be tested thoroughly in isolation.

pub mod config;
pub mod error;
pub mod instances;
pub mod logging;
pub mod mods;
pub mod platform;
pub mod worlds;

pub use config::{APP_DATA_FOLDER_NAME, AppSettings, default_app_data_dir};
pub use error::{HyxiumError, Result};
pub use instances::{
    FirstRunReport, InstanceManager, InstanceMeta, LinkKind, LinkStatus, RecoveryReport,
    SwitchJournal, SwitchOperation,
};
pub use logging::{redact_home_in_str, redact_home_path};
pub use mods::{
    InstalledMod, InstanceModsReport, ModKind, ModManifest, ModWarning, WarningSeverity,
};
pub use platform::{NativePlatform, PlatformOps};
pub use worlds::WorldInfo;
