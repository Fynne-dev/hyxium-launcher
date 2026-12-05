//! Local mod scanning, `manifest.json` parsing, enable/disable, removal, and diagnostics.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use semver::{Version, VersionReq};
use serde::{Deserialize, Deserializer, Serialize};
use sha1::{Digest, Sha1};
use tracing::info;
use zip::ZipArchive;

use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;
use crate::platform::PlatformOps;

const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const DISABLED_SUFFIX: &str = ".disabled";

/// Parsed root `manifest.json` from a Hytale `.jar` plugin or `.zip` asset pack.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModManifest {
    #[serde(rename = "Group")]
    pub group: String,
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Version", default)]
    pub version: String,
    #[serde(rename = "Description", default)]
    pub description: String,
    #[serde(rename = "Authors", default, deserialize_with = "deserialize_authors")]
    pub authors: Vec<String>,
    #[serde(rename = "Website", default)]
    pub website: Option<String>,
    #[serde(rename = "ServerVersion", default)]
    pub server_version: Option<String>,
    #[serde(rename = "Dependencies", default)]
    pub dependencies: BTreeMap<String, String>,
    #[serde(rename = "OptionalDependencies", default)]
    pub optional_dependencies: BTreeMap<String, String>,
    #[serde(rename = "DisabledByDefault", default)]
    pub disabled_by_default: bool,
    #[serde(rename = "Main", default)]
    pub main: Option<String>,
    #[serde(rename = "IncludesAssetPack", default)]
    pub includes_asset_pack: bool,
}

impl ModManifest {
    /// Canonical Hytale mod identifier: `"Group:Name"`.
    pub fn mod_id(&self) -> String {
        format!("{}:{}", self.group.trim(), self.name.trim())
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AuthorEntry {
    Object {
        #[serde(rename = "Name", alias = "name")]
        name: String,
    },
    Plain(String),
}

fn deserialize_authors<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw: Option<Vec<AuthorEntry>> = Option::deserialize(deserializer)?;
    let list = raw
        .unwrap_or_default()
        .into_iter()
        .map(|entry| match entry {
            AuthorEntry::Object { name } => name,
            AuthorEntry::Plain(s) => s,
        })
        .filter(|s| !s.trim().is_empty())
        .collect();
    Ok(list)
}

/// Classification of an archive inside an instance's `Mods/` directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModKind {
    PluginJar,
    AssetPackZip,
    WorldArchive,
    UnknownArchive { reason: String },
}

/// Metadata for a single mod file located in an instance's `Mods/` directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledMod {
    /// Actual filename on disk (may end with `.disabled`).
    pub file_name: String,
    /// Filename without `.disabled` suffix.
    pub base_file_name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub kind: ModKind,
    pub manifest: Option<ModManifest>,
    /// Canonical `"Group:Name"` identifier when `manifest.json` was parsed.
    pub mod_id: Option<String>,
    pub size_bytes: u64,
    pub sha1: String,
}

impl InstalledMod {
    pub fn display_name(&self) -> &str {
        self.manifest
            .as_ref()
            .map(|m| m.name.as_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&self.base_file_name)
    }

    pub fn version_display(&self) -> &str {
        self.manifest
            .as_ref()
            .map(|m| m.version.as_str())
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("—")
    }
}

/// Severity of a diagnostic warning for an instance's mod set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarningSeverity {
    Warning,
    Error,
}

/// Structured warning produced when analyzing an instance's mods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModWarning {
    MissingDependency {
        mod_id: String,
        required_id: String,
        required_version: String,
        installed_but_disabled: bool,
    },
    DuplicateMod {
        mod_id: String,
        files: Vec<String>,
    },
    DependencyVersionMismatch {
        mod_id: String,
        required_id: String,
        required_version: String,
        installed_version: String,
    },
    ServerVersionMismatch {
        versions: Vec<String>,
    },
    InvalidManifest {
        file_name: String,
        reason: String,
    },
}

