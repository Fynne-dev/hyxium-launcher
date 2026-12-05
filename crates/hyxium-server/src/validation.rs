//! Strict upload validation for `hyxium-server`.
//!
//! Accepts ONLY:
//! - `modpack.json` (format_version 1, with NO bundled local mods)
//! - optional root icon image (`.png`, `.jpg`, `.jpeg`, `.webp` with verified magic bytes)
//! - allowlisted UTF-8 text config files under `overrides/`
//!
//! Rejects `.jar` files, executables, nested archives (`.zip`), worlds (`Saves/`),
//! `Mods/` binaries, login/token files, logs, backups, symlinks, zip-slip paths, and oversized payloads.

use std::io::{Cursor, Read};

use hyxium_core::modpacks::{
    ALLOWLISTED_ICON_EXTENSIONS, MODPACK_MANIFEST_FILE, MODPACK_OVERRIDES_DIR, ModpackManifest,
    has_extension, is_allowlisted_config_path, is_denied_relative_path, sanitize_relative_zip_path,
};
use zip::ZipArchive;

/// Maximum compressed `.zip` upload size accepted by the share server (4 MiB).
pub const MAX_SERVER_ZIP_BYTES: usize = 4 * 1024 * 1024;
/// Maximum total uncompressed bytes across all entries in a shared pack (16 MiB).
pub const MAX_SERVER_UNCOMPRESSED_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of entries in a shared pack `.zip`.
pub const MAX_SERVER_ENTRIES: usize = 500;
/// Maximum size of `modpack.json` (512 KiB).
pub const MAX_SERVER_MANIFEST_BYTES: u64 = 512 * 1024;
/// Maximum size of an optional icon image (1 MiB).
pub const MAX_SERVER_ICON_BYTES: u64 = 1024 * 1024;
/// Maximum size of any single text config file (512 KiB).
pub const MAX_SERVER_CONFIG_FILE_BYTES: u64 = 512 * 1024;

/// Result of strictly validating an uploaded share-server `.zip`.
pub struct ValidatedUpload {
    pub manifest: ModpackManifest,
    pub icon_bytes: Option<Vec<u8>>,
    pub icon_mime: Option<String>,
}

