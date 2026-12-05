use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::ColorImage;
use hyxium_core::curseforge::install::{
    apply_mod_updates, check_instance_updates, install_mod_with_dependencies,
};
use hyxium_core::{
    ApiKeySource, AppSettings, AvailableModUpdate, CfCategory, CfModFile, CfSearchQuery,
    CfSearchResult, CfSortField, CurseForgeClient, ExportPlanRequest, ExportReview,
    ExportScanCandidates, FindingResolution, HyxiumError, InstanceManager, InstanceMeta,
    InstanceModsReport, KeyringSecretStore, LinkStatus, ManualDownloadItem, ManualMatchResult,
    ModpackOrigin, ModpackPreview, ModpackUpdateDiff, NativePlatform, PlatformOps,
    PublishedPackRecord, RecoveryReport, ShareClient, SharedPackInfo, WorldInfo,
    apply_modpack_update, build_share_server_zip_bytes, curseforge_key_source, execute_zip_export,
    get_pack_owner_key, import_manual_file_for_item, import_modpack_zip_with_share_code,
    normalize_share_code, prepare_export_review, preview_modpack_update, preview_modpack_zip,
    redact_home_path, remove_pack_owner_key, remove_user_curseforge_api_key,
    resolve_curseforge_api_key, save_pack_owner_key, save_user_curseforge_api_key,
    scan_folder_for_manual_matches, scan_instance_for_export,
};
use secrecy::SecretString;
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
        game_version: Option<String>,
        icon_src: Option<PathBuf>,
    },
    UpdateInstance {
        id: String,
        name: String,
        notes: String,
        game_version: Option<String>,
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
    TestCurseForgeKey {
        key: SecretString,
    },
    SaveCurseForgeKey {
        key: SecretString,
    },
    RemoveCurseForgeKey,
    CfLoadMetadata,
    CfInitAndSearch {
        search_text: String,
        category_id: Option<u64>,
        game_version: Option<String>,
        sort_field: CfSortField,
        index: u32,
    },
    CfLoadModDetails {
        mod_id: u64,
    },
    CfFetchRemoteIcon {
        mod_id: u64,
        url: String,
    },
    CfInstallMod {
        instance_id: String,
        project_id: u64,
        file_id: Option<u64>,
    },
    CfCheckUpdates {
        instance_id: String,
    },
    CfApplyUpdates {
        instance_id: String,
        updates: Vec<AvailableModUpdate>,
    },
    ScanManualDownloads {
        instance_id: String,
        watch_dir: PathBuf,
        pending: Vec<ManualDownloadItem>,
    },
    ImportManualFile {
        instance_id: String,
        item: ManualDownloadItem,
        picked_file: PathBuf,
    },
    ScanExportCandidates {
        instance_id: String,
    },
    PrepareExportReview {
        instance_id: String,
        request: Box<ExportPlanRequest>,
    },
    ExecuteZipExport {
        instance_id: String,
        review: Box<ExportReview>,
        icon_src: Option<PathBuf>,
        resolutions: HashMap<String, FindingResolution>,
        output_zip: PathBuf,
    },
    UploadShareCode {
        instance_id: String,
        review: Box<ExportReview>,
        icon_src: Option<PathBuf>,
        resolutions: HashMap<String, FindingResolution>,
        keep: bool,
        is_public: bool,
    },
    UpdatePublishedPack {
        instance_id: String,
        code: String,
        review: Box<ExportReview>,
        icon_src: Option<PathBuf>,
        resolutions: HashMap<String, FindingResolution>,
        keep: bool,
        is_public: bool,
    },
    DeletePublishedPack {
        instance_id: String,
        code: String,
    },
    ListPublicPacks {
        query: String,
        game_version: Option<String>,
        sort_by_downloads: bool,
        offset: u32,
    },
    FetchPublicPackIcon {
        code: String,
    },
    CheckSharedPackUpdates,
    PreviewSharedPackUpdate {
        instance_id: String,
        code: String,
    },
    ReportSharedPack {
        code: String,
        reason: String,
    },
    FetchShareCodePreview {
        code: String,
    },
    PreviewModpackZip {
        zip_path: PathBuf,
    },
    ImportModpackZip {
        zip_path: PathBuf,
        new_instance_name: String,
        share_code: Option<String>,
    },
    PreviewModpackUpdate {
        instance_id: String,
        zip_path: PathBuf,
    },
    ApplyModpackUpdate {
        instance_id: String,
        zip_path: PathBuf,
    },
}

