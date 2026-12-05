//! CurseForge mod installation (with recursive required dependencies), opt-out handling,
//! minimal local ID link tracking (`cf_links.json`), and update checks / "Update all".
//!
//! Never writes CurseForge API descriptions, icons, or metadata to disk — stores ONLY
//! `{ file_name -> { project_id, file_id } }` pointers so updates and modpack export work.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tracing::info;

use crate::config::write_json_atomic;
use crate::curseforge::{CfMod, CfModFile, CurseForgeClient, sanitize_download_filename};
use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;
use crate::platform::PlatformOps;

const CF_LINKS_FILE: &str = "cf_links.json";
const HYTALE_INSTALLED_FILE: &str = ".installed.json";

/// Minimal CurseForge reference pointer stored per installed mod file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CfLinkEntry {
    pub project_id: u64,
    pub file_id: u64,
}

/// Map of `base_file_name -> CfLinkEntry` stored in `<instance>/cf_links.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CfLinksStore {
    #[serde(default)]
    pub files: BTreeMap<String, CfLinkEntry>,
}

impl CfLinksStore {
    pub fn load(instance_dir: &Path) -> Result<Self> {
        let path = instance_dir.join(CF_LINKS_FILE);
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path).map_err(|source| HyxiumError::Io {
            context: format!("Reading {}", redact_home_path(&path)),
            source,
        })?;
        serde_json::from_str(&raw).map_err(|source| HyxiumError::Json {
            context: format!("Parsing {}", redact_home_path(&path)),
            source,
        })
    }

    pub fn save(&self, instance_dir: &Path) -> Result<()> {
        write_json_atomic(&instance_dir.join(CF_LINKS_FILE), self)
    }

    /// Loads `cf_links.json` and merges read-only fallback CurseForge IDs from Hytale's
    /// `Mods/.installed.json` (if present) without modifying `.installed.json`.
    pub fn load_with_hytale_fallback(instance_dir: &Path) -> Result<Self> {
        let mut store = Self::load(instance_dir)?;
        let installed_path = instance_dir.join("Mods").join(HYTALE_INSTALLED_FILE);
        if installed_path.is_file()
            && let Ok(raw) = fs::read_to_string(&installed_path)
            && let Ok(parsed) = serde_json::from_str::<HytaleInstalledJson>(&raw)
        {
            for (key, entry) in parsed.mods {
                if let (Some(project_id), Some(file_id)) = (
                    parse_prefixed_cf_id(&key),
                    parse_prefixed_cf_id(&entry.file_id),
                ) && !entry.file_name.trim().is_empty()
                {
                    store.files.entry(entry.file_name).or_insert(CfLinkEntry {
                        project_id,
                        file_id,
                    });
                }
            }
        }
        Ok(store)
    }
}

#[derive(Deserialize)]
struct HytaleInstalledJson {
    #[serde(default)]
    mods: BTreeMap<String, HytaleInstalledMod>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HytaleInstalledMod {
    #[serde(default)]
    file_id: String,
    #[serde(default)]
    file_name: String,
}

fn parse_prefixed_cf_id(raw: &str) -> Option<u64> {
    raw.strip_prefix("curseforge:")?.trim().parse::<u64>().ok()
}

/// A mod file that cannot be downloaded automatically (author opt-out or missing API key)
/// and must be downloaded by the user in the Manual Download window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualDownloadItem {
    pub project_id: u64,
    pub file_id: u64,
    pub mod_name: String,
    pub file_name: String,
    pub website_url: String,
    pub expected_sha1: Option<String>,
    pub expected_md5: Option<String>,
    pub expected_size: Option<u64>,
    pub reason: String,
}

/// Summary returned after installing a CurseForge mod (and its required dependencies).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallSummary {
    pub installed_files: Vec<String>,
    pub skipped_already_installed: Vec<String>,
    pub manual_downloads: Vec<ManualDownloadItem>,
}

/// Represents a newer file available on CurseForge for an installed mod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableModUpdate {
    pub installed_file_name: String,
    pub project_id: u64,
    pub mod_name: String,
    pub current_file_id: u64,
    pub latest_file_id: u64,
    pub latest_file_name: String,
    pub latest_display_name: String,
    pub website_url: String,
    pub allow_third_party_download: bool,
    pub download_url: Option<String>,
    pub expected_sha1: Option<String>,
    pub expected_md5: Option<String>,
    pub file_length: u64,
}

