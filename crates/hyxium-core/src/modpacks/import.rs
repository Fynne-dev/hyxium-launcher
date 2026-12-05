//! Untrusted modpack `.zip` preview and safe import into a brand-new instance.
//!
//! Security guarantees:
//! - Protects against zip-slip (`..`, absolute paths, drive prefixes, symlinks).
//! - Enforces strict compressed size, uncompressed size, and entry count caps.
//! - Rejects denied files (auth/token files, logs, backups, executables).
//! - Writes strictly inside the newly created instance folder.
//! - Warns clearly that `.jar` mods execute code (Hyxium itself never executes them).
//! - Downloads CurseForge mods using the importer's own API key (with retries) and routes
//!   author-opt-out, failed, or no-key mods to the Manual Download window.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use zip::ZipArchive;

use crate::curseforge::CurseForgeClient;
use crate::curseforge::install::{CfLinkEntry, CfLinksStore, ManualDownloadItem};
use crate::error::{HyxiumError, Result};
use crate::instances::{InstanceManager, InstanceMeta};
use crate::logging::redact_home_path;
use crate::modpacks::{
    ALLOWLISTED_ICON_EXTENSIONS, MAX_ICON_BYTES, MAX_IMPORT_ENTRIES, MAX_IMPORT_UNCOMPRESSED_BYTES,
    MAX_IMPORT_ZIP_BYTES, MAX_MANIFEST_BYTES, MODPACK_MANIFEST_FILE, MODPACK_OVERRIDES_DIR,
    ModpackCurseForgeMod, ModpackManifest, ModpackOrigin, has_extension,
    is_allowlisted_config_path, is_denied_relative_path, safe_join_under,
    sanitize_relative_zip_path, sha1_bytes, validate_mod_file_name,
};
use crate::platform::PlatformOps;

/// Preview of an untrusted `.zip` modpack before importing.
#[derive(Debug, Clone)]
pub struct ModpackPreview {
    pub zip_path: PathBuf,
    pub manifest: ModpackManifest,
    pub override_files: Vec<String>,
    pub included_worlds: Vec<String>,
    pub icon_bytes: Option<Vec<u8>>,
    pub total_uncompressed_bytes: u64,
    pub warnings: Vec<String>,
}

/// Summary returned after importing a `.zip` modpack into a new instance.
#[derive(Debug, Clone)]
pub struct ImportReport {
    pub instance: InstanceMeta,
    pub installed_cf_mods: Vec<String>,
    pub installed_bundled_mods: Vec<String>,
    pub extracted_override_files: usize,
    pub manual_downloads: Vec<ManualDownloadItem>,
}