/// Snapshot of launcher state returned from the background worker to the UI thread.
#[derive(Debug, Clone)]
pub struct StateSnapshot {
    pub app_data_dir: PathBuf,
    pub settings: AppSettings,
    pub instances: Vec<InstanceMeta>,
    pub modpack_origins: HashMap<String, ModpackOrigin>,
    pub published_packs: HashMap<String, PublishedPackRecord>,
    pub link_status: Option<LinkStatus>,
    pub hytale_running: Option<String>,
    pub curseforge_key_source: ApiKeySource,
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
    KeyTestResult {
        ok: bool,
        message: String,
    },
    CfKeyRejected,
    CfMetadataLoaded {
        game_id: u64,
        categories: Vec<CfCategory>,
        game_versions: Vec<String>,
    },
    CfSearchCompleted(CfSearchResult),
    CfModDetailsLoaded {
        mod_id: u64,
        description: String,
        files: Vec<CfModFile>,
    },
    CfRemoteIconLoaded {
        mod_id: u64,
        image: ColorImage,
    },
    CfUpdatesChecked {
        instance_id: String,
        updates: Vec<AvailableModUpdate>,
    },
    ManualDownloadsNeeded {
        instance_id: String,
        items: Vec<ManualDownloadItem>,
    },
    ManualMatchesFound {
        instance_id: String,
        matches: Vec<ManualMatchResult>,
    },
    ExportCandidatesLoaded(ExportScanCandidates),
    ExportReviewReady(Box<ExportReview>),
    ExportCompleted,
    ShareCodeCreated(Box<SharedPackInfo>),
    PublicPacksLoaded {
        packs: Vec<SharedPackInfo>,
        offset: u32,
    },
    PublicPackIconLoaded {
        code: String,
        image: ColorImage,
    },
    SharedPackUpdatesChecked(HashMap<String, SharedPackInfo>),
    ModpackPreviewReady {
        preview: Box<ModpackPreview>,
        share_code: Option<String>,
    },
    ModpackImported,
    ModpackUpdateDiffReady(Box<ModpackUpdateDiff>),
    ModpackUpdated,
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
                    WorkerCommand::CfFetchRemoteIcon { mod_id, url } => {
                        if let Ok(client) = state.build_curseforge_client() {
                            let tx = evt_tx.clone();
                            let ctx = egui_ctx.clone();
                            tokio::spawn(async move {
                                if let Ok(bytes) = client.fetch_icon_bytes(&url).await
                                    && let Some(image) = decode_icon_bytes(&bytes)
                                {
                                    let _ =
                                        tx.send(WorkerEvent::CfRemoteIconLoaded { mod_id, image });
                                    ctx.request_repaint();
                                }
                            });
                        }
                    }
                    WorkerCommand::FetchPublicPackIcon { code } => {
                        let share_url = state.settings.share_server_url.clone();
                        if let Ok(client) = ShareClient::new(&share_url) {
                            let tx = evt_tx.clone();
                            let ctx = egui_ctx.clone();
                            tokio::spawn(async move {
                                if let Ok(bytes) = client.fetch_pack_icon(&code).await
                                    && let Some(image) = decode_icon_bytes(&bytes)
                                {
                                    let _ =
                                        tx.send(WorkerEvent::PublicPackIconLoaded { code, image });
                                    ctx.request_repaint();
                                }
                            });
                        }
                    }
                    other => {
                        state
                            .handle_command(other, &evt_tx, &egui_ctx, &worker_cancel)
                            .await;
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
    // Session-only in-memory CurseForge discovery cache (NEVER written to disk).
    cf_hytale_game_id: Option<u64>,
    cf_categories: Vec<CfCategory>,
    cf_game_versions: Vec<String>,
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
            cf_hytale_game_id: None,
            cf_categories: Vec::new(),
            cf_game_versions: Vec::new(),
        }
    }

    fn build_curseforge_client(&self) -> hyxium_core::Result<CurseForgeClient> {
        let (_, maybe_key) = resolve_curseforge_api_key(&KeyringSecretStore)?;
        let Some(key) = maybe_key else {
            return Err(HyxiumError::CurseForgeKeyMissing);
        };
        CurseForgeClient::new(key)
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
        let mut modpack_origins = HashMap::new();
        let mut published_packs = HashMap::new();
        for inst in &instances {
            let dir = mgr.instance_dir(&inst.id);
            if let Ok(Some(origin)) = ModpackOrigin::load(&dir) {
                modpack_origins.insert(inst.id.clone(), origin);
            }
            if let Ok(Some(pub_rec)) = PublishedPackRecord::load(&dir) {
                published_packs.insert(inst.id.clone(), pub_rec);
            }
        }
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
        let key_source = curseforge_key_source(&KeyringSecretStore).unwrap_or(ApiKeySource::None);

        Self::emit(
            tx,
            ctx,
            WorkerEvent::StateUpdated(Box::new(StateSnapshot {
                app_data_dir: self.app_data_dir.clone(),
                settings: self.settings.clone(),
                instances,
                modpack_origins,
                published_packs,
                link_status,
                hytale_running,
                curseforge_key_source: key_source,
            })),
        );
    }

    async fn handle_command(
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
                game_version,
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
                match mgr.create_instance(
                    &name,
                    &notes,
                    game_version.as_deref(),
                    icon_src.as_deref(),
                ) {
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
                game_version,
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
                match mgr.update_instance(
                    &id,
                    &name,
                    &notes,
                    game_version.as_deref(),
                    icon_src.as_deref(),
                    clear_icon,
                ) {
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
            WorkerCommand::TestCurseForgeKey { key } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Testing CurseForge API key...".to_owned(),
                        progress: None,
                    },
                );
                let result = match CurseForgeClient::new(key) {
                    Ok(client) => match client.validate_key().await {
                        Ok(()) => (true, "API key is valid!".to_owned()),
                        Err(err) => (false, err.to_string()),
                    },
                    Err(err) => (false, err.to_string()),
                };
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::KeyTestResult {
                        ok: result.0,
                        message: result.1,
                    },
                );
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::SaveCurseForgeKey { key } => {
                match save_user_curseforge_api_key(&KeyringSecretStore, key) {
                    Ok(()) => {
                        self.cf_hytale_game_id = None;
                        self.cf_categories.clear();
                        self.cf_game_versions.clear();
                        Self::emit(tx, ctx, WorkerEvent::InfoBanner("Key saved.".to_owned()));
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
            }
            WorkerCommand::RemoveCurseForgeKey => {
                match remove_user_curseforge_api_key(&KeyringSecretStore) {
                    Ok(()) => {
                        self.cf_hytale_game_id = None;
                        self.cf_categories.clear();
                        self.cf_game_versions.clear();
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(
                                "Removed CurseForge API key from OS credential store.".to_owned(),
                            ),
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
            }
            WorkerCommand::CfLoadMetadata => {
                if let Ok(client) = self.build_curseforge_client() {
                    let _ = self.ensure_cf_metadata(&client, tx, ctx).await;
                }
            }
            WorkerCommand::CfInitAndSearch {
                search_text,
                category_id,
                game_version,
                sort_field,
                index,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Searching CurseForge for Hytale mods...".to_owned(),
                        progress: None,
                    },
                );
                match self.build_curseforge_client() {
                    Ok(client) => match self.ensure_cf_metadata(&client, tx, ctx).await {
                        Ok(game_id) => {
                            let query = CfSearchQuery {
                                game_id,
                                search_filter: search_text,
                                class_id: None,
                                category_id,
                                game_version,
                                sort_field,
                                index,
                                page_size: 20,
                            };
                            match client.search_mods(&query).await {
                                Ok(res) => {
                                    Self::emit(tx, ctx, WorkerEvent::CfSearchCompleted(res));
                                }
                                Err(err) => self.emit_cf_error(err, tx, ctx),
                            }
                        }
                        Err(err) => self.emit_cf_error(err, tx, ctx),
                    },
                    Err(err) => self.emit_cf_error(err, tx, ctx),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::CfLoadModDetails { mod_id } => match self.build_curseforge_client() {
                Ok(client) => {
                    let desc = client
                        .get_mod_description_text(mod_id)
                        .await
                        .unwrap_or_default();
                    match client.get_mod_files(mod_id).await {
                        Ok(files) => {
                            Self::emit(
                                tx,
                                ctx,
                                WorkerEvent::CfModDetailsLoaded {
                                    mod_id,
                                    description: desc,
                                    files,
                                },
                            );
                        }
                        Err(err) => self.emit_cf_error(err, tx, ctx),
                    }
                }
                Err(err) => self.emit_cf_error(err, tx, ctx),
            },
            WorkerCommand::CfInstallMod {
                instance_id,
                project_id,
                file_id,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Installing mod and required dependencies from CurseForge..."
                            .to_owned(),
                        progress: Some(0.45),
                    },
                );
                if self.settings.active_instance_id.as_deref() == Some(instance_id.as_str())
                    && let Ok(Some(running)) = NativePlatform.is_hytale_running()
                {
                    Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::ErrorBanner(HyxiumError::HytaleRunning(running).to_string()),
                    );
                    Self::emit(tx, ctx, WorkerEvent::Idle);
                    return;
                }

                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                let preferred_game_version = mgr
                    .get_instance(&instance_id)
                    .ok()
                    .and_then(|meta| meta.game_version);
                match self.build_curseforge_client() {
                    Ok(client) => {
                        match install_mod_with_dependencies(
                            &client,
                            &inst_dir,
                            project_id,
                            file_id,
                            preferred_game_version.as_deref(),
                        )
                        .await
                        {
                            Ok(summary) => {
                                if !summary.installed_files.is_empty() {
                                    Self::emit(
                                        tx,
                                        ctx,
                                        WorkerEvent::InfoBanner(format!(
                                            "Installed {} mod(s): {}",
                                            summary.installed_files.len(),
                                            summary.installed_files.join(", ")
                                        )),
                                    );
                                } else if !summary.skipped_already_installed.is_empty()
                                    && summary.manual_downloads.is_empty()
                                {
                                    Self::emit(
                                        tx,
                                        ctx,
                                        WorkerEvent::InfoBanner(
                                            "Mod is already installed in this instance.".to_owned(),
                                        ),
                                    );
                                }
                                if !summary.manual_downloads.is_empty() {
                                    Self::emit(
                                        tx,
                                        ctx,
                                        WorkerEvent::ManualDownloadsNeeded {
                                            instance_id: instance_id.clone(),
                                            items: summary.manual_downloads,
                                        },
                                    );
                                }
                            }
                            Err(err) => self.emit_cf_error(err, tx, ctx),
                        }
                    }
                    Err(err) => self.emit_cf_error(err, tx, ctx),
                }
                self.emit_instance_content(&instance_id, tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::CfCheckUpdates { instance_id } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Checking CurseForge for mod updates...".to_owned(),
                        progress: None,
                    },
                );
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                let preferred_game_version = mgr
                    .get_instance(&instance_id)
                    .ok()
                    .and_then(|meta| meta.game_version);
                match self.build_curseforge_client() {
                    Ok(client) => match check_instance_updates(
                        &client,
                        &inst_dir,
                        preferred_game_version.as_deref(),
                    )
                    .await
                    {
                        Ok(updates) => {
                            let count = updates.len();
                            Self::emit(
                                tx,
                                ctx,
                                WorkerEvent::CfUpdatesChecked {
                                    instance_id,
                                    updates,
                                },
                            );
                            if count == 0 {
                                Self::emit(
                                    tx,
                                    ctx,
                                    WorkerEvent::InfoBanner(
                                        "All tracked CurseForge mods are up to date.".to_owned(),
                                    ),
                                );
                            }
                        }
                        Err(err) => self.emit_cf_error(err, tx, ctx),
                    },
                    Err(err) => self.emit_cf_error(err, tx, ctx),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::CfApplyUpdates {
                instance_id,
                updates,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Updating {} mod(s)...", updates.len()),
                        progress: Some(0.5),
                    },
                );
                if self.settings.active_instance_id.as_deref() == Some(instance_id.as_str())
                    && let Ok(Some(running)) = NativePlatform.is_hytale_running()
                {
                    Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::ErrorBanner(HyxiumError::HytaleRunning(running).to_string()),
                    );
                    Self::emit(tx, ctx, WorkerEvent::Idle);
                    return;
                }
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                match self.build_curseforge_client() {
                    Ok(client) => {
                        match apply_mod_updates(&client, &inst_dir, &updates, &NativePlatform).await
                        {
                            Ok(summary) => {
                                if !summary.installed_files.is_empty() {
                                    Self::emit(
                                        tx,
                                        ctx,
                                        WorkerEvent::InfoBanner(format!(
                                            "Updated {} mod(s): {}",
                                            summary.installed_files.len(),
                                            summary.installed_files.join(", ")
                                        )),
                                    );
                                }
                                if !summary.manual_downloads.is_empty() {
                                    Self::emit(
                                        tx,
                                        ctx,
                                        WorkerEvent::ManualDownloadsNeeded {
                                            instance_id: instance_id.clone(),
                                            items: summary.manual_downloads,
                                        },
                                    );
                                }
                                // Refresh remaining updates list cleanly.
                                let preferred_game_version = mgr
                                    .get_instance(&instance_id)
                                    .ok()
                                    .and_then(|meta| meta.game_version);
                                if let Ok(remaining) = check_instance_updates(
                                    &client,
                                    &inst_dir,
                                    preferred_game_version.as_deref(),
                                )
                                .await
                                {
                                    Self::emit(
                                        tx,
                                        ctx,
                                        WorkerEvent::CfUpdatesChecked {
                                            instance_id: instance_id.clone(),
                                            updates: remaining,
                                        },
                                    );
                                }
                            }
                            Err(err) => self.emit_cf_error(err, tx, ctx),
                        }
                    }
                    Err(err) => self.emit_cf_error(err, tx, ctx),
                }
                self.emit_instance_content(&instance_id, tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::ScanManualDownloads {
                instance_id,
                watch_dir,
                pending,
            } => {
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                match scan_folder_for_manual_matches(&watch_dir, &pending, &inst_dir) {
                    Ok(matches) if !matches.is_empty() => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::ManualMatchesFound {
                                instance_id: instance_id.clone(),
                                matches,
                            },
                        );
                        self.emit_instance_content(&instance_id, tx, ctx);
                    }
                    Ok(_) => {}
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
            }
            WorkerCommand::ImportManualFile {
                instance_id,
                item,
                picked_file,
            } => {
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                match import_manual_file_for_item(&picked_file, &item, &inst_dir) {
                    Ok(matched) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::ManualMatchesFound {
                                instance_id: instance_id.clone(),
                                matches: vec![matched],
                            },
                        );
                        self.emit_instance_content(&instance_id, tx, ctx);
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
            }
            WorkerCommand::ScanExportCandidates { instance_id } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Scanning instance mods, configs, and worlds for export..."
                            .to_owned(),
                        progress: None,
                    },
                );
                let mgr = self.manager_or_fallback();
                match mgr.get_instance(&instance_id) {
                    Ok(meta) => {
                        let inst_dir = mgr.instance_dir(&instance_id);
                        match scan_instance_for_export(&inst_dir, &meta) {
                            Ok(candidates) => {
                                Self::emit(
                                    tx,
                                    ctx,
                                    WorkerEvent::ExportCandidatesLoaded(candidates),
                                );
                            }
                            Err(err) => {
                                Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                            }
                        }
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::PrepareExportReview {
                instance_id,
                request,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Scanning selected configs for secrets and personal data..."
                            .to_owned(),
                        progress: Some(0.5),
                    },
                );
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                match prepare_export_review(&inst_dir, &request) {
                    Ok(review) => {
                        Self::emit(tx, ctx, WorkerEvent::ExportReviewReady(Box::new(review)));
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::ExecuteZipExport {
                instance_id,
                review,
                icon_src,
                resolutions,
                output_zip,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Exporting modpack .zip archive...".to_owned(),
                        progress: Some(0.6),
                    },
                );
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                match execute_zip_export(
                    &inst_dir,
                    &review,
                    icon_src.as_deref(),
                    &resolutions,
                    &output_zip,
                ) {
                    Ok(summary) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!(
                                "Exported modpack to {} ({} CurseForge refs, {} bundled mods, {} configs, {} redacted).",
                                redact_home_path(&summary.output_path),
                                summary.curseforge_mod_count,
                                summary.bundled_local_mod_count,
                                summary.override_file_count,
                                summary.redacted_finding_count
                            )),
                        );
                        Self::emit(tx, ctx, WorkerEvent::ExportCompleted);
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::UploadShareCode {
                instance_id,
                review,
                icon_src,
                resolutions,
                keep,
                is_public,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Uploading config-only pack to share server...".to_owned(),
                        progress: Some(0.55),
                    },
                );
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                let share_url = self.settings.share_server_url.clone();
                match build_share_server_zip_bytes(
                    &inst_dir,
                    &review,
                    icon_src.as_deref(),
                    &resolutions,
                ) {
                    Ok(zip_bytes) => match ShareClient::new(&share_url) {
                        Ok(client) => match client.upload_pack(zip_bytes, keep, is_public).await {
                            Ok(created) => {
                                if let Err(err) = save_pack_owner_key(
                                    &KeyringSecretStore,
                                    &created.pack.code,
                                    created.owner_key,
                                ) {
                                    warn!("Could not store owner key in keyring: {}", err);
                                }
                                let pub_rec = PublishedPackRecord {
                                    code: created.pack.code.clone(),
                                    pack_id: created.pack.pack_id.clone(),
                                    version: created.pack.version.clone(),
                                    is_public: created.pack.is_public,
                                };
                                let _ = pub_rec.save(&inst_dir);
                                let action_verb = if created.pack.is_public {
                                    "Published modpack"
                                } else {
                                    "Created share code"
                                };
                                Self::emit(
                                    tx,
                                    ctx,
                                    WorkerEvent::InfoBanner(format!(
                                        "{action_verb} '{}' (owner key saved in OS credential store).",
                                        created.pack.code
                                    )),
                                );
                                Self::emit(
                                    tx,
                                    ctx,
                                    WorkerEvent::ShareCodeCreated(Box::new(created.pack)),
                                );
                                self.emit_snapshot(tx, ctx);
                            }
                            Err(err) => {
                                Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                            }
                        },
                        Err(err) => {
                            Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                        }
                    },
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::FetchShareCodePreview { code } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Fetching modpack for share code '{code}'..."),
                        progress: None,
                    },
                );
                let share_url = self.settings.share_server_url.clone();
                match normalize_share_code(&code) {
                    Ok(norm_code) => match ShareClient::new(&share_url) {
                        Ok(client) => {
                            let dest = self
                                .app_data_dir
                                .join("tmp")
                                .join(format!("share-{norm_code}.zip"));
                            match client.download_pack_zip(&norm_code, &dest).await {
                                Ok(zip_path) => {
                                    let has_key = curseforge_key_source(&KeyringSecretStore)
                                        .map(|s| s.has_key())
                                        .unwrap_or(false);
                                    match preview_modpack_zip(&zip_path, has_key) {
                                        Ok(preview) => {
                                            Self::emit(
                                                tx,
                                                ctx,
                                                WorkerEvent::ModpackPreviewReady {
                                                    preview: Box::new(preview),
                                                    share_code: Some(norm_code),
                                                },
                                            );
                                        }
                                        Err(err) => {
                                            Self::emit(
                                                tx,
                                                ctx,
                                                WorkerEvent::ErrorBanner(err.to_string()),
                                            );
                                        }
                                    }
                                }
                                Err(err) => {
                                    Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                                }
                            }
                        }
                        Err(err) => {
                            Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                        }
                    },
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::PreviewModpackZip { zip_path } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Validating and inspecting modpack .zip...".to_owned(),
                        progress: None,
                    },
                );
                let has_key = curseforge_key_source(&KeyringSecretStore)
                    .map(|s| s.has_key())
                    .unwrap_or(false);
                match preview_modpack_zip(&zip_path, has_key) {
                    Ok(preview) => {
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::ModpackPreviewReady {
                                preview: Box::new(preview),
                                share_code: None,
                            },
                        );
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::ImportModpackZip {
                zip_path,
                new_instance_name,
                share_code,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!(
                            "Importing modpack into new instance '{new_instance_name}'..."
                        ),
                        progress: Some(0.45),
                    },
                );
                let mgr = self.manager_or_fallback();
                let cf_client = self.build_curseforge_client().ok();
                match import_modpack_zip_with_share_code(
                    &mgr,
                    &zip_path,
                    &new_instance_name,
                    cf_client.as_ref(),
                    Some(cancel_flag),
                    share_code.as_deref(),
                )
                .await
                {
                    Ok(report) => {
                        let manual_count = report.manual_downloads.len();
                        let msg = if manual_count > 0 {
                            format!(
                                "Imported '{}' ({} CurseForge, {} bundled, {} overrides). {} mod(s) need manual download.",
                                report.instance.name,
                                report.installed_cf_mods.len(),
                                report.installed_bundled_mods.len(),
                                report.extracted_override_files,
                                manual_count
                            )
                        } else {
                            format!(
                                "Imported '{}' ({} CurseForge, {} bundled, {} overrides).",
                                report.instance.name,
                                report.installed_cf_mods.len(),
                                report.installed_bundled_mods.len(),
                                report.extracted_override_files
                            )
                        };
                        Self::emit(tx, ctx, WorkerEvent::InfoBanner(msg));
                        if !report.manual_downloads.is_empty() {
                            Self::emit(
                                tx,
                                ctx,
                                WorkerEvent::ManualDownloadsNeeded {
                                    instance_id: report.instance.id.clone(),
                                    items: report.manual_downloads.clone(),
                                },
                            );
                        }
                        Self::emit(tx, ctx, WorkerEvent::ModpackImported);
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::PreviewModpackUpdate {
                instance_id,
                zip_path,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Computing safe modpack update diff...".to_owned(),
                        progress: None,
                    },
                );
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                let has_key = curseforge_key_source(&KeyringSecretStore)
                    .map(|s| s.has_key())
                    .unwrap_or(false);
                match preview_modpack_update(&inst_dir, &instance_id, &zip_path, has_key) {
                    Ok(diff) => {
                        Self::emit(tx, ctx, WorkerEvent::ModpackUpdateDiffReady(Box::new(diff)));
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::ApplyModpackUpdate {
                instance_id,
                zip_path,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Applying safe modpack update (backing up changed configs, keeping Saves & user mods)..."
                            .to_owned(),
                        progress: Some(0.5),
                    },
                );
                let mgr = self.manager_or_fallback();
                let cf_client = self.build_curseforge_client().ok();
                match apply_modpack_update(
                    &mgr,
                    &instance_id,
                    self.settings.active_instance_id.as_deref(),
                    &zip_path,
                    cf_client.as_ref(),
                    Some(cancel_flag),
                )
                .await
                {
                    Ok(report) => {
                        let backup_note = report
                            .backup_dir
                            .as_ref()
                            .map(|p| {
                                format!(
                                    " Backed up {} config(s) to {}.",
                                    report.backed_up_configs.len(),
                                    redact_home_path(p)
                                )
                            })
                            .unwrap_or_default();
                        Self::emit(
                            tx,
                            ctx,
                            WorkerEvent::InfoBanner(format!(
                                "Updated modpack {} → {} (+{} installed/updated, -{} removed, {} user mods kept).{}",
                                report.from_version,
                                report.to_version,
                                report.added_or_updated_mods.len(),
                                report.removed_mods.len(),
                                report.preserved_user_mods.len(),
                                backup_note
                            )),
                        );
                        if !report.manual_downloads.is_empty() {
                            Self::emit(
                                tx,
                                ctx,
                                WorkerEvent::ManualDownloadsNeeded {
                                    instance_id: instance_id.clone(),
                                    items: report.manual_downloads.clone(),
                                },
                            );
                        }
                        Self::emit(tx, ctx, WorkerEvent::ModpackUpdated);
                        self.emit_instance_content(&instance_id, tx, ctx);
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                self.emit_snapshot(tx, ctx);
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::UpdatePublishedPack {
                instance_id,
                code,
                review,
                icon_src,
                resolutions,
                keep,
                is_public,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Publishing new version for '{code}'..."),
                        progress: Some(0.55),
                    },
                );
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                let share_url = self.settings.share_server_url.clone();
                match get_pack_owner_key(&KeyringSecretStore, &code) {
                    Ok(Some(owner_key)) => match build_share_server_zip_bytes(
                        &inst_dir,
                        &review,
                        icon_src.as_deref(),
                        &resolutions,
                    ) {
                        Ok(zip_bytes) => match ShareClient::new(&share_url) {
                            Ok(client) => match client
                                .update_pack(&code, &owner_key, zip_bytes, keep, is_public)
                                .await
                            {
                                Ok(updated) => {
                                    let pub_rec = PublishedPackRecord {
                                        code: updated.code.clone(),
                                        pack_id: updated.pack_id.clone(),
                                        version: updated.version.clone(),
                                        is_public: updated.is_public,
                                    };
                                    let _ = pub_rec.save(&inst_dir);
                                    Self::emit(
                                        tx,
                                        ctx,
                                        WorkerEvent::InfoBanner(format!(
                                            "Published v{} for share code '{}'.",
                                            updated.version, updated.code
                                        )),
                                    );
                                    Self::emit(
                                        tx,
                                        ctx,
                                        WorkerEvent::ShareCodeCreated(Box::new(updated)),
                                    );
                                    self.emit_snapshot(tx, ctx);
                                }
                                Err(err) => {
                                    Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                                }
                            },
                            Err(err) => {
                                Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                            }
                        },
                        Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                    },
                    Ok(None) => Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::ErrorBanner(format!(
                            "Owner key for '{code}' was not found in your OS credential store. Only the original publisher can update it."
                        )),
                    ),
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::DeletePublishedPack { instance_id, code } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Deleting published pack '{code}' from share server..."),
                        progress: None,
                    },
                );
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                let share_url = self.settings.share_server_url.clone();
                match get_pack_owner_key(&KeyringSecretStore, &code) {
                    Ok(Some(owner_key)) => match ShareClient::new(&share_url) {
                        Ok(client) => match client.delete_pack(&code, &owner_key).await {
                            Ok(()) => {
                                let _ = remove_pack_owner_key(&KeyringSecretStore, &code);
                                let _ = PublishedPackRecord::remove(&inst_dir);
                                Self::emit(
                                    tx,
                                    ctx,
                                    WorkerEvent::InfoBanner(format!(
                                        "Deleted shared pack '{code}' from the share server."
                                    )),
                                );
                                self.emit_snapshot(tx, ctx);
                            }
                            Err(err) => {
                                Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                            }
                        },
                        Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                    },
                    Ok(None) => Self::emit(
                        tx,
                        ctx,
                        WorkerEvent::ErrorBanner(format!(
                            "Owner key for '{code}' was not found in your OS credential store."
                        )),
                    ),
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::ListPublicPacks {
                query,
                game_version,
                sort_by_downloads,
                offset,
            } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Loading public modpacks from share server...".to_owned(),
                        progress: None,
                    },
                );
                let share_url = self.settings.share_server_url.clone();
                match ShareClient::new(&share_url) {
                    Ok(client) => match client
                        .list_public_packs(
                            Some(&query),
                            game_version.as_deref(),
                            sort_by_downloads,
                            20,
                            offset,
                        )
                        .await
                    {
                        Ok(packs) => {
                            Self::emit(tx, ctx, WorkerEvent::PublicPacksLoaded { packs, offset });
                        }
                        Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                    },
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::CheckSharedPackUpdates => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: "Checking share server for modpack updates...".to_owned(),
                        progress: None,
                    },
                );
                let mgr = self.manager_or_fallback();
                let share_url = self.settings.share_server_url.clone();
                match ShareClient::new(&share_url) {
                    Ok(client) => {
                        let instances = mgr.list_instances().unwrap_or_default();
                        let mut available = HashMap::new();
                        let mut checked_any = false;
                        for inst in instances {
                            let dir = mgr.instance_dir(&inst.id);
                            if let Ok(Some(origin)) = ModpackOrigin::load(&dir)
                                && let Some(ref code) = origin.share_code
                            {
                                checked_any = true;
                                if let Ok(remote) = client.get_pack_info(code).await
                                    && remote.version != origin.installed_version
                                {
                                    available.insert(inst.id, remote);
                                }
                            }
                        }
                        let count = available.len();
                        Self::emit(tx, ctx, WorkerEvent::SharedPackUpdatesChecked(available));
                        if !checked_any {
                            Self::emit(
                                tx,
                                ctx,
                                WorkerEvent::InfoBanner(
                                    "No instances imported via Share Code or Public Browser yet."
                                        .to_owned(),
                                ),
                            );
                        } else if count == 0 {
                            Self::emit(
                                tx,
                                ctx,
                                WorkerEvent::InfoBanner(
                                    "All shared modpack instances are up to date.".to_owned(),
                                ),
                            );
                        }
                    }
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::PreviewSharedPackUpdate { instance_id, code } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Downloading update for '{code}' to compute diff..."),
                        progress: Some(0.4),
                    },
                );
                let mgr = self.manager_or_fallback();
                let inst_dir = mgr.instance_dir(&instance_id);
                let share_url = self.settings.share_server_url.clone();
                match normalize_share_code(&code) {
                    Ok(norm_code) => match ShareClient::new(&share_url) {
                        Ok(client) => {
                            let dest = self
                                .app_data_dir
                                .join("tmp")
                                .join(format!("update-{norm_code}.zip"));
                            match client.download_pack_zip(&norm_code, &dest).await {
                                Ok(zip_path) => {
                                    let has_key = curseforge_key_source(&KeyringSecretStore)
                                        .map(|s| s.has_key())
                                        .unwrap_or(false);
                                    match preview_modpack_update(
                                        &inst_dir,
                                        &instance_id,
                                        &zip_path,
                                        has_key,
                                    ) {
                                        Ok(diff) => {
                                            Self::emit(
                                                tx,
                                                ctx,
                                                WorkerEvent::ModpackUpdateDiffReady(Box::new(diff)),
                                            );
                                        }
                                        Err(err) => {
                                            Self::emit(
                                                tx,
                                                ctx,
                                                WorkerEvent::ErrorBanner(err.to_string()),
                                            );
                                        }
                                    }
                                }
                                Err(err) => {
                                    Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
                                }
                            }
                        }
                        Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                    },
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::ReportSharedPack { code, reason } => {
                Self::emit(
                    tx,
                    ctx,
                    WorkerEvent::Busy {
                        label: format!("Submitting report for '{code}'..."),
                        progress: None,
                    },
                );
                let share_url = self.settings.share_server_url.clone();
                match ShareClient::new(&share_url) {
                    Ok(client) => match client.report_pack(&code, &reason).await {
                        Ok(()) => {
                            Self::emit(
                                tx,
                                ctx,
                                WorkerEvent::InfoBanner(
                                    "Report submitted. Thank you for helping keep the modpack browser safe."
                                        .to_owned(),
                                ),
                            );
                        }
                        Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                    },
                    Err(err) => Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string())),
                }
                Self::emit(tx, ctx, WorkerEvent::Idle);
            }
            WorkerCommand::LoadInstanceIcon { .. }
            | WorkerCommand::CfFetchRemoteIcon { .. }
            | WorkerCommand::FetchPublicPackIcon { .. } => {}
        }
    }

    async fn ensure_cf_metadata(
        &mut self,
        client: &CurseForgeClient,
        tx: &mpsc::UnboundedSender<WorkerEvent>,
        ctx: &egui::Context,
    ) -> hyxium_core::Result<u64> {
        if let Some(gid) = self.cf_hytale_game_id {
            return Ok(gid);
        }
        let gid = client.discover_hytale_game_id().await?;
        self.cf_hytale_game_id = Some(gid);
        if let Ok(cats) = client.list_categories(gid).await {
            self.cf_categories = cats;
        }
        if let Ok(versions) = client.list_game_versions(gid).await {
            self.cf_game_versions = versions;
        }
        Self::emit(
            tx,
            ctx,
            WorkerEvent::CfMetadataLoaded {
                game_id: gid,
                categories: self.cf_categories.clone(),
                game_versions: self.cf_game_versions.clone(),
            },
        );
        Ok(gid)
    }

    fn emit_cf_error(
        &self,
        err: HyxiumError,
        tx: &mpsc::UnboundedSender<WorkerEvent>,
        ctx: &egui::Context,
    ) {
        if matches!(err, HyxiumError::CurseForgeKeyRejected) {
            Self::emit(tx, ctx, WorkerEvent::CfKeyRejected);
        }
        Self::emit(tx, ctx, WorkerEvent::ErrorBanner(err.to_string()));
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
    decode_icon_bytes(&bytes)
}

fn decode_icon_bytes(bytes: &[u8]) -> Option<ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let resized = img.thumbnail(128, 128).to_rgba8();
    let (w, h) = resized.dimensions();
    Some(ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        resized.as_raw(),
    ))
}
