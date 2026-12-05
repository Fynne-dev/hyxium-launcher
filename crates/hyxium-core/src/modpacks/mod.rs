//! Modpack `.zip` format, privacy/secret scanner, export, untrusted import, and safe updates.
//!
//! Layout inside a `.zip` modpack:
//! - `modpack.json` (format version 1 manifest; NEVER stores API keys or cached CurseForge API metadata)
//! - optional `icon.png` / `icon.jpg` / `icon.webp`
//! - `overrides/...` (allowlisted config files, optional permission-confirmed local mods in `overrides/Mods/`,
//!   and optional worlds in `overrides/Saves/<World>/` only when explicitly enabled by the user)

pub mod export;
pub mod import;
pub mod scanner;
pub mod update;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::curseforge::bytes_to_hex;
use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;

pub const MODPACK_FORMAT_VERSION: u32 = 1;
pub const MODPACK_MANIFEST_FILE: &str = "modpack.json";
pub const MODPACK_ORIGIN_FILE: &str = "modpack_origin.json";
pub const PUBLISHED_PACK_FILE: &str = "published_pack.json";
pub const MODPACK_OVERRIDES_DIR: &str = "overrides";

/// Maximum compressed `.zip` size accepted for local modpack imports (256 MiB).
pub const MAX_IMPORT_ZIP_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum total uncompressed size extracted from a local modpack `.zip` (512 MiB).
pub const MAX_IMPORT_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of archive entries allowed in a modpack `.zip`.
pub const MAX_IMPORT_ENTRIES: usize = 5_000;
/// Maximum size of `modpack.json` (2 MiB).
pub const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum size of a pack icon file (2 MiB).
pub const MAX_ICON_BYTES: u64 = 2 * 1024 * 1024;

/// Allowlisted text/config file extensions that may be exported in `overrides/`.
pub const ALLOWLISTED_CONFIG_EXTENSIONS: &[&str] = &[
    "json",
    "toml",
    "yml",
    "yaml",
    "cfg",
    "ini",
    "properties",
    "txt",
    "conf",
];

/// Allowlisted image extensions for the optional pack icon.
pub const ALLOWLISTED_ICON_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];

/// Denied extensions that must NEVER be exported or extracted into an instance.
pub const DENIED_EXTENSIONS: &[&str] = &[
    "log", "bak", "env", "key", "pem", "crt", "p12", "pfx", "enc", "db", "db-shm", "db-wal",
    "sqlite", "sqlite3", "exe", "dll", "msi", "bat", "cmd", "ps1", "sh", "vbs", "scr", "com",
    "appimage", "dylib", "so",
];

/// Denied filenames (case-insensitive) that must NEVER be exported or extracted.
pub const DENIED_FILENAMES: &[&str] = &[
    "auth.enc",
    "account.dat",
    "credentials.json",
    "token.json",
    "tokens.json",
    "secrets.json",
    "cf_links.json",
    "instance.json",
    "modpack_origin.json",
    "published_pack.json",
    ".installed.json",
    ".env",
    "id_rsa",
    "id_ed25519",
];

/// Denied directory names anywhere in a relative path (case-insensitive).
pub const DENIED_DIR_NAMES: &[&str] = &[".keys", ".git", ".ssh", "logs", "crash-reports"];

/// A CurseForge-hosted mod entry inside `modpack.json`.
///
/// Respects CurseForge API terms by storing only stable IDs and locally-verified file info
/// (never caching API descriptions, icons, or download URLs).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModpackCurseForgeMod {
    pub project_id: u64,
    pub file_id: u64,
    pub file_name: String,
    pub sha1: String,
    #[serde(default = "default_true")]
    pub required: bool,
}

impl ModpackCurseForgeMod {
    /// Deterministic CurseForge project link derived strictly from `project_id`.
    pub fn project_page_url(&self) -> String {
        format!("https://www.curseforge.com/projects/{}", self.project_id)
    }
}

/// A local (non-CurseForge) mod bundled inside `overrides/Mods/` of a `.zip` export.
/// Only permitted in `.zip` exports when the user explicitly confirms redistribution rights.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModpackBundledMod {
    pub file_name: String,
    pub sha1: String,
    #[serde(default = "default_true")]
    pub required: bool,
}

/// Root `modpack.json` manifest inside a Hyxium `.zip` modpack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModpackManifest {
    pub format_version: u32,
    pub pack_id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub changelog: String,
    #[serde(default)]
    pub game_version: Option<String>,
    #[serde(default)]
    pub icon_file: Option<String>,
    #[serde(default)]
    pub curseforge_mods: Vec<ModpackCurseForgeMod>,
    #[serde(default)]
    pub bundled_local_mods: Vec<ModpackBundledMod>,
    #[serde(default = "default_overrides_dir")]
    pub overrides_dir: String,
}

