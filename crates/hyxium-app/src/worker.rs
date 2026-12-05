use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::ColorImage;
use hyxium_core::{
    AppSettings, InstanceManager, InstanceMeta, InstanceModsReport, LinkStatus, NativePlatform,
    PlatformOps, RecoveryReport, WorldInfo, redact_home_path,
};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

/// Commands sent from the UI thread to the background tokio worker.
#[derive(Debug)]
pub enum WorkerCommand {
    Bootstrap,
    RefreshAll,
    FirstRunImport,
    CreateInstance {
        name: String,
        notes: String,
        icon_src: Option<PathBuf>,
    },
    UpdateInstance {
        id: String,
        name: String,
        notes: String,
        icon_src: Option<PathBuf>,
        clear_icon: bool,
    },
    DuplicateInstance {
        source_id: String,
        new_name: String,
    },
    DeleteInstance {
        id: String,
    },
    ActivateInstance {
        id: String,
    },
    PlayInstance {
        id: String,
    },
    RestoreOriginalFolders,
    SaveSettings {
        hytale_user_data_dir: Option<PathBuf>,
        hytale_launcher_path: Option<PathBuf>,
        share_server_url: String,
    },
    AutoDetectPaths,
    LoadInstanceIcon {
        instance_id: String,
        icon_path: PathBuf,
    },
    LoadInstanceContent {
        instance_id: String,
    },
    AddLocalMods {
        instance_id: String,
        files: Vec<PathBuf>,
    },
    ToggleModEnabled {
        instance_id: String,
        file_name: String,
        enabled: bool,
    },
    RemoveMod {
        instance_id: String,
        file_name: String,
    },
    SetWorldModsBatch {
        instance_id: String,
        world_folder: String,
        updates: Vec<(String, bool)>,
    },
}

/// Snapshot of launcher state returned from the background worker to the UI thread.
#[derive(Debug, Clone)]
pub struct StateSnapshot {
    pub app_data_dir: PathBuf,
    pub settings: AppSettings,
    pub instances: Vec<InstanceMeta>,
    pub link_status: Option<LinkStatus>,
    pub hytale_running: Option<String>,
}

/// Events sent from the background worker back to the UI thread.
#[derive(Debug)]
pub enum WorkerEvent {
    Busy {
        label: String,
        progress: Option<f32>,
    },
    Idle,
    StateUpdated(Box<StateSnapshot>),
    RecoveryCompleted(RecoveryReport),
    InfoBanner(String),
    ErrorBanner(String),
    IconLoaded {
        instance_id: String,
        image: ColorImage,
    },
    InstanceContentLoaded {
        instance_id: String,
        mods: InstanceModsReport,
        worlds: Vec<WorldInfo>,
    },
}

/// Handle held by the UI thread to submit commands and drain worker events without blocking.
pub struct BackgroundWorker {
    cmd_tx: mpsc::UnboundedSender<WorkerCommand>,
    evt_rx: mpsc::UnboundedReceiver<WorkerEvent>,
    cancel_flag: Arc<AtomicBool>,
    _runtime: tokio::runtime::Runtime,
}

impl BackgroundWorker {
    pub fn spawn(
        app_data_dir: PathBuf,
        override_hytale_dir: Option<PathBuf>,
        egui_ctx: egui::Context,
    ) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("hyxium-worker")
            .build()
            .map_err(|err| format!("Failed to start tokio runtime: {err}"))?;

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<WorkerCommand>();
        let (evt_tx, evt_rx) = mpsc::unbounded_channel::<WorkerEvent>();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel_flag);

        runtime.spawn(async move {
            let mut state = WorkerState::init(app_data_dir, override_hytale_dir);

            while let Some(cmd) = cmd_rx.recv().await {
                worker_cancel.store(false, Ordering::SeqCst);

                match cmd {
                    WorkerCommand::LoadInstanceIcon {
                        instance_id,
                        icon_path,
                    } => {
                        let tx = evt_tx.clone();
                        let ctx = egui_ctx.clone();
                        tokio::task::spawn_blocking(move || {
                            if let Some(image) = decode_icon_image(&icon_path) {
                                let _ = tx.send(WorkerEvent::IconLoaded { instance_id, image });
                                ctx.request_repaint();
                            }
                        });
                    }
                    other => {
                        state.handle_command(other, &evt_tx, &egui_ctx, &worker_cancel);
                    }
                }
            }
        });

        Ok(Self {
            cmd_tx,
            evt_rx,
            cancel_flag,
            _runtime: runtime,
        })
    }

    pub fn send(&self, cmd: WorkerCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn request_cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    pub fn poll_events(&mut self) -> Vec<WorkerEvent> {
        let mut events = Vec::new();
        while let Ok(evt) = self.evt_rx.try_recv() {
            events.push(evt);
        }
        events
    }
}

