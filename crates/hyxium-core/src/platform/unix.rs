use std::fs;
use std::os::unix::fs as unix_fs;
use std::path::{Path, PathBuf};

use directories::BaseDirs;

use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;

pub(super) fn create_dir_link(link: &Path, target: &Path) -> Result<()> {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).map_err(|source| HyxiumError::Io {
            context: format!("Creating parent directory for {}", redact_home_path(link)),
            source,
        })?;
    }
    unix_fs::symlink(target, link).map_err(|source| HyxiumError::Io {
        context: format!(
            "Creating symlink {} -> {}",
            redact_home_path(link),
            redact_home_path(target)
        ),
        source,
    })
}

pub(super) fn is_dir_link(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_symlink()),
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
    // `remove_file` on Unix removes only the symlink entry, never its target.
    fs::remove_file(link).map_err(|source| HyxiumError::Io {
        context: format!("Removing symlink {}", redact_home_path(link)),
        source,
    })
}

pub(super) fn read_dir_link_target(path: &Path) -> Result<PathBuf> {
    if !is_dir_link(path)? {
        return Err(HyxiumError::NotALink(redact_home_path(path)));
    }
    fs::read_link(path).map_err(|source| HyxiumError::Io {
        context: format!("Reading symlink target for {}", redact_home_path(path)),
        source,
    })
}

pub(super) fn default_hytale_user_data_dir() -> Option<PathBuf> {
    let base_dirs = BaseDirs::new()?;
    Some(base_dirs.data_dir().join("Hytale").join("UserData"))
}

pub(super) fn detect_official_launcher() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let app_bundle = PathBuf::from("/Applications/Hytale Launcher.app");
        if app_bundle.exists() {
            return Some(app_bundle);
        }
    }
    None
}

pub(super) fn launch_official_launcher(launcher_path: &Path) -> Result<()> {
    if !launcher_path.exists() {
        return Err(HyxiumError::LauncherNotFound(redact_home_path(
            launcher_path,
        )));
    }
    open::that(launcher_path).map_err(|err| HyxiumError::LaunchFailed(err.to_string()))
}
