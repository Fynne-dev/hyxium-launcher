//! OS-specific functionality behind a single trait so Windows ships first
//! while macOS and Linux can plug in cleanly later.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::path::{Path, PathBuf};

use sysinfo::{ProcessesToUpdate, System};

use crate::error::Result;

/// Abstraction over OS-specific filesystem links, process checks, trash, and launcher execution.
pub trait PlatformOps: Send + Sync {
    /// Creates a directory junction (Windows) or directory symlink (macOS/Linux) at `link`
    /// pointing to `target`.
    fn create_dir_link(&self, link: &Path, target: &Path) -> Result<()>;

    /// Removes ONLY the directory junction or symlink at `link`.
    ///
    /// Implementations MUST verify `link` is a link first and MUST NEVER delete files inside
    /// the link target.
    fn remove_dir_link(&self, link: &Path) -> Result<()>;

    /// Returns `true` if `path` exists and is a directory junction or symlink.
    fn is_dir_link(&self, path: &Path) -> Result<bool>;

    /// Reads the target path of an existing directory junction or symlink.
    fn read_dir_link_target(&self, path: &Path) -> Result<PathBuf>;

    /// Returns `Ok(Some(description))` if Hytale client, integrated server, or node editor
    /// appears to be running, or `Ok(None)` if it is closed.
    fn is_hytale_running(&self) -> Result<Option<String>>;

    /// Moves `path` to the OS Recycle Bin / Trash instead of permanently deleting it.
    fn move_to_trash(&self, path: &Path) -> Result<()>;

    /// Returns the default OS path for Hytale's `UserData` folder, if determinable.
    fn default_hytale_user_data_dir(&self) -> Option<PathBuf>;

    /// Attempts to auto-detect the official Hytale Launcher executable path.
    fn detect_official_launcher(&self) -> Option<PathBuf>;

    /// Opens the official Hytale Launcher without modifying or bypassing it.
    fn launch_official_launcher(&self, launcher_path: &Path) -> Result<()>;
}

/// Default production platform implementation for the current operating system.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativePlatform;

impl PlatformOps for NativePlatform {
    fn create_dir_link(&self, link: &Path, target: &Path) -> Result<()> {
        #[cfg(windows)]
        {
            windows::create_dir_link(link, target)
        }
        #[cfg(unix)]
        {
            unix::create_dir_link(link, target)
        }
    }

    fn remove_dir_link(&self, link: &Path) -> Result<()> {
        #[cfg(windows)]
        {
            windows::remove_dir_link(link)
        }
        #[cfg(unix)]
        {
            unix::remove_dir_link(link)
        }
    }

    fn is_dir_link(&self, path: &Path) -> Result<bool> {
        #[cfg(windows)]
        {
            windows::is_dir_link(path)
        }
        #[cfg(unix)]
        {
            unix::is_dir_link(path)
        }
    }

    fn read_dir_link_target(&self, path: &Path) -> Result<PathBuf> {
        #[cfg(windows)]
        {
            windows::read_dir_link_target(path)
        }
        #[cfg(unix)]
        {
            unix::read_dir_link_target(path)
        }
    }

    fn is_hytale_running(&self) -> Result<Option<String>> {
        detect_running_hytale_process()
    }

    fn move_to_trash(&self, path: &Path) -> Result<()> {
        trash::delete(path).map_err(|err| crate::error::HyxiumError::TrashFailed {
            path: crate::logging::redact_home_path(path),
            message: err.to_string(),
        })
    }

    fn default_hytale_user_data_dir(&self) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            windows::default_hytale_user_data_dir()
        }
        #[cfg(unix)]
        {
            unix::default_hytale_user_data_dir()
        }
    }

    fn detect_official_launcher(&self) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            windows::detect_official_launcher()
        }
        #[cfg(unix)]
        {
            unix::detect_official_launcher()
        }
    }

    fn launch_official_launcher(&self, launcher_path: &Path) -> Result<()> {
        #[cfg(windows)]
        {
            windows::launch_official_launcher(launcher_path)
        }
        #[cfg(unix)]
        {
            unix::launch_official_launcher(launcher_path)
        }
    }
}

/// Shared process-scanning logic for Hytale client, integrated server, and node editor.
pub(crate) fn detect_running_hytale_process() -> Result<Option<String>> {
    let mut sys =
        System::new().map_err(|err| crate::error::HyxiumError::Platform(err.to_string()))?;
    sys.refresh_processes(ProcessesToUpdate::All, true);

    for process in sys.processes().values() {
        let name = process.name().to_string_lossy().to_ascii_lowercase();
        let exe_lower = process
            .exe()
            .map(|p| p.display().to_string().to_ascii_lowercase())
            .unwrap_or_default();

        if name == "hytaleclient.exe" || name == "hytaleclient" {
            return Ok(Some("HytaleClient".to_owned()));
        }

        if (name == "nodeeditor.exe" || name == "nodeeditor") && exe_lower.contains("hytale") {
            return Ok(Some("Hytale NodeEditor".to_owned()));
        }

        // Hytale runs its integrated/dedicated server on Java (`HytaleServer.jar` or bundled JRE).
        if name == "java.exe" || name == "javaw.exe" || name == "java" {
            if exe_lower.contains("hytale") {
                return Ok(Some("Hytale Server (bundled Java)".to_owned()));
            }
            let runs_hytale_server = process.cmd().iter().any(|arg| {
                arg.to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("hytaleserver")
            });
            if runs_hytale_server {
                return Ok(Some("HytaleServer.jar".to_owned()));
            }
        }
    }

    Ok(None)
}