impl ModpackManifest {
    pub fn validate(&self) -> Result<()> {
        if self.format_version != MODPACK_FORMAT_VERSION {
            return Err(HyxiumError::InvalidModpack(format!(
                "Unsupported modpack format_version {} (expected {}).",
                self.format_version, MODPACK_FORMAT_VERSION
            )));
        }
        if self.name.trim().is_empty() || self.name.len() > 120 {
            return Err(HyxiumError::InvalidModpack(
                "Modpack name must be between 1 and 120 characters.".to_owned(),
            ));
        }
        if self.version.trim().is_empty() || self.version.len() > 64 {
            return Err(HyxiumError::InvalidModpack(
                "Modpack version must be between 1 and 64 characters.".to_owned(),
            ));
        }
        if self.pack_id.trim().is_empty() || self.pack_id.len() > 64 {
            return Err(HyxiumError::InvalidModpack(
                "Modpack pack_id is missing or too long.".to_owned(),
            ));
        }
        if let Some(ref icon) = self.icon_file {
            let clean = sanitize_relative_zip_path(icon)?;
            if clean.contains('/') || !has_extension(&clean, ALLOWLISTED_ICON_EXTENSIONS) {
                return Err(HyxiumError::InvalidModpack(format!(
                    "Invalid icon_file '{icon}'."
                )));
            }
        }
        for m in &self.curseforge_mods {
            if m.project_id == 0 || m.file_id == 0 {
                return Err(HyxiumError::InvalidModpack(format!(
                    "CurseForge mod '{}' has an invalid project_id or file_id.",
                    m.file_name
                )));
            }
            validate_mod_file_name(&m.file_name)?;
        }
        for b in &self.bundled_local_mods {
            validate_mod_file_name(&b.file_name)?;
        }
        Ok(())
    }
}

/// Stored in `<instance_dir>/modpack_origin.json` when an instance is imported or updated from a
/// modpack so future updates can compute accurate diffs without touching user-added mods or Saves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModpackOrigin {
    pub pack_id: String,
    pub pack_name: String,
    pub installed_version: String,
    #[serde(default)]
    pub share_code: Option<String>,
    #[serde(default)]
    pub managed_curseforge_mods: Vec<ModpackCurseForgeMod>,
    #[serde(default)]
    pub managed_bundled_mods: Vec<ModpackBundledMod>,
    #[serde(default)]
    pub managed_mod_files: Vec<String>,
    #[serde(default)]
    pub managed_override_hashes: BTreeMap<String, String>,
}

impl ModpackOrigin {
    pub fn load(instance_dir: &Path) -> Result<Option<Self>> {
        let path = instance_dir.join(MODPACK_ORIGIN_FILE);
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path).map_err(|source| HyxiumError::Io {
            context: format!("Reading {}", redact_home_path(&path)),
            source,
        })?;
        let origin: Self = serde_json::from_str(&raw).map_err(|source| HyxiumError::Json {
            context: format!("Parsing {}", redact_home_path(&path)),
            source,
        })?;
        Ok(Some(origin))
    }

    pub fn save(&self, instance_dir: &Path) -> Result<()> {
        let path = instance_dir.join(MODPACK_ORIGIN_FILE);
        let json = serde_json::to_string_pretty(self).map_err(|source| HyxiumError::Json {
            context: "Serializing modpack_origin.json".to_owned(),
            source,
        })?;
        let tmp = instance_dir.join("modpack_origin.json.tmp");
        fs::write(&tmp, json).map_err(|source| HyxiumError::Io {
            context: format!("Writing {}", redact_home_path(&tmp)),
            source,
        })?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        fs::rename(&tmp, &path).map_err(|source| HyxiumError::Io {
            context: format!("Committing {}", redact_home_path(&path)),
            source,
        })
    }
}

/// Non-secret metadata stored in `<instance_dir>/published_pack.json` linking an instance
/// to the share code / public pack the user created from it.
///
/// The secret owner key is NEVER stored here — it lives exclusively in the OS credential store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishedPackRecord {
    pub code: String,
    pub pack_id: String,
    pub version: String,
    pub is_public: bool,
}

impl PublishedPackRecord {
    pub fn load(instance_dir: &Path) -> Result<Option<Self>> {
        let path = instance_dir.join(PUBLISHED_PACK_FILE);
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path).map_err(|source| HyxiumError::Io {
            context: format!("Reading {}", redact_home_path(&path)),
            source,
        })?;
        let rec: Self = serde_json::from_str(&raw).map_err(|source| HyxiumError::Json {
            context: format!("Parsing {}", redact_home_path(&path)),
            source,
        })?;
        Ok(Some(rec))
    }

    pub fn save(&self, instance_dir: &Path) -> Result<()> {
        let path = instance_dir.join(PUBLISHED_PACK_FILE);
        let json = serde_json::to_string_pretty(self).map_err(|source| HyxiumError::Json {
            context: "Serializing published_pack.json".to_owned(),
            source,
        })?;
        let tmp = instance_dir.join("published_pack.json.tmp");
        fs::write(&tmp, json).map_err(|source| HyxiumError::Io {
            context: format!("Writing {}", redact_home_path(&tmp)),
            source,
        })?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        fs::rename(&tmp, &path).map_err(|source| HyxiumError::Io {
            context: format!("Committing {}", redact_home_path(&path)),
            source,
        })
    }

    pub fn remove(instance_dir: &Path) -> Result<()> {
        let path = instance_dir.join(PUBLISHED_PACK_FILE);
        if path.is_file() {
            fs::remove_file(&path).map_err(|source| HyxiumError::Io {
                context: format!("Removing {}", redact_home_path(&path)),
                source,
            })?;
        }
        Ok(())
    }
}