impl ModWarning {
    pub fn severity(&self) -> WarningSeverity {
        match self {
            Self::MissingDependency { .. } | Self::DuplicateMod { .. } => WarningSeverity::Error,
            Self::DependencyVersionMismatch { .. }
            | Self::ServerVersionMismatch { .. }
            | Self::InvalidManifest { .. } => WarningSeverity::Warning,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::MissingDependency {
                mod_id,
                required_id,
                required_version,
                installed_but_disabled,
            } => {
                if *installed_but_disabled {
                    format!(
                        "{mod_id} requires {required_id} ({required_version}), which is installed but currently disabled."
                    )
                } else {
                    format!(
                        "{mod_id} requires missing dependency {required_id} ({required_version})."
                    )
                }
            }
            Self::DuplicateMod { mod_id, files } => {
                format!(
                    "Duplicate mod '{mod_id}' found in multiple files: {}.",
                    files.join(", ")
                )
            }
            Self::DependencyVersionMismatch {
                mod_id,
                required_id,
                required_version,
                installed_version,
            } => format!(
                "{mod_id} expects {required_id} {required_version}, but installed version is {installed_version}."
            ),
            Self::ServerVersionMismatch { versions } => format!(
                "Enabled mods target different Hytale server versions: {}.",
                versions.join(", ")
            ),
            Self::InvalidManifest { file_name, reason } => {
                format!("{file_name}: could not read manifest.json ({reason}).")
            }
        }
    }
}

/// Complete scan result for an instance's `Mods/` directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceModsReport {
    pub mods: Vec<InstalledMod>,
    pub warnings: Vec<ModWarning>,
}

/// Scans `mods_dir`, reads each mod's `manifest.json`, computes SHA-1 hashes, and checks for
/// missing dependencies, duplicates, and version mismatches.
pub fn scan_mods_dir(mods_dir: &Path) -> Result<InstanceModsReport> {
    if !mods_dir.exists() {
        return Ok(InstanceModsReport::default());
    }

    let mut mods = Vec::new();
    let entries = fs::read_dir(mods_dir).map_err(|source| HyxiumError::Io {
        context: format!("Listing mods in {}", redact_home_path(mods_dir)),
        source,
    })?;

    for entry_res in entries {
        let entry = entry_res.map_err(|source| HyxiumError::Io {
            context: format!("Reading entry in {}", redact_home_path(mods_dir)),
            source,
        })?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        // Ignore dotfiles like `.installed.json` and `.installed.json.bak`.
        if file_name.starts_with('.') {
            continue;
        }

        let Some((base_file_name, enabled, is_jar)) = classify_mod_filename(file_name) else {
            continue;
        };

        let installed = inspect_mod_file(&path, file_name, base_file_name, enabled, is_jar)?;
        mods.push(installed);
    }

    mods.sort_by(|a, b| {
        a.display_name()
            .to_lowercase()
            .cmp(&b.display_name().to_lowercase())
            .then_with(|| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()))
    });

    let warnings = analyze_mod_warnings(&mods);
    Ok(InstanceModsReport { mods, warnings })
}

/// Copies one or more local `.jar`/`.zip` files into `mods_dir` after verifying each is a valid
/// ZIP archive. Returns the newly installed mod entries.
pub fn install_local_mod_files(
    mods_dir: &Path,
    source_files: &[PathBuf],
) -> Result<Vec<InstalledMod>> {
    fs::create_dir_all(mods_dir).map_err(|source| HyxiumError::Io {
        context: format!("Creating mods folder {}", redact_home_path(mods_dir)),
        source,
    })?;

    let mut installed = Vec::new();
    for src in source_files {
        let Some(raw_name) = src.file_name().and_then(|n| n.to_str()) else {
            return Err(HyxiumError::InvalidModFile {
                file: redact_home_path(src),
                reason: "Missing or non-UTF-8 file name.".to_owned(),
            });
        };
        validate_safe_filename(raw_name)?;

        let Some((_, true, is_jar)) = classify_mod_filename(raw_name) else {
            return Err(HyxiumError::InvalidModFile {
                file: raw_name.to_owned(),
                reason: "Only .jar and .zip mod files are supported.".to_owned(),
            });
        };

        if !src.is_file() {
            return Err(HyxiumError::InvalidModFile {
                file: raw_name.to_owned(),
                reason: "File does not exist.".to_owned(),
            });
        }

        // Verify the file is actually a readable ZIP archive before copying it in.
        verify_readable_zip(src, raw_name)?;

        let dst = mods_dir.join(raw_name);
        let dst_disabled = mods_dir.join(format!("{raw_name}{DISABLED_SUFFIX}"));
        if dst.exists() || dst_disabled.exists() {
            return Err(HyxiumError::ModAlreadyInstalled(raw_name.to_owned()));
        }

        fs::copy(src, &dst).map_err(|source| HyxiumError::Io {
            context: format!(
                "Copying mod {} into {}",
                redact_home_path(src),
                redact_home_path(&dst)
            ),
            source,
        })?;

        let meta = inspect_mod_file(&dst, raw_name, raw_name, true, is_jar)?;
        info!("Installed local mod '{}'", raw_name);
        installed.push(meta);
    }

    Ok(installed)
}

