//! Modpack `.zip` export: candidate scanning, allowlist filtering, privacy/secret review,
//! copy-only redaction, and atomic `.zip` generation.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::curseforge::install::{CfLinkEntry, CfLinksStore};
use crate::error::{HyxiumError, Result};
use crate::instances::InstanceMeta;
use crate::logging::redact_home_path;
use crate::modpacks::scanner::{
    FindingResolution, SecretFinding, apply_redactions_to_copy, scan_text_content,
};
use crate::modpacks::{
    ALLOWLISTED_ICON_EXTENSIONS, MAX_ICON_BYTES, MODPACK_FORMAT_VERSION, MODPACK_MANIFEST_FILE,
    MODPACK_ORIGIN_FILE, MODPACK_OVERRIDES_DIR, ModpackBundledMod, ModpackCurseForgeMod,
    ModpackManifest, ModpackOrigin, generate_pack_id, has_extension, is_allowlisted_config_path,
    is_denied_relative_path, is_scannable_text_path, safe_join_under, sanitize_relative_zip_path,
    sha1_file, validate_mod_file_name,
};
use crate::mods::scan_mods_dir;

/// A mod discovered in an instance that can be included in a modpack export.
#[derive(Debug, Clone)]
pub struct ExportCandidateMod {
    pub file_name: String,
    pub display_name: String,
    pub curseforge: Option<CfLinkEntry>,
    pub size_bytes: u64,
    pub sha1: String,
}

/// An allowlisted config/text file discovered in an instance (`Config/` or `Saves/<World>/mods/`).
#[derive(Debug, Clone)]
pub struct ExportCandidateConfig {
    pub rel_path: String,
    pub size_bytes: u64,
}

/// A world folder discovered in `Saves/` (OFF by default in exports).
#[derive(Debug, Clone)]
pub struct ExportCandidateWorld {
    pub folder_name: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

/// Full set of exportable items discovered inside an instance.
#[derive(Debug, Clone)]
pub struct ExportScanCandidates {
    pub instance_id: String,
    pub instance_name: String,
    pub game_version: Option<String>,
    pub existing_pack_id: Option<String>,
    pub mods: Vec<ExportCandidateMod>,
    pub configs: Vec<ExportCandidateConfig>,
    pub worlds: Vec<ExportCandidateWorld>,
}

/// User selections submitted to prepare a modpack export review.
#[derive(Debug, Clone)]
pub struct ExportPlanRequest {
    pub pack_id: Option<String>,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub changelog: String,
    pub game_version: Option<String>,
    pub icon_path: Option<PathBuf>,
    /// `(file_name, required)` for CurseForge-linked mods (never bundled).
    pub selected_cf_mods: Vec<(String, bool)>,
    /// `(file_name, required)` for local non-CurseForge mods (bundled only in `.zip` with permission).
    pub selected_local_mods: Vec<(String, bool)>,
    /// Must be `true` when `selected_local_mods` is non-empty.
    pub local_mods_permission_confirmed: bool,
    /// Relative paths under instance dir (e.g. `Config/foo.json` or `Saves/W/mods/...`).
    pub selected_configs: Vec<String>,
    /// World folder names under `Saves/` (OFF by default; player data warning shown).
    pub selected_worlds: Vec<String>,
}

/// Kind of file scheduled to be placed inside the exported `.zip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedEntryKind {
    Manifest,
    Icon,
    BundledLocalMod,
    ConfigOverride,
    WorldFile,
}

/// Every file that will be written into the exported `.zip` archive.
#[derive(Debug, Clone)]
pub struct PlannedZipEntry {
    pub zip_path: String,
    /// Relative path inside the instance directory (`None` for generated `modpack.json` or external icon).
    pub source_rel_path: Option<String>,
    pub kind: PlannedEntryKind,
    pub size_bytes: u64,
}

/// Complete pre-export review showing every file that will be shared and all scanner findings.
#[derive(Debug, Clone)]
pub struct ExportReview {
    pub manifest: ModpackManifest,
    pub planned_entries: Vec<PlannedZipEntry>,
    pub findings: Vec<SecretFinding>,
    pub warnings: Vec<String>,
}