fn default_true() -> bool {
    true
}

fn default_overrides_dir() -> String {
    MODPACK_OVERRIDES_DIR.to_owned()
}

/// Generates a random 16-hex-character pack ID.
pub fn generate_pack_id() -> String {
    let mut buf = [0u8; 8];
    rand::rng().fill_bytes(&mut buf);
    bytes_to_hex(&buf)
}

/// Computes lowercase hex SHA-1 of an in-memory byte slice.
pub fn sha1_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(bytes);
    bytes_to_hex(&hasher.finalize())
}

/// Computes lowercase hex SHA-1 of a file on disk.
pub fn sha1_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|source| HyxiumError::Io {
        context: format!("Reading {} for SHA-1", redact_home_path(path)),
        source,
    })?;
    Ok(sha1_bytes(&bytes))
}

/// Validates a single mod filename (must be a flat `.jar` or `.zip` name, no path separators).
pub fn validate_mod_file_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed != name
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('\0')
    {
        return Err(HyxiumError::UnsafeArchivePath(name.to_owned()));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.ends_with(".jar") || lower.ends_with(".zip")) {
        return Err(HyxiumError::InvalidModpack(format!(
            "Mod entry '{name}' must end with .jar or .zip."
        )));
    }
    Ok(())
}

/// Normalizes and strictly validates a relative archive path against zip-slip attacks.
///
/// Rejects absolute paths, Windows drive letters, `..`, backslashes escaping root, NUL bytes,
/// and empty paths. Returns a forward-slash normalized relative path.
pub fn sanitize_relative_zip_path(raw: &str) -> Result<String> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(HyxiumError::UnsafeArchivePath(raw.to_owned()));
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.starts_with("//") {
        return Err(HyxiumError::UnsafeArchivePath(raw.to_owned()));
    }
    // Reject Windows drive prefixes like `C:...`
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return Err(HyxiumError::UnsafeArchivePath(raw.to_owned()));
    }

    let mut clean_parts = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s == "." || s == ".." || s.contains(':') {
                    return Err(HyxiumError::UnsafeArchivePath(raw.to_owned()));
                }
                clean_parts.push(s.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(HyxiumError::UnsafeArchivePath(raw.to_owned()));
            }
        }
    }

    if clean_parts.is_empty() {
        return Err(HyxiumError::UnsafeArchivePath(raw.to_owned()));
    }

    Ok(clean_parts.join("/"))
}

/// Converts a validated forward-slash relative path to a `PathBuf` strictly inside `base_dir`.
pub fn safe_join_under(base_dir: &Path, rel_path: &str) -> Result<PathBuf> {
    let clean = sanitize_relative_zip_path(rel_path)?;
    let mut out = base_dir.to_path_buf();
    for part in clean.split('/') {
        out.push(part);
    }
    Ok(out)
}

/// Returns `true` if a relative path matches any denied directory, filename, or extension
/// (login/token files, keys, logs, backups, executables, databases).
pub fn is_denied_relative_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return true;
    }

    // Check directory segments
    for seg in &segments[..segments.len().saturating_sub(1)] {
        let lower = seg.to_ascii_lowercase();
        if DENIED_DIR_NAMES.iter().any(|d| *d == lower) {
            return true;
        }
    }

    let Some(file_name) = segments.last() else {
        return true;
    };
    let file_lower = file_name.to_ascii_lowercase();
    if DENIED_FILENAMES.iter().any(|f| *f == file_lower) || file_lower.starts_with(".env.") {
        return true;
    }

    // Also block double extensions ending in `.bak` or `.log` or denied extensions.
    if let Some((_, ext)) = file_lower.rsplit_once('.')
        && DENIED_EXTENSIONS.contains(&ext)
    {
        return true;
    }

    false
}

/// Returns `true` if `rel_path` has an extension in `allowed` (case-insensitive).
pub fn has_extension(rel_path: &str, allowed: &[&str]) -> bool {
    Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|ext| allowed.iter().any(|a| *a == ext))
}

/// Returns `true` if `rel_path` is an allowlisted config/text file (not denied and has an
/// allowlisted text config extension).
pub fn is_allowlisted_config_path(rel_path: &str) -> bool {
    !is_denied_relative_path(rel_path) && has_extension(rel_path, ALLOWLISTED_CONFIG_EXTENSIONS)
}

/// Returns `true` if `rel_path` should be scanned for secrets/PII as text.
pub fn is_scannable_text_path(rel_path: &str) -> bool {
    has_extension(rel_path, ALLOWLISTED_CONFIG_EXTENSIONS)
}
