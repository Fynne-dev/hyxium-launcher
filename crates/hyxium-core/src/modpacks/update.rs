//! Safe modpack updates for instances previously imported from a modpack.
//!
//! Guarantees:
//! - NEVER touches `Saves/` (even if the update `.zip` contains world files).
//! - Keeps user-added mods untouched (only removes mods listed in `modpack_origin.json`).
//! - Backs up any existing config file before overwriting it.
//! - Blocks if the target instance is currently active and Hytale is running.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use jiff::Timestamp;
use zip::ZipArchive;

use crate::curseforge::CurseForgeClient;
use crate::curseforge::install::{CfLinksStore, ManualDownloadItem};
use crate::error::{HyxiumError, Result};
use crate::instances::InstanceManager;
use crate::logging::redact_home_path;
use crate::modpacks::import::{
    CfPackDownloadOutcome, download_pack_cf_mod_with_retry, preview_modpack_zip, read_entry_capped,
    write_bytes_safely,
};
use crate::modpacks::{
    MAX_IMPORT_UNCOMPRESSED_BYTES, MODPACK_OVERRIDES_DIR, ModpackBundledMod, ModpackCurseForgeMod,
    ModpackOrigin, is_denied_relative_path, safe_join_under, sanitize_relative_zip_path,
    sha1_bytes, sha1_file, validate_mod_file_name,
};
use crate::platform::PlatformOps;

/// Preview diff between an installed modpack instance and a new modpack `.zip`.
#[derive(Debug, Clone)]
pub struct ModpackUpdateDiff {
    pub instance_id: String,
    pub zip_path: PathBuf,
    pub pack_name: String,
    pub from_version: String,
    pub to_version: String,
    pub added_cf_mods: Vec<ModpackCurseForgeMod>,
    pub updated_cf_mods: Vec<(ModpackCurseForgeMod, ModpackCurseForgeMod)>,
    pub removed_cf_mods: Vec<ModpackCurseForgeMod>,
    pub added_bundled_mods: Vec<ModpackBundledMod>,
    pub updated_bundled_mods: Vec<(ModpackBundledMod, ModpackBundledMod)>,
    pub removed_bundled_mods: Vec<ModpackBundledMod>,
    pub preserved_user_mods: Vec<String>,
    pub configs_to_add: Vec<String>,
    pub configs_to_update_with_backup: Vec<String>,
    pub skipped_save_entries: usize,
    pub warnings: Vec<String>,
}

/// Summary returned after safely applying a modpack update.
#[derive(Debug, Clone)]
pub struct ModpackUpdateReport {
    pub from_version: String,
    pub to_version: String,
    pub added_or_updated_mods: Vec<String>,
    pub removed_mods: Vec<String>,
    pub preserved_user_mods: Vec<String>,
    pub backed_up_configs: Vec<String>,
    pub backup_dir: Option<PathBuf>,
    pub manual_downloads: Vec<ManualDownloadItem>,
}