/// Installs `(project_id, file_id)` (or latest file if `file_id` is `None`) into `instance_dir`,
/// automatically resolving and installing required CurseForge dependencies.
///
/// Any mod whose author disabled third-party downloads (`allowModDistribution == false` or
/// `downloadUrl == None`) is NEVER bypassed — it is returned in `summary.manual_downloads`.
pub async fn install_mod_with_dependencies(
    client: &CurseForgeClient,
    instance_dir: &Path,
    project_id: u64,
    file_id: Option<u64>,
    preferred_game_version: Option<&str>,
) -> Result<InstallSummary> {
    let mods_dir = instance_dir.join("Mods");
    let mut links = CfLinksStore::load_with_hytale_fallback(instance_dir)?;
    let mut summary = InstallSummary::default();
    let mut visited_projects = HashSet::new();

    // Iterative BFS queue of `(project_id, optional_file_id)` to avoid recursive async boxing.
    let mut queue = vec![(project_id, file_id)];

    while let Some((pid, requested_fid)) = queue.pop() {
        if !visited_projects.insert(pid) {
            continue;
        }

        // Skip if this exact project (and file, when pinned) is already tracked & present on disk.
        if let Some((existing_name, _entry)) = links
            .files
            .iter()
            .find(|(_, e)| e.project_id == pid && requested_fid.is_none_or(|fid| e.file_id == fid))
            && (mods_dir.join(existing_name).is_file()
                || mods_dir.join(format!("{existing_name}.disabled")).is_file())
        {
            summary
                .skipped_already_installed
                .push(existing_name.clone());
            continue;
        }

        let cf_mod = client.get_mod(pid).await?;
        let cf_file = match requested_fid {
            Some(fid) => client.get_file(pid, fid).await?,
            None => pick_latest_file(client, &cf_mod, preferred_game_version).await?,
        };

        // Enqueue all required dependencies before installing.
        for dep_id in cf_file.required_dependency_ids() {
            if !visited_projects.contains(&dep_id) {
                queue.push((dep_id, None));
            }
        }

        // Respect author opt-out strictly: never work around `allowModDistribution == false`
        // or missing `downloadUrl`.
        if !cf_mod.allows_third_party_download() || cf_file.download_url.is_none() {
            summary.manual_downloads.push(ManualDownloadItem {
                project_id: cf_mod.id,
                file_id: cf_file.id,
                mod_name: cf_mod.name.clone(),
                file_name: cf_file.file_name.clone(),
                website_url: cf_mod.website_url(),
                expected_sha1: cf_file.sha1_hex().map(ToOwned::to_owned),
                expected_md5: cf_file.md5_hex().map(ToOwned::to_owned),
                expected_size: Some(cf_file.file_length),
                reason: "Author disabled third-party downloads on CurseForge.".to_owned(),
            });
            continue;
        }

        let safe_name = sanitize_download_filename(&cf_file.file_name)?;
        client.download_and_verify_file(&cf_file, &mods_dir).await?;
        links.files.insert(
            safe_name.clone(),
            CfLinkEntry {
                project_id: cf_mod.id,
                file_id: cf_file.id,
            },
        );
        links.save(instance_dir)?;
        info!(
            "Installed CurseForge mod '{}' (project {}, file {})",
            safe_name, cf_mod.id, cf_file.id
        );
        summary.installed_files.push(safe_name);
    }

    Ok(summary)
}

/// Checks CurseForge for updates to all tracked mods in `instance_dir`.
pub async fn check_instance_updates(
    client: &CurseForgeClient,
    instance_dir: &Path,
    preferred_game_version: Option<&str>,
) -> Result<Vec<AvailableModUpdate>> {
    let mods_dir = instance_dir.join("Mods");
    let links = CfLinksStore::load_with_hytale_fallback(instance_dir)?;
    let mut updates = Vec::new();

    for (base_file_name, entry) in &links.files {
        // Only check mods that still exist on disk (enabled or disabled).
        let enabled_path = mods_dir.join(base_file_name);
        let disabled_path = mods_dir.join(format!("{base_file_name}.disabled"));
        let actual_file_name = if enabled_path.is_file() {
            base_file_name.clone()
        } else if disabled_path.is_file() {
            format!("{base_file_name}.disabled")
        } else {
            continue;
        };

        let cf_mod = client.get_mod(entry.project_id).await?;
        let Ok(latest) = pick_latest_file(client, &cf_mod, preferred_game_version).await else {
            continue;
        };

        if latest.id > entry.file_id {
            updates.push(AvailableModUpdate {
                installed_file_name: actual_file_name,
                project_id: cf_mod.id,
                mod_name: cf_mod.name.clone(),
                current_file_id: entry.file_id,
                latest_file_id: latest.id,
                latest_file_name: latest.file_name.clone(),
                latest_display_name: latest.display_name.clone(),
                website_url: cf_mod.website_url(),
                allow_third_party_download: cf_mod.allows_third_party_download()
                    && latest.download_url.is_some(),
                download_url: latest.download_url.clone(),
                expected_sha1: latest.sha1_hex().map(ToOwned::to_owned),
                expected_md5: latest.md5_hex().map(ToOwned::to_owned),
                file_length: latest.file_length,
            });
        }
    }

    updates.sort_by_key(|a| a.mod_name.to_lowercase());
    Ok(updates)
}