/// Summary returned after writing a modpack `.zip`.
#[derive(Debug, Clone)]
pub struct ExportSummary {
    pub output_path: PathBuf,
    pub curseforge_mod_count: usize,
    pub bundled_local_mod_count: usize,
    pub override_file_count: usize,
    pub redacted_finding_count: usize,
    pub excluded_file_count: usize,
}

/// Scans an instance for enabled mods, allowlisted config files, and worlds available to export.
pub fn scan_instance_for_export(
    instance_dir: &Path,
    meta: &InstanceMeta,
) -> Result<ExportScanCandidates> {
    let links = CfLinksStore::load_with_hytale_fallback(instance_dir)?;
    let mods_dir = instance_dir.join("Mods");
    let mods_report = scan_mods_dir(&mods_dir)?;

    let mut mods = Vec::new();
    for m in mods_report.mods {
        // Export only enabled `.jar`/`.zip` files (not `.disabled`).
        if !m.enabled {
            continue;
        }
        let curseforge = links.files.get(&m.file_name).cloned();
        let display_name = m.display_name().to_owned();
        mods.push(ExportCandidateMod {
            file_name: m.file_name,
            display_name,
            curseforge,
            size_bytes: m.size_bytes,
            sha1: m.sha1,
        });
    }
    mods.sort_by_key(|a| a.file_name.to_lowercase());

    // Collect allowlisted config files from `Config/` (if present) and per-world `Saves/<World>/mods/`.
    let mut configs = Vec::new();
    let global_config_dir = instance_dir.join("Config");
    if global_config_dir.is_dir() {
        collect_allowlisted_configs(instance_dir, &global_config_dir, &mut configs)?;
    }

    let saves_dir = instance_dir.join("Saves");
    let mut worlds = Vec::new();
    if saves_dir.is_dir() {
        let entries = fs::read_dir(&saves_dir).map_err(|source| HyxiumError::Io {
            context: format!("Reading {}", redact_home_path(&saves_dir)),
            source,
        })?;
        for entry_res in entries {
            let entry = entry_res.map_err(|source| HyxiumError::Io {
                context: format!("Reading entry in {}", redact_home_path(&saves_dir)),
                source,
            })?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let folder_name = entry.file_name().to_string_lossy().into_owned();
            if is_denied_relative_path(&format!("Saves/{folder_name}/placeholder")) {
                continue;
            }

            // Per-world mod configs live under Saves/<World>/mods/
            let world_mods_dir = path.join("mods");
            if world_mods_dir.is_dir() {
                collect_allowlisted_configs(instance_dir, &world_mods_dir, &mut configs)?;
            }

            let mut world_files = Vec::new();
            collect_exportable_world_files(instance_dir, &path, &mut world_files)?;
            if !world_files.is_empty() {
                let total_bytes: u64 = world_files.iter().map(|(_, sz)| *sz).sum();
                worlds.push(ExportCandidateWorld {
                    folder_name,
                    file_count: world_files.len(),
                    total_bytes,
                });
            }
        }
    }

    configs.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    worlds.sort_by_key(|a| a.folder_name.to_lowercase());

    let existing_pack_id = ModpackOrigin::load(instance_dir)
        .ok()
        .flatten()
        .map(|o| o.pack_id);

    Ok(ExportScanCandidates {
        instance_id: meta.id.clone(),
        instance_name: meta.name.clone(),
        game_version: meta.game_version.clone(),
        existing_pack_id,
        mods,
        configs,
        worlds,
    })
}