/// Enables or disables a mod file in `mods_dir` by toggling the `.disabled` suffix.
/// Returns the resulting filename on disk.
pub fn set_mod_enabled(mods_dir: &Path, file_name: &str, enabled: bool) -> Result<String> {
    validate_safe_filename(file_name)?;
    let Some((base_name, currently_enabled, _)) = classify_mod_filename(file_name) else {
        return Err(HyxiumError::InvalidModFile {
            file: file_name.to_owned(),
            reason: "Not a recognized .jar or .zip mod file.".to_owned(),
        });
    };

    let current_path = mods_dir.join(file_name);
    if !current_path.is_file() {
        return Err(HyxiumError::ModNotFound(file_name.to_owned()));
    }

    if currently_enabled == enabled {
        return Ok(file_name.to_owned());
    }

    let new_name = if enabled {
        base_name.to_owned()
    } else {
        format!("{base_name}{DISABLED_SUFFIX}")
    };
    let new_path = mods_dir.join(&new_name);
    if new_path.exists() {
        return Err(HyxiumError::ModAlreadyInstalled(new_name));
    }

    fs::rename(&current_path, &new_path).map_err(|source| HyxiumError::Io {
        context: format!(
            "Renaming mod {} to {}",
            redact_home_path(&current_path),
            redact_home_path(&new_path)
        ),
        source,
    })?;

    info!(
        "{} mod '{}'",
        if enabled { "Enabled" } else { "Disabled" },
        base_name
    );
    Ok(new_name)
}

/// Removes a mod file from `mods_dir` by moving it to the OS Recycle Bin / Trash.
pub fn remove_mod(mods_dir: &Path, file_name: &str, platform: &dyn PlatformOps) -> Result<()> {
    validate_safe_filename(file_name)?;
    let path = mods_dir.join(file_name);
    if !path.is_file() {
        return Err(HyxiumError::ModNotFound(file_name.to_owned()));
    }
    platform.move_to_trash(&path)?;
    info!("Removed mod '{}' to Recycle Bin", file_name);
    Ok(())
}