struct WorkerState {
    app_data_dir: PathBuf,
    settings: AppSettings,
    override_hytale_dir: Option<PathBuf>,
}

impl WorkerState {
    fn init(app_data_dir: PathBuf, override_hytale_dir: Option<PathBuf>) -> Self {
        let mut settings = AppSettings::load(&app_data_dir).unwrap_or_default();
        let platform = NativePlatform;

        if let Some(ref custom) = override_hytale_dir {
            settings.hytale_user_data_dir = Some(custom.clone());
        } else if settings.hytale_user_data_dir.is_none() {
            settings.hytale_user_data_dir = platform.default_hytale_user_data_dir();
        }
        if settings.hytale_launcher_path.is_none() {
            settings.hytale_launcher_path = platform.detect_official_launcher();
        }

        Self {
            app_data_dir,
            settings,
            override_hytale_dir,
        }
    }

    fn manager(&self) -> Option<InstanceManager<NativePlatform>> {
        let user_data = self.settings.hytale_user_data_dir.clone()?;
        Some(InstanceManager::new(
            self.app_data_dir.clone(),
            user_data,
            NativePlatform,
        ))
    }

    fn manager_or_fallback(&self) -> InstanceManager<NativePlatform> {
        let user_data = self
            .settings
            .hytale_user_data_dir
            .clone()
            .unwrap_or_default();
        InstanceManager::new(self.app_data_dir.clone(), user_data, NativePlatform)
    }

    fn emit(tx: &mpsc::UnboundedSender<WorkerEvent>, ctx: &egui::Context, evt: WorkerEvent) {
        let _ = tx.send(evt);
        ctx.request_repaint();
    }

    fn emit_snapshot(&self, tx: &mpsc::UnboundedSender<WorkerEvent>, ctx: &egui::Context) {
        let mgr = self.manager_or_fallback();
        let instances = mgr.list_instances().unwrap_or_default();
        let link_status = if self
            .settings
            .hytale_user_data_dir
            .as_ref()
            .is_some_and(|p| p.is_dir())
        {
            mgr.inspect_link_status().ok()
        } else {
            None
        };
        let hytale_running = NativePlatform.is_hytale_running().ok().flatten();

        Self::emit(
            tx,
            ctx,
            WorkerEvent::StateUpdated(Box::new(StateSnapshot {
                app_data_dir: self.app_data_dir.clone(),
                settings: self.settings.clone(),
                instances,
                link_status,
                hytale_running,
            })),
        );
    }

