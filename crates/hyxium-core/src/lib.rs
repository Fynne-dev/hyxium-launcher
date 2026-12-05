//! Core business logic for Hyxium Launcher.
//!
//! This crate intentionally contains zero UI code so all instance, mod,
//! modpack, and platform operations can be tested thoroughly in isolation.

pub mod config;
pub mod curseforge;
pub mod error;
pub mod instances;
pub mod logging;
pub mod modpacks;
pub mod mods;
pub mod platform;
pub mod secrets;
pub mod share;
pub mod worlds;

pub use config::{APP_DATA_FOLDER_NAME, AppSettings, default_app_data_dir};
pub use curseforge::install::{
    AvailableModUpdate, CfLinkEntry, CfLinksStore, InstallSummary, ManualDownloadItem,
};
pub use curseforge::manual::{
    ManualMatchResult, default_downloads_dir, import_manual_file_for_item,
    scan_folder_for_manual_matches,
};
pub use curseforge::{
    CURSEFORGE_CONSOLE_URL, CfCategory, CfMod, CfModFile, CfPagination, CfSearchQuery,
    CfSearchResult, CfSortField, CurseForgeClient,
};
pub use error::{HyxiumError, Result};
pub use instances::{
    FirstRunReport, InstanceManager, InstanceMeta, LinkKind, LinkStatus, RecoveryReport,
    SwitchJournal, SwitchOperation,
};
pub use logging::{redact_home_in_str, redact_home_path};
pub use modpacks::export::{
    ExportCandidateConfig, ExportCandidateMod, ExportCandidateWorld, ExportPlanRequest,
    ExportReview, ExportScanCandidates, ExportSummary, PlannedEntryKind, PlannedZipEntry,
    build_share_server_zip_bytes, execute_zip_export, prepare_export_review,
    scan_instance_for_export,
};
pub use modpacks::import::{
    ImportReport, ModpackPreview, import_modpack_zip, import_modpack_zip_with_share_code,
    preview_modpack_zip,
};
pub use modpacks::scanner::{
    FindingKind, FindingResolution, SecretFinding, apply_redactions_to_copy, scan_text_content,
};
pub use modpacks::update::{
    ModpackUpdateDiff, ModpackUpdateReport, apply_modpack_update, preview_modpack_update,
};
pub use modpacks::{
    MODPACK_FORMAT_VERSION, ModpackBundledMod, ModpackCurseForgeMod, ModpackManifest,
    ModpackOrigin, PublishedPackRecord,
};
pub use mods::{
    InstalledMod, InstanceModsReport, ModKind, ModManifest, ModWarning, WarningSeverity,
};
pub use platform::{NativePlatform, PlatformOps};
pub use secrets::{
    ApiKeySource, KeyringSecretStore, MemorySecretStore, SecretStore, curseforge_key_source,
    get_pack_owner_key, remove_pack_owner_key, remove_user_curseforge_api_key,
    resolve_curseforge_api_key, save_pack_owner_key, save_user_curseforge_api_key,
};
pub use share::{CreatedSharePack, ShareClient, SharedPackInfo, normalize_share_code};
pub use worlds::WorldInfo;