/// Computes the lowercase hex SHA-1 digest of a file on disk.
pub fn compute_file_sha1(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(|source| HyxiumError::Io {
        context: format!("Opening {} for SHA-1 hash", redact_home_path(path)),
        source,
    })?;
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|source| HyxiumError::Io {
            context: format!("Hashing {}", redact_home_path(path)),
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(bytes_to_hex(&digest))
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn classify_mod_filename(file_name: &str) -> Option<(&str, bool, bool)> {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".jar.disabled") {
        let base = &file_name[..file_name.len() - DISABLED_SUFFIX.len()];
        Some((base, false, true))
    } else if lower.ends_with(".zip.disabled") {
        let base = &file_name[..file_name.len() - DISABLED_SUFFIX.len()];
        Some((base, false, false))
    } else if lower.ends_with(".jar") {
        Some((file_name, true, true))
    } else if lower.ends_with(".zip") {
        Some((file_name, true, false))
    } else {
        None
    }
}

fn validate_safe_filename(file_name: &str) -> Result<()> {
    if file_name.is_empty()
        || file_name.contains("..")
        || file_name.contains('/')
        || file_name.contains('\\')
    {
        return Err(HyxiumError::InvalidModFile {
            file: file_name.to_owned(),
            reason: "File name contains invalid path characters.".to_owned(),
        });
    }
    Ok(())
}

fn verify_readable_zip(path: &Path, display_name: &str) -> Result<()> {
    let file = File::open(path).map_err(|source| HyxiumError::Io {
        context: format!("Opening {}", redact_home_path(path)),
        source,
    })?;
    ZipArchive::new(file).map_err(|err| HyxiumError::InvalidModFile {
        file: display_name.to_owned(),
        reason: format!("Not a valid .jar/.zip archive: {err}"),
    })?;
    Ok(())
}

fn inspect_mod_file(
    path: &Path,
    file_name: &str,
    base_file_name: &str,
    enabled: bool,
    is_jar: bool,
) -> Result<InstalledMod> {
    let size_bytes = fs::metadata(path)
        .map_err(|source| HyxiumError::Io {
            context: format!("Reading metadata for {}", redact_home_path(path)),
            source,
        })?
        .len();
    let sha1 = compute_file_sha1(path)?;

    let (kind, manifest) = read_archive_manifest(path, is_jar);
    let mod_id = manifest.as_ref().map(ModManifest::mod_id);

    Ok(InstalledMod {
        file_name: file_name.to_owned(),
        base_file_name: base_file_name.to_owned(),
        path: path.to_path_buf(),
        enabled,
        kind,
        manifest,
        mod_id,
        size_bytes,
        sha1,
    })
}

fn read_archive_manifest(path: &Path, is_jar: bool) -> (ModKind, Option<ModManifest>) {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            return (
                ModKind::UnknownArchive {
                    reason: format!("Could not open archive: {err}"),
                },
                None,
            );
        }
    };

    let mut archive = match ZipArchive::new(file) {
        Ok(a) => a,
        Err(err) => {
            return (
                ModKind::UnknownArchive {
                    reason: format!("Invalid ZIP archive: {err}"),
                },
                None,
            );
        }
    };

    // Try reading root `manifest.json`.
    let manifest_result = match archive.by_name("manifest.json") {
        Ok(entry) => {
            if entry.size() > MAX_MANIFEST_BYTES {
                return (
                    ModKind::UnknownArchive {
                        reason: "manifest.json exceeds 256 KiB safety limit.".to_owned(),
                    },
                    None,
                );
            }
            let mut raw = String::new();
            let mut limited = entry.take(MAX_MANIFEST_BYTES + 1);
            match limited.read_to_string(&mut raw) {
                Ok(_) if raw.len() as u64 > MAX_MANIFEST_BYTES => {
                    return (
                        ModKind::UnknownArchive {
                            reason: "manifest.json exceeds 256 KiB safety limit.".to_owned(),
                        },
                        None,
                    );
                }
                Ok(_) => Some(raw),
                Err(err) => {
                    return (
                        ModKind::UnknownArchive {
                            reason: format!("Failed reading manifest.json: {err}"),
                        },
                        None,
                    );
                }
            }
        }
        Err(_) => None,
    };

    if let Some(raw) = manifest_result {
        // Strip optional UTF-8 BOM.
        let cleaned = raw.trim_start_matches('\u{feff}');
        return match serde_json::from_str::<ModManifest>(cleaned) {
            Ok(manifest) => {
                let kind = if is_jar {
                    ModKind::PluginJar
                } else {
                    ModKind::AssetPackZip
                };
                (kind, Some(manifest))
            }
            Err(err) => (
                ModKind::UnknownArchive {
                    reason: format!("Malformed manifest.json: {err}"),
                },
                None,
            ),
        };
    }

    // No root manifest.json: check whether this is a Hytale World template archive
    // (contains `config.json` and `universe/`).
    if !is_jar && is_world_archive(&mut archive) {
        return (ModKind::WorldArchive, None);
    }

    (
        ModKind::UnknownArchive {
            reason: "No root manifest.json found.".to_owned(),
        },
        None,
    )
}

fn is_world_archive(archive: &mut ZipArchive<File>) -> bool {
    let mut has_config = false;
    let mut has_universe = false;
    for idx in 0..archive.len() {
        if let Ok(entry) = archive.by_index(idx)
            && let Ok(name) = entry.name()
        {
            if name == "config.json" {
                has_config = true;
            } else if name.starts_with("universe/") {
                has_universe = true;
            }
            if has_config && has_universe {
                return true;
            }
        }
    }
    false
}

