use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::config::write_json_atomic;
use crate::error::{HyxiumError, Result};
use crate::logging::redact_home_path;
use crate::platform::PlatformOps;

const INSTANCES_DIR_NAME: &str = "instances";
const BACKUPS_DIR_NAME: &str = "backups";
const INSTANCE_META_FILE: &str = "instance.json";
const SWITCH_JOURNAL_FILE: &str = "switch_journal.json";
const MODS_DIR_NAME: &str = "Mods";
const SAVES_DIR_NAME: &str = "Saves";

const DEFAULT_ACCENT_PALETTE: &[[u8; 3]] = &[
    [138, 108, 255], // Amethyst crystal
    [76, 194, 255],  // Glacier cyan
    [98, 220, 168],  // Emerald shard
    [255, 164, 92],  // Amber prism
    [240, 114, 178], // Rose quartz
    [146, 170, 255], // Sapphire mist
];

/// Metadata stored in `<app_data_dir>/instances/<id>/instance.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstanceMeta {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub notes: String,
    /// Optional Hytale game version targeted by this instance (e.g. `"0.6"`, `"Early Access"`).
    #[serde(default)]
    pub game_version: Option<String>,
    /// Optional filename of a custom icon copied into the instance directory.
    #[serde(default)]
    pub icon_file: Option<String>,
    /// Crystal tint color used when no custom icon is set.
    #[serde(default = "default_accent_color")]
    pub accent_color: [u8; 3],
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub last_played_at: Option<Timestamp>,
}

fn default_accent_color() -> [u8; 3] {
    DEFAULT_ACCENT_PALETTE[0]
}

/// Kind of filesystem entry currently at `UserData/Mods` or `UserData/Saves`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkKind {
    Missing,
    RealDirectory,
    Link { target: PathBuf },
    OtherFile,
}

/// Current filesystem state of `UserData/Mods` and `UserData/Saves`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkStatus {
    pub mods: LinkKind,
    pub saves: LinkKind,
}

impl LinkStatus {
    /// Returns true if either `Mods` or `Saves` is currently a real directory.
    pub fn has_real_directories(&self) -> bool {
        matches!(self.mods, LinkKind::RealDirectory)
            || matches!(self.saves, LinkKind::RealDirectory)
    }

    /// Returns true if both `Mods` and `Saves` are directory links.
    pub fn both_linked(&self) -> bool {
        matches!(self.mods, LinkKind::Link { .. }) && matches!(self.saves, LinkKind::Link { .. })
    }
}

/// Operation recorded in `switch_journal.json` so crashes mid-switch can be repaired safely.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SwitchOperation {
    Switching {
        target_instance_id: String,
        previous_instance_id: Option<String>,
        mods_linked: bool,
        saves_linked: bool,
    },
    FirstRunImport {
        target_instance_id: String,
        backup_dir: PathBuf,
        mods_linked: bool,
        saves_linked: bool,
    },
    RestoringOriginal {
        source_instance_id: Option<String>,
        mods_restored: bool,
        saves_restored: bool,
    },
}

/// On-disk journal tracking an active filesystem switch or restore.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwitchJournal {
    pub started_at: Timestamp,
    pub operation: SwitchOperation,
}

/// Result returned when an interrupted switch or restore was repaired on startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub summary: String,
    pub active_instance_id: Option<String>,
}

/// Result returned after first-run backup and import into the `"Default"` instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstRunReport {
    pub instance: InstanceMeta,
    pub backup_dir: PathBuf,
    pub mods_files_backed_up: usize,
    pub saves_files_backed_up: usize,
}

/// Manages instances, backups, junctions/symlinks, crash recovery, and launching.
pub struct InstanceManager<P: PlatformOps> {
    app_data_dir: PathBuf,
    hytale_user_data_dir: PathBuf,
    platform: P,
}

impl<P: PlatformOps> InstanceManager<P> {
    pub fn new(app_data_dir: PathBuf, hytale_user_data_dir: PathBuf, platform: P) -> Self {
        Self {
            app_data_dir,
            hytale_user_data_dir,
            platform,
        }
    }

    pub fn app_data_dir(&self) -> &Path {
        &self.app_data_dir
    }

    pub fn hytale_user_data_dir(&self) -> &Path {
        &self.hytale_user_data_dir
    }

    pub fn platform(&self) -> &P {
        &self.platform
    }

    pub fn instances_root(&self) -> PathBuf {
        self.app_data_dir.join(INSTANCES_DIR_NAME)
    }

    pub fn backups_root(&self) -> PathBuf {
        self.app_data_dir.join(BACKUPS_DIR_NAME)
    }

    pub fn instance_dir(&self, id: &str) -> PathBuf {
        self.instances_root().join(id)
    }

    pub fn instance_mods_dir(&self, id: &str) -> PathBuf {
        self.instance_dir(id).join(MODS_DIR_NAME)
    }

    pub fn instance_saves_dir(&self, id: &str) -> PathBuf {
        self.instance_dir(id).join(SAVES_DIR_NAME)
    }

    pub fn journal_path(&self) -> PathBuf {
        self.app_data_dir.join(SWITCH_JOURNAL_FILE)
    }

    fn user_mods_path(&self) -> PathBuf {
        self.hytale_user_data_dir.join(MODS_DIR_NAME)
    }

    fn user_saves_path(&self) -> PathBuf {
        self.hytale_user_data_dir.join(SAVES_DIR_NAME)
    }

    fn ensure_hytale_closed(&self) -> Result<()> {
        if let Some(running) = self.platform.is_hytale_running()? {
            return Err(HyxiumError::HytaleRunning(running));
        }
        Ok(())
    }

    fn ensure_user_data_exists(&self) -> Result<()> {
        if !self.hytale_user_data_dir.is_dir() {
            return Err(HyxiumError::HytaleFolderNotFound(redact_home_path(
                &self.hytale_user_data_dir,
            )));
        }
        Ok(())
    }

    /// Inspects whether `UserData/Mods` and `UserData/Saves` are links, real folders, or missing.
    pub fn inspect_link_status(&self) -> Result<LinkStatus> {
        Ok(LinkStatus {
            mods: self.inspect_single_path(&self.user_mods_path())?,
            saves: self.inspect_single_path(&self.user_saves_path())?,
        })
    }

