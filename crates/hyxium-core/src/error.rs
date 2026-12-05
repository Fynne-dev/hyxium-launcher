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
}