/// Analyzes installed mods for missing dependencies, duplicates, version mismatches, and
/// unreadable manifests.
pub fn analyze_mod_warnings(mods: &[InstalledMod]) -> Vec<ModWarning> {
    let mut warnings = Vec::new();

    // 1. Report unreadable manifests (skipping recognized WorldArchive zips).
    for m in mods {
        if let ModKind::UnknownArchive { ref reason } = m.kind {
            warnings.push(ModWarning::InvalidManifest {
                file_name: m.file_name.clone(),
                reason: reason.clone(),
            });
        }
    }

    // 2. Index installed mods by lowercase mod_id for duplicate + dependency checks.
    let mut by_id: HashMap<String, Vec<&InstalledMod>> = HashMap::new();
    for m in mods {
        if let Some(ref id) = m.mod_id {
            by_id.entry(id.to_ascii_lowercase()).or_default().push(m);
        }
    }

    // Duplicates check.
    let mut dup_ids: Vec<String> = by_id
        .iter()
        .filter(|(_, list)| list.len() > 1)
        .map(|(k, _)| k.clone())
        .collect();
    dup_ids.sort();
    for key in dup_ids {
        if let Some(list) = by_id.get(&key) {
            let display_id = list.first().and_then(|m| m.mod_id.clone()).unwrap_or(key);
            let files = list.iter().map(|m| m.file_name.clone()).collect();
            warnings.push(ModWarning::DuplicateMod {
                mod_id: display_id,
                files,
            });
        }
    }

    // 3. Check required dependencies and version constraints for every ENABLED mod.
    for m in mods.iter().filter(|m| m.enabled) {
        let Some(ref manifest) = m.manifest else {
            continue;
        };
        let mod_id = manifest.mod_id();

        for (dep_id, req_str) in &manifest.dependencies {
            if is_builtin_hytale_module(dep_id) {
                continue;
            }

            let dep_key = dep_id.to_ascii_lowercase();
            let Some(candidates) = by_id.get(&dep_key) else {
                warnings.push(ModWarning::MissingDependency {
                    mod_id: mod_id.clone(),
                    required_id: dep_id.clone(),
                    required_version: req_str.clone(),
                    installed_but_disabled: false,
                });
                continue;
            };

            let enabled_candidates: Vec<&&InstalledMod> =
                candidates.iter().filter(|c| c.enabled).collect();
            if enabled_candidates.is_empty() {
                warnings.push(ModWarning::MissingDependency {
                    mod_id: mod_id.clone(),
                    required_id: dep_id.clone(),
                    required_version: req_str.clone(),
                    installed_but_disabled: true,
                });
                continue;
            }

            // Check dependency version requirement if non-wildcard and parseable.
            let any_matches = enabled_candidates.iter().any(|cand| {
                let installed_ver = cand
                    .manifest
                    .as_ref()
                    .map(|cm| cm.version.as_str())
                    .unwrap_or("");
                version_satisfies_requirement(installed_ver, req_str)
            });

            if !any_matches {
                let installed_ver = enabled_candidates
                    .first()
                    .and_then(|c| c.manifest.as_ref())
                    .map(|cm| cm.version.clone())
                    .unwrap_or_else(|| "unknown".to_owned());
                warnings.push(ModWarning::DependencyVersionMismatch {
                    mod_id: mod_id.clone(),
                    required_id: dep_id.clone(),
                    required_version: req_str.clone(),
                    installed_version: installed_ver,
                });
            }
        }
    }

    // 4. Check pinned ServerVersion conflicts across enabled mods.
    let mut pinned_server_versions: Vec<String> = mods
        .iter()
        .filter(|m| m.enabled)
        .filter_map(|m| m.manifest.as_ref()?.server_version.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != "*")
        .map(ToOwned::to_owned)
        .collect();
    pinned_server_versions.sort();
    pinned_server_versions.dedup();
    if pinned_server_versions.len() > 1 {
        warnings.push(ModWarning::ServerVersionMismatch {
            versions: pinned_server_versions,
        });
    }

    warnings
}

fn is_builtin_hytale_module(mod_id: &str) -> bool {
    mod_id.trim().to_ascii_lowercase().starts_with("hytale:")
}

