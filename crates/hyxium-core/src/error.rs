use thiserror::Error;

/// Canonical result type for `hyxium-core`.
pub type Result<T> = std::result::Result<T, HyxiumError>;

/// Errors returned by `hyxium-core` operations.
#[derive(Debug, Error)]
pub enum HyxiumError {
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("{context}: {source}")]
    Json {
        context: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("Hytale appears to be running ({0}). Close Hytale before making changes.")]
    HytaleRunning(String),

    #[error("Hytale UserData folder is not configured. Select it in Settings first.")]
    HytaleFolderNotConfigured,

    #[error("Hytale UserData folder does not exist: {0}")]
    HytaleFolderNotFound(String),

    #[error("Official Hytale Launcher path is not configured. Select it in Settings.")]
    LauncherNotConfigured,

    #[error("Official Hytale Launcher was not found at: {0}")]
    LauncherNotFound(String),

    #[error("Instance '{0}' was not found.")]
    InstanceNotFound(String),

    #[error("An instance named '{0}' already exists.")]
    InstanceAlreadyExists(String),

    #[error("Cannot delete the currently active instance '{0}'. Switch to another instance first.")]
    InstanceIsActive(String),

    #[error("Invalid instance name: {0}")]
    InvalidInstanceName(String),

    #[error("Refusing to remove '{0}' because it is not a directory junction or symlink.")]
    NotALink(String),

    #[error(
        "Refusing to overwrite real Hytale folder '{folder}' at '{path}'. Run first-run import or back it up first."
    )]
    RealDirectoryBlocksSwitch { folder: String, path: String },

    #[error("Failed to move '{path}' to Recycle Bin / Trash: {message}")]
    TrashFailed { path: String, message: String },

    #[error("Failed to launch official Hytale Launcher: {0}")]
    LaunchFailed(String),

    #[error("Platform operation failed: {0}")]
    Platform(String),

    #[error("Recovery failed: {0}")]
    RecoveryFailed(String),

    #[error("Invalid mod file '{file}': {reason}")]
    InvalidModFile { file: String, reason: String },

    #[error("Mod file '{0}' is already installed in this instance.")]
    ModAlreadyInstalled(String),

    #[error("Mod file '{0}' was not found in this instance.")]
    ModNotFound(String),

    #[error("World '{0}' was not found or has no config.json.")]
    WorldNotFound(String),

    #[error("Invalid world config.json for '{world}': {reason}")]
    InvalidWorldConfig { world: String, reason: String },

    #[error("Credential store error: {0}")]
    SecretStore(String),

    #[error("No CurseForge API key is configured. Add one in Settings or via the setup screen.")]
    CurseForgeKeyMissing,

    #[error(
        "CurseForge rejected your API key (HTTP 401/403). Check or replace your key in Settings."
    )]
    CurseForgeKeyRejected,

    #[error(
        "CurseForge rate limit reached (HTTP 429). Please wait {retry_after_secs}s and try again."
    )]
    CurseForgeRateLimited { retry_after_secs: u64 },

    #[error("Cannot reach CurseForge (offline or network error): {0}")]
    CurseForgeOffline(String),

    #[error("CurseForge API returned an error: {0}")]
    CurseForgeApi(String),

    #[error("Download blocked: invalid or insecure URL.")]
    InsecureUrl,

    #[error("Hash verification failed for '{file}': expected {expected}, got {actual}.")]
    HashMismatch {
        file: String,
        expected: String,
        actual: String,
    },

    #[error("Invalid modpack: {0}")]
    InvalidModpack(String),

    #[error("Unsafe archive path rejected (zip-slip protection): {0}")]
    UnsafeArchivePath(String),

    #[error("Archive safety limit exceeded: {0}")]
    ArchiveLimitExceeded(String),

    #[error(
        "Export blocked: {0} potential secret or personal data finding(s) must be redacted, excluded, or confirmed first."
    )]
    UnresolvedSecretFindings(usize),

    #[error(
        "Cannot bundle local mod '{0}' without explicit redistribution permission confirmation."
    )]
    PermissionNotConfirmed(String),

    #[error("Instance '{0}' was not imported from a modpack, so no baseline exists for diffing.")]
    ModpackOriginMissing(String),

    #[error("Invalid share code: {0}")]
    InvalidShareCode(String),

    #[error(
        "Cannot reach share server ({0}). Local instances, mods, and .zip packs still work offline."
    )]
    ShareServerOffline(String),

    #[error("Share server error: {0}")]
    ShareServerApi(String),
}