/// Prepares the full pre-export review (manifest, every planned zip entry, and secret/PII scan).
pub fn prepare_export_review(instance_dir: &Path, req: &ExportPlanRequest) -> Result<ExportReview> {
    if req.name.trim().is_empty() {
        return Err(HyxiumError::InvalidModpack(
            "Modpack name cannot be empty.".to_owned(),
        ));
    }
    if req.version.trim().is_empty() {
        return Err(HyxiumError::InvalidModpack(
            "Modpack version cannot be empty.".to_owned(),
        ));
    }

    let links = CfLinksStore::load_with_hytale_fallback(instance_dir)?;
    let mods_dir = instance_dir.join("Mods");

    // Build CurseForge mod list (NEVER bundled).
    let mut curseforge_mods = Vec::new();
    let mut seen_mods = HashSet::new();
    for (file_name, required) in &req.selected_cf_mods {
        validate_mod_file_name(file_name)?;
        if !seen_mods.insert(file_name.clone()) {
            continue;
        }
        let Some(cf) = links.files.get(file_name) else {
            return Err(HyxiumError::InvalidModpack(format!(
                "Mod '{file_name}' does not have CurseForge IDs recorded."
            )));
        };
        let path = mods_dir.join(file_name);
        if !path.is_file() {
            return Err(HyxiumError::ModNotFound(file_name.clone()));
        }
        let sha1 = sha1_file(&path)?;
        curseforge_mods.push(ModpackCurseForgeMod {
            project_id: cf.project_id,
            file_id: cf.file_id,
            file_name: file_name.clone(),
            sha1,
            required: *required,
        });
    }

    // Build bundled local mod list (ONLY for non-CurseForge mods, ONLY if permission confirmed).
    let mut bundled_local_mods = Vec::new();
    let mut planned_entries = Vec::new();
    let mut warnings = Vec::new();

    if !req.selected_local_mods.is_empty() && !req.local_mods_permission_confirmed {
        let first = req
            .selected_local_mods
            .first()
            .map(|(n, _)| n.clone())
            .unwrap_or_default();
        return Err(HyxiumError::PermissionNotConfirmed(first));
    }

    for (file_name, required) in &req.selected_local_mods {
        validate_mod_file_name(file_name)?;
        if links.files.contains_key(file_name) {
            return Err(HyxiumError::InvalidModpack(format!(
                "CurseForge mod '{file_name}' cannot be bundled directly; it must be referenced by CurseForge ID."
            )));
        }
        if !seen_mods.insert(file_name.clone()) {
            continue;
        }
        let path = mods_dir.join(file_name);
        if !path.is_file() {
            return Err(HyxiumError::ModNotFound(file_name.clone()));
        }
        let meta = fs::metadata(&path).map_err(|source| HyxiumError::Io {
            context: format!("Reading metadata for {}", redact_home_path(&path)),
            source,
        })?;
        let sha1 = sha1_file(&path)?;
        bundled_local_mods.push(ModpackBundledMod {
            file_name: file_name.clone(),
            sha1,
            required: *required,
        });
        planned_entries.push(PlannedZipEntry {
            zip_path: format!("{MODPACK_OVERRIDES_DIR}/Mods/{file_name}"),
            source_rel_path: Some(format!("Mods/{file_name}")),
            kind: PlannedEntryKind::BundledLocalMod,
            size_bytes: meta.len(),
        });
    }

    if !bundled_local_mods.is_empty() {
        warnings.push(format!(
            "{} local mod file(s) will be bundled inside this .zip (local .zip export only; share server rejects .jar/.zip binaries).",
            bundled_local_mods.len()
        ));
    }

    // Optional pack icon
    let mut icon_file_name = None;
    if let Some(ref icon_src) = req.icon_path {
        let ext = icon_src
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .filter(|e| ALLOWLISTED_ICON_EXTENSIONS.iter().any(|a| a == e))
            .ok_or_else(|| {
                HyxiumError::InvalidModpack(
                    "Pack icon must be a .png, .jpg, .jpeg, or .webp image.".to_owned(),
                )
            })?;
        let meta = fs::metadata(icon_src).map_err(|source| HyxiumError::Io {
            context: format!("Reading icon {}", redact_home_path(icon_src)),
            source,
        })?;
        if meta.len() > MAX_ICON_BYTES {
            return Err(HyxiumError::ArchiveLimitExceeded(
                "Pack icon exceeds the 2 MiB size limit.".to_owned(),
            ));
        }
        let zip_icon = format!("icon.{ext}");
        planned_entries.push(PlannedZipEntry {
            zip_path: zip_icon.clone(),
            source_rel_path: None,
            kind: PlannedEntryKind::Icon,
            size_bytes: meta.len(),
        });
        icon_file_name = Some(zip_icon);
    }

    // Track deduplicated relative paths for overrides
    let mut added_override_paths = BTreeSet::new();

    // Selected config files (strictly allowlisted)
    for raw_rel in &req.selected_configs {
        let rel = sanitize_relative_zip_path(raw_rel)?;
        if !is_allowlisted_config_path(&rel) {
            return Err(HyxiumError::InvalidModpack(format!(
                "File '{rel}' is not an allowlisted config type and cannot be shared."
            )));
        }
        if !added_override_paths.insert(rel.clone()) {
            continue;
        }
        let abs = safe_join_under(instance_dir, &rel)?;
        if !abs.is_file() {
            continue;
        }
        let meta = fs::metadata(&abs).map_err(|source| HyxiumError::Io {
            context: format!("Reading metadata for {}", redact_home_path(&abs)),
            source,
        })?;
        planned_entries.push(PlannedZipEntry {
            zip_path: format!("{MODPACK_OVERRIDES_DIR}/{rel}"),
            source_rel_path: Some(rel),
            kind: PlannedEntryKind::ConfigOverride,
            size_bytes: meta.len(),
        });
    }

    // Selected worlds (OFF by default; player data warning!)
    if !req.selected_worlds.is_empty() {
        warnings.push(
            "Warning: Worlds can contain personal player data (usernames, coordinates, signs, chat, or server passwords). Review scanner findings carefully before sharing."
                .to_owned(),
        );
        for world_name in &req.selected_worlds {
            let clean_world = sanitize_relative_zip_path(world_name)?;
            if clean_world.contains('/') {
                return Err(HyxiumError::UnsafeArchivePath(world_name.clone()));
            }
            let world_dir = instance_dir.join("Saves").join(&clean_world);
            if !world_dir.is_dir() {
                continue;
            }
            let mut files = Vec::new();
            collect_exportable_world_files(instance_dir, &world_dir, &mut files)?;
            for (rel, sz) in files {
                if !added_override_paths.insert(rel.clone()) {
                    continue;
                }
                planned_entries.push(PlannedZipEntry {
                    zip_path: format!("{MODPACK_OVERRIDES_DIR}/{rel}"),
                    source_rel_path: Some(rel),
                    kind: PlannedEntryKind::WorldFile,
                    size_bytes: sz,
                });
            }
        }
    }

    let pack_id = req
        .pack_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(generate_pack_id);

    let manifest = ModpackManifest {
        format_version: MODPACK_FORMAT_VERSION,
        pack_id,
        name: req.name.trim().to_owned(),
        version: req.version.trim().to_owned(),
        author: req.author.trim().to_owned(),
        description: req.description.trim().to_owned(),
        changelog: req.changelog.trim().to_owned(),
        game_version: req
            .game_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        icon_file: icon_file_name,
        curseforge_mods,
        bundled_local_mods,
        overrides_dir: MODPACK_OVERRIDES_DIR.to_owned(),
    };
    manifest.validate()?;

    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|source| HyxiumError::Json {
            context: "Estimating modpack.json size".to_owned(),
            source,
        })?;
    planned_entries.insert(
        0,
        PlannedZipEntry {
            zip_path: MODPACK_MANIFEST_FILE.to_owned(),
            source_rel_path: None,
            kind: PlannedEntryKind::Manifest,
            size_bytes: manifest_bytes.len() as u64,
        },
    );

    // Run secret & PII scanner on all text/config files going into the pack (including text inside worlds).
    let mut findings = Vec::new();
    for entry in &planned_entries {
        if let Some(ref rel) = entry.source_rel_path
            && matches!(
                entry.kind,
                PlannedEntryKind::ConfigOverride | PlannedEntryKind::WorldFile
            )
            && is_scannable_text_path(rel)
        {
            let abs = safe_join_under(instance_dir, rel)?;
            if let Ok(text) = fs::read_to_string(&abs) {
                findings.extend(scan_text_content(rel, &text));
            }
        }
    }

    Ok(ExportReview {
        manifest,
        planned_entries,
        findings,
        warnings,
    })
}