/// Validates and inspects an untrusted `.zip` modpack without modifying any files on disk.
pub fn preview_modpack_zip(zip_path: &Path, has_curseforge_key: bool) -> Result<ModpackPreview> {
    let file_meta = fs::metadata(zip_path).map_err(|source| HyxiumError::Io {
        context: format!("Reading {}", redact_home_path(zip_path)),
        source,
    })?;
    if file_meta.len() > MAX_IMPORT_ZIP_BYTES {
        return Err(HyxiumError::ArchiveLimitExceeded(format!(
            "Modpack archive is too large ({} bytes; max {} bytes).",
            file_meta.len(),
            MAX_IMPORT_ZIP_BYTES
        )));
    }

    let file = File::open(zip_path).map_err(|source| HyxiumError::Io {
        context: format!("Opening {}", redact_home_path(zip_path)),
        source,
    })?;
    let mut archive = ZipArchive::new(file).map_err(|err| {
        HyxiumError::InvalidModpack(format!("Failed to open .zip archive: {err}"))
    })?;

    if archive.len() > MAX_IMPORT_ENTRIES {
        return Err(HyxiumError::ArchiveLimitExceeded(format!(
            "Archive contains {} entries (max {}).",
            archive.len(),
            MAX_IMPORT_ENTRIES
        )));
    }

    // Pass 1: Read and validate modpack.json + check every entry path & safety budget.
    let mut manifest: Option<ModpackManifest> = None;
    let mut total_uncompressed = 0u64;
    let mut entry_paths: Vec<String> = Vec::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|err| {
            HyxiumError::InvalidModpack(format!("Failed to read zip entry #{i}: {err}"))
        })?;
        let raw_name = entry
            .name()
            .map_err(|err| HyxiumError::InvalidModpack(format!("Invalid zip entry name: {err}")))?
            .into_owned();

        // Reject Unix symlinks inside untrusted zips (S_IFLNK = 0o120000).
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(HyxiumError::UnsafeArchivePath(format!(
                "Symlink entry not allowed: {raw_name}"
            )));
        }

        if entry.is_dir() {
            if !raw_name.trim_end_matches('/').is_empty() {
                let _ = sanitize_relative_zip_path(raw_name.trim_end_matches('/'))?;
            }
            continue;
        }

        let clean = sanitize_relative_zip_path(&raw_name)?;
        total_uncompressed = total_uncompressed.saturating_add(entry.size());
        if total_uncompressed > MAX_IMPORT_UNCOMPRESSED_BYTES {
            return Err(HyxiumError::ArchiveLimitExceeded(format!(
                "Modpack uncompressed size exceeds {} MiB limit.",
                MAX_IMPORT_UNCOMPRESSED_BYTES / (1024 * 1024)
            )));
        }

        if clean == MODPACK_MANIFEST_FILE {
            let bytes = read_entry_capped(&mut entry, MAX_MANIFEST_BYTES, MODPACK_MANIFEST_FILE)?;
            let parsed: ModpackManifest =
                serde_json::from_slice(&bytes).map_err(|source| HyxiumError::Json {
                    context: "Parsing modpack.json inside archive".to_owned(),
                    source,
                })?;
            parsed.validate()?;
            manifest = Some(parsed);
        } else {
            entry_paths.push(clean);
        }
    }

    let manifest = manifest.ok_or_else(|| {
        HyxiumError::InvalidModpack("Archive is missing a root modpack.json manifest.".to_owned())
    })?;

    let overrides_prefix = format!(
        "{}/",
        sanitize_relative_zip_path(if manifest.overrides_dir.trim().is_empty() {
            MODPACK_OVERRIDES_DIR
        } else {
            &manifest.overrides_dir
        })?
    );

    let expected_bundled: HashSet<&str> = manifest
        .bundled_local_mods
        .iter()
        .map(|b| b.file_name.as_str())
        .collect();
    let mut found_bundled: HashSet<String> = HashSet::new();
    let mut override_files = Vec::new();
    let mut included_worlds = BTreeSet::new();
    let mut icon_bytes = None;

    for clean in &entry_paths {
        if let Some(ref icon_name) = manifest.icon_file
            && clean == icon_name
        {
            if let Ok(mut entry) = archive.by_name(clean) {
                icon_bytes = Some(read_entry_capped(&mut entry, MAX_ICON_BYTES, clean)?);
            }
            continue;
        }

        let Some(rel_under_instance) = clean.strip_prefix(&overrides_prefix) else {
            // Allow root icon even if not listed, reject unknown unexpected files outside overrides/.
            if !clean.contains('/') && has_extension(clean, ALLOWLISTED_ICON_EXTENSIONS) {
                continue;
            }
            return Err(HyxiumError::InvalidModpack(format!(
                "Unexpected file outside '{overrides_prefix}': {clean}"
            )));
        };

        let rel_clean = sanitize_relative_zip_path(rel_under_instance)?;
        if is_denied_relative_path(&rel_clean) {
            return Err(HyxiumError::UnsafeArchivePath(format!(
                "Disallowed file inside modpack overrides: {rel_clean}"
            )));
        }

        if let Some(mod_file) = rel_clean.strip_prefix("Mods/") {
            validate_mod_file_name(mod_file)?;
            if !expected_bundled.contains(mod_file) {
                return Err(HyxiumError::InvalidModpack(format!(
                    "Unlisted mod binary '{mod_file}' inside overrides/Mods/ (not declared in modpack.json)."
                )));
            }
            found_bundled.insert(mod_file.to_owned());
        } else if let Some(rest) = rel_clean.strip_prefix("Saves/") {
            if let Some(world_name) = rest.split('/').next()
                && !world_name.is_empty()
            {
                included_worlds.insert(world_name.to_owned());
            }
            // Reject nested .jar/.zip inside Saves/
            if has_extension(&rel_clean, &["jar", "zip"]) {
                return Err(HyxiumError::UnsafeArchivePath(format!(
                    "Nested archive not allowed inside Saves/: {rel_clean}"
                )));
            }
            override_files.push(rel_clean);
        } else {
            // Non-Save, non-Mod overrides must be allowlisted config/text files!
            if !is_allowlisted_config_path(&rel_clean) {
                return Err(HyxiumError::UnsafeArchivePath(format!(
                    "Disallowed override file type: {rel_clean}"
                )));
            }
            override_files.push(rel_clean);
        }
    }

    // Verify all declared bundled local mods actually exist in the zip.
    for b in &manifest.bundled_local_mods {
        if !found_bundled.contains(&b.file_name) {
            return Err(HyxiumError::InvalidModpack(format!(
                "Bundled local mod '{}' is declared in modpack.json but missing from {overrides_prefix}Mods/.",
                b.file_name
            )));
        }
    }

    override_files.sort();
    let included_worlds: Vec<String> = included_worlds.into_iter().collect();

    let mut warnings = Vec::new();
    if !manifest.curseforge_mods.is_empty() || !manifest.bundled_local_mods.is_empty() {
        warnings.push(
            "Security notice: .jar mod files run executable code when Hytale loads them. Hyxium Launcher never executes mod files itself — only import modpacks from people you trust."
                .to_owned(),
        );
    }
    if !manifest.curseforge_mods.is_empty() && !has_curseforge_key {
        warnings.push(format!(
            "No CurseForge API key is configured: {} CurseForge mod(s) will open in the Manual Download window after import.",
            manifest.curseforge_mods.len()
        ));
    }
    if !manifest.bundled_local_mods.is_empty() {
        warnings.push(format!(
            "Contains {} bundled local mod file(s) packaged directly inside this .zip.",
            manifest.bundled_local_mods.len()
        ));
    }
    if !included_worlds.is_empty() {
        warnings.push(format!(
            "Includes {} world save(s): {}.",
            included_worlds.len(),
            included_worlds.join(", ")
        ));
    }

    Ok(ModpackPreview {
        zip_path: zip_path.to_path_buf(),
        manifest,
        override_files,
        included_worlds,
        icon_bytes,
        total_uncompressed_bytes: total_uncompressed,
        warnings,
    })
}

