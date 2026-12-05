use std::fs;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use serde::{Deserialize, Serialize};

use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;

/// Folder name under the OS app-data directory and credential store service name.
pub const APP_DATA_FOLDER_NAME: &str = "HyxiumLauncher";

const SETTINGS_FILE_NAME: &str = "settings.json";
const FALLBACK_SHARE_SERVER_URL: &str = "http://127.0.0.1:8080";

/// Persistent non-secret application settings stored in `settings.json`.
///
/// Secrets such as CurseForge API keys and pack owner keys are NEVER stored here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    /// Path to Hytale's `UserData` folder (auto-detected or user-selected).
    pub hytale_user_data_dir: Option<PathBuf>,
    /// Path to the official Hytale Launcher executable.
    pub hytale_launcher_path: Option<PathBuf>,
    /// Currently active instance ID, if any.
    pub active_instance_id: Option<String>,
    /// Whether the initial first-run backup & import has completed.
    pub initialized_first_run: bool,
    /// Path to the first-run backup directory created before touching `UserData`.
    pub initial_backup_dir: Option<PathBuf>,
    /// Base URL for the optional modpack share server.
    #[serde(default = "default_share_server_url")]
    pub share_server_url: String,
}

fn default_share_server_url() -> String {
    normalize_default_share_url(option_env!("HYXIUM_DEFAULT_SHARE_SERVER_URL"))
}

fn normalize_default_share_url(raw: Option<&str>) -> String {
    raw.map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or(FALLBACK_SHARE_SERVER_URL)
        .to_owned()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            hytale_user_data_dir: None,
            hytale_launcher_path: None,
            active_instance_id: None,
            initialized_first_run: false,
            initial_backup_dir: None,
            share_server_url: default_share_server_url(),
        }
    }
}

/// Returns the default OS-specific Hyxium Launcher data directory.
pub fn default_app_data_dir() -> Option<PathBuf> {
    let base_dirs = BaseDirs::new()?;
    Some(base_dirs.data_dir().join(APP_DATA_FOLDER_NAME))
}

impl AppSettings {
    /// Loads `settings.json` from `app_data_dir`, returning defaults if it does not exist yet.
    pub fn load(app_data_dir: &Path) -> Result<Self> {
        let path = app_data_dir.join(SETTINGS_FILE_NAME);
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path).map_err(|source| HyxiumError::Io {
            context: format!("Reading settings from {}", redact_home_path(&path)),
            source,
        })?;
        serde_json::from_str(&raw).map_err(|source| HyxiumError::Json {
            context: format!("Parsing settings from {}", redact_home_path(&path)),
            source,
        })
    }

    /// Atomically persists `settings.json` to `app_data_dir`.
    pub fn save(&self, app_data_dir: &Path) -> Result<()> {
        fs::create_dir_all(app_data_dir).map_err(|source| HyxiumError::Io {
            context: format!(
                "Creating app data directory {}",
                redact_home_path(app_data_dir)
            ),
            source,
        })?;
        let target = app_data_dir.join(SETTINGS_FILE_NAME);
        write_json_atomic(&target, self)
    }
}

/// Writes a JSON value atomically via a temporary sibling file and rename.
pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| HyxiumError::Io {
        context: format!("Creating directory {}", redact_home_path(parent)),
        source,
    })?;

    let serialized = serde_json::to_string_pretty(value).map_err(|source| HyxiumError::Json {
        context: format!("Serializing JSON for {}", redact_home_path(path)),
        source,
    })?;

    let tmp_name = format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("hyxium")
    );
    let tmp_path = parent.join(tmp_name);

    fs::write(&tmp_path, serialized).map_err(|source| HyxiumError::Io {
        context: format!("Writing temporary file {}", redact_home_path(&tmp_path)),
        source,
    })?;

    // On Windows, `fs::rename` fails if the destination already exists on older filesystems
    // or specific error paths; try rename and fall back to replace if needed.
    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        if path.exists() {
            fs::remove_file(path).map_err(|source| HyxiumError::Io {
                context: format!("Replacing existing file {}", redact_home_path(path)),
                source,
            })?;
            fs::rename(&tmp_path, path).map_err(|source| HyxiumError::Io {
                context: format!("Finalizing atomic write to {}", redact_home_path(path)),
                source,
            })?;
        } else {
            return Err(HyxiumError::Io {
                context: format!("Finalizing atomic write to {}", redact_home_path(path)),
                source: rename_err,
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn settings_round_trip() -> Result<()> {
        let dir = TempDir::new().map_err(|source| HyxiumError::Io {
            context: "tempdir".into(),
            source,
        })?;
        let settings = AppSettings {
            hytale_user_data_dir: Some(PathBuf::from("/fake/hytale/UserData")),
            hytale_launcher_path: Some(PathBuf::from("/fake/hytale-launcher.exe")),
            active_instance_id: Some("default".into()),
            initialized_first_run: true,
            initial_backup_dir: Some(PathBuf::from("/fake/backups/initial")),
            share_server_url: "http://127.0.0.1:9000".into(),
        };
        settings.save(dir.path())?;
        let loaded = AppSettings::load(dir.path())?;
        assert_eq!(loaded.hytale_user_data_dir, settings.hytale_user_data_dir);
        assert_eq!(loaded.active_instance_id, settings.active_instance_id);
        assert!(loaded.initialized_first_run);
        assert_eq!(loaded.share_server_url, "http://127.0.0.1:9000");
        assert_eq!(normalize_default_share_url(None), "http://127.0.0.1:8080");
        assert_eq!(
            normalize_default_share_url(Some("   ")),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            normalize_default_share_url(Some(" https://share.example.test/ ")),
            "https://share.example.test"
        );
        Ok(())
    }
}