    fn inspect_single_path(&self, path: &Path) -> Result<LinkKind> {
        if self.platform.is_dir_link(path)? {
            let target = self.platform.read_dir_link_target(path)?;
            return Ok(LinkKind::Link { target });
        }
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => Ok(LinkKind::RealDirectory),
            Ok(_) => Ok(LinkKind::OtherFile),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(LinkKind::Missing),
            Err(source) => Err(HyxiumError::Io {
                context: format!("Inspecting {}", redact_home_path(path)),
                source,
            }),
        }
    }

    /// Lists all instances sorted alphabetically by display name (`Default` first if present).
    pub fn list_instances(&self) -> Result<Vec<InstanceMeta>> {
        let root = self.instances_root();
        if !root.exists() {
            return Ok(Vec::new());
        }

        let mut instances = Vec::new();
        let entries = fs::read_dir(&root).map_err(|source| HyxiumError::Io {
            context: format!("Listing instances in {}", redact_home_path(&root)),
            source,
        })?;

        for entry_res in entries {
            let entry = entry_res.map_err(|source| HyxiumError::Io {
                context: format!("Reading entry in {}", redact_home_path(&root)),
                source,
            })?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let meta_path = path.join(INSTANCE_META_FILE);
            if !meta_path.is_file() {
                continue;
            }
            let raw = fs::read_to_string(&meta_path).map_err(|source| HyxiumError::Io {
                context: format!("Reading instance metadata {}", redact_home_path(&meta_path)),
                source,
            })?;
            let meta: InstanceMeta =
                serde_json::from_str(&raw).map_err(|source| HyxiumError::Json {
                    context: format!("Parsing instance metadata {}", redact_home_path(&meta_path)),
                    source,
                })?;
            instances.push(meta);
        }

        instances.sort_by(|a, b| {
            let a_default = a.id == "default";
            let b_default = b.id == "default";
            b_default
                .cmp(&a_default)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(instances)
    }

    /// Reads metadata for a single instance by ID.
    pub fn get_instance(&self, id: &str) -> Result<InstanceMeta> {
        validate_instance_id(id)?;
        let meta_path = self.instance_dir(id).join(INSTANCE_META_FILE);
        if !meta_path.is_file() {
            return Err(HyxiumError::InstanceNotFound(id.to_owned()));
        }
        let raw = fs::read_to_string(&meta_path).map_err(|source| HyxiumError::Io {
            context: format!("Reading {}", redact_home_path(&meta_path)),
            source,
        })?;
        serde_json::from_str(&raw).map_err(|source| HyxiumError::Json {
            context: format!("Parsing {}", redact_home_path(&meta_path)),
            source,
        })
    }

    /// Creates a new empty instance with `instance.json`, `Mods/`, and `Saves/`.
    pub fn create_instance(
        &self,
        name: &str,
        notes: &str,
        game_version: Option<&str>,
        custom_icon_src: Option<&Path>,
    ) -> Result<InstanceMeta> {
        let trimmed = validate_display_name(name)?;
        let existing = self.list_instances()?;
        if existing
            .iter()
            .any(|inst| inst.name.eq_ignore_ascii_case(trimmed))
        {
            return Err(HyxiumError::InstanceAlreadyExists(trimmed.to_owned()));
        }

        let id = self.allocate_unique_id(trimmed);
        let accent = DEFAULT_ACCENT_PALETTE[existing.len() % DEFAULT_ACCENT_PALETTE.len()];
        self.create_instance_with_id(&id, trimmed, notes, game_version, accent, custom_icon_src)
    }

    fn create_instance_with_id(
        &self,
        id: &str,
        name: &str,
        notes: &str,
        game_version: Option<&str>,
        accent_color: [u8; 3],
        custom_icon_src: Option<&Path>,
    ) -> Result<InstanceMeta> {
        validate_instance_id(id)?;
        let inst_dir = self.instance_dir(id);
        let mods_dir = self.instance_mods_dir(id);
        let saves_dir = self.instance_saves_dir(id);

        fs::create_dir_all(&mods_dir).map_err(|source| HyxiumError::Io {
            context: format!("Creating {}", redact_home_path(&mods_dir)),
            source,
        })?;
        fs::create_dir_all(&saves_dir).map_err(|source| HyxiumError::Io {
            context: format!("Creating {}", redact_home_path(&saves_dir)),
            source,
        })?;

        let icon_file = match custom_icon_src {
            Some(src) => Some(copy_instance_icon(src, &inst_dir)?),
            None => None,
        };

        let cleaned_version = game_version
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);

        let now = Timestamp::now();
        let meta = InstanceMeta {
            id: id.to_owned(),
            name: name.to_owned(),
            notes: notes.to_owned(),
            game_version: cleaned_version,
            icon_file,
            accent_color,
            created_at: now,
            updated_at: now,
            last_played_at: None,
        };
        write_json_atomic(&inst_dir.join(INSTANCE_META_FILE), &meta)?;
        Ok(meta)
    }

    /// Updates an instance's display name, notes, game version, and optional custom icon.
    /// The folder ID remains stable so active junctions do not break.
    pub fn update_instance(
        &self,
        id: &str,
        new_name: &str,
        notes: &str,
        game_version: Option<&str>,
        custom_icon_src: Option<&Path>,
        clear_icon: bool,
    ) -> Result<InstanceMeta> {
        let trimmed = validate_display_name(new_name)?;
        let existing = self.list_instances()?;
        if existing
            .iter()
            .any(|inst| inst.id != id && inst.name.eq_ignore_ascii_case(trimmed))
        {
            return Err(HyxiumError::InstanceAlreadyExists(trimmed.to_owned()));
        }

        let mut meta = self.get_instance(id)?;
        let inst_dir = self.instance_dir(id);

        if clear_icon {
            if let Some(old_icon) = meta.icon_file.take() {
                let old_path = inst_dir.join(old_icon);
                if old_path.is_file() {
                    let _ = fs::remove_file(&old_path);
                }
            }
        } else if let Some(src) = custom_icon_src {
            if let Some(old_icon) = meta.icon_file.take() {
                let old_path = inst_dir.join(old_icon);
                if old_path.is_file() {
                    let _ = fs::remove_file(&old_path);
                }
            }
            meta.icon_file = Some(copy_instance_icon(src, &inst_dir)?);
        }

        meta.name = trimmed.to_owned();
        meta.notes = notes.to_owned();
        meta.game_version = game_version
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);
        meta.updated_at = Timestamp::now();
        write_json_atomic(&inst_dir.join(INSTANCE_META_FILE), &meta)?;
        Ok(meta)
    }

    /// Duplicates an existing instance (including its `Mods/`, `Saves/`, and icon).
    pub fn duplicate_instance(&self, source_id: &str, new_name: &str) -> Result<InstanceMeta> {
        let source_meta = self.get_instance(source_id)?;
        let trimmed = validate_display_name(new_name)?;
        let existing = self.list_instances()?;
        if existing
            .iter()
            .any(|inst| inst.name.eq_ignore_ascii_case(trimmed))
        {
            return Err(HyxiumError::InstanceAlreadyExists(trimmed.to_owned()));
        }

        let new_id = self.allocate_unique_id(trimmed);
        let accent = DEFAULT_ACCENT_PALETTE[existing.len() % DEFAULT_ACCENT_PALETTE.len()];
        let source_icon_path = source_meta
            .icon_file
            .as_ref()
            .map(|f| self.instance_dir(source_id).join(f))
            .filter(|p| p.is_file());

        let new_meta = self.create_instance_with_id(
            &new_id,
            trimmed,
            &source_meta.notes,
            source_meta.game_version.as_deref(),
            accent,
            source_icon_path.as_deref(),
        )?;

        copy_dir_recursive(
            &self.instance_mods_dir(source_id),
            &self.instance_mods_dir(&new_id),
        )?;
        copy_dir_recursive(
            &self.instance_saves_dir(source_id),
            &self.instance_saves_dir(&new_id),
        )?;

        Ok(new_meta)
    }

    /// Moves an inactive instance directory to the OS Recycle Bin / Trash.
    pub fn delete_instance(&self, id: &str, active_instance_id: Option<&str>) -> Result<()> {
        self.ensure_hytale_closed()?;
        let _meta = self.get_instance(id)?;

        if active_instance_id == Some(id) {
            return Err(HyxiumError::InstanceIsActive(id.to_owned()));
        }

        // Extra safety check: verify neither UserData/Mods nor UserData/Saves points to this instance.
        if self.hytale_user_data_dir.is_dir() {
            let status = self.inspect_link_status()?;
            let inst_dir = self.instance_dir(id);
            if link_points_inside(&status.mods, &inst_dir)
                || link_points_inside(&status.saves, &inst_dir)
            {
                return Err(HyxiumError::InstanceIsActive(id.to_owned()));
            }
        }

        let dir = self.instance_dir(id);
        self.platform.move_to_trash(&dir)?;
        info!("Moved instance '{}' to trash", id);
        Ok(())
    }

    /// First-run setup: backs up existing `UserData/Mods` and `UserData/Saves`, imports them
    /// into a `"Default"` instance, and replaces the original folders with junctions/symlinks.
    pub fn first_run_import(&self) -> Result<FirstRunReport> {
        self.ensure_hytale_closed()?;
        self.ensure_user_data_exists()?;

        let timestamp = Timestamp::now().strftime("%Y%m%d-%H%M%S").to_string();
        let backup_dir = self.backups_root().join(format!("initial-{timestamp}"));
        let backup_mods = backup_dir.join(MODS_DIR_NAME);
        let backup_saves = backup_dir.join(SAVES_DIR_NAME);

        fs::create_dir_all(&backup_mods).map_err(|source| HyxiumError::Io {
            context: format!("Creating backup folder {}", redact_home_path(&backup_mods)),
            source,
        })?;
        fs::create_dir_all(&backup_saves).map_err(|source| HyxiumError::Io {
            context: format!("Creating backup folder {}", redact_home_path(&backup_saves)),
            source,
        })?;

        let user_mods = self.user_mods_path();
        let user_saves = self.user_saves_path();

        let mods_files = if user_mods.exists() {
            copy_dir_recursive(&user_mods, &backup_mods)?
        } else {
            0
        };
        let saves_files = if user_saves.exists() {
            copy_dir_recursive(&user_saves, &backup_saves)?
        } else {
            0
        };

        let instance = if self
            .instance_dir("default")
            .join(INSTANCE_META_FILE)
            .is_file()
        {
            self.get_instance("default")?
        } else {
            self.create_instance_with_id(
                "default",
                "Default",
                "Imported from your original Hytale UserData folder.",
                None,
                DEFAULT_ACCENT_PALETTE[0],
                None,
            )?
        };

        // Populate Default instance from the verified backup so original folders remain intact
        // until everything is safely duplicated.
        let inst_mods = self.instance_mods_dir(&instance.id);
        let inst_saves = self.instance_saves_dir(&instance.id);
        copy_dir_recursive(&backup_mods, &inst_mods)?;
        copy_dir_recursive(&backup_saves, &inst_saves)?;

        // Write journal before modifying UserData.
        let mut journal = SwitchJournal {
            started_at: Timestamp::now(),
            operation: SwitchOperation::FirstRunImport {
                target_instance_id: instance.id.clone(),
                backup_dir: backup_dir.clone(),
                mods_linked: false,
                saves_linked: false,
            },
        };
        self.write_journal(&journal)?;

        // Replace UserData/Mods with link -> Default/Mods.
        self.replace_user_folder_with_link(&user_mods, &inst_mods, true)?;
        if let SwitchOperation::FirstRunImport {
            ref mut mods_linked,
            ..
        } = journal.operation
        {
            *mods_linked = true;
        }
        self.write_journal(&journal)?;

        // Replace UserData/Saves with link -> Default/Saves.
        self.replace_user_folder_with_link(&user_saves, &inst_saves, true)?;
        if let SwitchOperation::FirstRunImport {
            ref mut saves_linked,
            ..
        } = journal.operation
        {
            *saves_linked = true;
        }
        self.write_journal(&journal)?;

        self.clear_journal()?;
        info!(
            "First-run import complete: {} mod files, {} save files backed up to {}",
            mods_files,
            saves_files,
            redact_home_path(&backup_dir)
        );

        Ok(FirstRunReport {
            instance,
            backup_dir,
            mods_files_backed_up: mods_files,
            saves_files_backed_up: saves_files,
        })
    }

    /// Activates `target_id` by pointing `UserData/Mods` and `UserData/Saves` to it via links.
    ///
    /// Refuses to run while Hytale is open, refuses to overwrite real non-link directories,
    /// and journals every step so a mid-switch crash can be recovered.
    pub fn activate_instance(&self, target_id: &str, previous_id: Option<&str>) -> Result<()> {
        self.ensure_hytale_closed()?;
        self.ensure_user_data_exists()?;
        let _meta = self.get_instance(target_id)?;

        let inst_mods = self.instance_mods_dir(target_id);
        let inst_saves = self.instance_saves_dir(target_id);
        fs::create_dir_all(&inst_mods).map_err(|source| HyxiumError::Io {
            context: format!("Ensuring {}", redact_home_path(&inst_mods)),
            source,
        })?;
        fs::create_dir_all(&inst_saves).map_err(|source| HyxiumError::Io {
            context: format!("Ensuring {}", redact_home_path(&inst_saves)),
            source,
        })?;

        // Refuse to destroy any real (non-link) directory in UserData.
        let status = self.inspect_link_status()?;
        if matches!(status.mods, LinkKind::RealDirectory) {
            return Err(HyxiumError::RealDirectoryBlocksSwitch {
                folder: MODS_DIR_NAME.to_owned(),
                path: redact_home_path(&self.user_mods_path()),
            });
        }
        if matches!(status.saves, LinkKind::RealDirectory) {
            return Err(HyxiumError::RealDirectoryBlocksSwitch {
                folder: SAVES_DIR_NAME.to_owned(),
                path: redact_home_path(&self.user_saves_path()),
            });
        }

        let mut journal = SwitchJournal {
            started_at: Timestamp::now(),
            operation: SwitchOperation::Switching {
                target_instance_id: target_id.to_owned(),
                previous_instance_id: previous_id.map(ToOwned::to_owned),
                mods_linked: false,
                saves_linked: false,
            },
        };
        self.write_journal(&journal)?;

        self.replace_user_folder_with_link(&self.user_mods_path(), &inst_mods, false)?;
        if let SwitchOperation::Switching {
            ref mut mods_linked,
            ..
        } = journal.operation
        {
            *mods_linked = true;
        }
        self.write_journal(&journal)?;

        self.replace_user_folder_with_link(&self.user_saves_path(), &inst_saves, false)?;
        if let SwitchOperation::Switching {
            ref mut saves_linked,
            ..
        } = journal.operation
        {
            *saves_linked = true;
        }
        self.write_journal(&journal)?;

        self.clear_journal()?;
        info!("Activated instance '{}'", target_id);
        Ok(())
    }

    /// Checks for an interrupted `switch_journal.json` and repairs links to a consistent state.
    pub fn check_and_recover_journal(&self) -> Result<Option<RecoveryReport>> {
        let jpath = self.journal_path();
        if !jpath.is_file() {
            return Ok(None);
        }

        self.ensure_hytale_closed()?;
        self.ensure_user_data_exists()?;

        let raw = fs::read_to_string(&jpath).map_err(|source| HyxiumError::Io {
            context: format!("Reading switch journal {}", redact_home_path(&jpath)),
            source,
        })?;
        let journal: SwitchJournal =
            serde_json::from_str(&raw).map_err(|source| HyxiumError::Json {
                context: format!("Parsing switch journal {}", redact_home_path(&jpath)),
                source,
            })?;

        warn!("Found interrupted switch journal: {:?}", journal.operation);

        match journal.operation {
            SwitchOperation::Switching {
                target_instance_id,
                previous_instance_id,
                ..
            } => {
                // Prefer finishing the switch to target; fall back to previous if target vanished.
                let chosen = if self.get_instance(&target_instance_id).is_ok() {
                    target_instance_id
                } else if let Some(prev) = previous_instance_id
                    && self.get_instance(&prev).is_ok()
                {
                    prev
                } else {
                    return Err(HyxiumError::RecoveryFailed(
                        "Neither target nor previous instance exists to complete recovery."
                            .to_owned(),
                    ));
                };

                self.repair_links_to_instance(&chosen, false)?;
                self.clear_journal()?;
                Ok(Some(RecoveryReport {
                    summary: format!(
                        "Repaired an interrupted instance switch; both Mods and Saves now point to '{chosen}'."
                    ),
                    active_instance_id: Some(chosen),
                }))
            }
            SwitchOperation::FirstRunImport {
                target_instance_id, ..
            } => {
                if self.get_instance(&target_instance_id).is_err() {
                    return Err(HyxiumError::RecoveryFailed(format!(
                        "Default instance '{target_instance_id}' is missing after interrupted first-run import."
                    )));
                }
                self.repair_links_to_instance(&target_instance_id, true)?;
                self.clear_journal()?;
                Ok(Some(RecoveryReport {
                    summary: format!(
                        "Completed an interrupted first-run import for '{target_instance_id}'."
                    ),
                    active_instance_id: Some(target_instance_id),
                }))
            }
            SwitchOperation::RestoringOriginal {
                source_instance_id, ..
            } => {
                self.restore_original_folders(source_instance_id.as_deref(), None)?;
                Ok(Some(RecoveryReport {
                    summary: "Completed an interrupted restore of your original Hytale folders."
                        .to_owned(),
                    active_instance_id: None,
                }))
            }
        }
    }

    /// Removes Hyxium's junctions/symlinks (without touching instance data) and copies the
    /// active instance (or a chosen initial backup) back into real `UserData/Mods` and
    /// `UserData/Saves` directories.
    pub fn restore_original_folders(
        &self,
        active_instance_id: Option<&str>,
        from_backup_dir: Option<&Path>,
    ) -> Result<()> {
        self.ensure_hytale_closed()?;
        self.ensure_user_data_exists()?;

        let (src_mods, src_saves) = if let Some(backup) = from_backup_dir {
            (backup.join(MODS_DIR_NAME), backup.join(SAVES_DIR_NAME))
        } else if let Some(inst_id) = active_instance_id {
            let _ = self.get_instance(inst_id)?;
            (
                self.instance_mods_dir(inst_id),
                self.instance_saves_dir(inst_id),
            )
        } else {
            // If no active ID passed, try resolving from current links if present.
            let status = self.inspect_link_status()?;
            let mods_target = match status.mods {
                LinkKind::Link { target } => target,
                _ => self.instance_mods_dir("default"),
            };
            let saves_target = match status.saves {
                LinkKind::Link { target } => target,
                _ => self.instance_saves_dir("default"),
            };
            (mods_target, saves_target)
        };

        let mut journal = SwitchJournal {
            started_at: Timestamp::now(),
            operation: SwitchOperation::RestoringOriginal {
                source_instance_id: active_instance_id.map(ToOwned::to_owned),
                mods_restored: false,
                saves_restored: false,
            },
        };
        self.write_journal(&journal)?;

        self.restore_single_folder(&self.user_mods_path(), &src_mods)?;
        if let SwitchOperation::RestoringOriginal {
            ref mut mods_restored,
            ..
        } = journal.operation
        {
            *mods_restored = true;
        }
        self.write_journal(&journal)?;

        self.restore_single_folder(&self.user_saves_path(), &src_saves)?;
        if let SwitchOperation::RestoringOriginal {
            ref mut saves_restored,
            ..
        } = journal.operation
        {
            *saves_restored = true;
        }
        self.write_journal(&journal)?;

        self.clear_journal()?;
        info!("Restored real Mods and Saves folders inside Hytale UserData");
        Ok(())
    }

    /// Checks Hytale is closed, activates `target_id`, records `last_played_at`, and opens the
    /// official Hytale Launcher.
    pub fn play_instance(
        &self,
        target_id: &str,
        previous_id: Option<&str>,
        launcher_path: &Path,
    ) -> Result<InstanceMeta> {
        self.ensure_hytale_closed()?;
        if !launcher_path.exists() {
            return Err(HyxiumError::LauncherNotFound(redact_home_path(
                launcher_path,
            )));
        }

        self.activate_instance(target_id, previous_id)?;
        self.platform.launch_official_launcher(launcher_path)?;

        let mut meta = self.get_instance(target_id)?;
        meta.last_played_at = Some(Timestamp::now());
        write_json_atomic(
            &self.instance_dir(target_id).join(INSTANCE_META_FILE),
            &meta,
        )?;
        Ok(meta)
    }

    /// Scans all mods in an instance's `Mods/` folder and runs dependency/duplicate diagnostics.
    pub fn list_instance_mods(&self, instance_id: &str) -> Result<crate::mods::InstanceModsReport> {
        let _meta = self.get_instance(instance_id)?;
        crate::mods::scan_mods_dir(&self.instance_mods_dir(instance_id))
    }

    /// Installs local `.jar`/`.zip` mod files into an instance, blocking if the target instance
    /// is currently active while Hytale is running.
    pub fn install_instance_mods(
        &self,
        instance_id: &str,
        active_instance_id: Option<&str>,
        files: &[PathBuf],
    ) -> Result<Vec<crate::mods::InstalledMod>> {
        let _meta = self.get_instance(instance_id)?;
        if active_instance_id == Some(instance_id) {
            self.ensure_hytale_closed()?;
        }
        crate::mods::install_local_mod_files(&self.instance_mods_dir(instance_id), files)
    }

    /// Enables or disables a mod in an instance, blocking if active while Hytale is running.
    pub fn set_instance_mod_enabled(
        &self,
        instance_id: &str,
        active_instance_id: Option<&str>,
        file_name: &str,
        enabled: bool,
    ) -> Result<String> {
        let _meta = self.get_instance(instance_id)?;
        if active_instance_id == Some(instance_id) {
            self.ensure_hytale_closed()?;
        }
        crate::mods::set_mod_enabled(&self.instance_mods_dir(instance_id), file_name, enabled)
    }

    /// Removes a mod from an instance (to Recycle Bin), blocking if active while Hytale runs.
    pub fn remove_instance_mod(
        &self,
        instance_id: &str,
        active_instance_id: Option<&str>,
        file_name: &str,
    ) -> Result<()> {
        let _meta = self.get_instance(instance_id)?;
        if active_instance_id == Some(instance_id) {
            self.ensure_hytale_closed()?;
        }
        crate::mods::remove_mod(
            &self.instance_mods_dir(instance_id),
            file_name,
            &self.platform,
        )
    }

    /// Lists all worlds in an instance's `Saves/` folder.
    pub fn list_instance_worlds(&self, instance_id: &str) -> Result<Vec<crate::worlds::WorldInfo>> {
        let _meta = self.get_instance(instance_id)?;
        crate::worlds::list_worlds(&self.instance_saves_dir(instance_id))
    }

    /// Toggles one or more mods in a world's `config.json` (with automatic backup), blocking if
    /// the instance is active while Hytale is running.
    pub fn set_world_mods_batch(
        &self,
        instance_id: &str,
        active_instance_id: Option<&str>,
        world_folder: &str,
        updates: &[(String, bool)],
    ) -> Result<PathBuf> {
        let _meta = self.get_instance(instance_id)?;
        if active_instance_id == Some(instance_id) {
            self.ensure_hytale_closed()?;
        }
        crate::worlds::set_world_mods_batch(
            &self.instance_saves_dir(instance_id),
            world_folder,
            updates,
            &self.backups_root(),
        )
    }

    fn repair_links_to_instance(&self, instance_id: &str, allow_replace_real: bool) -> Result<()> {
        let inst_mods = self.instance_mods_dir(instance_id);
        let inst_saves = self.instance_saves_dir(instance_id);
        fs::create_dir_all(&inst_mods).map_err(|source| HyxiumError::Io {
            context: format!("Ensuring {}", redact_home_path(&inst_mods)),
            source,
        })?;
        fs::create_dir_all(&inst_saves).map_err(|source| HyxiumError::Io {
            context: format!("Ensuring {}", redact_home_path(&inst_saves)),
            source,
        })?;

        self.replace_user_folder_with_link(&self.user_mods_path(), &inst_mods, allow_replace_real)?;
        self.replace_user_folder_with_link(
            &self.user_saves_path(),
            &inst_saves,
            allow_replace_real,
        )?;
        Ok(())
    }

    fn replace_user_folder_with_link(
        &self,
        link_path: &Path,
        target_dir: &Path,
        allow_remove_backed_up_real_dir: bool,
    ) -> Result<()> {
        if self.platform.is_dir_link(link_path)? {
            // Safe: removes ONLY the junction/symlink, never its target.
            self.platform.remove_dir_link(link_path)?;
        } else if link_path.exists() {
            if allow_remove_backed_up_real_dir && link_path.is_dir() {
                // Only called AFTER first-run backup & import into Default succeeded.
                fs::remove_dir_all(link_path).map_err(|source| HyxiumError::Io {
                    context: format!(
                        "Removing backed-up original folder {}",
                        redact_home_path(link_path)
                    ),
                    source,
                })?;
            } else {
                return Err(HyxiumError::RealDirectoryBlocksSwitch {
                    folder: link_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("folder")
                        .to_owned(),
                    path: redact_home_path(link_path),
                });
            }
        }

        self.platform.create_dir_link(link_path, target_dir)
    }

    fn restore_single_folder(&self, user_folder: &Path, source_dir: &Path) -> Result<()> {
        if self.platform.is_dir_link(user_folder)? {
            // Unlink ONLY the junction/symlink; source_dir (instance folder) stays completely safe.
            self.platform.remove_dir_link(user_folder)?;
        } else if user_folder.is_dir() {
            // Already a real directory; leave it intact to avoid losing data.
            return Ok(());
        }

        fs::create_dir_all(user_folder).map_err(|source| HyxiumError::Io {
            context: format!("Creating restored folder {}", redact_home_path(user_folder)),
            source,
        })?;
        if source_dir.is_dir() {
            copy_dir_recursive(source_dir, user_folder)?;
        }
        Ok(())
    }

    fn write_journal(&self, journal: &SwitchJournal) -> Result<()> {
        write_json_atomic(&self.journal_path(), journal)
    }

    fn clear_journal(&self) -> Result<()> {
        let path = self.journal_path();
        if path.exists() {
            fs::remove_file(&path).map_err(|source| HyxiumError::Io {
                context: format!("Removing completed journal {}", redact_home_path(&path)),
                source,
            })?;
        }
        Ok(())
    }

    fn allocate_unique_id(&self, display_name: &str) -> String {
        let base = slugify(display_name);
        let base = if base.is_empty() {
            "instance".to_owned()
        } else {
            base
        };

        if !self.instance_dir(&base).exists() {
            return base;
        }
        for n in 2..10_000 {
            let candidate = format!("{base}-{n}");
            if !self.instance_dir(&candidate).exists() {
                return candidate;
            }
        }
        format!("{base}-{}", Timestamp::now().as_second())
    }
}