/// Imports a `.zip` modpack into a **new** instance, downloading CurseForge mods with retries
/// and routing opt-out / no-key / failed downloads to the Manual Download window.
pub async fn import_modpack_zip<P: PlatformOps>(
    mgr: &InstanceManager<P>,
    zip_path: &Path,
    new_instance_name: &str,
    cf_client: Option<&CurseForgeClient>,
    cancel_flag: Option<&AtomicBool>,
) -> Result<ImportReport> {
    import_modpack_zip_with_share_code(
        mgr,
        zip_path,
        new_instance_name,
        cf_client,
        cancel_flag,
        None,
    )
    .await
}

/// Same as `import_modpack_zip`, while also recording the originating share code in
/// `modpack_origin.json` when imported from the share server.
pub async fn import_modpack_zip_with_share_code<P: PlatformOps>(
    mgr: &InstanceManager<P>,
    zip_path: &Path,
    new_instance_name: &str,
    cf_client: Option<&CurseForgeClient>,
    cancel_flag: Option<&AtomicBool>,
    share_code: Option<&str>,
) -> Result<ImportReport> {
    let preview = preview_modpack_zip(zip_path, cf_client.is_some())?;
    let manifest = &preview.manifest;

    // Save pack icon to a temp file briefly if present so InstanceManager can copy it safely.
    let mut temp_icon_path: Option<PathBuf> = None;
    if let (Some(icon_bytes), Some(icon_name)) = (&preview.icon_bytes, &manifest.icon_file) {
        let ext = Path::new(icon_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png");
        let tmp = std::env::temp_dir().join(format!(
            "hyxium-pack-icon-{}.{ext}",
            crate::modpacks::generate_pack_id()
        ));
        if fs::write(&tmp, icon_bytes).is_ok() {
            temp_icon_path = Some(tmp);
        }
    }

    let notes = if manifest.description.trim().is_empty() {
        format!(
            "Imported from modpack '{}' v{}",
            manifest.name, manifest.version
        )
    } else {
        manifest.description.clone()
    };

    let instance_res = mgr.create_instance(
        new_instance_name,
        &notes,
        manifest.game_version.as_deref(),
        temp_icon_path.as_deref(),
    );
    if let Some(ref tmp) = temp_icon_path {
        let _ = fs::remove_file(tmp);
    }
    let instance = instance_res?;
    let instance_dir = mgr.instance_dir(&instance.id);

    // Extract overrides + verify bundled local mods strictly inside `instance_dir`.
    let (installed_bundled_mods, extracted_override_files, override_hashes) =
        extract_overrides_safely(zip_path, manifest, &instance_dir, false)?;

    // Download CurseForge mods (with retries); fall back to Manual Download items if needed.
    let mut installed_cf_mods = Vec::new();
    let mut manual_downloads = Vec::new();
    let mut links = CfLinksStore::load(&instance_dir)?;

    for cf_mod in &manifest.curseforge_mods {
        if cancel_flag.is_some_and(|f| f.load(Ordering::SeqCst)) {
            break;
        }
        match download_pack_cf_mod_with_retry(cf_client, &instance_dir, cf_mod, &mut links).await {
            CfPackDownloadOutcome::Installed(file_name) => {
                installed_cf_mods.push(file_name);
            }
            CfPackDownloadOutcome::ManualNeeded(item) => {
                manual_downloads.push(item);
            }
        }
    }
    links.save(&instance_dir)?;

    // Record modpack origin so future updates know which mods & overrides belong to the pack.
    let mut managed_mod_files = Vec::new();
    for m in &manifest.curseforge_mods {
        managed_mod_files.push(m.file_name.clone());
    }
    for b in &manifest.bundled_local_mods {
        managed_mod_files.push(b.file_name.clone());
    }

    let origin = ModpackOrigin {
        pack_id: manifest.pack_id.clone(),
        pack_name: manifest.name.clone(),
        installed_version: manifest.version.clone(),
        share_code: share_code.map(ToOwned::to_owned),
        managed_curseforge_mods: manifest.curseforge_mods.clone(),
        managed_bundled_mods: manifest.bundled_local_mods.clone(),
        managed_mod_files,
        managed_override_hashes: override_hashes,
    };
    origin.save(&instance_dir)?;

    Ok(ImportReport {
        instance,
        installed_cf_mods,
        installed_bundled_mods,
        extracted_override_files,
        manual_downloads,
    })
}

pub(crate) enum CfPackDownloadOutcome {
    Installed(String),
    ManualNeeded(ManualDownloadItem),
}

/// Downloads a single CurseForge mod declared in a modpack with up to 2 automatic retries on
/// transient network errors. Author opt-out, missing key, or repeated failures route cleanly
/// to `ManualDownloadItem` (never bypassing CurseForge opt-out!).
pub(crate) async fn download_pack_cf_mod_with_retry(
    cf_client: Option<&CurseForgeClient>,
    instance_dir: &Path,
    cf_mod: &ModpackCurseForgeMod,
    links: &mut CfLinksStore,
) -> CfPackDownloadOutcome {
    let Some(client) = cf_client else {
        return CfPackDownloadOutcome::ManualNeeded(ManualDownloadItem {
            project_id: cf_mod.project_id,
            file_id: cf_mod.file_id,
            mod_name: cf_mod.file_name.clone(),
            file_name: cf_mod.file_name.clone(),
            website_url: cf_mod.project_page_url(),
            expected_sha1: non_empty_hash(&cf_mod.sha1),
            expected_md5: None,
            expected_size: None,
            reason: "No CurseForge API key configured — download manually and match by hash."
                .to_owned(),
        });
    };

    let mods_dir = instance_dir.join("Mods");
    let _ = fs::create_dir_all(&mods_dir);

    // Fetch mod + file info from CurseForge API (with retries for transient errors).
    let mut last_err = String::new();
    for attempt in 0..3u8 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(400 * u64::from(attempt))).await;
        }

        let mod_info = match client.get_mod(cf_mod.project_id).await {
            Ok(m) => m,
            Err(HyxiumError::CurseForgeKeyRejected) => {
                return CfPackDownloadOutcome::ManualNeeded(ManualDownloadItem {
                    project_id: cf_mod.project_id,
                    file_id: cf_mod.file_id,
                    mod_name: cf_mod.file_name.clone(),
                    file_name: cf_mod.file_name.clone(),
                    website_url: cf_mod.project_page_url(),
                    expected_sha1: non_empty_hash(&cf_mod.sha1),
                    expected_md5: None,
                    expected_size: None,
                    reason: "CurseForge rejected your API key.".to_owned(),
                });
            }
            Err(err) => {
                last_err = err.to_string();
                continue;
            }
        };

        let file_info = match client.get_file(cf_mod.project_id, cf_mod.file_id).await {
            Ok(f) => f,
            Err(err) => {
                last_err = err.to_string();
                continue;
            }
        };

        // Respect author opt-out strictly — NEVER work around it!
        if file_info.download_url.is_none() || !mod_info.allows_third_party_download() {
            return CfPackDownloadOutcome::ManualNeeded(ManualDownloadItem {
                project_id: cf_mod.project_id,
                file_id: cf_mod.file_id,
                mod_name: mod_info.name.clone(),
                file_name: cf_mod.file_name.clone(),
                website_url: mod_info.website_url(),
                expected_sha1: file_info
                    .sha1_hex()
                    .map(ToOwned::to_owned)
                    .or_else(|| non_empty_hash(&cf_mod.sha1)),
                expected_md5: file_info.md5_hex().map(ToOwned::to_owned),
                expected_size: Some(file_info.file_length),
                reason: "Author disabled third-party downloads on CurseForge.".to_owned(),
            });
        }

        match client.download_and_verify_file(&file_info, &mods_dir).await {
            Ok(downloaded_path) => {
                // Also verify against the SHA-1 declared in modpack.json if present!
                if let Some(pack_sha1) = non_empty_hash(&cf_mod.sha1)
                    && let Ok(actual) = crate::modpacks::sha1_file(&downloaded_path)
                    && !actual.eq_ignore_ascii_case(&pack_sha1)
                {
                    let _ = fs::remove_file(&downloaded_path);
                    last_err = format!(
                        "Hash mismatch against modpack.json for '{}': expected {pack_sha1}, got {actual}",
                        cf_mod.file_name
                    );
                    continue;
                }
                let final_name = downloaded_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| cf_mod.file_name.clone());
                links.files.insert(
                    final_name.clone(),
                    CfLinkEntry {
                        project_id: cf_mod.project_id,
                        file_id: cf_mod.file_id,
                    },
                );
                return CfPackDownloadOutcome::Installed(final_name);
            }
            Err(err) => {
                last_err = err.to_string();
            }
        }
    }

    CfPackDownloadOutcome::ManualNeeded(ManualDownloadItem {
        project_id: cf_mod.project_id,
        file_id: cf_mod.file_id,
        mod_name: cf_mod.file_name.clone(),
        file_name: cf_mod.file_name.clone(),
        website_url: cf_mod.project_page_url(),
        expected_sha1: non_empty_hash(&cf_mod.sha1),
        expected_md5: None,
        expected_size: None,
        reason: format!("Download failed after retries ({last_err}). Download manually instead."),
    })
}

