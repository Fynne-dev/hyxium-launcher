//! Per-world listing and `Saves/<World>/config.json` mod toggles.
//!
//! Always backs up `config.json` before modifying it and preserves all unknown fields.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::{Map, Value};
use tracing::info;

use crate::config::write_json_atomic;
use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;

const WORLD_CONFIG_FILE: &str = "config.json";
const WORLD_MODS_DIR: &str = "mods";
const WORLD_PREVIEW_FILE: &str = "preview.png";

/// Summary of a Hytale world inside `<instance>/Saves/<World>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldInfo {
    pub folder_name: String,
    pub server_name: Option<String>,
    pub game_mode: Option<String>,
    pub config_path: PathBuf,
    pub has_preview_png: bool,
    /// Per-world mod toggles from `config.json["Mods"]["Group:Name"]["Enabled"]`.
    pub mod_toggles: BTreeMap<String, bool>,
    /// World-local `.jar`/`.zip` files directly under `Saves/<World>/mods/`.
    pub world_local_mod_files: Vec<String>,
    /// Mod config/data subdirectories under `Saves/<World>/mods/<Group>_<Name>/`.
    pub mod_config_dirs: Vec<String>,
}

/// Lists all worlds under `saves_dir` that contain a `config.json`.
pub fn list_worlds(saves_dir: &Path) -> Result<Vec<WorldInfo>> {
    if !saves_dir.exists() {
        return Ok(Vec::new());
    }

    let mut worlds = Vec::new();
    let entries = fs::read_dir(saves_dir).map_err(|source| HyxiumError::Io {
        context: format!("Listing worlds in {}", redact_home_path(saves_dir)),
        source,
    })?;

    for entry_res in entries {
        let entry = entry_res.map_err(|source| HyxiumError::Io {
            context: format!("Reading entry in {}", redact_home_path(saves_dir)),
            source,
        })?;
        let world_dir = entry.path();
        if !world_dir.is_dir() {
            continue;
        }
        let Some(folder_name) = world_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if folder_name.starts_with('.') {
            continue;
        }

        let config_path = world_dir.join(WORLD_CONFIG_FILE);
        if !config_path.is_file() {
            continue;
        }

        let info = inspect_world(&world_dir, folder_name, &config_path)?;
        worlds.push(info);
    }

    worlds.sort_by(|a, b| {
        a.folder_name
            .to_lowercase()
            .cmp(&b.folder_name.to_lowercase())
    });
    Ok(worlds)
}

/// Updates a single mod's `"Enabled"` flag in `Saves/<world_folder>/config.json`.
///
/// Creates a timestamped backup of `config.json` before writing and preserves all unknown fields.
/// Returns the backup file path.
pub fn set_world_mod_enabled(
    saves_dir: &Path,
    world_folder: &str,
    mod_id: &str,
    enabled: bool,
    backup_root: &Path,
) -> Result<PathBuf> {
    set_world_mods_batch(
        saves_dir,
        world_folder,
        &[(mod_id.to_owned(), enabled)],
        backup_root,
    )
}