/// Checks if `installed_version` satisfies `requirement` using semver when possible,
/// gracefully returning `true` for wildcards (`*`) or non-semver date versions that cannot be
/// compared strictly unless an exact string match was requested.
pub fn version_satisfies_requirement(installed_version: &str, requirement: &str) -> bool {
    let req_trim = requirement.trim();
    if req_trim.is_empty() || req_trim == "*" {
        return true;
    }

    let inst_trim = installed_version.trim();
    if inst_trim == req_trim {
        return true;
    }

    let Some(parsed_ver) = parse_lenient_semver(inst_trim) else {
        // Non-semver version string (e.g., date build); only mismatch if exact string differs
        // and requirement has no comparator.
        return req_trim.contains('*');
    };

    if let Ok(req) = VersionReq::parse(req_trim) {
        return req.matches(&parsed_ver);
    }

    // Handle bare version requirement like "1.2" or "1.2.0" as `^1.2.0`.
    if let Some(req_ver) = parse_lenient_semver(req_trim) {
        return parsed_ver.major == req_ver.major && parsed_ver >= req_ver;
    }

    true
}

fn parse_lenient_semver(raw: &str) -> Option<Version> {
    let stripped = raw.trim().trim_start_matches(['v', 'V']);
    if let Ok(v) = Version::parse(stripped) {
        return Some(v);
    }
    // Expand `major.minor` -> `major.minor.0`.
    let parts: Vec<&str> = stripped.split('.').collect();
    if parts.len() == 2 {
        let expanded = format!("{}.{}.0", parts[0], parts[1]);
        if let Ok(v) = Version::parse(&expanded) {
            return Some(v);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn create_test_archive(path: &Path, entries: &[(&str, &str)]) -> Result<()> {
        let file = File::create(path).map_err(|source| HyxiumError::Io {
            context: "create test zip".into(),
            source,
        })?;
        let mut writer = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        for (name, body) in entries {
            writer
                .start_file(*name, options)
                .map_err(|e| HyxiumError::Platform(e.to_string()))?;
            writer
                .write_all(body.as_bytes())
                .map_err(|source| HyxiumError::Io {
                    context: "write zip entry".into(),
                    source,
                })?;
        }
        writer
            .finish()
            .map_err(|e| HyxiumError::Platform(e.to_string()))?;
        Ok(())
    }

    #[test]
    fn scans_manifests_ignores_builtin_hytale_deps_and_detects_world_archive() -> Result<()> {
        let dir = TempDir::new().map_err(|source| HyxiumError::Io {
            context: "tempdir".into(),
            source,
        })?;
        let mods_dir = dir.path();

        // Dotfile written by Hytale should be ignored cleanly.
        fs::write(mods_dir.join(".installed.json"), r#"{"version":1}"#).map_err(|source| {
            HyxiumError::Io {
                context: "dotfile".into(),
                source,
            }
        })?;

        // Real-style Hytale plugin depending on built-in `Hytale:EntityModule`.
        create_test_archive(
            &mods_dir.join("BetterItemViewer-1.17.10.jar"),
            &[(
                "manifest.json",
                r#"{
                    "Group": "Drex",
                    "Name": "BetterItemViewer",
                    "Version": "1.17.10",
                    "Authors": [{"Name": "Drex"}],
                    "ServerVersion": "*",
                    "Dependencies": { "Hytale:EntityModule": "*" },
                    "OptionalDependencies": {},
                    "IncludesAssetPack": true
                }"#,
            )],
        )?;

        // World archive zip without root manifest.json.
        create_test_archive(
            &mods_dir.join("Skyblock_v0.3.zip"),
            &[
                ("config.json", r#"{"Version": 4}"#),
                ("universe/worlds/default/info.txt", "world"),
            ],
        )?;

        let report = scan_mods_dir(mods_dir)?;
        assert_eq!(report.mods.len(), 2);
        assert!(report.warnings.is_empty());

        let plugin = report
            .mods
            .iter()
            .find(|m| m.mod_id.as_deref() == Some("Drex:BetterItemViewer"));
        assert!(plugin.is_some());
        if let Some(p) = plugin {
            assert_eq!(p.kind, ModKind::PluginJar);
            assert_eq!(p.sha1.len(), 40);
            assert!(p.enabled);
        }

        let world_zip = report
            .mods
            .iter()
            .find(|m| m.file_name == "Skyblock_v0.3.zip");
        assert!(matches!(
            world_zip.map(|w| &w.kind),
            Some(ModKind::WorldArchive)
        ));
        Ok(())
    }

    #[test]
    fn detects_missing_dep_duplicate_and_version_mismatch() -> Result<()> {
        let dir = TempDir::new().map_err(|source| HyxiumError::Io {
            context: "tempdir".into(),
            source,
        })?;
        let mods_dir = dir.path();

        // Core library v1.0.0
        create_test_archive(
            &mods_dir.join("CoreLib-1.0.0.jar"),
            &[(
                "manifest.json",
                r#"{"Group":"Acme","Name":"CoreLib","Version":"1.0.0","ServerVersion":"0.6"}"#,
            )],
        )?;
        // Duplicate CoreLib
        create_test_archive(
            &mods_dir.join("CoreLib-duplicate.jar"),
            &[(
                "manifest.json",
                r#"{"Group":"Acme","Name":"CoreLib","Version":"1.0.0","ServerVersion":"0.6"}"#,
            )],
        )?;
        // Mod requiring CoreLib >=2.0.0 and missing EnergyAPI, with conflicting ServerVersion.
        create_test_archive(
            &mods_dir.join("Addon-1.0.0.jar"),
            &[(
                "manifest.json",
                r#"{
                    "Group":"Acme",
                    "Name":"Addon",
                    "Version":"1.0.0",
                    "ServerVersion":"0.7",
                    "Dependencies": {
                        "Acme:CoreLib": ">=2.0.0",
                        "Acme:EnergyAPI": "*"
                    }
                }"#,
            )],
        )?;

        let report = scan_mods_dir(mods_dir)?;
        assert!(report.warnings.iter().any(
            |w| matches!(w, ModWarning::DuplicateMod { mod_id, .. } if mod_id == "Acme:CoreLib")
        ));
        assert!(report.warnings.iter().any(|w| matches!(
            w,
            ModWarning::MissingDependency {
                required_id,
                installed_but_disabled: false,
                ..
            } if required_id == "Acme:EnergyAPI"
        )));
        assert!(report.warnings.iter().any(|w| matches!(
            w,
            ModWarning::DependencyVersionMismatch {
                required_id,
                ..
            } if required_id == "Acme:CoreLib"
        )));
        assert!(
            report
                .warnings
                .iter()
                .any(|w| matches!(w, ModWarning::ServerVersionMismatch { .. }))
        );
        Ok(())
    }

    #[test]
    fn install_toggle_and_disabled_dep_warning() -> Result<()> {
        let src_dir = TempDir::new().map_err(|source| HyxiumError::Io {
            context: "src tempdir".into(),
            source,
        })?;
        let mods_dir = TempDir::new().map_err(|source| HyxiumError::Io {
            context: "mods tempdir".into(),
            source,
        })?;

        let lib_src = src_dir.path().join("HyFlux-1.0.0.jar");
        let solar_src = src_dir.path().join("HyFluxSolar-1.0.0.jar");
        create_test_archive(
            &lib_src,
            &[(
                "manifest.json",
                r#"{"Group":"HyFlux","Name":"HyFlux","Version":"1.0.0"}"#,
            )],
        )?;
        create_test_archive(
            &solar_src,
            &[(
                "manifest.json",
                r#"{"Group":"Fynne","Name":"HyFluxSolar","Version":"1.0.0","Dependencies":{"HyFlux:HyFlux":">=1.0.0"}}"#,
            )],
        )?;

        let installed = install_local_mod_files(mods_dir.path(), &[lib_src, solar_src])?;
        assert_eq!(installed.len(), 2);

        // Disable HyFlux -> HyFluxSolar should warn that HyFlux is installed but disabled.
        let disabled_name = set_mod_enabled(mods_dir.path(), "HyFlux-1.0.0.jar", false)?;
        assert_eq!(disabled_name, "HyFlux-1.0.0.jar.disabled");

        let report = scan_mods_dir(mods_dir.path())?;
        assert!(report.warnings.iter().any(|w| matches!(
            w,
            ModWarning::MissingDependency {
                required_id,
                installed_but_disabled: true,
                ..
            } if required_id == "HyFlux:HyFlux"
        )));

        // Re-enable HyFlux -> warnings clear.
        let reenabled = set_mod_enabled(mods_dir.path(), &disabled_name, true)?;
        assert_eq!(reenabled, "HyFlux-1.0.0.jar");
        let clean_report = scan_mods_dir(mods_dir.path())?;
        assert!(clean_report.warnings.is_empty());
        Ok(())
    }
}
