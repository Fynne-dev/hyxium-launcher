//! Manual download folder watcher and hash-based matcher.
//!
//! Only scans a user-approved Downloads folder while the Manual Download window is open,
//! matches expected mod files by SHA-1 (or MD5), copies ONLY matched files into the target
//! instance, and ignores all other files.

use std::fs;
use std::path::{Path, PathBuf};

use directories::UserDirs;
use tracing::info;

use crate::curseforge::compute_file_md5;
use crate::curseforge::install::{CfLinkEntry, CfLinksStore, ManualDownloadItem};
use crate::curseforge::sanitize_download_filename;
use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;
use crate::mods::compute_file_sha1;

/// Returns the user's default OS Downloads folder, if available.
pub fn default_downloads_dir() -> Option<PathBuf> {
    UserDirs::new()?.download_dir().map(Path::to_path_buf)
}

/// Record of a manual download item that was matched and copied into the instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualMatchResult {
    pub project_id: u64,
    pub file_id: u64,
    pub installed_file_name: String,
    pub matched_source_name: String,
}

/// Scans `watch_dir` (non-recursively) for `.jar`/`.zip` files matching any pending
/// `ManualDownloadItem` by hash (SHA-1 preferred, then MD5). Unrelated files and partial
/// browser downloads (`.crdownload`, `.part`, `.tmp`) are strictly ignored.
pub fn scan_folder_for_manual_matches(
    watch_dir: &Path,
    pending: &[ManualDownloadItem],
    instance_dir: &Path,
) -> Result<Vec<ManualMatchResult>> {
    if pending.is_empty() || !watch_dir.is_dir() {
        return Ok(Vec::new());
    }

    let entries = fs::read_dir(watch_dir).map_err(|source| HyxiumError::Io {
        context: format!("Scanning downloads folder {}", redact_home_path(watch_dir)),
        source,
    })?;

    // Collect candidate .jar / .zip files only.
    let mut candidates = Vec::new();
    for entry_res in entries.flatten() {
        let path = entry_res.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
        else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !lower.ends_with(".jar") && !lower.ends_with(".zip") {
            continue;
        }
        if let Ok(meta) = entry_res.metadata() {
            candidates.push((path, name, meta.len()));
        }
    }

    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let mods_dir = instance_dir.join("Mods");
    fs::create_dir_all(&mods_dir).map_err(|source| HyxiumError::Io {
        context: format!("Ensuring mods dir {}", redact_home_path(&mods_dir)),
        source,
    })?;

    let mut links = CfLinksStore::load_with_hytale_fallback(instance_dir)?;
    let mut matches = Vec::new();

    for item in pending {
        for (cand_path, cand_name, cand_size) in &candidates {
            // Fast reject on size when expected size is known (> 0).
            if let Some(expected_sz) = item.expected_size
                && expected_sz > 0
                && *cand_size != expected_sz
            {
                continue;
            }

            if !candidate_matches_item(cand_path, cand_name, *cand_size, item) {
                continue;
            }

            let target_name = sanitize_download_filename(&item.file_name)
                .or_else(|_| sanitize_download_filename(cand_name))?;
            let dst = mods_dir.join(&target_name);
            fs::copy(cand_path, &dst).map_err(|source| HyxiumError::Io {
                context: format!(
                    "Copying manually downloaded mod {} to {}",
                    redact_home_path(cand_path),
                    redact_home_path(&dst)
                ),
                source,
            })?;

            if item.project_id > 0 && item.file_id > 0 {
                links.files.insert(
                    target_name.clone(),
                    CfLinkEntry {
                        project_id: item.project_id,
                        file_id: item.file_id,
                    },
                );
                links.save(instance_dir)?;
            }

            info!(
                "Matched manual download '{}' -> '{}'",
                cand_name, target_name
            );
            matches.push(ManualMatchResult {
                project_id: item.project_id,
                file_id: item.file_id,
                installed_file_name: target_name,
                matched_source_name: cand_name.clone(),
            });
            break;
        }
    }

    Ok(matches)
}

/// Manually imports a single user-picked file for `item`, verifying its hash if known.
pub fn import_manual_file_for_item(
    picked_file: &Path,
    item: &ManualDownloadItem,
    instance_dir: &Path,
) -> Result<ManualMatchResult> {
    let source_name = picked_file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mod.jar")
        .to_owned();

    if let Some(ref expected_sha1) = item.expected_sha1 {
        let actual = compute_file_sha1(picked_file)?;
        if !actual.eq_ignore_ascii_case(expected_sha1) {
            return Err(HyxiumError::HashMismatch {
                file: source_name,
                expected: expected_sha1.clone(),
                actual,
            });
        }
    } else if let Some(ref expected_md5) = item.expected_md5 {
        let actual = compute_file_md5(picked_file)?;
        if !actual.eq_ignore_ascii_case(expected_md5) {
            return Err(HyxiumError::HashMismatch {
                file: source_name,
                expected: expected_md5.clone(),
                actual,
            });
        }
    }

    let mods_dir = instance_dir.join("Mods");
    fs::create_dir_all(&mods_dir).map_err(|source| HyxiumError::Io {
        context: format!("Creating {}", redact_home_path(&mods_dir)),
        source,
    })?;

    let target_name = sanitize_download_filename(&item.file_name)
        .or_else(|_| sanitize_download_filename(&source_name))?;
    let dst = mods_dir.join(&target_name);
    fs::copy(picked_file, &dst).map_err(|source| HyxiumError::Io {
        context: format!(
            "Copying {} to {}",
            redact_home_path(picked_file),
            redact_home_path(&dst)
        ),
        source,
    })?;

    if item.project_id > 0 && item.file_id > 0 {
        let mut links = CfLinksStore::load_with_hytale_fallback(instance_dir)?;
        links.files.insert(
            target_name.clone(),
            CfLinkEntry {
                project_id: item.project_id,
                file_id: item.file_id,
            },
        );
        links.save(instance_dir)?;
    }

    Ok(ManualMatchResult {
        project_id: item.project_id,
        file_id: item.file_id,
        installed_file_name: target_name,
        matched_source_name: source_name,
    })
}

fn candidate_matches_item(
    cand_path: &Path,
    cand_name: &str,
    cand_size: u64,
    item: &ManualDownloadItem,
) -> bool {
    if let Some(ref expected_sha1) = item.expected_sha1 {
        return compute_file_sha1(cand_path)
            .map(|h| h.eq_ignore_ascii_case(expected_sha1))
            .unwrap_or(false);
    }
    if let Some(ref expected_md5) = item.expected_md5 {
        return compute_file_md5(cand_path)
            .map(|h| h.eq_ignore_ascii_case(expected_md5))
            .unwrap_or(false);
    }
    // Fallback only when neither hash was supplied: exact filename + size.
    cand_name.eq_ignore_ascii_case(&item.file_name)
        && item.expected_size.is_some_and(|s| s == cand_size)
}