/// Updates multiple mods' `"Enabled"` flags in `Saves/<world_folder>/config.json` in one atomic
/// write after backing up the original `config.json`. Preserves all unknown fields.
pub fn set_world_mods_batch(
    saves_dir: &Path,
    world_folder: &str,
    updates: &[(String, bool)],
    backup_root: &Path,
) -> Result<PathBuf> {
    validate_world_folder(world_folder)?;
    let config_path = saves_dir.join(world_folder).join(WORLD_CONFIG_FILE);
    if !config_path.is_file() {
        return Err(HyxiumError::WorldNotFound(world_folder.to_owned()));
    }

    let raw = fs::read_to_string(&config_path).map_err(|source| HyxiumError::Io {
        context: format!("Reading world config {}", redact_home_path(&config_path)),
        source,
    })?;
    let mut root: Value = serde_json::from_str(&raw).map_err(|source| HyxiumError::Json {
        context: format!("Parsing world config {}", redact_home_path(&config_path)),
        source,
    })?;

    let Some(root_obj) = root.as_object_mut() else {
        return Err(HyxiumError::InvalidWorldConfig {
            world: world_folder.to_owned(),
            reason: "Top-level config.json value is not a JSON object.".to_owned(),
        });
    };

    // Always back up the original config.json BEFORE writing changes.
    let backup_path = backup_world_config(&config_path, world_folder, backup_root)?;

    let mods_val = root_obj
        .entry("Mods".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !mods_val.is_object() {
        return Err(HyxiumError::InvalidWorldConfig {
            world: world_folder.to_owned(),
            reason: "'Mods' field in config.json is not a JSON object.".to_owned(),
        });
    }

    if let Some(mods_map) = mods_val.as_object_mut() {
        for (mod_id, enabled) in updates {
            let trimmed = mod_id.trim();
            if trimmed.is_empty() {
                continue;
            }
            let entry_val = mods_map
                .entry(trimmed.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(entry_obj) = entry_val.as_object_mut() {
                entry_obj.insert("Enabled".to_owned(), Value::Bool(*enabled));
            } else {
                let mut obj = Map::new();
                obj.insert("Enabled".to_owned(), Value::Bool(*enabled));
                *entry_val = Value::Object(obj);
            }
        }
    }

    write_json_atomic(&config_path, &root)?;
    info!(
        "Updated {} mod toggle(s) for world '{}' (backup: {})",
        updates.len(),
        world_folder,
        redact_home_path(&backup_path)
    );
    Ok(backup_path)
}

fn inspect_world(world_dir: &Path, folder_name: &str, config_path: &Path) -> Result<WorldInfo> {
    let raw = fs::read_to_string(config_path).map_err(|source| HyxiumError::Io {
        context: format!("Reading world config {}", redact_home_path(config_path)),
        source,
    })?;
    let root: Value = serde_json::from_str(&raw).map_err(|source| HyxiumError::Json {
        context: format!("Parsing world config {}", redact_home_path(config_path)),
        source,
    })?;

    let server_name = root
        .get("ServerName")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let game_mode = root
        .get("Defaults")
        .and_then(|d| d.get("GameMode"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let mut mod_toggles = BTreeMap::new();
    if let Some(mods_obj) = root.get("Mods").and_then(Value::as_object) {
        for (mod_id, mod_entry) in mods_obj {
            if let Some(enabled) = mod_entry.get("Enabled").and_then(Value::as_bool) {
                mod_toggles.insert(mod_id.clone(), enabled);
            }
        }
    }

    let (world_local_mod_files, mod_config_dirs) =
        scan_world_mods_subdir(&world_dir.join(WORLD_MODS_DIR));

    Ok(WorldInfo {
        folder_name: folder_name.to_owned(),
        server_name,
        game_mode,
        config_path: config_path.to_path_buf(),
        has_preview_png: world_dir.join(WORLD_PREVIEW_FILE).is_file(),
        mod_toggles,
        world_local_mod_files,
        mod_config_dirs,
    })
}

fn scan_world_mods_subdir(world_mods_dir: &Path) -> (Vec<String>, Vec<String>) {
    let mut local_files = Vec::new();
    let mut config_dirs = Vec::new();

    let Ok(entries) = fs::read_dir(world_mods_dir) else {
        return (local_files, config_dirs);
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            config_dirs.push(name.to_owned());
        } else if path.is_file() {
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".jar") || lower.ends_with(".zip") {
                local_files.push(name.to_owned());
            }
        }
    }

    local_files.sort();
    config_dirs.sort();
    (local_files, config_dirs)
}

fn backup_world_config(
    config_path: &Path,
    world_folder: &str,
    backup_root: &Path,
) -> Result<PathBuf> {
    let dir = backup_root.join("world-configs");
    fs::create_dir_all(&dir).map_err(|source| HyxiumError::Io {
        context: format!("Creating world backup folder {}", redact_home_path(&dir)),
        source,
    })?;

    let safe_world: String = world_folder
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ts = Timestamp::now().strftime("%Y%m%d-%H%M%S").to_string();
    let backup_path = dir.join(format!("{safe_world}-{ts}-config.json"));

    fs::copy(config_path, &backup_path).map_err(|source| HyxiumError::Io {
        context: format!(
            "Backing up {} to {}",
            redact_home_path(config_path),
            redact_home_path(&backup_path)
        ),
        source,
    })?;

    Ok(backup_path)
}

fn validate_world_folder(name: &str) -> Result<()> {
    if name.is_empty() || name.contains("..") || name.contains('/') || name.contains('\\') {
        return Err(HyxiumError::WorldNotFound(name.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn toggling_world_mod_backs_up_and_preserves_unknown_fields() -> Result<()> {
        let dir = TempDir::new().map_err(|source| HyxiumError::Io {
            context: "tempdir".into(),
            source,
        })?;
        let saves = dir.path().join("Saves");
        let backups = dir.path().join("backups");
        let world = saves.join("New World");
        fs::create_dir_all(world.join("mods").join("AdOmnia_AdOmnia")).map_err(|source| {
            HyxiumError::Io {
                context: "create world".into(),
                source,
            }
        })?;
        fs::write(world.join("mods").join("Skyblock_Utils-1.0.0.jar"), b"jar").map_err(
            |source| HyxiumError::Io {
                context: "world local jar".into(),
                source,
            },
        )?;

        let original_json = r#"{
  "Version": 4,
  "ServerName": "Hytale Server",
  "Defaults": { "World": "default", "GameMode": "Adventure" },
  "CustomUnknownField": { "KeepMe": 42, "Nested": ["a", "b"] },
  "Mods": {
    "AdOmnia:AdOmnia": { "Enabled": true, "CustomModProp": "stay" },
    "JarHax:EyeSpy": { "Enabled": false }
  },
  "AuthCredentialStore": { "Type": "Encrypted", "Path": "auth.enc" }
}"#;
        fs::write(world.join("config.json"), original_json).map_err(|source| HyxiumError::Io {
            context: "write config".into(),
            source,
        })?;

        let worlds = list_worlds(&saves)?;
        assert_eq!(worlds.len(), 1);
        assert_eq!(worlds[0].folder_name, "New World");
        assert_eq!(worlds[0].game_mode.as_deref(), Some("Adventure"));
        assert_eq!(worlds[0].mod_toggles.get("AdOmnia:AdOmnia"), Some(&true));
        assert_eq!(worlds[0].mod_toggles.get("JarHax:EyeSpy"), Some(&false));
        assert_eq!(
            worlds[0].world_local_mod_files,
            vec!["Skyblock_Utils-1.0.0.jar"]
        );
        assert_eq!(worlds[0].mod_config_dirs, vec!["AdOmnia_AdOmnia"]);

        // Toggle AdOmnia off and enable a brand-new mod ID.
        let backup = set_world_mods_batch(
            &saves,
            "New World",
            &[
                ("AdOmnia:AdOmnia".to_owned(), false),
                ("HyFlux:HyFlux".to_owned(), true),
            ],
            &backups,
        )?;
        assert!(backup.is_file());

        // Verify backup still has original unmodified content.
        let backup_text = fs::read_to_string(&backup).map_err(|source| HyxiumError::Io {
            context: "read backup".into(),
            source,
        })?;
        assert!(backup_text.contains(r#""Enabled": true"#));

        // Verify updated config preserved ALL unknown top-level and per-mod fields!
        let updated_raw =
            fs::read_to_string(world.join("config.json")).map_err(|source| HyxiumError::Io {
                context: "read updated config".into(),
                source,
            })?;
        let parsed: Value =
            serde_json::from_str(&updated_raw).map_err(|source| HyxiumError::Json {
                context: "parse updated config".into(),
                source,
            })?;
        assert_eq!(parsed["CustomUnknownField"]["KeepMe"], Value::from(42));
        assert_eq!(
            parsed["AuthCredentialStore"]["Path"],
            Value::from("auth.enc")
        );
        assert_eq!(
            parsed["Mods"]["AdOmnia:AdOmnia"]["Enabled"],
            Value::from(false)
        );
        assert_eq!(
            parsed["Mods"]["AdOmnia:AdOmnia"]["CustomModProp"],
            Value::from("stay")
        );
        assert_eq!(
            parsed["Mods"]["JarHax:EyeSpy"]["Enabled"],
            Value::from(false)
        );
        assert_eq!(
            parsed["Mods"]["HyFlux:HyFlux"]["Enabled"],
            Value::from(true)
        );
        Ok(())
    }
}