/// Validates a raw `.zip` upload against all share-server security and content rules.
pub fn validate_share_zip(zip_bytes: &[u8]) -> Result<ValidatedUpload, String> {
    if zip_bytes.is_empty() {
        return Err("Upload body is empty.".to_owned());
    }
    if zip_bytes.len() > MAX_SERVER_ZIP_BYTES {
        return Err(format!(
            "Modpack upload exceeds maximum compressed size of {} MiB.",
            MAX_SERVER_ZIP_BYTES / (1024 * 1024)
        ));
    }

    let cursor = Cursor::new(zip_bytes);
    let mut archive =
        ZipArchive::new(cursor).map_err(|err| format!("Invalid .zip archive: {err}"))?;

    if archive.len() > MAX_SERVER_ENTRIES {
        return Err(format!(
            "Archive contains {} entries (max {MAX_SERVER_ENTRIES}).",
            archive.len()
        ));
    }

    let mut manifest: Option<ModpackManifest> = None;
    let mut icon_bytes: Option<Vec<u8>> = None;
    let mut icon_mime: Option<String> = None;
    let mut total_uncompressed = 0u64;
    let mut other_entries: Vec<(usize, String)> = Vec::new();

    // Pass 1: inspect every entry for zip-slip, symlinks, size budget, and parse modpack.json.
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|err| format!("Failed reading archive entry #{i}: {err}"))?;
        let raw_name = entry
            .name()
            .map_err(|err| format!("Invalid archive entry name: {err}"))?
            .into_owned();

        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(format!("Symlinks are not allowed: {raw_name}"));
        }

        if entry.is_dir() {
            let trimmed = raw_name.trim_end_matches('/');
            if !trimmed.is_empty() {
                sanitize_relative_zip_path(trimmed)
                    .map_err(|err| format!("Unsafe directory path: {err}"))?;
            }
            continue;
        }

        let clean = sanitize_relative_zip_path(&raw_name)
            .map_err(|err| format!("Unsafe archive path: {err}"))?;

        if clean == MODPACK_MANIFEST_FILE {
            let bytes = read_capped(&mut entry, MAX_SERVER_MANIFEST_BYTES, MODPACK_MANIFEST_FILE)?;
            total_uncompressed = total_uncompressed.saturating_add(bytes.len() as u64);
            let parsed: ModpackManifest = serde_json::from_slice(&bytes)
                .map_err(|err| format!("Invalid modpack.json: {err}"))?;
            parsed
                .validate()
                .map_err(|err| format!("Invalid modpack.json: {err}"))?;
            if !parsed.bundled_local_mods.is_empty() {
                return Err(
                    "Share server rejects bundled local mods (.jar/.zip). Only CurseForge mod IDs and text configs are allowed."
                        .to_owned(),
                );
            }
            manifest = Some(parsed);
        } else {
            other_entries.push((i, clean));
        }
    }

    let manifest = manifest.ok_or_else(|| "Archive is missing root modpack.json.".to_owned())?;

    let overrides_prefix = format!(
        "{}/",
        sanitize_relative_zip_path(if manifest.overrides_dir.trim().is_empty() {
            MODPACK_OVERRIDES_DIR
        } else {
            &manifest.overrides_dir
        })
        .map_err(|err| format!("Invalid overrides_dir: {err}"))?
    );

    // Pass 2: validate every non-manifest entry strictly.
    for (idx, clean) in other_entries {
        let mut entry = archive
            .by_index(idx)
            .map_err(|err| format!("Failed reading archive entry '{clean}': {err}"))?;

        // Optional root icon image
        if let Some(ref declared_icon) = manifest.icon_file
            && &clean == declared_icon
        {
            if !has_extension(&clean, ALLOWLISTED_ICON_EXTENSIONS) {
                return Err(format!("Unsupported icon file type: {clean}"));
            }
            let bytes = read_capped(&mut entry, MAX_SERVER_ICON_BYTES, &clean)?;
            total_uncompressed = total_uncompressed.saturating_add(bytes.len() as u64);
            if total_uncompressed > MAX_SERVER_UNCOMPRESSED_BYTES {
                return Err("Archive exceeds maximum uncompressed size.".to_owned());
            }
            let mime = detect_validated_image_mime(&bytes).ok_or_else(|| {
                format!("Icon '{clean}' is not a valid PNG, JPEG, or WebP image.")
            })?;
            icon_bytes = Some(bytes);
            icon_mime = Some(mime.to_owned());
            continue;
        }

        // Everything else MUST live under `overrides/`
        let Some(rel_raw) = clean.strip_prefix(&overrides_prefix) else {
            return Err(format!(
                "Disallowed file outside '{overrides_prefix}': {clean}"
            ));
        };
        let rel = sanitize_relative_zip_path(rel_raw)
            .map_err(|err| format!("Unsafe override path: {err}"))?;

        // Explicitly reject Mods/, Saves/ (worlds), nested archives, executables, denied files.
        let lower = rel.to_ascii_lowercase();
        if lower.starts_with("mods/") || lower == "mods" {
            return Err(format!(
                "Share server rejects files inside Mods/ ('{rel}'). Reference mods via CurseForge IDs instead."
            ));
        }
        if lower.starts_with("saves/") || lower == "saves" {
            return Err(format!(
                "Share server rejects worlds and Saves/ files ('{rel}'). Use local .zip export to share worlds."
            ));
        }
        if has_extension(&rel, &["jar", "zip", "tar", "gz", "7z", "rar"]) {
            return Err(format!(
                "Share server rejects .jar files and nested archives ('{rel}')."
            ));
        }
        if is_denied_relative_path(&rel) {
            return Err(format!("Disallowed file rejected: {rel}"));
        }
        if !is_allowlisted_config_path(&rel) {
            return Err(format!(
                "Only allowlisted text config files are accepted by the share server; rejected '{rel}'."
            ));
        }

        let bytes = read_capped(&mut entry, MAX_SERVER_CONFIG_FILE_BYTES, &rel)?;
        total_uncompressed = total_uncompressed.saturating_add(bytes.len() as u64);
        if total_uncompressed > MAX_SERVER_UNCOMPRESSED_BYTES {
            return Err("Archive exceeds maximum uncompressed size.".to_owned());
        }

        // Reject binary payloads masquerading with text extensions (must be valid UTF-8, no NULs).
        if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
            return Err(format!(
                "Config file '{rel}' must be valid UTF-8 text without binary data."
            ));
        }
        // Reject ZIP/PE/ELF/Mach-O magic headers even if somehow valid UTF-8
        if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"MZ") {
            return Err(format!("Rejected binary/archive signature inside '{rel}'."));
        }
    }

    Ok(ValidatedUpload {
        manifest,
        icon_bytes,
        icon_mime,
    })
}

fn read_capped(entry: &mut impl Read, max_bytes: u64, label: &str) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    entry
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| format!("Failed reading '{label}': {err}"))?;
    if (buf.len() as u64) > max_bytes {
        return Err(format!(
            "Entry '{label}' exceeds maximum allowed size ({max_bytes} bytes)."
        ));
    }
    Ok(buf)
}

fn detect_validated_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}