fn validate_display_name(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(HyxiumError::InvalidInstanceName(
            "Name cannot be empty.".to_owned(),
        ));
    }
    if trimmed.len() > 80 {
        return Err(HyxiumError::InvalidInstanceName(
            "Name must be 80 characters or fewer.".to_owned(),
        ));
    }
    Ok(trimmed)
}

fn validate_instance_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.contains("..")
        || id.contains('/')
        || id.contains('\\')
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(HyxiumError::InvalidInstanceName(format!(
            "Invalid instance ID '{id}'."
        )));
    }
    Ok(())
}

fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

fn copy_instance_icon(src: &Path, inst_dir: &Path) -> Result<String> {
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp"))
        .ok_or_else(|| {
            HyxiumError::InvalidInstanceName(
                "Icon must be a .png, .jpg, .jpeg, or .webp image.".to_owned(),
            )
        })?;
    let file_name = format!("icon.{ext}");
    let dst = inst_dir.join(&file_name);
    fs::copy(src, &dst).map_err(|source| HyxiumError::Io {
        context: format!(
            "Copying icon {} to {}",
            redact_home_path(src),
            redact_home_path(&dst)
        ),
        source,
    })?;
    Ok(file_name)
}

fn link_points_inside(kind: &LinkKind, dir: &Path) -> bool {
    let LinkKind::Link { target } = kind else {
        return false;
    };
    let norm_target = normalize_for_compare(target);
    let norm_dir = normalize_for_compare(dir);
    norm_target == norm_dir || norm_target.starts_with(&norm_dir)
}