/// Writes the reviewed modpack `.zip` atomically, applying copy-only redactions or file exclusions.
///
/// Refuses to export if any scanner finding remains `Unresolved`.
/// NEVER modifies any file inside `instance_dir`.
pub fn execute_zip_export(
    instance_dir: &Path,
    review: &ExportReview,
    icon_src: Option<&Path>,
    resolutions: &HashMap<String, FindingResolution>,
    output_zip: &Path,
) -> Result<ExportSummary> {
    let mut unresolved = 0usize;
    let mut excluded_rel_paths = HashSet::new();
    let mut redacted_finding_count = 0usize;

    for finding in &review.findings {
        match resolutions
            .get(&finding.id)
            .copied()
            .unwrap_or(FindingResolution::Unresolved)
        {
            FindingResolution::Unresolved => unresolved += 1,
            FindingResolution::ExcludeFile => {
                excluded_rel_paths.insert(finding.rel_path.clone());
            }
            FindingResolution::RedactInPack => {
                redacted_finding_count += 1;
            }
            FindingResolution::ConfirmedSafe => {}
        }
    }

    if unresolved > 0 {
        return Err(HyxiumError::UnresolvedSecretFindings(unresolved));
    }

    // Group findings by relative path so copy-only redactions apply cleanly per file.
    let mut findings_by_file: HashMap<&str, Vec<SecretFinding>> = HashMap::new();
    for f in &review.findings {
        findings_by_file
            .entry(f.rel_path.as_str())
            .or_default()
            .push(f.clone());
    }

    if let Some(parent) = output_zip.parent() {
        fs::create_dir_all(parent).map_err(|source| HyxiumError::Io {
            context: format!("Creating output directory {}", redact_home_path(parent)),
            source,
        })?;
    }

    let tmp_path = output_zip.with_extension("zip.tmp");
    let file = File::create(&tmp_path).map_err(|source| HyxiumError::Io {
        context: format!("Creating {}", redact_home_path(&tmp_path)),
        source,
    })?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    // 1. Write modpack.json
    let manifest_json =
        serde_json::to_vec_pretty(&review.manifest).map_err(|source| HyxiumError::Json {
            context: "Serializing modpack.json".to_owned(),
            source,
        })?;
    writer
        .start_file(MODPACK_MANIFEST_FILE, options)
        .map_err(|err| HyxiumError::InvalidModpack(format!("Zip write error: {err}")))?;
    writer
        .write_all(&manifest_json)
        .map_err(|source| HyxiumError::Io {
            context: "Writing modpack.json to archive".to_owned(),
            source,
        })?;

    // 2. Write remaining planned entries
    let mut override_file_count = 0usize;
    let mut excluded_file_count = 0usize;

    for entry in &review.planned_entries {
        match entry.kind {
            PlannedEntryKind::Manifest => continue,
            PlannedEntryKind::Icon => {
                if let Some(src) = icon_src {
                    let bytes = fs::read(src).map_err(|source| HyxiumError::Io {
                        context: format!("Reading pack icon {}", redact_home_path(src)),
                        source,
                    })?;
                    writer.start_file(&entry.zip_path, options).map_err(|err| {
                        HyxiumError::InvalidModpack(format!("Zip write error: {err}"))
                    })?;
                    writer.write_all(&bytes).map_err(|source| HyxiumError::Io {
                        context: "Writing icon to archive".to_owned(),
                        source,
                    })?;
                }
            }
            PlannedEntryKind::BundledLocalMod
            | PlannedEntryKind::ConfigOverride
            | PlannedEntryKind::WorldFile => {
                let Some(ref rel) = entry.source_rel_path else {
                    continue;
                };
                if excluded_rel_paths.contains(rel) {
                    excluded_file_count += 1;
                    continue;
                }
                let abs = safe_join_under(instance_dir, rel)?;
                let data: Vec<u8> = if let Some(file_findings) = findings_by_file.get(rel.as_str())
                {
                    let original_text =
                        fs::read_to_string(&abs).map_err(|source| HyxiumError::Io {
                            context: format!("Reading {}", redact_home_path(&abs)),
                            source,
                        })?;
                    apply_redactions_to_copy(&original_text, file_findings, resolutions)
                        .into_bytes()
                } else {
                    fs::read(&abs).map_err(|source| HyxiumError::Io {
                        context: format!("Reading {}", redact_home_path(&abs)),
                        source,
                    })?
                };

                writer.start_file(&entry.zip_path, options).map_err(|err| {
                    HyxiumError::InvalidModpack(format!("Zip write error: {err}"))
                })?;
                writer.write_all(&data).map_err(|source| HyxiumError::Io {
                    context: format!("Writing {} to archive", entry.zip_path),
                    source,
                })?;

                if entry.kind != PlannedEntryKind::BundledLocalMod {
                    override_file_count += 1;
                }
            }
        }
    }

    writer
        .finish()
        .map_err(|err| HyxiumError::InvalidModpack(format!("Finalizing zip archive: {err}")))?;

    if output_zip.exists() {
        let _ = fs::remove_file(output_zip);
    }
    fs::rename(&tmp_path, output_zip).map_err(|source| HyxiumError::Io {
        context: format!("Moving archive to {}", redact_home_path(output_zip)),
        source,
    })?;

    Ok(ExportSummary {
        output_path: output_zip.to_path_buf(),
        curseforge_mod_count: review.manifest.curseforge_mods.len(),
        bundled_local_mod_count: review.manifest.bundled_local_mods.len(),
        override_file_count,
        redacted_finding_count,
        excluded_file_count,
    })
}