    fn handle_command(
        &mut self,
        cmd: WorkerCommand,
        tx: &mpsc::UnboundedSender<WorkerEvent>,
        ctx: &egui::Context,
        cancel_flag: &AtomicBool,
    ) {
        match cmd {
            WorkerCommand::Bootstrap => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Checking instance state and switch journal...".to_owned(),
                        progress: None,
                    },
                );
                if let Some(mgr) = self.manager()
                    && mgr.hytale_user_data_dir().is_dir()
                {
                    match mgr.check_and_recover_journal() {
                        Ok(Some(report)) => {
                            self.settings.active_instance_id = report.active_instance_id.clone();
                            let _ = self.settings.save(&self.app_data_dir);
                            Self::emit(tx, ctx, WorkerEvent::RecoveryCompleted(report));
                        }
                        Ok(None) => {}
                        Err(err) => {
                            warn!("Journal recovery warning: {}", err);
                            Self::emit(
                                tx,
                                ctx,
                                WorkerEvent::ErrorBanner(format!(
                                    "Interrupted switch detected, but recovery could not run: {err}"
                                )),
                            );
                        }
                    }
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::RefreshAll => {
                self.emit_snapshot(tx, ctx);
            }
            WorkerCommand::FirstRunImport => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label:
                            "Backing up existing Hytale Mods and Saves, then importing Default..."
                                .to_owned(),
                        progress: Some(0.35),
                    },
                );
                let Some(mgr) = self.manager() else {
                    Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::ErrorBanner(
                            "Configure your Hytale UserData folder in Settings first.".to_owned(),
                        ),
                    );
                    Self::emit(tx, ctx, WorkerEvent::Idle);
                    return;
                };

                if cancel_flag.load(Ordering::SeqCst) {
                    Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::InfoBanner("Import cancelled.".to_owned()),
                    );
                    Self::emit(tx, ctx, WorkerEvent::Idle);
                    return;
                }

                match mgr.first_run_import() {
                    Ok(report) => {
                        self.settings.initialized_first_run = true;
                        self.settings.active_instance_id = Some(report.instance.id.clone());
                        self.settings.initial_backup_dir = Some(report.backup_dir.clone());
                        if let Err(err) = self.settings.save(&self.app_data_dir) {
                            error!("Failed to save settings after first-run import: {}", err);
                        }
                        info!("First-run import finished");
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!(
                                "Backed up {} mod file(s) and {} save file(s) to {}, and imported Default.",
                                report.mods_files_backed_up,
                                report.saves_files_backed_up,
                                redact_home_path(&report.backup_dir)
                            )),
                        );
                    }
                    Err(err) => {
                        Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                    }
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::CreateInstance {
                name,
                notes,
                icon_src,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Creating instance '{name}'..."),
                        progress: Some(0.5),
                    },
                );
                let mgr = self.manager_or_fallback();
                match mgr.create_instance(&name, &notes, icon_src.as_deref()) {
                    Ok(meta) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!("Created instance '{}'.", meta.name)),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::UpdateInstance {
                id,
                name,
                notes,
                icon_src,
                clear_icon,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Updating instance '{name}'..."),
                        progress: Some(0.5),
                    },
                );
                let mgr = self.manager_or_fallback();
                match mgr.update_instance(&id, &name, &notes, icon_src.as_deref(), clear_icon) {
                    Ok(meta) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!("Saved changes to '{}'.", meta.name)),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::DuplicateInstance {
                source_id,
                new_name,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Duplicating instance into '{new_name}'..."),
                        progress: Some(0.45),
                    },
                );
                let mgr = self.manager_or_fallback();
                match mgr.duplicate_instance(&source_id, &new_name) {
                    Ok(meta) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!(
                                "Duplicated instance as '{}'.",
                                meta.name
                            )),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::DeleteInstance { id } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Moving instance '{id}' to Recycle Bin..."),
                        progress: Some(0.5),
                    },
                );
                let mgr = self.manager_or_fallback();
                match mgr.delete_instance(&id, self.settings.active_instance_id.as_deref()) {
                    Ok(()) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!(
                                "Moved instance '{id}' to Recycle Bin."
                            )),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::ActivateInstance { id } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Switching active instance to '{id}'..."),
                        progress: Some(0.6),
                    },
                );
                let Some(mgr) = self.manager() else {
                    Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::ErrorBanner(
                            "Configure your Hytale UserData folder in Settings first.".to_owned(),
                        ),
                    );
                    Self::emit(tx, ctx, WorkerEvent::Idle);
                    return;
                };
                match mgr.activate_instance(&id, self.settings.active_instance_id.as_deref()) {
                    Ok(()) => {
                        self.settings.active_instance_id = Some(id.clone());
                        let _ = self.settings.save(&self.app_data_dir);
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!("Active instance switched to '{id}'.")),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::PlayInstance { id } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Activating '{id}' and opening Hytale Launcher..."),
                        progress: Some(0.6),
                    },
                );
                let Some(mgr) = self.manager() else {
                    Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::ErrorBanner(
                            "Configure your Hytale UserData folder in Settings first.".to_owned(),
                        ),
                    );
                    Self::emit(tx, ctx, WorkerEvent::Idle);
                    return;
                };
                let Some(launcher_path) = self.settings.hytale_launcher_path.clone() else {
                    Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::ErrorBanner(
                            "Official Hytale Launcher path is not set. Configure it in Settings."
                                .to_owned(),
                        ),
                    );
                    Self::emit(tx, ctx, WorkerEvent::Idle);
                    return;
                };

                match mgr.play_instance(
                    &id,
                    self.settings.active_instance_id.as_deref(),
                    &launcher_path,
                ) {
                    Ok(meta) => {
                        self.settings.active_instance_id = Some(meta.id.clone());
                        let _ = self.settings.save(&self.app_data_dir);
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!(
                                "Activated '{}' and opened the official Hytale Launcher.",
                                meta.name
                            )),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::RestoreOriginalFolders => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Unlinking junctions and restoring real Mods & Saves folders..."
                            .to_owned(),
                        progress: Some(0.45),
                    },
                );
                let Some(mgr) = self.manager() else {
                    Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::ErrorBanner(
                            "Configure your Hytale UserData folder in Settings first.".to_owned(),
                        ),
                    );
                    Self::emit(tx, ctx, WorkerEvent::Idle);
                    return;
                };
                match mgr
                    .restore_original_folders(self.settings.active_instance_id.as_deref(), None)
                {
                    Ok(()) => {
                        self.settings.active_instance_id = None;
                        self.settings.initialized_first_run = false;
                        let _ = self.settings.save(&self.app_data_dir);
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(
                                "Restored real Mods and Saves folders in Hytale UserData. Your instance copies remain safely stored."
                                    .to_owned(),
                            ),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::SaveSettings {
                hytale_user_data_dir,
                hytale_launcher_path,
                share_server_url,
            } => {
                self.settings.hytale_user_data_dir = hytale_user_data_dir;
                self.settings.hytale_launcher_path = hytale_launcher_path;
                self.settings.share_server_url = share_server_url;
                match self.settings.save(&self.app_data_dir) {
                    Ok(()) => Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::InfoBanner("Settings saved.".to_owned()),
                    ),
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
            }
            WorkerCommand::AutoDetectPaths => {
                let platform = NativePlatform;
                self.settings.hytale_user_data_dir = self
                    .override_hytale_dir
                    .clone()
                    .or_else(|| platform.default_hytale_user_data_dir());
                self.settings.hytale_launcher_path = platform.detect_official_launcher();
                let _ = self.settings.save(&self.app_data_dir);
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::InfoBanner("Auto-detected Hytale paths.".to_owned()),
                );
                self.emit_snapshot(tx, ctx);
            }
            WorkerCommand::LoadInstanceContent { instance_id } => {
                self.emit_instance_content(&instance_id, tx, ctx);
            }
            WorkerCommand::AddLocalMods { instance_id, files } => {
                let total = files.len();
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Installing {total} local mod file(s)..."),
                        progress: Some(0.5),
                    },
                );
                let mgr = self.manager_or_fallback();
                match mgr.install_instance_mods(
                    &instance_id,
                    self.settings.active_instance_id.as_deref(),
                    &files,
                ) {
                    Ok(added) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!(
                                "Installed {} mod file(s) into instance '{}'.",
                                added.len(),
                                instance_id
                            )),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_instance_content(&instance_id, tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::ToggleModEnabled {
                instance_id,
                file_name,
                enabled,
            } => {
                let mgr = self.manager_or_fallback();
                match mgr.set_instance_mod_enabled(
                    &instance_id,
                    self.settings.active_instance_id.as_deref(),
                    &file_name,
                    enabled,
                ) {
                    Ok(_) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!(
                                "{} '{}'.",
                                if enabled { "Enabled" } else { "Disabled" },
                                file_name
                            )),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_instance_content(&instance_id, tx, ctx);
            }
            WorkerCommand::RemoveMod {
                instance_id,
                file_name,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Moving '{file_name}' to Recycle Bin..."),
                        progress: Some(0.5),
                    },
                );
                let mgr = self.manager_or_fallback();
                match mgr.remove_instance_mod(
                    &instance_id,
                    self.settings.active_instance_id.as_deref(),
                    &file_name,
                ) {
                    Ok(()) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!("Moved '{file_name}' to Recycle Bin.")),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_instance_content(&instance_id, tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::SetWorldModsBatch {
                instance_id,
                world_folder,
                updates,
            } => {
                let mgr = self.manager_or_fallback();
                match mgr.set_world_mods_batch(
                    &instance_id,
                    self.settings.active_instance_id.as_deref(),
                    &world_folder,
                    &updates,
                ) {
                    Ok(backup_path) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!(
                                "Updated world '{}' config.json (backup saved to {}).",
                                world_folder,
                                redact_home_path(&backup_path)
                            )),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_instance_content(&instance_id, tx, ctx);
            }
            WorkerCommand::LoadInstanceIcon { .. } => {}
        }
    }

    fn emit_instance_content(
        &self,
        instance_id: &str,
        tx: &mpsc::UnboundedSender<WorkerEvent>,
        ctx: &egui::Context,
    ) {
        let mgr = self.manager_or_fallback();
        let mods = match mgr.list_instance_mods(instance_id) {
            Ok(report) => report,
            Err(err) => {
                Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                return;
            }
        };
        let worlds = match mgr.list_instance_worlds(instance_id) {
            Ok(w) => w,
            Err(err) => {
                Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                Vec::new()
            }
        };

        Self::emit(
            tx,
            ctx,
            WorkerEvent::InstanceContentLoaded {
                instance_id: instance_id.to_owned(),
                mods,
                worlds,
            },
        );
    }
}

fn decode_icon_image(path: &PathBuf) -> Option<ColorImage> {
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let resized = img.thumbnail(128, 128).to_rgba8();
    let (w, h) = resized.dimensions();
    Some(ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        resized.as_raw(),
    ))
}