fn normalize_for_compare(path: &Path) -> PathBuf {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canonical.display().to_string();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    PathBuf::from(stripped)
}

/// Recursively copies files and subdirectories from `src` into `dst`, returning the number of
/// files copied.
pub(crate) fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<usize> {
    fs::create_dir_all(dst).map_err(|source| HyxiumError::Io {
        context: format!("Creating destination directory {}", redact_home_path(dst)),
        source,
    })?;

    if !src.exists() {
        return Ok(0);
    }

    let mut count = 0usize;
    let entries = fs::read_dir(src).map_err(|source| HyxiumError::Io {
        context: format!("Reading directory {}", redact_home_path(src)),
        source,
    })?;

    for entry_res in entries {
        let entry = entry_res.map_err(|source| HyxiumError::Io {
            context: format!("Iterating directory {}", redact_home_path(src)),
            source,
        })?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let file_type = entry.file_type().map_err(|source| HyxiumError::Io {
            context: format!("Inspecting {}", redact_home_path(&src_path)),
            source,
        })?;

        if file_type.is_dir() {
            count += copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|source| HyxiumError::Io {
                context: format!(
                    "Copying {} to {}",
                    redact_home_path(&src_path),
                    redact_home_path(&dst_path)
                ),
                source,
            })?;
            count += 1;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tempfile::TempDir;

    use super::*;
    use crate::platform::NativePlatform;

    /// Wraps `NativePlatform` for real filesystem link tests while letting tests simulate
    /// Hytale running, trash deletion, and launcher launches without touching OS state.
    #[derive(Clone)]
    struct TestPlatform {
        running_hytale: Arc<Mutex<Option<String>>>,
        launched: Arc<Mutex<Vec<PathBuf>>>,
        trashed: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl TestPlatform {
        fn new() -> Self {
            Self {
                running_hytale: Arc::new(Mutex::new(None)),
                launched: Arc::new(Mutex::new(Vec::new())),
                trashed: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn set_running(&self, process: Option<&str>) {
            if let Ok(mut guard) = self.running_hytale.lock() {
                *guard = process.map(ToOwned::to_owned);
            }
        }
    }

    impl PlatformOps for TestPlatform {
        fn create_dir_link(&self, link: &Path, target: &Path) -> Result<()> {
            NativePlatform.create_dir_link(link, target)
        }

        fn remove_dir_link(&self, link: &Path) -> Result<()> {
            NativePlatform.remove_dir_link(link)
        }

        fn is_dir_link(&self, path: &Path) -> Result<bool> {
            NativePlatform.is_dir_link(path)
        }

        fn read_dir_link_target(&self, path: &Path) -> Result<PathBuf> {
            NativePlatform.read_dir_link_target(path)
        }

        fn is_hytale_running(&self) -> Result<Option<String>> {
            let guard = self
                .running_hytale
                .lock()
                .map_err(|e| HyxiumError::Platform(e.to_string()))?;
            Ok(guard.clone())
        }

        fn move_to_trash(&self, path: &Path) -> Result<()> {
            // Record and move to a sibling `.trash` dir inside TempDir so tests never pollute
            // the user's real Recycle Bin.
            if let Ok(mut guard) = self.trashed.lock() {
                guard.push(path.to_path_buf());
            }
            let trash_dir = path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(".test_trash");
            fs::create_dir_all(&trash_dir).map_err(|source| HyxiumError::Io {
                context: "test trash".into(),
                source,
            })?;
            let dest = trash_dir.join(
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("deleted"),
            );
            fs::rename(path, dest).map_err(|source| HyxiumError::Io {
                context: "move to test trash".into(),
                source,
            })
        }

        fn default_hytale_user_data_dir(&self) -> Option<PathBuf> {
            None
        }

        fn detect_official_launcher(&self) -> Option<PathBuf> {
            None
        }

        fn launch_official_launcher(&self, launcher_path: &Path) -> Result<()> {
            if let Ok(mut guard) = self.launched.lock() {
                guard.push(launcher_path.to_path_buf());
            }
            Ok(())
        }
    }

    fn setup_fake_env() -> Result<(TempDir, PathBuf, PathBuf, TestPlatform)> {
        let root = TempDir::new().map_err(|source| HyxiumError::Io {
            context: "tempdir".into(),
            source,
        })?;
        let app_data = root.path().join("HyxiumLauncher");
        let user_data = root.path().join("FakeHytale").join("UserData");
        fs::create_dir_all(user_data.join("Mods")).map_err(|source| HyxiumError::Io {
            context: "fake mods".into(),
            source,
        })?;
        fs::create_dir_all(user_data.join("Saves").join("World1")).map_err(|source| {
            HyxiumError::Io {
                context: "fake saves".into(),
                source,
            }
        })?;
        fs::write(user_data.join("Mods").join("sample-mod.jar"), b"fake jar").map_err(
            |source| HyxiumError::Io {
                context: "fake mod file".into(),
                source,
            },
        )?;
        fs::write(
            user_data.join("Saves").join("World1").join("config.json"),
            br#"{"Version": 4, "Mods": {}}"#,
        )
        .map_err(|source| HyxiumError::Io {
            context: "fake world config".into(),
            source,
        })?;

        Ok((root, app_data, user_data, TestPlatform::new()))
    }

    #[test]
    fn first_run_import_backs_up_and_links_without_data_loss() -> Result<()> {
        let (_root, app_data, user_data, platform) = setup_fake_env()?;
        let mgr = InstanceManager::new(app_data, user_data.clone(), platform);

        let report = mgr.first_run_import()?;
        assert_eq!(report.instance.id, "default");
        assert_eq!(report.instance.name, "Default");
        assert_eq!(report.mods_files_backed_up, 1);
        assert_eq!(report.saves_files_backed_up, 1);

        // Backup exists with original files.
        assert!(
            report
                .backup_dir
                .join("Mods")
                .join("sample-mod.jar")
                .is_file()
        );
        assert!(
            report
                .backup_dir
                .join("Saves")
                .join("World1")
                .join("config.json")
                .is_file()
        );

        // UserData/Mods and UserData/Saves are now links pointing to Default.
        let status = mgr.inspect_link_status()?;
        assert!(status.both_linked());
        assert!(user_data.join("Mods").join("sample-mod.jar").is_file());
        assert!(
            user_data
                .join("Saves")
                .join("World1")
                .join("config.json")
                .is_file()
        );

        // Journal was cleared cleanly.
        assert!(!mgr.journal_path().exists());
        Ok(())
    }

    #[test]
    fn switching_instances_never_deletes_previous_target_files() -> Result<()> {
        let (_root, app_data, user_data, platform) = setup_fake_env()?;
        let mgr = InstanceManager::new(app_data, user_data.clone(), platform);

        mgr.first_run_import()?;
        let skyblock = mgr.create_instance("Skyblock Pack", "Test notes", Some("0.6"), None)?;
        fs::write(
            mgr.instance_mods_dir(&skyblock.id).join("skyblock.jar"),
            b"skyblock",
        )
        .map_err(|source| HyxiumError::Io {
            context: "write skyblock mod".into(),
            source,
        })?;

        // Switch from Default -> Skyblock.
        mgr.activate_instance(&skyblock.id, Some("default"))?;
        assert!(user_data.join("Mods").join("skyblock.jar").is_file());
        assert!(!user_data.join("Mods").join("sample-mod.jar").exists());

        // Default instance files MUST STILL BE INTACT (link removal never touches target!).
        assert!(
            mgr.instance_mods_dir("default")
                .join("sample-mod.jar")
                .is_file()
        );
        assert!(
            mgr.instance_saves_dir("default")
                .join("World1")
                .join("config.json")
                .is_file()
        );

        // Switch back to Default.
        mgr.activate_instance("default", Some(&skyblock.id))?;
        assert!(user_data.join("Mods").join("sample-mod.jar").is_file());
        assert!(
            mgr.instance_mods_dir(&skyblock.id)
                .join("skyblock.jar")
                .is_file()
        );
        Ok(())
    }

    #[test]
    fn blocks_switching_deleting_and_restoring_while_hytale_is_running() -> Result<()> {
        let (_root, app_data, user_data, platform) = setup_fake_env()?;
        let mgr = InstanceManager::new(app_data, user_data, platform.clone());

        mgr.first_run_import()?;
        let other = mgr.create_instance("Adventure", "", None, None)?;

        platform.set_running(Some("HytaleClient"));

        assert!(matches!(
            mgr.activate_instance(&other.id, Some("default")),
            Err(HyxiumError::HytaleRunning(_))
        ));
        assert!(matches!(
            mgr.delete_instance(&other.id, Some("default")),
            Err(HyxiumError::HytaleRunning(_))
        ));
        assert!(matches!(
            mgr.restore_original_folders(Some("default"), None),
            Err(HyxiumError::HytaleRunning(_))
        ));

        platform.set_running(None);
        mgr.delete_instance(&other.id, Some("default"))?;
        assert!(!mgr.instance_dir(&other.id).exists());
        Ok(())
    }

    #[test]
    fn recovers_from_interrupted_halfway_switch() -> Result<()> {
        let (_root, app_data, user_data, platform) = setup_fake_env()?;
        let mgr = InstanceManager::new(app_data, user_data.clone(), platform);

        mgr.first_run_import()?;
        let tech = mgr.create_instance("Tech Pack", "", None, None)?;
        fs::write(mgr.instance_mods_dir(&tech.id).join("tech.jar"), b"tech").map_err(|source| {
            HyxiumError::Io {
                context: "write tech mod".into(),
                source,
            }
        })?;
        fs::create_dir_all(mgr.instance_saves_dir(&tech.id).join("TechWorld")).map_err(
            |source| HyxiumError::Io {
                context: "create tech world".into(),
                source,
            },
        )?;

        // Simulate crash halfway: Mods already switched to `tech`, Saves still points to `default`,
        // and switch_journal.json is left on disk.
        mgr.platform().remove_dir_link(&user_data.join("Mods"))?;
        mgr.platform()
            .create_dir_link(&user_data.join("Mods"), &mgr.instance_mods_dir(&tech.id))?;
        let crash_journal = SwitchJournal {
            started_at: Timestamp::now(),
            operation: SwitchOperation::Switching {
                target_instance_id: tech.id.clone(),
                previous_instance_id: Some("default".to_owned()),
                mods_linked: true,
                saves_linked: false,
            },
        };
        write_json_atomic(&mgr.journal_path(), &crash_journal)?;

        // Startup recovery should complete the switch consistently.
        let recovery = mgr.check_and_recover_journal()?;
        let Some(report) = recovery else {
            return Err(HyxiumError::RecoveryFailed(
                "Expected a recovery report".into(),
            ));
        };
        assert_eq!(report.active_instance_id.as_deref(), Some(tech.id.as_str()));
        assert!(!mgr.journal_path().exists());
        assert!(user_data.join("Mods").join("tech.jar").is_file());
        assert!(user_data.join("Saves").join("TechWorld").is_dir());

        // Original Default instance still untouched.
        assert!(
            mgr.instance_mods_dir("default")
                .join("sample-mod.jar")
                .is_file()
        );
        Ok(())
    }

    #[test]
    fn restore_original_folders_unlinks_safely_and_restores_real_dirs() -> Result<()> {
        let (_root, app_data, user_data, platform) = setup_fake_env()?;
        let mgr = InstanceManager::new(app_data, user_data.clone(), platform);

        mgr.first_run_import()?;
        mgr.restore_original_folders(Some("default"), None)?;

        let status = mgr.inspect_link_status()?;
        assert_eq!(status.mods, LinkKind::RealDirectory);
        assert_eq!(status.saves, LinkKind::RealDirectory);
        assert!(user_data.join("Mods").join("sample-mod.jar").is_file());
        assert!(
            user_data
                .join("Saves")
                .join("World1")
                .join("config.json")
                .is_file()
        );

        // Instance copy also preserved safely.
        assert!(
            mgr.instance_mods_dir("default")
                .join("sample-mod.jar")
                .is_file()
        );
        Ok(())
    }

    #[test]
    fn refuses_to_overwrite_real_directories_during_switch() -> Result<()> {
        let (_root, app_data, user_data, platform) = setup_fake_env()?;
        let mgr = InstanceManager::new(app_data, user_data, platform);

        let inst = mgr.create_instance("Fresh", "", None, None)?;
        let res = mgr.activate_instance(&inst.id, None);
        assert!(matches!(
            res,
            Err(HyxiumError::RealDirectoryBlocksSwitch { .. })
        ));
        Ok(())
    }

    #[test]
    fn duplicate_rename_and_play_instance() -> Result<()> {
        let (root, app_data, user_data, platform) = setup_fake_env()?;
        let fake_launcher = root.path().join("hytale-launcher.exe");
        fs::write(&fake_launcher, b"fake").map_err(|source| HyxiumError::Io {
            context: "fake launcher".into(),
            source,
        })?;

        let mgr = InstanceManager::new(app_data, user_data, platform.clone());
        mgr.first_run_import()?;

        let copy = mgr.duplicate_instance("default", "Default Copy")?;
        assert!(
            mgr.instance_mods_dir(&copy.id)
                .join("sample-mod.jar")
                .is_file()
        );

        let renamed = mgr.update_instance(
            &copy.id,
            "Co-op Pack",
            "Play with friends",
            Some("Early Access"),
            None,
            false,
        )?;
        assert_eq!(renamed.id, copy.id);
        assert_eq!(renamed.name, "Co-op Pack");
        assert_eq!(renamed.notes, "Play with friends");
        assert_eq!(renamed.game_version.as_deref(), Some("Early Access"));

        let played = mgr.play_instance(&copy.id, Some("default"), &fake_launcher)?;
        assert!(played.last_played_at.is_some());

        let launched = platform
            .launched
            .lock()
            .map_err(|e| HyxiumError::Platform(e.to_string()))?;
        assert_eq!(launched.as_slice(), &[fake_launcher]);
        Ok(())
    }
}