/// Builds an in-memory `.zip` archive strictly conforming to share-server rules:
/// - No bundled local mods (`.jar`/`.zip`)
/// - No worlds (`Saves/`)
/// - All secret/PII scanner findings resolved (with copy-only redaction applied)
pub fn build_share_server_zip_bytes(
    instance_dir: &Path,
    review: &ExportReview,
    icon_src: Option<&Path>,
    resolutions: &HashMap<String, FindingResolution>,
) -> Result<Vec<u8>> {
    if !review.manifest.bundled_local_mods.is_empty() {
        return Err(HyxiumError::InvalidModpack(
            "Share server does not allow bundled local mods. Remove local mods or use Export .zip instead."
                .to_owned(),
        ));
    }
    if review
        .planned_entries
        .iter()
        .any(|e| e.kind == PlannedEntryKind::WorldFile)
    {
        return Err(HyxiumError::InvalidModpack(
            "Share server does not allow worlds/Saves. Uncheck worlds or use Export .zip instead."
                .to_owned(),
        ));
    }

    let mut unresolved = 0usize;
    let mut excluded_rel_paths = HashSet::new();
    for finding in &review.findings {
        match resolutions
            .get(&finding.id)
            .copied()
            .unwrap_or(FindingResolution::Unresolved)
        {
            FindingResolution::Unresolved => unresolved += 1,
            FindingResolution::ExcludeFile => {
                excluded_rel_paths.insert(finding.rel_path.clone());
            }
            FindingResolution::RedactInPack | FindingResolution::ConfirmedSafe => {}
        }
    }
    if unresolved > 0 {
        return Err(HyxiumError::UnresolvedSecretFindings(unresolved));
    }

    let mut findings_by_file: HashMap<&str, Vec<SecretFinding>> = HashMap::new();
    for f in &review.findings {
        findings_by_file
            .entry(f.rel_path.as_str())
            .or_default()
            .push(f.clone());
    }

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let manifest_json =
            serde_json::to_vec_pretty(&review.manifest).map_err(|source| HyxiumError::Json {
                context: "Serializing modpack.json for share upload".to_owned(),
                source,
            })?;
        writer
            .start_file(MODPACK_MANIFEST_FILE, options)
            .map_err(|err| HyxiumError::InvalidModpack(format!("Zip write error: {err}")))?;
        writer
            .write_all(&manifest_json)
            .map_err(|source| HyxiumError::Io {
                context: "Writing modpack.json to share archive".to_owned(),
                source,
            })?;

        for entry in &review.planned_entries {
            match entry.kind {
                PlannedEntryKind::Manifest
                | PlannedEntryKind::BundledLocalMod
                | PlannedEntryKind::WorldFile => continue,
                PlannedEntryKind::Icon => {
                    if let Some(src) = icon_src {
                        let bytes = fs::read(src).map_err(|source| HyxiumError::Io {
                            context: format!("Reading pack icon {}", redact_home_path(src)),
                            source,
                        })?;
                        writer.start_file(&entry.zip_path, options).map_err(|err| {
                            HyxiumError::InvalidModpack(format!("Zip write error: {err}"))
                        })?;
                        writer.write_all(&bytes).map_err(|source| HyxiumError::Io {
                            context: "Writing icon to share archive".to_owned(),
                            source,
                        })?;
                    }
                }
                PlannedEntryKind::ConfigOverride => {
                    let Some(ref rel) = entry.source_rel_path else {
                        continue;
                    };
                    if excluded_rel_paths.contains(rel) {
                        continue;
                    }
                    // Share server rejects Saves/ even for per-world mod configs under Saves/.
                    if rel.to_ascii_lowercase().starts_with("saves/") {
                        continue;
                    }
                    let abs = safe_join_under(instance_dir, rel)?;
                    let original_text =
                        fs::read_to_string(&abs).map_err(|source| HyxiumError::Io {
                            context: format!("Reading {}", redact_home_path(&abs)),
                            source,
                        })?;
                    let final_text = if let Some(file_findings) = findings_by_file.get(rel.as_str())
                    {
                        apply_redactions_to_copy(&original_text, file_findings, resolutions)
                    } else {
                        original_text
                    };
                    writer.start_file(&entry.zip_path, options).map_err(|err| {
                        HyxiumError::InvalidModpack(format!("Zip write error: {err}"))
                    })?;
                    writer
                        .write_all(final_text.as_bytes())
                        .map_err(|source| HyxiumError::Io {
                            context: format!("Writing {} to share archive", entry.zip_path),
                            source,
                        })?;
                }
            }
        }

        writer
            .finish()
            .map_err(|err| HyxiumError::InvalidModpack(format!("Finalizing share zip: {err}")))?;
    }

    Ok(cursor.into_inner())
}

