use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use directories::BaseDirs;
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const ERROR_NOT_A_REPARSE_POINT: i32 = 4390;

pub(super) fn create_dir_link(link: &Path, target: &Path) -> Result<()> {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).map_err(|source| HyxiumError::Io {
            context: format!("Creating parent directory for {}", redact_home_path(link)),
            source,
        })?;
    }
    // `junction::create` takes (target, junction_path).
    junction::create(target, link).map_err(|source| HyxiumError::Io {
        context: format!(
            "Creating NTFS junction {} -> {}",
            redact_home_path(link),
            redact_home_path(target)
        ),
        source,
    })
}

pub(super) fn is_dir_link(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Ok(true);
            }
            if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
                return Ok(false);
            }
            match junction::exists(path) {
                Ok(exists) => Ok(exists),
                Err(err) if err.raw_os_error() == Some(ERROR_NOT_A_REPARSE_POINT) => Ok(false),
                Err(source) => Err(HyxiumError::Io {
                    context: format!("Checking junction status for {}", redact_home_path(path)),
                    source,
                }),
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(HyxiumError::Io {
            context: format!("Inspecting metadata for {}", redact_home_path(path)),
            source,
        }),
    }
}

pub(super) fn remove_dir_link(link: &Path) -> Result<()> {
    if !is_dir_link(link)? {
        return Err(HyxiumError::NotALink(redact_home_path(link)));
    }

    let is_junction = junction::exists(link).map_err(|source| HyxiumError::Io {
        context: format!("Verifying junction at {}", redact_home_path(link)),
        source,
    })?;

    if is_junction {
        // First strip the reparse point without touching the target directory.
        junction::delete(link).map_err(|source| HyxiumError::Io {
            context: format!("Removing NTFS junction tag at {}", redact_home_path(link)),
            source,
        })?;
        // `junction::delete` leaves behind an empty directory stub; `remove_dir` removes ONLY
        // an empty directory and never recurses.
        if link.exists() {
            fs::remove_dir(link).map_err(|source| HyxiumError::Io {
                context: format!("Removing empty junction stub at {}", redact_home_path(link)),
                source,
            })?;
        }
    } else {
        // Directory symlink: `remove_dir` removes the symlink itself, never its target.
        fs::remove_dir(link).map_err(|source| HyxiumError::Io {
            context: format!("Removing directory symlink at {}", redact_home_path(link)),
            source,
        })?;
    }

    Ok(())
}

pub(super) fn read_dir_link_target(path: &Path) -> Result<PathBuf> {
    if !is_dir_link(path)? {
        return Err(HyxiumError::NotALink(redact_home_path(path)));
    }
    if junction::exists(path).unwrap_or(false) {
        junction::get_target(path).map_err(|source| HyxiumError::Io {
            context: format!("Reading junction target for {}", redact_home_path(path)),
            source,
        })
    } else {
        fs::read_link(path).map_err(|source| HyxiumError::Io {
            context: format!("Reading symlink target for {}", redact_home_path(path)),
            source,
        })
    }
}

pub(super) fn default_hytale_user_data_dir() -> Option<PathBuf> {
    let base_dirs = BaseDirs::new()?;
    Some(base_dirs.data_dir().join("Hytale").join("UserData"))
}

pub(super) fn detect_official_launcher() -> Option<PathBuf> {
    if let Some(from_reg) = detect_launcher_from_uninstall_registry() {
        return Some(from_reg);
    }

    let base_dirs = BaseDirs::new()?;
    let default_exe = base_dirs
        .data_local_dir()
        .join("Programs")
        .join("Hypixel Studios")
        .join("Hytale Launcher")
        .join("hytale-launcher.exe");
    if default_exe.is_file() {
        return Some(default_exe);
    }

    None
}

fn detect_launcher_from_uninstall_registry() -> Option<PathBuf> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let uninstall = hkcu
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Uninstall")
        .ok()?;

    for subkey_name in uninstall.enum_keys().flatten() {
        let Ok(subkey) = uninstall.open_subkey(&subkey_name) else {
            continue;
        };
        let Ok(display_name): std::result::Result<String, _> = subkey.get_value("DisplayName")
        else {
            continue;
        };
        if !display_name
            .to_ascii_lowercase()
            .contains("hytale launcher")
        {
            continue;
        }
        if let Ok(display_icon) = subkey.get_value::<String, _>("DisplayIcon") {
            let cleaned = display_icon
                .split(',')
                .next()
                .unwrap_or(&display_icon)
                .trim()
                .trim_matches('"');
            let candidate = PathBuf::from(cleaned);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub(super) fn launch_official_launcher(launcher_path: &Path) -> Result<()> {
    if !launcher_path.is_file() {
        return Err(HyxiumError::LauncherNotFound(redact_home_path(
            launcher_path,
        )));
    }
    Command::new(launcher_path)
        .spawn()
        .map_err(|err| HyxiumError::LaunchFailed(err.to_string()))?;
    Ok(())
}