/// Computes a safe update diff between an instance's `modpack_origin.json` and a newer `.zip` pack.
pub fn preview_modpack_update(
    instance_dir: &Path,
    instance_id: &str,
    new_zip_path: &Path,
    has_cf_key: bool,
) -> Result<ModpackUpdateDiff> {
    let origin = ModpackOrigin::load(instance_dir)?
        .ok_or_else(|| HyxiumError::ModpackOriginMissing(instance_id.to_owned()))?;
    let preview = preview_modpack_zip(new_zip_path, has_cf_key)?;
    let new_manifest = &preview.manifest;

    // Diff CurseForge mods by project_id.
    let old_cf: HashMap<u64, &ModpackCurseForgeMod> = origin
        .managed_curseforge_mods
        .iter()
        .map(|m| (m.project_id, m))
        .collect();
    let new_cf: HashMap<u64, &ModpackCurseForgeMod> = new_manifest
        .curseforge_mods
        .iter()
        .map(|m| (m.project_id, m))
        .collect();

    let mut added_cf_mods = Vec::new();
    let mut updated_cf_mods = Vec::new();
    let mut removed_cf_mods = Vec::new();

    for m in &new_manifest.curseforge_mods {
        match old_cf.get(&m.project_id) {
            None => added_cf_mods.push(m.clone()),
            Some(old) if old.file_id != m.file_id || old.file_name != m.file_name => {
                updated_cf_mods.push(((*old).clone(), m.clone()));
            }
            Some(_) => {}
        }
    }
    for old in &origin.managed_curseforge_mods {
        if !new_cf.contains_key(&old.project_id) {
            removed_cf_mods.push(old.clone());
        }
    }

    // Diff bundled local mods by file_name & sha1.
    let old_bundled: HashMap<&str, &ModpackBundledMod> = origin
        .managed_bundled_mods
        .iter()
        .map(|b| (b.file_name.as_str(), b))
        .collect();
    let new_bundled: HashMap<&str, &ModpackBundledMod> = new_manifest
        .bundled_local_mods
        .iter()
        .map(|b| (b.file_name.as_str(), b))
        .collect();

    let mut added_bundled_mods = Vec::new();
    let mut updated_bundled_mods = Vec::new();
    let mut removed_bundled_mods = Vec::new();

    for b in &new_manifest.bundled_local_mods {
        match old_bundled.get(b.file_name.as_str()) {
            None => added_bundled_mods.push(b.clone()),
            Some(old) if !old.sha1.eq_ignore_ascii_case(&b.sha1) => {
                updated_bundled_mods.push(((*old).clone(), b.clone()));
            }
            Some(_) => {}
        }
    }
    for old in &origin.managed_bundled_mods {
        if !new_bundled.contains_key(old.file_name.as_str()) {
            removed_bundled_mods.push(old.clone());
        }
    }

    // Identify user-added mods currently in `Mods/` that are NOT pack-managed (will be preserved!).
    let managed_set: HashSet<&str> = origin
        .managed_mod_files
        .iter()
        .map(String::as_str)
        .collect();
    let mut preserved_user_mods = Vec::new();
    let mods_dir = instance_dir.join("Mods");
    if mods_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&mods_dir)
    {
        for entry in entries.flatten() {
            if !entry.path().is_file() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().into_owned();
            let base = fname.strip_suffix(".disabled").unwrap_or(&fname);
            let lower = base.to_ascii_lowercase();
            if !(lower.ends_with(".jar") || lower.ends_with(".zip")) {
                continue;
            }
            if !managed_set.contains(base) && !managed_set.contains(fname.as_str()) {
                preserved_user_mods.push(fname);
            }
        }
    }
    preserved_user_mods.sort();

    // Classify override files: NEVER touch `Saves/`, back up existing non-Save configs!
    let mut configs_to_add = Vec::new();
    let mut configs_to_update_with_backup = Vec::new();
    let mut skipped_save_entries = 0usize;

    for rel in &preview.override_files {
        if rel.starts_with("Saves/") {
            skipped_save_entries += 1;
            continue;
        }
        let existing_path = safe_join_under(instance_dir, rel)?;
        if existing_path.is_file() {
            configs_to_update_with_backup.push(rel.clone());
        } else {
            configs_to_add.push(rel.clone());
        }
    }

    let mut warnings = preview.warnings;
    if origin.pack_id != new_manifest.pack_id {
        warnings.push(format!(
            "Note: This .zip has a different pack ID than '{}' (installed pack: '{}'). Verify you selected the right update file.",
            new_manifest.name, origin.pack_name
        ));
    }
    if skipped_save_entries > 0 {
        warnings.push(format!(
            "{skipped_save_entries} file(s) inside Saves/ will be skipped — modpack updates never touch your worlds or Saves."
        ));
    }

    Ok(ModpackUpdateDiff {
        instance_id: instance_id.to_owned(),
        zip_path: new_zip_path.to_path_buf(),
        pack_name: new_manifest.name.clone(),
        from_version: origin.installed_version,
        to_version: new_manifest.version.clone(),
        added_cf_mods,
        updated_cf_mods,
        removed_cf_mods,
        added_bundled_mods,
        updated_bundled_mods,
        removed_bundled_mods,
        preserved_user_mods,
        configs_to_add,
        configs_to_update_with_backup,
        skipped_save_entries,
        warnings,
    })
}