fn collect_allowlisted_configs(
    instance_dir: &Path,
    dir: &Path,
    out: &mut Vec<ExportCandidateConfig>,
) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|source| HyxiumError::Io {
        context: format!("Scanning configs in {}", redact_home_path(dir)),
        source,
    })?;
    for entry_res in entries {
        let entry = entry_res.map_err(|source| HyxiumError::Io {
            context: format!("Reading config entry in {}", redact_home_path(dir)),
            source,
        })?;
        let path = entry.path();
        let Ok(rel_os) = path.strip_prefix(instance_dir) else {
            continue;
        };
        let rel = rel_os.to_string_lossy().replace('\\', "/");
        if is_denied_relative_path(&rel) {
            continue;
        }
        if path.is_dir() {
            collect_allowlisted_configs(instance_dir, &path, out)?;
        } else if path.is_file() && is_allowlisted_config_path(&rel) {
            let meta = fs::metadata(&path).map_err(|source| HyxiumError::Io {
                context: format!("Reading metadata for {}", redact_home_path(&path)),
                source,
            })?;
            out.push(ExportCandidateConfig {
                rel_path: rel,
                size_bytes: meta.len(),
            });
        }
    }
    Ok(())
}

/// Collects files inside a world folder while strictly excluding denied security/log/backup/exec files.
fn collect_exportable_world_files(
    instance_dir: &Path,
    dir: &Path,
    out: &mut Vec<(String, u64)>,
) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|source| HyxiumError::Io {
        context: format!("Scanning world folder {}", redact_home_path(dir)),
        source,
    })?;
    for entry_res in entries {
        let entry = entry_res.map_err(|source| HyxiumError::Io {
            context: format!("Reading world entry in {}", redact_home_path(dir)),
            source,
        })?;
        let path = entry.path();
        let Ok(rel_os) = path.strip_prefix(instance_dir) else {
            continue;
        };
        let rel = rel_os.to_string_lossy().replace('\\', "/");
        if is_denied_relative_path(&rel) {
            continue;
        }
        if path.is_dir() {
            collect_exportable_world_files(instance_dir, &path, out)?;
        } else if path.is_file() {
            // Skip nested archives inside worlds and metadata files.
            if has_extension(&rel, &["jar", "zip"]) || rel.ends_with(MODPACK_ORIGIN_FILE) {
                continue;
            }
            let meta = fs::metadata(&path).map_err(|source| HyxiumError::Io {
                context: format!("Reading metadata for {}", redact_home_path(&path)),
                source,
            })?;
            out.push((rel, meta.len()));
        }
    }
    Ok(())
}