/// Applies one or more available updates, verifying hashes, moving replaced files to Recycle Bin,
/// and returning any author-opt-out updates as `ManualDownloadItem`s.
pub async fn apply_mod_updates(
    client: &CurseForgeClient,
    instance_dir: &Path,
    updates: &[AvailableModUpdate],
    platform: &dyn PlatformOps,
) -> Result<InstallSummary> {
    let mods_dir = instance_dir.join("Mods");
    let mut links = CfLinksStore::load_with_hytale_fallback(instance_dir)?;
    let mut summary = InstallSummary::default();

    for upd in updates {
        if !upd.allow_third_party_download || upd.download_url.is_none() {
            summary.manual_downloads.push(ManualDownloadItem {
                project_id: upd.project_id,
                file_id: upd.latest_file_id,
                mod_name: upd.mod_name.clone(),
                file_name: upd.latest_file_name.clone(),
                website_url: upd.website_url.clone(),
                expected_sha1: upd.expected_sha1.clone(),
                expected_md5: upd.expected_md5.clone(),
                expected_size: Some(upd.file_length),
                reason: "Author disabled third-party downloads on CurseForge.".to_owned(),
            });
            continue;
        }

        let cf_file = client.get_file(upd.project_id, upd.latest_file_id).await?;
        let new_safe_name = sanitize_download_filename(&cf_file.file_name)?;
        client.download_and_verify_file(&cf_file, &mods_dir).await?;

        // Move the superseded file to Recycle Bin if its filename changed.
        let old_path = mods_dir.join(&upd.installed_file_name);
        let was_disabled = upd.installed_file_name.ends_with(".disabled");
        let old_base = upd
            .installed_file_name
            .strip_suffix(".disabled")
            .unwrap_or(&upd.installed_file_name);

        if old_path.is_file() && upd.installed_file_name != new_safe_name {
            platform.move_to_trash(&old_path)?;
        }

        // Preserve disabled state if the user had disabled the previous version.
        if was_disabled {
            let new_enabled = mods_dir.join(&new_safe_name);
            let new_disabled = mods_dir.join(format!("{new_safe_name}.disabled"));
            if new_enabled.is_file() {
                let _ = fs::rename(&new_enabled, &new_disabled);
            }
        }

        links.files.remove(old_base);
        links.files.insert(
            new_safe_name.clone(),
            CfLinkEntry {
                project_id: upd.project_id,
                file_id: upd.latest_file_id,
            },
        );
        links.save(instance_dir)?;
        summary.installed_files.push(new_safe_name);
    }

    Ok(summary)
}

async fn pick_latest_file(
    client: &CurseForgeClient,
    cf_mod: &CfMod,
    preferred_game_version: Option<&str>,
) -> Result<CfModFile> {
    let files = client.get_mod_files(cf_mod.id).await?;
    let version_filter = preferred_game_version
        .map(str::trim)
        .filter(|v| !v.is_empty());

    let pick_from = |list: &[CfModFile]| -> Option<CfModFile> {
        if let Some(target_ver) = version_filter {
            let matching = list
                .iter()
                .filter(|f| {
                    f.game_versions
                        .iter()
                        .any(|gv| gv.eq_ignore_ascii_case(target_ver))
                })
                .max_by(|a, b| a.file_date.cmp(&b.file_date).then_with(|| a.id.cmp(&b.id)))
                .cloned();
            if matching.is_some() {
                return matching;
            }
        }
        list.iter()
            .max_by(|a, b| a.file_date.cmp(&b.file_date).then_with(|| a.id.cmp(&b.id)))
            .cloned()
    };

    let best = pick_from(&files).or_else(|| pick_from(&cf_mod.latest_files));
    best.ok_or_else(|| {
        HyxiumError::CurseForgeApi(format!(
            "No downloadable files found for '{}'.",
            cf_mod.name
        ))
    })
}