/// Applies a safe modpack update to an existing instance:
/// - Blocks if the instance is active and Hytale is running.
/// - Never touches `Saves/`.
/// - Preserves user-added mods.
/// - Moves removed pack-managed mods to Recycle Bin.
/// - Backs up changed config files before overwriting them.
pub async fn apply_modpack_update<P: PlatformOps>(
    mgr: &InstanceManager<P>,
    instance_id: &str,
    active_instance_id: Option<&str>,
    new_zip_path: &Path,
    cf_client: Option<&CurseForgeClient>,
    cancel_flag: Option<&AtomicBool>,
) -> Result<ModpackUpdateReport> {
    if active_instance_id == Some(instance_id)
        && let Some(running) = mgr.platform().is_hytale_running()?
    {
        return Err(HyxiumError::HytaleRunning(running));
    }

    let instance_dir = mgr.instance_dir(instance_id);
    let diff = preview_modpack_update(
        &instance_dir,
        instance_id,
        new_zip_path,
        cf_client.is_some(),
    )?;
    let preview = preview_modpack_zip(new_zip_path, cf_client.is_some())?;
    let new_manifest = &preview.manifest;

    let mods_dir = instance_dir.join("Mods");
    fs::create_dir_all(&mods_dir).map_err(|source| HyxiumError::Io {
        context: format!("Ensuring {}", redact_home_path(&mods_dir)),
        source,
    })?;
    let mut links = CfLinksStore::load(&instance_dir)?;

    // 1. Move removed pack-managed mods (and replaced versions with different filenames) to Recycle Bin.
    let mut removed_mods = Vec::new();
    let mut files_to_trash: Vec<String> = Vec::new();
    for old in &diff.removed_cf_mods {
        files_to_trash.push(old.file_name.clone());
    }
    for (old, new) in &diff.updated_cf_mods {
        if old.file_name != new.file_name {
            files_to_trash.push(old.file_name.clone());
        }
    }
    for old in &diff.removed_bundled_mods {
        files_to_trash.push(old.file_name.clone());
    }

    for file_name in files_to_trash {
        let enabled_path = mods_dir.join(&file_name);
        let disabled_path = mods_dir.join(format!("{file_name}.disabled"));
        if enabled_path.is_file() {
            mgr.platform().move_to_trash(&enabled_path)?;
            removed_mods.push(file_name.clone());
        } else if disabled_path.is_file() {
            mgr.platform().move_to_trash(&disabled_path)?;
            removed_mods.push(format!("{file_name}.disabled"));
        }
        links.files.remove(&file_name);
    }

    // 2. Apply non-Save overrides (backing up any existing file whose bytes differ) and updated/added bundled mods.
    let mut added_or_updated_mods = Vec::new();
    let mut backed_up_configs = Vec::new();
    let mut backup_dir: Option<PathBuf> = None;
    let mut override_hashes = BTreeMap::new();

    let bundled_to_write: HashMap<&str, &str> = diff
        .added_bundled_mods
        .iter()
        .chain(diff.updated_bundled_mods.iter().map(|(_, new)| new))
        .map(|b| (b.file_name.as_str(), b.sha1.as_str()))
        .collect();

    {
        let file = File::open(new_zip_path).map_err(|source| HyxiumError::Io {
            context: format!("Opening {}", redact_home_path(new_zip_path)),
            source,
        })?;
        let mut archive = ZipArchive::new(file)
            .map_err(|err| HyxiumError::InvalidModpack(format!("Opening zip: {err}")))?;

        let overrides_prefix = format!(
            "{}/",
            sanitize_relative_zip_path(if new_manifest.overrides_dir.trim().is_empty() {
                MODPACK_OVERRIDES_DIR
            } else {
                &new_manifest.overrides_dir
            })?
        );
        let mut remaining_budget = MAX_IMPORT_UNCOMPRESSED_BYTES;

        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|err| {
                HyxiumError::InvalidModpack(format!("Reading zip entry #{i}: {err}"))
            })?;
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
            // HARD SAFETY RULE: Updates NEVER touch Saves/!
            if rel.starts_with("Saves/") {
                continue;
            }

            let bytes = read_entry_capped(&mut entry, remaining_budget, &rel)?;
            remaining_budget = remaining_budget.saturating_sub(bytes.len() as u64);

            if let Some(mod_file) = rel.strip_prefix("Mods/") {
                validate_mod_file_name(mod_file)?;
                let Some(expected_sha1) = bundled_to_write.get(mod_file) else {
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
                let dest = safe_join_under(&instance_dir, &rel)?;
                write_bytes_safely(&dest, &bytes)?;
                added_or_updated_mods.push(mod_file.to_owned());
            } else {
                let dest = safe_join_under(&instance_dir, &rel)?;
                let new_sha1 = sha1_bytes(&bytes);
                let needs_write = if dest.is_file() {
                    let old_sha1 = sha1_file(&dest)?;
                    if old_sha1 != new_sha1 {
                        // Back up existing config before overwriting!
                        let bdir = match &backup_dir {
                            Some(d) => d.clone(),
                            None => {
                                let ts = Timestamp::now().strftime("%Y%m%d-%H%M%S");
                                let d = mgr
                                    .backups_root()
                                    .join(format!("modpack-update-{instance_id}-{ts}"));
                                fs::create_dir_all(&d).map_err(|source| HyxiumError::Io {
                                    context: format!(
                                        "Creating backup dir {}",
                                        redact_home_path(&d)
                                    ),
                                    source,
                                })?;
                                backup_dir = Some(d.clone());
                                d
                            }
                        };
                        let backup_dest = safe_join_under(&bdir, &rel)?;
                        if let Some(parent) = backup_dest.parent() {
                            fs::create_dir_all(parent).map_err(|source| HyxiumError::Io {
                                context: format!("Creating {}", redact_home_path(parent)),
                                source,
                            })?;
                        }
                        fs::copy(&dest, &backup_dest).map_err(|source| HyxiumError::Io {
                            context: format!("Backing up {}", redact_home_path(&dest)),
                            source,
                        })?;
                        backed_up_configs.push(rel.clone());
                        true
                    } else {
                        false
                    }
                } else {
                    true
                };

                if needs_write {
                    write_bytes_safely(&dest, &bytes)?;
                }
                override_hashes.insert(rel, new_sha1);
            }
        }
    }

    // 3. Download added & updated CurseForge mods (with retries + manual fallback).
    let mut manual_downloads = Vec::new();
    let cf_to_install: Vec<ModpackCurseForgeMod> = diff
        .added_cf_mods
        .iter()
        .cloned()
        .chain(diff.updated_cf_mods.iter().map(|(_, new)| new.clone()))
        .collect();

    for cf_mod in &cf_to_install {
        if cancel_flag.is_some_and(|f| f.load(Ordering::SeqCst)) {
            break;
        }
        match download_pack_cf_mod_with_retry(cf_client, &instance_dir, cf_mod, &mut links).await {
            CfPackDownloadOutcome::Installed(file_name) => {
                added_or_updated_mods.push(file_name);
            }
            CfPackDownloadOutcome::ManualNeeded(item) => {
                manual_downloads.push(item);
            }
        }
    }
    links.save(&instance_dir)?;

    // 4. Update modpack_origin.json and instance game_version (if specified in new manifest).
    let mut managed_mod_files = Vec::new();
    for m in &new_manifest.curseforge_mods {
        managed_mod_files.push(m.file_name.clone());
    }
    for b in &new_manifest.bundled_local_mods {
        managed_mod_files.push(b.file_name.clone());
    }

    let existing_share_code = ModpackOrigin::load(&instance_dir)
        .ok()
        .flatten()
        .and_then(|o| o.share_code);

    let updated_origin = ModpackOrigin {
        pack_id: new_manifest.pack_id.clone(),
        pack_name: new_manifest.name.clone(),
        installed_version: new_manifest.version.clone(),
        share_code: existing_share_code,
        managed_curseforge_mods: new_manifest.curseforge_mods.clone(),
        managed_bundled_mods: new_manifest.bundled_local_mods.clone(),
        managed_mod_files,
        managed_override_hashes: override_hashes,
    };
    updated_origin.save(&instance_dir)?;

    if new_manifest.game_version.is_some()
        && let Ok(meta) = mgr.get_instance(instance_id)
    {
        let _ = mgr.update_instance(
            instance_id,
            &meta.name,
            &meta.notes,
            new_manifest.game_version.as_deref(),
            None,
            false,
        );
    }

    Ok(ModpackUpdateReport {
        from_version: diff.from_version,
        to_version: diff.to_version,
        added_or_updated_mods,
        removed_mods,
        preserved_user_mods: diff.preserved_user_mods,
        backed_up_configs,
        backup_dir,
        manual_downloads,
    })
}