fn non_empty_hash(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}

/// Safely extracts allowlisted overrides and SHA-1-verified bundled mods strictly inside `instance_dir`.
///
/// When `skip_saves` is `true`, every `Saves/...` entry is skipped (used by safe modpack updates).
pub(crate) fn extract_overrides_safely(
    zip_path: &Path,
    manifest: &ModpackManifest,
    instance_dir: &Path,
    skip_saves: bool,
) -> Result<(Vec<String>, usize, BTreeMap<String, String>)> {
    let file = File::open(zip_path).map_err(|source| HyxiumError::Io {
        context: format!("Opening {}", redact_home_path(zip_path)),
        source,
    })?;
    let mut archive = ZipArchive::new(file)
        .map_err(|err| HyxiumError::InvalidModpack(format!("Failed to read zip archive: {err}")))?;

    let overrides_prefix = format!(
        "{}/",
        sanitize_relative_zip_path(if manifest.overrides_dir.trim().is_empty() {
            MODPACK_OVERRIDES_DIR
        } else {
            &manifest.overrides_dir
        })?
    );

    let bundled_expected: HashMap<&str, &str> = manifest
        .bundled_local_mods
        .iter()
        .map(|b| (b.file_name.as_str(), b.sha1.as_str()))
        .collect();

    let mut remaining_budget = MAX_IMPORT_UNCOMPRESSED_BYTES;
    let mut installed_bundled = Vec::new();
    let mut extracted_overrides = 0usize;
    let mut override_hashes = BTreeMap::new();

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|err| HyxiumError::InvalidModpack(format!("Reading zip entry #{i}: {err}")))?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry
            .name()
            .map_err(|err| HyxiumError::InvalidModpack(format!("Invalid entry name: {err}")))?
            .into_owned();
        let clean = sanitize_relative_zip_path(&raw_name)?;
        let Some(rel_raw) = clean.strip_prefix(&overrides_prefix) else {
            continue;
        };
        let rel = sanitize_relative_zip_path(rel_raw)?;
        if is_denied_relative_path(&rel) {
            continue;
        }
        if skip_saves && rel.starts_with("Saves/") {
            continue;
        }

        let bytes = read_entry_capped(&mut entry, remaining_budget, &rel)?;
        remaining_budget = remaining_budget.saturating_sub(bytes.len() as u64);

        if let Some(mod_file) = rel.strip_prefix("Mods/") {
            validate_mod_file_name(mod_file)?;
            let Some(expected_sha1) = bundled_expected.get(mod_file) else {
                continue;
            };
            let actual_sha1 = sha1_bytes(&bytes);
            if !expected_sha1.trim().is_empty()
                && !actual_sha1.eq_ignore_ascii_case(expected_sha1.trim())
            {
                return Err(HyxiumError::HashMismatch {
                    file: mod_file.to_owned(),
                    expected: (*expected_sha1).to_owned(),
                    actual: actual_sha1,
                });
            }
            let dest = safe_join_under(instance_dir, &rel)?;
            write_bytes_safely(&dest, &bytes)?;
            installed_bundled.push(mod_file.to_owned());
        } else {
            let dest = safe_join_under(instance_dir, &rel)?;
            write_bytes_safely(&dest, &bytes)?;
            extracted_overrides += 1;
            if !rel.starts_with("Saves/") {
                override_hashes.insert(rel, sha1_bytes(&bytes));
            }
        }
    }

    Ok((installed_bundled, extracted_overrides, override_hashes))
}

use std::collections::HashMap;

/// Reads a single zip entry with a hard byte cap to defeat zip-bombs even if header sizes lie.
pub(crate) fn read_entry_capped(
    entry: &mut impl Read,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut limited = entry.take(max_bytes.saturating_add(1));
    limited
        .read_to_end(&mut buf)
        .map_err(|source| HyxiumError::Io {
            context: format!("Reading archive entry '{label}'"),
            source,
        })?;
    if (buf.len() as u64) > max_bytes {
        return Err(HyxiumError::ArchiveLimitExceeded(format!(
            "Archive entry '{label}' exceeded safety size limit ({max_bytes} bytes)."
        )));
    }
    Ok(buf)
}

pub(crate) fn write_bytes_safely(dest: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|source| HyxiumError::Io {
            context: format!("Creating {}", redact_home_path(parent)),
            source,
        })?;
    }
    fs::write(dest, bytes).map_err(|source| HyxiumError::Io {
        context: format!("Writing {}", redact_home_path(dest)),
        source,
    })
}
