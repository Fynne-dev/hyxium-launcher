use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{
    Align, Button, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke,
    TextureHandle, TextureOptions, Vec2,
};
use hyxium_core::{
    ApiKeySource, AppSettings, AvailableModUpdate, CURSEFORGE_CONSOLE_URL, InstanceMeta,
    InstanceModsReport, LinkKind, LinkStatus, ManualDownloadItem, ModpackOrigin, ModpackPreview,
    ModpackUpdateDiff, PublishedPackRecord, RecoveryReport, SharedPackInfo, WorldInfo,
    default_downloads_dir, redact_home_path,
};
use secrecy::SecretString;

use crate::curseforge_ui::{
    CfBrowseAction, CfBrowseState, KeySetupAction, ManualWindowAction, render_curseforge_browser,
    render_key_setup_screen, render_manual_download_window, render_updates_banner,
};
use crate::icon::crystal_color_image;
use crate::modpacks_ui::{
    ExportMode, ExportWizardAction, ExportWizardState, ModpacksSubTab, ModpacksUiAction,
    PublicBrowserState, render_export_wizard_window, render_modpacks_section,
};
use crate::mods_ui::{ModsUiAction, render_mods_panel};
use crate::theme::{
    ACCENT_CRYSTAL, ACCENT_DANGER, ACCENT_PLAY, ACCENT_WARNING, BG_CARD, BG_CARD_ACTIVE,
    BG_PRIMARY, BG_SIDEBAR, BORDER_SUBTLE, TEXT_MUTED,
};
use crate::worker::{BackgroundWorker, StateSnapshot, WorkerCommand, WorkerEvent};
use crate::worlds_ui::{WorldsUiAction, render_worlds_panel};

const INFO_BANNER_DURATION: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavSection {
    Instances,
    Mods,
    Modpacks,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstanceTab {
    Mods,
    Worlds,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModsSubTab {
    Installed,
    BrowseCurseForge,
}

struct ManualDownloadState {
    instance_id: String,
    instance_name: String,
    pending: Vec<ManualDownloadItem>,
    completed_names: Vec<String>,
    watch_enabled: bool,
    watch_dir: PathBuf,
    last_scan: Option<Instant>,
}

#[derive(Debug, Clone)]
enum ModalDialog {
    CreateInstance {
        name: String,
        notes: String,
        game_version: String,
        icon_src: Option<PathBuf>,
    },
    DuplicateInstance {
        source_id: String,
        source_name: String,
        new_name: String,
    },
    ConfirmDelete {
        id: String,
        name: String,
    },
    ConfirmRemoveMod {
        instance_id: String,
        file_name: String,
        display_name: String,
    },
    ConfirmRestoreOriginal,
    ShareInstance {
        instance_id: String,
        instance_name: String,
        game_version: Option<String>,
    },
    ShareCodeCreated {
        pack: Box<SharedPackInfo>,
    },
    ReportPack {
        code: String,
        name: String,
        reason: String,
    },
    ConfirmDeletePublished {
        instance_id: String,
        code: String,
        name: String,
    },
}

struct InstanceSettingsDraft {
    instance_id: String,
    name: String,
    notes: String,
    game_version: String,
    new_icon_src: Option<PathBuf>,
    clear_icon: bool,
}

pub struct HyxiumApp {
    worker: BackgroundWorker,
    section: NavSection,
    selected_instance_id: Option<String>,
    instance_tab: InstanceTab,

    // Live state snapshot from worker
    app_data_dir: PathBuf,
    settings: AppSettings,
    instances: Vec<InstanceMeta>,
    modpack_origins: HashMap<String, ModpackOrigin>,
    published_packs: HashMap<String, PublishedPackRecord>,
    link_status: Option<LinkStatus>,
    hytale_running: Option<String>,
    curseforge_key_source: ApiKeySource,

    // Settings form drafts
    settings_hytale_dir_input: String,
    settings_launcher_path_input: String,
    settings_share_url_input: String,
    settings_dirty: bool,
    show_diagnostics: bool,
    settings_editing_cf_key: bool,
    cf_key_input: String,
    cf_key_test_feedback: Option<(bool, String)>,
    cf_key_rejected: bool,
    cf_setup_skipped: bool,

    // Instance editing draft & Phase 2/3 mod/world/CurseForge state
    instance_draft: Option<InstanceSettingsDraft>,
    search_query: String,
    mods_section_instance_id: Option<String>,
    mods_sub_tab: ModsSubTab,
    instance_mods: HashMap<String, InstanceModsReport>,
    instance_worlds: HashMap<String, Vec<WorldInfo>>,
    instance_updates: HashMap<String, Vec<AvailableModUpdate>>,
    mods_filter: String,
    worlds_filter: String,
    selected_world: Option<String>,
    cf_browse: CfBrowseState,
    cf_metadata_requested: bool,
    cf_remote_icons: HashMap<u64, TextureHandle>,
    cf_requested_icons: HashSet<u64>,
    manual_download: Option<ManualDownloadState>,

    // Phase 4–6 Modpacks, Share Codes & Public Browser state
    export_wizard: Option<ExportWizardState>,
    modpacks_sub_tab: ModpacksSubTab,
    public_browser: PublicBrowserState,
    public_pack_icons: HashMap<String, TextureHandle>,
    requested_public_icons: HashSet<String>,
    available_pack_updates: HashMap<String, SharedPackInfo>,
    share_code_input: String,
    import_share_code: Option<String>,
    import_preview: Option<ModpackPreview>,
    import_instance_name: String,
    update_diff: Option<ModpackUpdateDiff>,

    // Banners, busy state & dialogs
    busy_label: Option<String>,
    busy_progress: Option<f32>,
    info_banner: Option<(String, Instant)>,
    error_banner: Option<String>,
    recovery_banner: Option<RecoveryReport>,
    modal: Option<ModalDialog>,

    // In-memory textures (header crystal + per-instance icons loaded asynchronously)
    brand_icon_tex: Option<TextureHandle>,
    instance_textures: HashMap<String, TextureHandle>,
    requested_icon_loads: HashSet<String>,
}

impl HyxiumApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        app_data_dir: PathBuf,
        override_hytale_dir: Option<PathBuf>,
    ) -> Result<Self, String> {
        crate::theme::apply_dark_theme(&cc.egui_ctx);
        crate::fonts::configure_fonts(&cc.egui_ctx);
        egui_extras::install_image_loaders(&cc.egui_ctx);

        let brand_img = crystal_color_image(64, [138, 108, 255]);
        let brand_icon_tex = Some(cc.egui_ctx.load_texture(
            "hyxium_brand_crystal",
            brand_img,
            TextureOptions::LINEAR,
        ));

        let worker = BackgroundWorker::spawn(
            app_data_dir.clone(),
            override_hytale_dir,
            cc.egui_ctx.clone(),
        )?;
        worker.send(WorkerCommand::Bootstrap);

        Ok(Self {
            worker,
            section: NavSection::Instances,
            selected_instance_id: None,
            instance_tab: InstanceTab::Settings,
            app_data_dir,
            settings: AppSettings::default(),
            instances: Vec::new(),
            modpack_origins: HashMap::new(),
            published_packs: HashMap::new(),
            link_status: None,
            hytale_running: None,
            curseforge_key_source: ApiKeySource::None,
            settings_hytale_dir_input: String::new(),
            settings_launcher_path_input: String::new(),
            settings_share_url_input: "http://127.0.0.1:8080".to_owned(),
            settings_dirty: false,
            show_diagnostics: false,
            settings_editing_cf_key: false,
            cf_key_input: String::new(),
            cf_key_test_feedback: None,
            cf_key_rejected: false,
            cf_setup_skipped: false,
            instance_draft: None,
            search_query: String::new(),
            mods_section_instance_id: None,
            mods_sub_tab: ModsSubTab::Installed,
            instance_mods: HashMap::new(),
            instance_worlds: HashMap::new(),
            instance_updates: HashMap::new(),
            mods_filter: String::new(),
            worlds_filter: String::new(),
            selected_world: None,
            cf_browse: CfBrowseState::default(),
            cf_metadata_requested: false,
            cf_remote_icons: HashMap::new(),
            cf_requested_icons: HashSet::new(),
            manual_download: None,
            export_wizard: None,
            modpacks_sub_tab: ModpacksSubTab::PublicBrowser,
            public_browser: PublicBrowserState::default(),
            public_pack_icons: HashMap::new(),
            requested_public_icons: HashSet::new(),
            available_pack_updates: HashMap::new(),
            share_code_input: String::new(),
            import_share_code: None,
            import_preview: None,
            import_instance_name: String::new(),
            update_diff: None,
            busy_label: Some("Starting Hyxium Launcher...".to_owned()),
            busy_progress: None,
            info_banner: None,
            error_banner: None,
            recovery_banner: None,
            modal: None,
            brand_icon_tex,
            instance_textures: HashMap::new(),
            requested_icon_loads: HashSet::new(),
        })
    }

    fn drain_worker_events(&mut self, ctx: &egui::Context) {
        for event in self.worker.poll_events() {
            match event {
                WorkerEvent::Busy { label, progress } => {
                    self.busy_label = Some(label);
                    self.busy_progress = progress;
                }
                WorkerEvent::Idle => {
                    self.busy_label = None;
                    self.busy_progress = None;
                }
                WorkerEvent::StateUpdated(snapshot) => {
                    self.apply_snapshot(*snapshot, ctx);
                }
                WorkerEvent::RecoveryCompleted(report) => {
                    self.recovery_banner = Some(report);
                }
                WorkerEvent::InfoBanner(msg) => {
                    self.set_info_banner(msg);
                    self.error_banner = None;
                }
                WorkerEvent::ErrorBanner(msg) => {
                    self.error_banner = Some(msg);
                }
                WorkerEvent::IconLoaded { instance_id, image } => {
                    let tex = ctx.load_texture(
                        format!("instance_icon_{instance_id}"),
                        image,
                        TextureOptions::LINEAR,
                    );
                    self.instance_textures.insert(instance_id, tex);
                }
                WorkerEvent::InstanceContentLoaded {
                    instance_id,
                    mods,
                    worlds,
                } => {
                    self.instance_mods.insert(instance_id.clone(), mods);
                    self.instance_worlds.insert(instance_id, worlds);
                }
                WorkerEvent::KeyTestResult { ok, message } => {
                    self.cf_key_test_feedback = Some((ok, message));
                    if ok {
                        self.cf_key_rejected = false;
                    }
                }
                WorkerEvent::CfKeyRejected => {
                    self.cf_key_rejected = true;
                    self.cf_setup_skipped = false;
                }
                WorkerEvent::CfMetadataLoaded {
                    game_id,
                    categories,
                    game_versions,
                } => {
                    self.cf_browse.game_id = Some(game_id);
                    self.cf_browse.categories = categories;
                    self.cf_browse.game_versions = game_versions;
                }
                WorkerEvent::CfSearchCompleted(result) => {
                    self.cf_key_rejected = false;
                    self.cf_browse.has_searched = true;
                    self.cf_browse.pagination = result.pagination;
                    // Queue in-memory async icon downloads (never written to disk).
                    for cf_mod in &result.mods {
                        if !self.cf_requested_icons.contains(&cf_mod.id)
                            && let Some(url) = cf_mod.logo_url()
                        {
                            self.cf_requested_icons.insert(cf_mod.id);
                            self.worker.send(WorkerCommand::CfFetchRemoteIcon {
                                mod_id: cf_mod.id,
                                url: url.to_owned(),
                            });
                        }
                    }
                    self.cf_browse.results = result.mods;
                }
                WorkerEvent::CfModDetailsLoaded {
                    mod_id,
                    description,
                    files,
                } => {
                    if self
                        .cf_browse
                        .selected_mod
                        .as_ref()
                        .is_some_and(|m| m.id == mod_id)
                    {
                        self.cf_browse.selected_mod_description = Some(description);
                        self.cf_browse.selected_mod_files = files;
                        self.cf_browse.loading_details = false;
                    }
                }
                WorkerEvent::CfRemoteIconLoaded { mod_id, image } => {
                    let tex = ctx.load_texture(
                        format!("cf_remote_icon_{mod_id}"),
                        image,
                        TextureOptions::LINEAR,
                    );
                    self.cf_remote_icons.insert(mod_id, tex);
                }
                WorkerEvent::CfUpdatesChecked {
                    instance_id,
                    updates,
                } => {
                    self.instance_updates.insert(instance_id, updates);
                }
                WorkerEvent::ManualDownloadsNeeded { instance_id, items } => {
                    self.open_manual_download_window(instance_id, items);
                }
                WorkerEvent::ManualMatchesFound {
                    instance_id,
                    matches,
                } => {
                    if let Some(ref mut md) = self.manual_download
                        && md.instance_id == instance_id
                    {
                        for m in &matches {
                            md.pending.retain(|p| {
                                !(p.project_id == m.project_id && p.file_id == m.file_id)
                            });
                            md.completed_names.push(m.installed_file_name.clone());
                        }
                    }
                    let names: Vec<String> = matches
                        .iter()
                        .map(|m| m.installed_file_name.clone())
                        .collect();
                    self.set_info_banner(format!(
                        "Matched & installed {} manual download(s): {}",
                        names.len(),
                        names.join(", ")
                    ));
                }
                WorkerEvent::ExportCandidatesLoaded(candidates) => {
                    if let Some(ref mut wizard) = self.export_wizard
                        && wizard.instance_id == candidates.instance_id
                    {
                        wizard.apply_candidates(candidates);
                    }
                }
                WorkerEvent::ExportReviewReady(review) => {
                    if let Some(ref mut wizard) = self.export_wizard {
                        wizard.apply_review(*review);
                    }
                }
                WorkerEvent::ExportCompleted => {
                    self.export_wizard = None;
                }
                WorkerEvent::ShareCodeCreated(pack) => {
                    self.export_wizard = None;
                    if pack.is_public {
                        self.public_browser.has_loaded = false;
                    }
                    self.modal = Some(ModalDialog::ShareCodeCreated { pack });
                }
                WorkerEvent::PublicPacksLoaded { packs, offset } => {
                    for p in &packs {
                        if p.has_icon && !self.requested_public_icons.contains(&p.code) {
                            self.requested_public_icons.insert(p.code.clone());
                            self.worker.send(WorkerCommand::FetchPublicPackIcon {
                                code: p.code.clone(),
                            });
                        }
                    }
                    self.public_browser.packs = packs;
                    self.public_browser.offset = offset;
                    self.public_browser.has_loaded = true;
                }
                WorkerEvent::PublicPackIconLoaded { code, image } => {
                    let tex = ctx.load_texture(
                        format!("public_pack_icon_{code}"),
                        image,
                        TextureOptions::LINEAR,
                    );
                    self.public_pack_icons.insert(code, tex);
                }
                WorkerEvent::SharedPackUpdatesChecked(updates) => {
                    self.available_pack_updates = updates;
                }
                WorkerEvent::ModpackPreviewReady {
                    preview,
                    share_code,
                } => {
                    self.import_instance_name = preview.manifest.name.clone();
                    self.import_preview = Some(*preview);
                    self.import_share_code = share_code;
                    self.section = NavSection::Modpacks;
                    self.modpacks_sub_tab = ModpacksSubTab::ImportAndUpdates;
                }
                WorkerEvent::ModpackImported => {
                    self.import_preview = None;
                    self.import_share_code = None;
                    self.import_instance_name.clear();
                    self.share_code_input.clear();
                }
                WorkerEvent::ModpackUpdateDiffReady(diff) => {
                    self.update_diff = Some(*diff);
                    self.modpacks_sub_tab = ModpacksSubTab::ImportAndUpdates;
                }
                WorkerEvent::ModpackUpdated => {
                    if let Some(ref diff) = self.update_diff {
                        self.available_pack_updates.remove(&diff.instance_id);
                    }
                    self.update_diff = None;
                }
            }
        }
    }

    fn set_info_banner(&mut self, msg: impl Into<String>) {
        self.info_banner = Some((msg.into(), Instant::now()));
    }

    fn apply_snapshot(&mut self, snap: StateSnapshot, ctx: &egui::Context) {
        self.app_data_dir = snap.app_data_dir;
        self.settings = snap.settings;
        self.instances = snap.instances;
        self.modpack_origins = snap.modpack_origins;
        self.published_packs = snap.published_packs;
        self.link_status = snap.link_status;
        self.hytale_running = snap.hytale_running;
        self.curseforge_key_source = snap.curseforge_key_source;
        if self.curseforge_key_source.has_key() {
            self.cf_key_rejected = false;
            if !self.cf_metadata_requested && self.cf_browse.game_versions.is_empty() {
                self.cf_metadata_requested = true;
                self.worker.send(WorkerCommand::CfLoadMetadata);
            }
        } else {
            self.cf_metadata_requested = false;
            self.cf_browse.game_versions.clear();
            self.cf_browse.categories.clear();
            self.cf_browse.game_id = None;
        }

        if !self.settings_dirty {
            self.settings_hytale_dir_input = self
                .settings
                .hytale_user_data_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            self.settings_launcher_path_input = self
                .settings
                .hytale_launcher_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            self.settings_share_url_input = self.settings.share_server_url.clone();
        }

        // Clear selected instance if it was deleted.
        if let Some(ref sel_id) = self.selected_instance_id
            && !self.instances.iter().any(|i| &i.id == sel_id)
        {
            self.selected_instance_id = None;
            self.instance_draft = None;
        }

        // Queue async custom icon loading & ensure tinted fallback crystal textures exist.
        for inst in &self.instances {
            let fallback_key = format!("fallback:{}", inst.id);
            self.instance_textures
                .entry(fallback_key)
                .or_insert_with(|| {
                    let img = crystal_color_image(64, inst.accent_color);
                    ctx.load_texture(
                        format!("instance_fallback_{}", inst.id),
                        img,
                        TextureOptions::LINEAR,
                    )
                });

            if let Some(ref icon_file) = inst.icon_file {
                let cache_key = format!("{}:{}", inst.id, icon_file);
                if !self.requested_icon_loads.contains(&cache_key) {
                    self.requested_icon_loads.insert(cache_key);
                    let icon_path = self
                        .app_data_dir
                        .join("instances")
                        .join(&inst.id)
                        .join(icon_file);
                    self.worker.send(WorkerCommand::LoadInstanceIcon {
                        instance_id: inst.id.clone(),
                        icon_path,
                    });
                }
            } else {
                self.instance_textures.remove(&inst.id);
            }
        }
    }

    fn instance_icon_texture(&self, inst: &InstanceMeta) -> Option<&TextureHandle> {
        if inst.icon_file.is_some()
            && let Some(tex) = self.instance_textures.get(&inst.id)
        {
            return Some(tex);
        }
        self.instance_textures
            .get(&format!("fallback:{}", inst.id))
            .or(self.brand_icon_tex.as_ref())
    }

    fn is_busy(&self) -> bool {
        self.busy_label.is_some()
    }

    fn open_instance_detail(&mut self, inst: &InstanceMeta) {
        self.selected_instance_id = Some(inst.id.clone());
        self.instance_tab = InstanceTab::Mods;
        self.selected_world = None;
        self.mods_filter.clear();
        self.worlds_filter.clear();
        self.instance_draft = Some(InstanceSettingsDraft {
            instance_id: inst.id.clone(),
            name: inst.name.clone(),
            notes: inst.notes.clone(),
            game_version: inst.game_version.clone().unwrap_or_default(),
            new_icon_src: None,
            clear_icon: false,
        });
        self.worker.send(WorkerCommand::LoadInstanceContent {
            instance_id: inst.id.clone(),
        });
    }

    /// Returns the instance ID currently targeted for drag-and-drop mod installation.
    fn drag_drop_target_instance(&self) -> Option<(String, String)> {
        let target_id = match self.section {
            NavSection::Instances => self.selected_instance_id.as_deref()?,
            NavSection::Mods => self.mods_section_instance_id.as_deref()?,
            NavSection::Modpacks | NavSection::Settings => return None,
        };
        let inst = self.instances.iter().find(|i| i.id == target_id)?;
        Some((inst.id.clone(), inst.name.clone()))
    }

    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) {
        // On the Modpacks screen, dragging a `.zip` file previews & imports it as a modpack.
        if self.section == NavSection::Modpacks {
            let is_hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
            if is_hovering {
                let screen = ctx.content_rect();
                let painter = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Foreground,
                    egui::Id::unique("hyxium_modpack_drop_overlay"),
                ));
                painter.rect_filled(
                    screen,
                    0.0,
                    Color32::from_rgba_unmultiplied(14, 12, 26, 210),
                );
                painter.rect_stroke(
                    screen.shrink(24.0),
                    CornerRadius::same(16),
                    Stroke::new(2.5, ACCENT_CRYSTAL),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    screen.center(),
                    egui::Align2::CENTER_CENTER,
                    "Drop a modpack .zip file to preview and import",
                    egui::FontId::proportional(20.0),
                    Color32::WHITE,
                );
            }

            let dropped_zip = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .find(|p| {
                        p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
                    })
            });
            if let Some(zip_path) = dropped_zip
                && !self.is_busy()
            {
                self.worker
                    .send(WorkerCommand::PreviewModpackZip { zip_path });
            }
            return;
        }

        let Some((target_id, target_name)) = self.drag_drop_target_instance() else {
            return;
        };

        let is_hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if is_hovering {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("hyxium_drop_overlay"),
            ));
            painter.rect_filled(
                screen,
                0.0,
                Color32::from_rgba_unmultiplied(14, 12, 26, 210),
            );
            painter.rect_stroke(
                screen.shrink(24.0),
                CornerRadius::same(16),
                Stroke::new(2.5, ACCENT_CRYSTAL),
                egui::StrokeKind::Inside,
            );
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                format!("Drop .jar or .zip mod files to install into '{target_name}'"),
                egui::FontId::proportional(20.0),
                Color32::WHITE,
            );
        }

        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() && !self.is_busy() {
            self.worker.send(WorkerCommand::AddLocalMods {
                instance_id: target_id,
                files: dropped,
            });
        }
    }

    fn handle_mods_ui_action(&mut self, instance_id: &str, action: ModsUiAction) {
        match action {
            ModsUiAction::AddFiles(files) => {
                self.worker.send(WorkerCommand::AddLocalMods {
                    instance_id: instance_id.to_owned(),
                    files,
                });
            }
            ModsUiAction::ToggleEnabled { file_name, enabled } => {
                self.worker.send(WorkerCommand::ToggleModEnabled {
                    instance_id: instance_id.to_owned(),
                    file_name,
                    enabled,
                });
            }
            ModsUiAction::RequestRemove {
                file_name,
                display_name,
            } => {
                self.modal = Some(ModalDialog::ConfirmRemoveMod {
                    instance_id: instance_id.to_owned(),
                    file_name,
                    display_name,
                });
            }
            ModsUiAction::Refresh => {
                self.worker.send(WorkerCommand::LoadInstanceContent {
                    instance_id: instance_id.to_owned(),
                });
            }
            ModsUiAction::OpenModsFolder => {
                let dir = self
                    .app_data_dir
                    .join("instances")
                    .join(instance_id)
                    .join("Mods");
                if let Err(err) = open::that(&dir) {
                    self.error_banner = Some(format!("Failed to open Mods folder: {err}"));
                }
            }
        }
    }

    fn handle_worlds_ui_action(&mut self, instance_id: &str, action: WorldsUiAction) {
        match action {
            WorldsUiAction::SetWorldModsBatch {
                world_folder,
                updates,
            } => {
                self.worker.send(WorkerCommand::SetWorldModsBatch {
                    instance_id: instance_id.to_owned(),
                    world_folder,
                    updates,
                });
            }
            WorldsUiAction::OpenSavesFolder => {
                let dir = self
                    .app_data_dir
                    .join("instances")
                    .join(instance_id)
                    .join("Saves");
                if let Err(err) = open::that(&dir) {
                    self.error_banner = Some(format!("Failed to open Saves folder: {err}"));
                }
            }
            WorldsUiAction::OpenWorldFolder(world_folder) => {
                let dir = self
                    .app_data_dir
                    .join("instances")
                    .join(instance_id)
                    .join("Saves")
                    .join(world_folder);
                if let Err(err) = open::that(&dir) {
                    self.error_banner = Some(format!("Failed to open world folder: {err}"));
                }
            }
            WorldsUiAction::Refresh => {
                self.worker.send(WorkerCommand::LoadInstanceContent {
                    instance_id: instance_id.to_owned(),
                });
            }
        }
    }

    fn build_redacted_diagnostics(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!(
            "App: Hyxium Launcher v{}",
            env!("CARGO_PKG_VERSION")
        ));
        lines.push(format!("OS: {}", std::env::consts::OS));
        lines.push(format!(
            "App data dir: {}",
            redact_home_path(&self.app_data_dir)
        ));
        lines.push(format!(
            "Hytale UserData: {}",
            self.settings
                .hytale_user_data_dir
                .as_ref()
                .map(|p| redact_home_path(p))
                .unwrap_or_else(|| "<not set>".to_owned())
        ));
        lines.push(format!(
            "Official Launcher: {}",
            self.settings
                .hytale_launcher_path
                .as_ref()
                .map(|p| redact_home_path(p))
                .unwrap_or_else(|| "<not set>".to_owned())
        ));
        lines.push(format!(
            "Active instance: {}",
            self.settings
                .active_instance_id
                .as_deref()
                .unwrap_or("<none>")
        ));
        lines.push(format!("Instance count: {}", self.instances.len()));
        lines.push(format!(
            "Hytale running: {}",
            self.hytale_running.as_deref().unwrap_or("No")
        ));
        if let Some(ref status) = self.link_status {
            lines.push(format!(
                "UserData/Mods: {}",
                describe_link_kind(&status.mods)
            ));
            lines.push(format!(
                "UserData/Saves: {}",
                describe_link_kind(&status.saves)
            ));
        }
        lines.join("\n")
    }
}

impl eframe::App for HyxiumApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_worker_events(&ctx);

        // Left navigation sidebar
        egui::Panel::left("hyxium_sidebar")
            .resizable(false)
            .exact_size(225.0)
            .frame(
                Frame::new()
                    .fill(BG_SIDEBAR)
                    .inner_margin(Margin::same(16))
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE)),
            )
            .show(ui, |ui| {
                self.render_sidebar(ui);
            });

        // Main content area
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_PRIMARY).inner_margin(Margin::same(22)))
            .show(ui, |ui| {
                self.render_banners(ui);

                match self.section {
                    NavSection::Instances => {
                        if self.selected_instance_id.is_some() {
                            self.render_instance_detail(ui);
                        } else {
                            self.render_instances_grid(ui);
                        }
                    }
                    NavSection::Mods => self.render_mods_section(ui),
                    NavSection::Modpacks => self.render_modpacks_tab(ui),
                    NavSection::Settings => self.render_settings(ui),
                }
            });

        // Drag-and-drop overlay & file installation
        self.handle_drag_and_drop(&ctx);

        // Modpack .zip export wizard window
        self.render_export_wizard_overlay(&ctx);

        // Manual download window (and opt-in Downloads folder watcher strictly while open)
        self.render_manual_download_overlay(&ctx);

        // Active modal dialog (if any)
        self.render_modal(&ctx);
    }
}

impl HyxiumApp {
    fn render_modpacks_tab(&mut self, ui: &mut egui::Ui) {
        let is_busy = self.is_busy();
        let hytale_running = self.hytale_running.is_some();
        if let Some(action) = render_modpacks_section(
            ui,
            &mut self.modpacks_sub_tab,
            &mut self.public_browser,
            &self.public_pack_icons,
            &self.cf_browse.game_versions,
            &self.instances,
            &self.modpack_origins,
            &self.available_pack_updates,
            self.settings.active_instance_id.as_deref(),
            hytale_running,
            &mut self.share_code_input,
            self.import_share_code.as_deref(),
            self.import_preview.as_ref(),
            &mut self.import_instance_name,
            self.update_diff.as_ref(),
            is_busy,
        ) {
            match action {
                ModpacksUiAction::SearchPublicPacks { offset } => {
                    self.worker.send(WorkerCommand::ListPublicPacks {
                        query: self.public_browser.search_query.clone(),
                        game_version: self.public_browser.game_version_filter.clone(),
                        sort_by_downloads: self.public_browser.sort_by_downloads,
                        offset,
                    });
                }
                ModpacksUiAction::InstallPublicPack { code } => {
                    self.worker
                        .send(WorkerCommand::FetchShareCodePreview { code });
                }
                ModpacksUiAction::RequestReportPack { code, name } => {
                    self.modal = Some(ModalDialog::ReportPack {
                        code,
                        name,
                        reason: String::new(),
                    });
                }
                ModpacksUiAction::FetchShareCode(code) => {
                    self.worker
                        .send(WorkerCommand::FetchShareCodePreview { code });
                }
                ModpacksUiAction::PickZipToImport(zip_path) => {
                    self.worker
                        .send(WorkerCommand::PreviewModpackZip { zip_path });
                }
                ModpacksUiAction::ConfirmImport {
                    zip_path,
                    new_instance_name,
                    share_code,
                } => {
                    self.worker.send(WorkerCommand::ImportModpackZip {
                        zip_path,
                        new_instance_name,
                        share_code,
                    });
                }
                ModpacksUiAction::CancelImportPreview => {
                    self.import_preview = None;
                    self.import_share_code = None;
                    self.import_instance_name.clear();
                }
                ModpacksUiAction::CheckSharedPackUpdates => {
                    self.worker.send(WorkerCommand::CheckSharedPackUpdates);
                }
                ModpacksUiAction::PreviewSharedPackUpdate { instance_id, code } => {
                    self.worker
                        .send(WorkerCommand::PreviewSharedPackUpdate { instance_id, code });
                }
                ModpacksUiAction::PickUpdateZip {
                    instance_id,
                    zip_path,
                } => {
                    self.worker.send(WorkerCommand::PreviewModpackUpdate {
                        instance_id,
                        zip_path,
                    });
                }
                ModpacksUiAction::ConfirmApplyUpdate {
                    instance_id,
                    zip_path,
                } => {
                    self.worker.send(WorkerCommand::ApplyModpackUpdate {
                        instance_id,
                        zip_path,
                    });
                }
                ModpacksUiAction::CancelUpdatePreview => {
                    self.update_diff = None;
                }
            }
        }
    }

    fn render_export_wizard_overlay(&mut self, ctx: &egui::Context) {
        let Some(mut wizard) = self.export_wizard.take() else {
            return;
        };
        let mut keep_open = true;
        if let Some(act) = render_export_wizard_window(ctx, &mut wizard, self.is_busy()) {
            match act {
                ExportWizardAction::PrepareReview(request) => {
                    self.worker.send(WorkerCommand::PrepareExportReview {
                        instance_id: wizard.instance_id.clone(),
                        request,
                    });
                }
                ExportWizardAction::ExecuteExport { output_zip } => {
                    if let Some(review) = wizard.review.clone() {
                        self.worker.send(WorkerCommand::ExecuteZipExport {
                            instance_id: wizard.instance_id.clone(),
                            review: Box::new(review),
                            icon_src: wizard.icon_path.clone(),
                            resolutions: wizard.resolutions.clone(),
                            output_zip,
                        });
                    }
                }
                ExportWizardAction::UploadShareCode { keep, is_public } => {
                    if let Some(review) = wizard.review.clone() {
                        self.worker.send(WorkerCommand::UploadShareCode {
                            instance_id: wizard.instance_id.clone(),
                            review: Box::new(review),
                            icon_src: wizard.icon_path.clone(),
                            resolutions: wizard.resolutions.clone(),
                            keep,
                            is_public,
                        });
                    }
                }
                ExportWizardAction::UpdatePublished {
                    code,
                    keep,
                    is_public,
                } => {
                    if let Some(review) = wizard.review.clone() {
                        self.worker.send(WorkerCommand::UpdatePublishedPack {
                            instance_id: wizard.instance_id.clone(),
                            code,
                            review: Box::new(review),
                            icon_src: wizard.icon_path.clone(),
                            resolutions: wizard.resolutions.clone(),
                            keep,
                            is_public,
                        });
                    }
                }
                ExportWizardAction::Close => {
                    keep_open = false;
                }
            }
        }
        if keep_open {
            self.export_wizard = Some(wizard);
        }
    }
    fn open_manual_download_window(&mut self, instance_id: String, items: Vec<ManualDownloadItem>) {
        let instance_name = self
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| instance_id.clone());

        if let Some(ref mut existing) = self.manual_download
            && existing.instance_id == instance_id
        {
            for item in items {
                if !existing
                    .pending
                    .iter()
                    .any(|p| p.project_id == item.project_id && p.file_id == item.file_id)
                {
                    existing.pending.push(item);
                }
            }
            return;
        }

        let watch_dir = default_downloads_dir().unwrap_or_else(|| self.app_data_dir.clone());
        self.manual_download = Some(ManualDownloadState {
            instance_id,
            instance_name,
            pending: items,
            completed_names: Vec::new(),
            watch_enabled: false,
            watch_dir,
            last_scan: None,
        });
    }

    fn render_manual_download_overlay(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.manual_download.take() else {
            return;
        };

        // Opt-in Downloads folder watcher runs ONLY while this window is open & checked.
        if state.watch_enabled && !state.pending.is_empty() && !self.is_busy() {
            let should_scan = state
                .last_scan
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
            if should_scan {
                state.last_scan = Some(Instant::now());
                self.worker.send(WorkerCommand::ScanManualDownloads {
                    instance_id: state.instance_id.clone(),
                    watch_dir: state.watch_dir.clone(),
                    pending: state.pending.clone(),
                });
            }
            ctx.request_repaint_after(Duration::from_secs(2));
        }

        let action = render_manual_download_window(
            ctx,
            &state.instance_name,
            &state.pending,
            &state.completed_names,
            &mut state.watch_enabled,
            &state.watch_dir,
            self.is_busy(),
        );

        let mut keep_open = true;
        if let Some(act) = action {
            match act {
                ManualWindowAction::ScanNow => {
                    state.last_scan = Some(Instant::now());
                    self.worker.send(WorkerCommand::ScanManualDownloads {
                        instance_id: state.instance_id.clone(),
                        watch_dir: state.watch_dir.clone(),
                        pending: state.pending.clone(),
                    });
                }
                ManualWindowAction::PickFileForItem { item, picked } => {
                    self.worker.send(WorkerCommand::ImportManualFile {
                        instance_id: state.instance_id.clone(),
                        item,
                        picked_file: picked,
                    });
                }
                ManualWindowAction::ChangeWatchDir(dir) => {
                    state.watch_dir = dir;
                    state.last_scan = None;
                }
                ManualWindowAction::Close => {
                    keep_open = false;
                }
            }
        }

        if keep_open {
            self.manual_download = Some(state);
        }
    }
    fn render_sidebar(&mut self, ui: &mut egui::Ui) {
        // Reserve the compact status footer at the bottom of the sidebar first so it sizes
        // strictly to its content without stretching.
        egui::Panel::bottom("hyxium_sidebar_footer")
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::NONE)
            .show(ui, |ui| {
                Frame::new()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (dot_color, status_text) = match &self.hytale_running {
                                Some(proc_name) => (ACCENT_DANGER, format!("Running: {proc_name}")),
                                None => (ACCENT_PLAY, "Hytale closed".to_owned()),
                            };
                            ui.label(RichText::new("●").color(dot_color));
                            ui.label(RichText::new(status_text).size(12.0).color(Color32::WHITE));
                        });
                        ui.add_space(4.0);
                        let active_label = self
                            .settings
                            .active_instance_id
                            .as_deref()
                            .and_then(|id| self.instances.iter().find(|i| i.id == id))
                            .map(|i| i.name.as_str())
                            .unwrap_or("None");
                        ui.label(
                            RichText::new(format!("Active: {active_label}"))
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(8.0);
                        if ui
                            .add_enabled(
                                !self.is_busy(),
                                Button::new("Refresh status")
                                    .min_size(Vec2::new(ui.available_width(), 26.0)),
                            )
                            .clicked()
                        {
                            self.worker.send(WorkerCommand::RefreshAll);
                        }
                    });
            });

        // Header with original dark crystal icon
        ui.horizontal(|ui| {
            if let Some(ref tex) = self.brand_icon_tex {
                ui.image((tex.id(), Vec2::splat(38.0)));
            }
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Hyxium Launcher")
                        .size(16.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new("Unofficial Hytale manager")
                        .size(11.0)
                        .color(TEXT_MUTED),
                );
            });
        });

        ui.add_space(18.0);
        ui.separator();
        ui.add_space(10.0);

        let nav_items = [
            (NavSection::Instances, "Instances"),
            (NavSection::Mods, "Mods"),
            (NavSection::Modpacks, "Modpacks"),
            (NavSection::Settings, "Settings"),
        ];

        for (section, label) in nav_items {
            let selected = self.section == section;
            let fill = if selected {
                Color32::from_rgba_unmultiplied(138, 108, 255, 42)
            } else {
                Color32::TRANSPARENT
            };
            let stroke = if selected {
                Stroke::new(1.0, ACCENT_CRYSTAL)
            } else {
                Stroke::NONE
            };
            let btn = Button::new(RichText::new(label).size(14.5).color(if selected {
                Color32::WHITE
            } else {
                TEXT_MUTED
            }))
            .fill(fill)
            .stroke(stroke)
            .min_size(Vec2::new(ui.available_width(), 36.0))
            .corner_radius(CornerRadius::same(8));

            if ui.add(btn).clicked() {
                self.section = section;
                if section == NavSection::Instances {
                    self.selected_instance_id = None;
                } else if section == NavSection::Modpacks
                    && self.modpacks_sub_tab == ModpacksSubTab::PublicBrowser
                    && !self.public_browser.has_loaded
                    && !self.is_busy()
                {
                    self.worker.send(WorkerCommand::ListPublicPacks {
                        query: self.public_browser.search_query.clone(),
                        game_version: self.public_browser.game_version_filter.clone(),
                        sort_by_downloads: self.public_browser.sort_by_downloads,
                        offset: 0,
                    });
                }
            }
            ui.add_space(4.0);
        }
    }

    fn render_banners(&mut self, ui: &mut egui::Ui) {
        if let Some(ref label) = self.busy_label.clone() {
            Frame::new()
                .fill(Color32::from_rgb(28, 25, 48))
                .stroke(Stroke::new(1.0, ACCENT_CRYSTAL))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(label).color(Color32::WHITE));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Cancel").clicked() {
                                self.worker.request_cancel();
                            }
                        });
                    });
                    if let Some(p) = self.busy_progress {
                        ui.add_space(6.0);
                        ui.add(egui::ProgressBar::new(p).animate(true));
                    }
                });
            ui.add_space(10.0);
        }

        if let Some(report) = self.recovery_banner.clone() {
            Frame::new()
                .fill(Color32::from_rgb(48, 38, 18))
                .stroke(Stroke::new(1.0, ACCENT_WARNING))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Crash Recovery: {}", report.summary))
                                .color(Color32::WHITE),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Dismiss").clicked() {
                                self.recovery_banner = None;
                            }
                        });
                    });
                });
            ui.add_space(10.0);
        }

        if let Some(err) = self.error_banner.clone() {
            Frame::new()
                .fill(Color32::from_rgb(56, 22, 28))
                .stroke(Stroke::new(1.0, ACCENT_DANGER))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(err).color(Color32::WHITE));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Dismiss").clicked() {
                                self.error_banner = None;
                            }
                        });
                    });
                });
            ui.add_space(10.0);
        }

        if let Some((msg, shown_at)) = self.info_banner.clone() {
            let elapsed = shown_at.elapsed();
            if elapsed >= INFO_BANNER_DURATION {
                self.info_banner = None;
            } else {
                ui.ctx()
                    .request_repaint_after(INFO_BANNER_DURATION.saturating_sub(elapsed));
                Frame::new()
                    .fill(Color32::from_rgb(20, 44, 34))
                    .stroke(Stroke::new(1.0, ACCENT_PLAY))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(msg).color(Color32::WHITE));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.button("Dismiss").clicked() {
                                    self.info_banner = None;
                                }
                            });
                        });
                    });
                ui.add_space(10.0);
            }
        }
    }

    fn render_instances_grid(&mut self, ui: &mut egui::Ui) {
        // Header row
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Instances")
                        .size(24.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new(
                        "Manage isolated Hytale mod setups and worlds. Signing in and playing happen in the official Hytale Launcher.",
                    )
                    .size(12.5)
                    .color(TEXT_MUTED),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let create_btn = Button::new(
                    RichText::new("+ New Instance")
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(ACCENT_CRYSTAL)
                .min_size(Vec2::new(135.0, 34.0))
                .corner_radius(CornerRadius::same(8));
                if ui.add_enabled(!self.is_busy(), create_btn).clicked() {
                    self.modal = Some(ModalDialog::CreateInstance {
                        name: String::new(),
                        notes: String::new(),
                        game_version: self
                            .cf_browse
                            .game_versions
                            .first()
                            .cloned()
                            .unwrap_or_default(),
                        icon_src: None,
                    });
                }
            });
        });

        ui.add_space(14.0);

        // First-run import prompt (never touches real Hytale folder without explicit click!)
        let needs_first_run = self
            .link_status
            .as_ref()
            .is_some_and(|s| s.has_real_directories())
            || (!self.settings.initialized_first_run && self.instances.is_empty());

        if needs_first_run {
            let folder_display = self
                .settings
                .hytale_user_data_dir
                .as_ref()
                .map(|p| redact_home_path(p))
                .unwrap_or_else(|| "<Not configured>".to_owned());

            Frame::new()
                .fill(Color32::from_rgb(28, 24, 46))
                .stroke(Stroke::new(1.5, ACCENT_CRYSTAL))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("First-Run Setup: Back Up & Import Your Hytale Folder")
                            .size(16.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "Target folder: {folder_display}\nHyxium will create a full backup of your Mods and Saves first, import them into a 'Default' instance, and point Hytale to it with safe directory junctions."
                        ))
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let can_import = !self.is_busy()
                            && self.hytale_running.is_none()
                            && self
                                .settings
                                .hytale_user_data_dir
                                .as_ref()
                                .is_some_and(|p| p.is_dir());
                        let import_btn = Button::new(
                            RichText::new("Back Up & Import as Default")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(ACCENT_PLAY)
                        .min_size(Vec2::new(210.0, 34.0));

                        if ui.add_enabled(can_import, import_btn).clicked() {
                            self.worker.send(WorkerCommand::FirstRunImport);
                        }
                        if ui.button("Change Hytale Folder in Settings").clicked() {
                            self.section = NavSection::Settings;
                        }
                    });
                });
            ui.add_space(14.0);
        }

        // Filter bar
        ui.horizontal(|ui| {
            ui.label(RichText::new("Filter:").color(TEXT_MUTED));
            ui.add(
                egui::TextEdit::singleline(&mut self.search_query)
                    .hint_text("Search instances...")
                    .desired_width(240.0),
            );
        });
        ui.add_space(12.0);

        let query = self.search_query.trim().to_lowercase();
        let filtered: Vec<InstanceMeta> = self
            .instances
            .iter()
            .filter(|inst| {
                query.is_empty()
                    || inst.name.to_lowercase().contains(&query)
                    || inst.notes.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        if filtered.is_empty() {
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(24))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("No instances yet. Use First-Run Setup above or click '+ New Instance'.")
                            .color(TEXT_MUTED),
                    );
                });
            return;
        }

        ScrollArea::vertical().show(ui, |ui| {
            let card_width = 310.0;
            let spacing = 14.0;
            let cols = ((ui.available_width() + spacing) / (card_width + spacing))
                .floor()
                .max(1.0) as usize;

            for row in filtered.chunks(cols) {
                ui.horizontal_top(|ui| {
                    for inst in row {
                        self.render_instance_card(ui, inst, card_width);
                        ui.add_space(spacing);
                    }
                });
                ui.add_space(spacing);
            }
        });
    }

    fn render_instance_card(&mut self, ui: &mut egui::Ui, inst: &InstanceMeta, width: f32) {
        let is_active = self.settings.active_instance_id.as_deref() == Some(inst.id.as_str());
        let bg = if is_active { BG_CARD_ACTIVE } else { BG_CARD };
        let border = if is_active {
            Stroke::new(1.5, ACCENT_CRYSTAL)
        } else {
            Stroke::new(1.0, BORDER_SUBTLE)
        };
        let inner_width = width - 28.0;

        Frame::new()
            .fill(bg)
            .stroke(border)
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                // Explicitly switch back to top-down vertical layout inside the horizontal row.
                ui.vertical(|ui| {
                    ui.set_width(inner_width);
                    ui.set_max_width(inner_width);

                    // Top row: icon + name + active badge
                    ui.horizontal(|ui| {
                        if let Some(tex) = self.instance_icon_texture(inst) {
                            ui.image((tex.id(), Vec2::splat(48.0)));
                        }
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(&inst.name)
                                        .size(16.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                if is_active {
                                    Frame::new()
                                        .fill(Color32::from_rgba_unmultiplied(46, 168, 114, 48))
                                        .stroke(Stroke::new(1.0, ACCENT_PLAY))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(6, 2))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new("ACTIVE")
                                                    .size(10.0)
                                                    .strong()
                                                    .color(ACCENT_PLAY),
                                            );
                                        });
                                }
                            });
                            let played_str = match inst.last_played_at {
                                Some(dt) => {
                                    format!("Last played {}", dt.strftime("%Y-%m-%d %H:%M"))
                                }
                                None => "Never played".to_owned(),
                            };
                            let subtitle = match inst.game_version.as_deref() {
                                Some(ver) => format!("v{ver}  •  {played_str}"),
                                None => played_str,
                            };
                            ui.label(RichText::new(subtitle).size(11.5).color(TEXT_MUTED));
                        });
                    });

                    ui.add_space(8.0);

                    let notes_preview = if inst.notes.trim().is_empty() {
                        "No notes".to_owned()
                    } else {
                        let mut preview: String = inst.notes.chars().take(72).collect();
                        if inst.notes.chars().count() > 72 {
                            preview.push_str("...");
                        }
                        preview
                    };
                    ui.allocate_ui_with_layout(
                        Vec2::new(inner_width, 32.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(notes_preview).size(12.0).color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                        },
                    );

                    ui.add_space(10.0);

                    // Big Play button + Share button
                    let blocked_by_game = self.hytale_running.is_some();
                    ui.horizontal(|ui| {
                        let play_btn = Button::new(
                            RichText::new("▶  Play")
                                .size(14.0)
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(ACCENT_PLAY)
                        .min_size(Vec2::new(166.0, 34.0))
                        .corner_radius(CornerRadius::same(8));

                        let play_resp =
                            ui.add_enabled(!self.is_busy() && !blocked_by_game, play_btn);
                        if play_resp.clicked() {
                            self.worker.send(WorkerCommand::PlayInstance {
                                id: inst.id.clone(),
                            });
                        }
                        if blocked_by_game {
                            play_resp.on_disabled_hover_text(
                                "Close Hytale before switching or launching.",
                            );
                        }

                        let share_btn = Button::new(RichText::new("Share").color(Color32::WHITE))
                            .min_size(Vec2::new(106.0, 34.0))
                            .corner_radius(CornerRadius::same(8));
                        if ui.add_enabled(!self.is_busy(), share_btn).clicked() {
                            self.modal = Some(ModalDialog::ShareInstance {
                                instance_id: inst.id.clone(),
                                instance_name: inst.name.clone(),
                                game_version: inst.game_version.clone(),
                            });
                        }
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // Secondary actions row
                    ui.horizontal_wrapped(|ui| {
                        if !is_active
                            && ui
                                .add_enabled(
                                    !self.is_busy() && !blocked_by_game,
                                    Button::new("Activate"),
                                )
                                .clicked()
                        {
                            self.worker.send(WorkerCommand::ActivateInstance {
                                id: inst.id.clone(),
                            });
                        }

                        if ui.button("Manage").clicked() {
                            self.open_instance_detail(inst);
                        }

                        if ui
                            .add_enabled(!self.is_busy(), Button::new("Duplicate"))
                            .clicked()
                        {
                            self.modal = Some(ModalDialog::DuplicateInstance {
                                source_id: inst.id.clone(),
                                source_name: inst.name.clone(),
                                new_name: format!("{} Copy", inst.name),
                            });
                        }

                        let can_delete = !self.is_busy() && !is_active && !blocked_by_game;
                        let del_resp = ui.add_enabled(
                            can_delete,
                            Button::new(RichText::new("Delete").color(if can_delete {
                                ACCENT_DANGER
                            } else {
                                TEXT_MUTED
                            })),
                        );
                        if del_resp.clicked() {
                            self.modal = Some(ModalDialog::ConfirmDelete {
                                id: inst.id.clone(),
                                name: inst.name.clone(),
                            });
                        }
                        if is_active {
                            del_resp.on_disabled_hover_text(
                                "Switch to another instance before deleting.",
                            );
                        }
                    });
                });
            });
    }

    fn render_instance_detail(&mut self, ui: &mut egui::Ui) {
        let Some(selected_id) = self.selected_instance_id.clone() else {
            return;
        };
        let Some(inst) = self.instances.iter().find(|i| i.id == selected_id).cloned() else {
            self.selected_instance_id = None;
            return;
        };

        let is_active = self.settings.active_instance_id.as_deref() == Some(inst.id.as_str());
        let blocked = self.hytale_running.is_some();

        // Top navigation bar
        ui.horizontal(|ui| {
            if ui.button("← Back to Instances").clicked() {
                self.selected_instance_id = None;
                self.instance_draft = None;
                return;
            }
            ui.add_space(10.0);
            if let Some(tex) = self.instance_icon_texture(&inst) {
                ui.image((tex.id(), Vec2::splat(36.0)));
            }
            ui.label(
                RichText::new(&inst.name)
                    .size(20.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            if is_active {
                ui.label(RichText::new("ACTIVE").color(ACCENT_PLAY).strong());
            }
            if let Some(ref ver) = inst.game_version {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(138, 108, 255, 34))
                    .stroke(Stroke::new(1.0, ACCENT_CRYSTAL))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(7, 2))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("Hytale {ver}"))
                                .size(11.5)
                                .color(Color32::WHITE),
                        );
                    });
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let share_btn = Button::new("Share").min_size(Vec2::new(82.0, 32.0));
                if ui.add_enabled(!self.is_busy(), share_btn).clicked() {
                    self.modal = Some(ModalDialog::ShareInstance {
                        instance_id: inst.id.clone(),
                        instance_name: inst.name.clone(),
                        game_version: inst.game_version.clone(),
                    });
                }

                let play_btn = Button::new(RichText::new("▶  Play").strong().color(Color32::WHITE))
                    .fill(ACCENT_PLAY)
                    .min_size(Vec2::new(110.0, 32.0));
                if ui
                    .add_enabled(!self.is_busy() && !blocked, play_btn)
                    .clicked()
                {
                    self.worker.send(WorkerCommand::PlayInstance {
                        id: inst.id.clone(),
                    });
                }
            });
        });

        ui.add_space(12.0);

        // Tabs: Mods | Worlds | Settings
        ui.horizontal(|ui| {
            for (tab, label) in [
                (InstanceTab::Mods, "Mods"),
                (InstanceTab::Worlds, "Worlds"),
                (InstanceTab::Settings, "Settings"),
            ] {
                let selected = self.instance_tab == tab;
                let btn = Button::new(RichText::new(label).color(if selected {
                    Color32::WHITE
                } else {
                    TEXT_MUTED
                }))
                .fill(if selected {
                    Color32::from_rgba_unmultiplied(138, 108, 255, 50)
                } else {
                    BG_CARD
                });
                if ui.add(btn).clicked() {
                    self.instance_tab = tab;
                }
            }
        });

        ui.separator();
        ui.add_space(12.0);

        let blocked_for_this_instance = is_active && blocked;
        let is_busy = self.is_busy();

        match self.instance_tab {
            InstanceTab::Mods => {
                // Quick CurseForge actions for this instance
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !is_busy,
                            Button::new(
                                RichText::new("Browse CurseForge")
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACCENT_CRYSTAL),
                        )
                        .clicked()
                    {
                        self.mods_section_instance_id = Some(inst.id.clone());
                        self.mods_sub_tab = ModsSubTab::BrowseCurseForge;
                        self.section = NavSection::Mods;
                        self.selected_instance_id = None;
                        let changed = self.sync_cf_game_version_for_instance(&inst.id);
                        if changed {
                            self.cf_browse.selected_mod = None;
                            self.send_cf_search_if_ready(0);
                        } else {
                            self.trigger_initial_cf_search_if_ready();
                        }
                    }

                    if ui
                        .add_enabled(
                            !is_busy && self.curseforge_key_source.has_key(),
                            Button::new("Check Updates"),
                        )
                        .clicked()
                    {
                        self.worker.send(WorkerCommand::CfCheckUpdates {
                            instance_id: inst.id.clone(),
                        });
                    }
                });
                ui.add_space(8.0);

                if let Some(updates) = self.instance_updates.get(&inst.id).cloned()
                    && let Some(to_apply) =
                        render_updates_banner(ui, &updates, is_busy, blocked_for_this_instance)
                {
                    self.worker.send(WorkerCommand::CfApplyUpdates {
                        instance_id: inst.id.clone(),
                        updates: to_apply,
                    });
                }
                if self
                    .instance_updates
                    .get(&inst.id)
                    .is_some_and(|u| !u.is_empty())
                {
                    ui.add_space(8.0);
                }

                let report = self.instance_mods.get(&inst.id);
                if let Some(action) = render_mods_panel(
                    ui,
                    report,
                    &mut self.mods_filter,
                    is_busy,
                    blocked_for_this_instance,
                ) {
                    self.handle_mods_ui_action(&inst.id, action);
                }
            }
            InstanceTab::Worlds => {
                let worlds = self.instance_worlds.get(&inst.id).map(Vec::as_slice);
                let report = self.instance_mods.get(&inst.id);
                if let Some(action) = render_worlds_panel(
                    ui,
                    worlds,
                    report,
                    &mut self.selected_world,
                    &mut self.worlds_filter,
                    is_busy,
                    blocked_for_this_instance,
                ) {
                    self.handle_worlds_ui_action(&inst.id, action);
                }
            }
            InstanceTab::Settings => {
                self.render_instance_settings_tab(ui, &inst, is_active, blocked);
            }
        }
    }

    fn sync_cf_game_version_for_instance(&mut self, instance_id: &str) -> bool {
        let target_ver = self
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .and_then(|i| i.game_version.clone());
        if self.cf_browse.selected_game_version != target_ver {
            self.cf_browse.selected_game_version = target_ver;
            true
        } else {
            false
        }
    }

    fn send_cf_search_if_ready(&mut self, index: u32) {
        if self.curseforge_key_source.has_key() && !self.cf_key_rejected && !self.is_busy() {
            self.worker.send(WorkerCommand::CfInitAndSearch {
                search_text: self.cf_browse.search_text.clone(),
                category_id: self.cf_browse.selected_category_id,
                game_version: self.cf_browse.selected_game_version.clone(),
                sort_field: self.cf_browse.sort_field,
                index,
            });
        }
    }

    fn trigger_initial_cf_search_if_ready(&mut self) {
        if !self.cf_browse.has_searched {
            self.send_cf_search_if_ready(0);
        }
    }

    fn render_mods_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Mods")
                        .size(24.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new(
                        "Manage installed .jar/.zip mods, browse CurseForge, and check for updates.",
                    )
                    .size(12.5)
                    .color(TEXT_MUTED),
                );
            });
        });

        ui.add_space(10.0);

        if self.instances.is_empty() {
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(18))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Create or import an instance in the Instances tab first.")
                            .color(TEXT_MUTED),
                    );
                });
            return;
        }

        // Ensure a valid instance is selected (prefer active instance, otherwise first).
        let valid = self
            .mods_section_instance_id
            .as_deref()
            .is_some_and(|id| self.instances.iter().any(|i| i.id == id));
        if !valid {
            let default_id = self
                .settings
                .active_instance_id
                .clone()
                .filter(|id| self.instances.iter().any(|i| &i.id == id))
                .or_else(|| self.instances.first().map(|i| i.id.clone()));
            self.mods_section_instance_id = default_id.clone();
            if let Some(id) = default_id {
                self.sync_cf_game_version_for_instance(&id);
                self.worker
                    .send(WorkerCommand::LoadInstanceContent { instance_id: id });
            }
        }

        let Some(mut chosen_id) = self.mods_section_instance_id.clone() else {
            return;
        };
        let prev_id = chosen_id.clone();

        // Sub-tabs + Target Instance selector
        ui.horizontal(|ui| {
            for (tab, label) in [
                (ModsSubTab::Installed, "Installed Mods"),
                (ModsSubTab::BrowseCurseForge, "Browse CurseForge"),
            ] {
                let selected = self.mods_sub_tab == tab;
                let btn = Button::new(RichText::new(label).color(if selected {
                    Color32::WHITE
                } else {
                    TEXT_MUTED
                }))
                .fill(if selected {
                    Color32::from_rgba_unmultiplied(138, 108, 255, 50)
                } else {
                    BG_CARD
                });
                if ui.add(btn).clicked() {
                    self.mods_sub_tab = tab;
                    if tab == ModsSubTab::BrowseCurseForge {
                        let changed = self.sync_cf_game_version_for_instance(&chosen_id);
                        if changed {
                            self.cf_browse.selected_mod = None;
                            self.send_cf_search_if_ready(0);
                        } else {
                            self.trigger_initial_cf_search_if_ready();
                        }
                    }
                }
            }

            ui.add_space(16.0);
            ui.label(RichText::new("Target Instance:").strong());
            let current_name = self
                .instances
                .iter()
                .find(|i| i.id == chosen_id)
                .map(|i| match i.game_version.as_deref() {
                    Some(v) => format!("{} (v{v})", i.name),
                    None => i.name.clone(),
                })
                .unwrap_or_else(|| "Select instance".to_owned());

            egui::ComboBox::from_id_salt("mods_section_instance_picker")
                .selected_text(current_name)
                .width(240.0)
                .show_ui(ui, |ui| {
                    for inst in &self.instances {
                        let label = match inst.game_version.as_deref() {
                            Some(v) => format!("{} (v{v})", inst.name),
                            None => inst.name.clone(),
                        };
                        ui.selectable_value(&mut chosen_id, inst.id.clone(), label);
                    }
                });

            if self.mods_sub_tab == ModsSubTab::Installed {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.is_busy() && self.curseforge_key_source.has_key(),
                            Button::new("Check Updates"),
                        )
                        .clicked()
                    {
                        self.worker.send(WorkerCommand::CfCheckUpdates {
                            instance_id: chosen_id.clone(),
                        });
                    }
                });
            }
        });

        if chosen_id != prev_id {
            self.mods_section_instance_id = Some(chosen_id.clone());
            self.worker.send(WorkerCommand::LoadInstanceContent {
                instance_id: chosen_id.clone(),
            });
            let changed = self.sync_cf_game_version_for_instance(&chosen_id);
            if self.mods_sub_tab == ModsSubTab::BrowseCurseForge && changed {
                self.cf_browse.selected_mod = None;
                self.send_cf_search_if_ready(0);
            }
        } else if !self.instance_mods.contains_key(&chosen_id) {
            self.worker.send(WorkerCommand::LoadInstanceContent {
                instance_id: chosen_id.clone(),
            });
        }

        ui.separator();
        ui.add_space(10.0);

        let is_active = self.settings.active_instance_id.as_deref() == Some(chosen_id.as_str());
        let blocked_for_this_instance = is_active && self.hytale_running.is_some();
        let is_busy = self.is_busy();

        match self.mods_sub_tab {
            ModsSubTab::Installed => {
                if let Some(updates) = self.instance_updates.get(&chosen_id).cloned()
                    && let Some(to_apply) =
                        render_updates_banner(ui, &updates, is_busy, blocked_for_this_instance)
                {
                    self.worker.send(WorkerCommand::CfApplyUpdates {
                        instance_id: chosen_id.clone(),
                        updates: to_apply,
                    });
                }
                if self
                    .instance_updates
                    .get(&chosen_id)
                    .is_some_and(|u| !u.is_empty())
                {
                    ui.add_space(8.0);
                }

                let report = self.instance_mods.get(&chosen_id);
                if let Some(action) = render_mods_panel(
                    ui,
                    report,
                    &mut self.mods_filter,
                    is_busy,
                    blocked_for_this_instance,
                ) {
                    self.handle_mods_ui_action(&chosen_id, action);
                }
            }
            ModsSubTab::BrowseCurseForge => {
                let needs_key_setup = (!self.curseforge_key_source.has_key()
                    || self.cf_key_rejected)
                    && !self.cf_setup_skipped;

                if needs_key_setup {
                    if let Some(act) = render_key_setup_screen(
                        ui,
                        &mut self.cf_key_input,
                        self.cf_key_rejected,
                        self.cf_key_test_feedback.as_ref(),
                        is_busy,
                    ) {
                        self.handle_key_setup_action(act);
                    }
                    return;
                }

                if !self.curseforge_key_source.has_key() {
                    Frame::new()
                        .fill(BG_CARD)
                        .stroke(Stroke::new(1.0, ACCENT_WARNING))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(16))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new("No CurseForge API key configured.")
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "You can continue using local mods, instances, and .zip packs, or configure a CurseForge API key to browse and install mods here.",
                                )
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(8.0);
                            if ui.button("Set Up CurseForge API Key").clicked() {
                                self.cf_setup_skipped = false;
                            }
                        });
                    return;
                }

                if let Some(act) = render_curseforge_browser(
                    ui,
                    &mut self.cf_browse,
                    &self.cf_remote_icons,
                    is_busy,
                    blocked_for_this_instance,
                ) {
                    match act {
                        CfBrowseAction::Search { index } => {
                            self.send_cf_search_if_ready(index);
                        }
                        CfBrowseAction::SelectMod(cf_mod) => {
                            let mod_id = cf_mod.id;
                            self.cf_browse.selected_mod = Some(cf_mod);
                            self.cf_browse.selected_mod_description = None;
                            self.cf_browse.selected_mod_files.clear();
                            self.cf_browse.loading_details = true;
                            self.worker.send(WorkerCommand::CfLoadModDetails { mod_id });
                        }
                        CfBrowseAction::CloseDetails => {
                            self.cf_browse.selected_mod = None;
                            self.cf_browse.selected_mod_description = None;
                            self.cf_browse.selected_mod_files.clear();
                            self.cf_browse.loading_details = false;
                        }
                        CfBrowseAction::InstallMod {
                            project_id,
                            file_id,
                        } => {
                            self.worker.send(WorkerCommand::CfInstallMod {
                                instance_id: chosen_id.clone(),
                                project_id,
                                file_id,
                            });
                        }
                        CfBrowseAction::OpenOnCurseForge(url) => {
                            let _ = open::that(url);
                        }
                    }
                }
            }
        }
    }

    fn handle_key_setup_action(&mut self, action: KeySetupAction) {
        match action {
            KeySetupAction::TestKey => {
                self.cf_key_test_feedback = None;
                let secret = SecretString::from(self.cf_key_input.trim().to_owned());
                self.worker
                    .send(WorkerCommand::TestCurseForgeKey { key: secret });
            }
            KeySetupAction::SaveKey => {
                let secret = SecretString::from(self.cf_key_input.trim().to_owned());
                self.cf_key_input.clear();
                self.cf_key_test_feedback = None;
                self.cf_key_rejected = false;
                self.cf_setup_skipped = false;
                self.settings_editing_cf_key = false;
                self.cf_metadata_requested = false;
                self.worker
                    .send(WorkerCommand::SaveCurseForgeKey { key: secret });
            }
            KeySetupAction::Skip => {
                self.cf_key_input.clear();
                self.cf_key_test_feedback = None;
                self.cf_setup_skipped = true;
            }
        }
    }

    fn render_instance_settings_tab(
        &mut self,
        ui: &mut egui::Ui,
        inst: &InstanceMeta,
        is_active: bool,
        blocked: bool,
    ) {
        if self
            .instance_draft
            .as_ref()
            .is_none_or(|d| d.instance_id != inst.id)
        {
            self.instance_draft = Some(InstanceSettingsDraft {
                instance_id: inst.id.clone(),
                name: inst.name.clone(),
                notes: inst.notes.clone(),
                game_version: inst.game_version.clone().unwrap_or_default(),
                new_icon_src: None,
                clear_icon: false,
            });
        }

        let mut save_clicked = false;
        let mut pick_icon_clicked = false;
        let is_busy = self.is_busy();
        let known_versions = self.cf_browse.game_versions.clone();

        if let Some(ref mut draft) = self.instance_draft {
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().min(620.0));
                    ui.label(RichText::new("Instance Details").size(16.0).strong());
                    ui.add_space(10.0);

                    ui.label("Name");
                    ui.add(egui::TextEdit::singleline(&mut draft.name).desired_width(360.0));
                    ui.add_space(8.0);

                    ui.label("Hytale Game Version (used to auto-filter CurseForge mods)");
                    render_game_version_picker(
                        ui,
                        "instance_settings_game_version",
                        &mut draft.game_version,
                        &known_versions,
                    );
                    ui.add_space(8.0);

                    ui.label("Notes");
                    ui.add(
                        egui::TextEdit::multiline(&mut draft.notes)
                            .desired_rows(4)
                            .desired_width(480.0),
                    );
                    ui.add_space(10.0);

                    ui.horizontal(|ui| {
                        if ui.button("Choose Custom Icon...").clicked() {
                            pick_icon_clicked = true;
                        }
                        if ui.button("Use Default Crystal Icon").clicked() {
                            draft.new_icon_src = None;
                            draft.clear_icon = true;
                        }
                        if let Some(ref path) = draft.new_icon_src {
                            ui.label(
                                RichText::new(format!("Selected: {}", redact_home_path(path)))
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                            );
                        }
                    });

                    ui.add_space(14.0);
                    let save_btn =
                        Button::new(RichText::new("Save Changes").strong().color(Color32::WHITE))
                            .fill(ACCENT_CRYSTAL);
                    if ui.add_enabled(!is_busy, save_btn).clicked() {
                        save_clicked = true;
                    }
                });
        }

        if pick_icon_clicked
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                .pick_file()
            && let Some(ref mut draft) = self.instance_draft
        {
            draft.new_icon_src = Some(path);
            draft.clear_icon = false;
        }

        if save_clicked && let Some(ref draft) = self.instance_draft {
            self.worker.send(WorkerCommand::UpdateInstance {
                id: draft.instance_id.clone(),
                name: draft.name.clone(),
                notes: draft.notes.clone(),
                game_version: non_empty_string(&draft.game_version),
                icon_src: draft.new_icon_src.clone(),
                clear_icon: draft.clear_icon,
            });
        }

        ui.add_space(14.0);

        // Folder & danger actions
        ui.horizontal(|ui| {
            if ui.button("Open Instance Folder").clicked() {
                let dir = self.app_data_dir.join("instances").join(&inst.id);
                if let Err(err) = open::that(&dir) {
                    self.error_banner = Some(format!("Failed to open folder: {err}"));
                }
            }
            if ui
                .add_enabled(!self.is_busy(), Button::new("Duplicate Instance"))
                .clicked()
            {
                self.modal = Some(ModalDialog::DuplicateInstance {
                    source_id: inst.id.clone(),
                    source_name: inst.name.clone(),
                    new_name: format!("{} Copy", inst.name),
                });
            }
            let can_delete = !self.is_busy() && !is_active && !blocked;
            if ui
                .add_enabled(
                    can_delete,
                    Button::new(RichText::new("Delete Instance").color(ACCENT_DANGER)),
                )
                .clicked()
            {
                self.modal = Some(ModalDialog::ConfirmDelete {
                    id: inst.id.clone(),
                    name: inst.name.clone(),
                });
            }
        });
    }

    fn render_settings(&mut self, ui: &mut egui::Ui) {
        ScrollArea::vertical().show(ui, |ui| {
            ui.label(
                RichText::new("Settings")
                    .size(24.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.add_space(12.0);

            // Paths card
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().min(720.0));
                    ui.label(RichText::new("Hytale Paths").size(16.0).strong());
                    ui.add_space(8.0);

                    ui.label("Hytale UserData Folder (Mods & Saves parent)");
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.settings_hytale_dir_input)
                                .desired_width(480.0),
                        );
                        if resp.changed() {
                            self.settings_dirty = true;
                        }
                        if ui.button("Browse...").clicked()
                            && let Some(dir) = rfd::FileDialog::new().pick_folder()
                        {
                            self.settings_hytale_dir_input = dir.display().to_string();
                            self.settings_dirty = true;
                        }
                    });

                    if let Some(ref status) = self.link_status {
                        ui.label(
                            RichText::new(format!(
                                "Mods: {}   |   Saves: {}",
                                describe_link_kind(&status.mods),
                                describe_link_kind(&status.saves)
                            ))
                            .size(11.5)
                            .color(TEXT_MUTED),
                        );
                    }

                    ui.add_space(10.0);
                    ui.label("Official Hytale Launcher Executable");
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.settings_launcher_path_input)
                                .desired_width(480.0),
                        );
                        if resp.changed() {
                            self.settings_dirty = true;
                        }
                        if ui.button("Browse...").clicked()
                            && let Some(file) = rfd::FileDialog::new().pick_file()
                        {
                            self.settings_launcher_path_input = file.display().to_string();
                            self.settings_dirty = true;
                        }
                    });

                    ui.add_space(10.0);
                    ui.label("Share Server URL (optional — for share codes & Public Modpacks)");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.settings_share_url_input)
                            .desired_width(360.0),
                    );
                    if resp.changed() {
                        self.settings_dirty = true;
                    }

                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        let save_btn = Button::new(
                            RichText::new("Save Settings").strong().color(Color32::WHITE),
                        )
                        .fill(ACCENT_CRYSTAL);
                        if ui.add_enabled(!self.is_busy(), save_btn).clicked() {
                            let hytale_dir = non_empty_path(&self.settings_hytale_dir_input);
                            let launcher_path = non_empty_path(&self.settings_launcher_path_input);
                            self.settings_dirty = false;
                            self.worker.send(WorkerCommand::SaveSettings {
                                hytale_user_data_dir: hytale_dir,
                                hytale_launcher_path: launcher_path,
                                share_server_url: self.settings_share_url_input.trim().to_owned(),
                            });
                        }

                        if ui
                            .add_enabled(!self.is_busy(), Button::new("Auto-Detect Paths"))
                            .clicked()
                        {
                            self.settings_dirty = false;
                            self.worker.send(WorkerCommand::AutoDetectPaths);
                        }
                    });
                });

            ui.add_space(14.0);

            // CurseForge API Key card (stored ONLY in OS keyring, never displayed)
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().min(720.0));
                    ui.label(RichText::new("CurseForge API Key").size(16.0).strong());
                    ui.add_space(6.0);

                    let status_color = match self.curseforge_key_source {
                        ApiKeySource::UserKeyring | ApiKeySource::BuiltIn => ACCENT_PLAY,
                        ApiKeySource::None => TEXT_MUTED,
                    };
                    ui.label(
                        RichText::new(self.curseforge_key_source.label())
                            .strong()
                            .color(status_color),
                    );
                    ui.label(
                        RichText::new(
                            "Stored only in your OS credential store. Never saved to config files, logs, or shared modpacks. User key overrides any built-in release key.",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(8.0);

                    if !self.settings_editing_cf_key {
                        ui.horizontal(|ui| {
                            let label = match self.curseforge_key_source {
                                ApiKeySource::UserKeyring => "Replace",
                                ApiKeySource::BuiltIn | ApiKeySource::None => "Add Key",
                            };
                            if ui.button(label).clicked() {
                                self.settings_editing_cf_key = true;
                                self.cf_key_input.clear();
                                self.cf_key_test_feedback = None;
                            }
                            if self.curseforge_key_source == ApiKeySource::UserKeyring
                                && ui
                                    .add_enabled(
                                        !self.is_busy(),
                                        Button::new(RichText::new("Remove").color(ACCENT_DANGER)),
                                    )
                                    .clicked()
                            {
                                self.worker.send(WorkerCommand::RemoveCurseForgeKey);
                            }
                            if ui.button("Get a key at console.curseforge.com ↗").clicked() {
                                let _ = open::that(CURSEFORGE_CONSOLE_URL);
                            }
                        });
                    } else {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.cf_key_input)
                                .password(true)
                                .hint_text("Paste CurseForge API key (hidden)...")
                                .desired_width(440.0),
                        );
                        if let Some((ok, ref msg)) = self.cf_key_test_feedback {
                            ui.add_space(4.0);
                            ui.label(RichText::new(msg).color(if ok {
                                ACCENT_PLAY
                            } else {
                                ACCENT_DANGER
                            }));
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let has_input = !self.cf_key_input.trim().is_empty();
                            if ui
                                .add_enabled(!self.is_busy() && has_input, Button::new("Test"))
                                .clicked()
                            {
                                self.handle_key_setup_action(KeySetupAction::TestKey);
                            }
                            if ui
                                .add_enabled(
                                    !self.is_busy() && has_input,
                                    Button::new(RichText::new("Save").strong().color(Color32::WHITE))
                                        .fill(ACCENT_PLAY),
                                )
                                .clicked()
                            {
                                self.handle_key_setup_action(KeySetupAction::SaveKey);
                            }
                            if ui.button("Cancel").clicked() {
                                self.cf_key_input.clear();
                                self.cf_key_test_feedback = None;
                                self.settings_editing_cf_key = false;
                            }
                        });
                    }
                });

            ui.add_space(14.0);

            // Safety & Restore card
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().min(720.0));
                    ui.label(RichText::new("Safety & Recovery").size(16.0).strong());
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Removes Hyxium's directory junctions from Hytale UserData and restores real Mods and Saves folders so Hytale works standalone. Your Hyxium instances stay intact.",
                        )
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(10.0);
                    let can_restore = !self.is_busy() && self.hytale_running.is_none();
                    if ui
                        .add_enabled(
                            can_restore,
                            Button::new(
                                RichText::new("Restore Original Folders").color(ACCENT_WARNING),
                            ),
                        )
                        .clicked()
                    {
                        self.modal = Some(ModalDialog::ConfirmRestoreOriginal);
                    }
                });

            ui.add_space(14.0);

            // Privacy-safe Diagnostics Preview
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().min(720.0));
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Diagnostics Preview").size(16.0).strong());
                        if ui
                            .button(if self.show_diagnostics { "Hide" } else { "Preview" })
                            .clicked()
                        {
                            self.show_diagnostics = !self.show_diagnostics;
                        }
                    });
                    ui.label(
                        RichText::new(
                            "Home directory paths are redacted to '~'. No telemetry or automatic uploads.",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    if self.show_diagnostics {
                        ui.add_space(8.0);
                        let mut diag = self.build_redacted_diagnostics();
                        ui.add(
                            egui::TextEdit::multiline(&mut diag)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(660.0)
                                .interactive(false),
                        );
                        ui.add_space(6.0);
                        if ui.button("Copy Redacted Diagnostics").clicked() {
                            ui.ctx().copy_text(diag);
                            self.set_info_banner("Copied redacted diagnostics to clipboard.");
                        }
                    }
                });

            ui.add_space(14.0);

            // About card
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().min(720.0));
                    ui.label(
                        RichText::new(format!("Hyxium Launcher v{}", env!("CARGO_PKG_VERSION")))
                            .size(16.0)
                            .strong(),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("An unofficial instance and modpack manager for Hytale.")
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Not affiliated with or endorsed by Hypixel Studios. Signing in, game updates, and launching Hytale always happen in the official Hytale Launcher.",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("GitHub Repository ↗").clicked() {
                            let _ = open::that(env!("CARGO_PKG_REPOSITORY"));
                        }
                        if ui.button("CurseForge Developer Console ↗").clicked() {
                            let _ = open::that(CURSEFORGE_CONSOLE_URL);
                        }
                    });
                });
        });
    }

    fn render_modal(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        let mut keep_open = true;

        let known_versions = self.cf_browse.game_versions.clone();

        match &mut modal {
            ModalDialog::CreateInstance {
                name,
                notes,
                game_version,
                icon_src,
            } => {
                egui::Window::new("Create New Instance")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(400.0);
                        ui.label("Instance Name");
                        ui.add(
                            egui::TextEdit::singleline(name)
                                .hint_text("e.g. Skyblock Co-op")
                                .desired_width(380.0),
                        );
                        ui.add_space(8.0);
                        ui.label("Hytale Game Version (optional — auto-filters CurseForge mods)");
                        render_game_version_picker(
                            ui,
                            "create_instance_game_version",
                            game_version,
                            &known_versions,
                        );
                        ui.add_space(8.0);
                        ui.label("Notes (optional)");
                        ui.add(
                            egui::TextEdit::multiline(notes)
                                .desired_rows(3)
                                .desired_width(380.0),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Choose Icon (optional)...").clicked()
                                && let Some(path) = rfd::FileDialog::new()
                                    .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                                    .pick_file()
                            {
                                *icon_src = Some(path);
                            }
                            if let Some(path) = icon_src {
                                ui.label(
                                    RichText::new(redact_home_path(path))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                            }
                        });
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            let can_create = !name.trim().is_empty();
                            if ui
                                .add_enabled(
                                    can_create,
                                    Button::new(
                                        RichText::new("Create").strong().color(Color32::WHITE),
                                    )
                                    .fill(ACCENT_CRYSTAL),
                                )
                                .clicked()
                            {
                                self.worker.send(WorkerCommand::CreateInstance {
                                    name: name.clone(),
                                    notes: notes.clone(),
                                    game_version: non_empty_string(game_version),
                                    icon_src: icon_src.clone(),
                                });
                                keep_open = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep_open = false;
                            }
                        });
                    });
            }
            ModalDialog::DuplicateInstance {
                source_id,
                source_name,
                new_name,
            } => {
                egui::Window::new("Duplicate Instance")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(360.0);
                        ui.label(format!("Copying Mods and Saves from '{source_name}'."));
                        ui.add_space(8.0);
                        ui.label("New Instance Name");
                        ui.add(egui::TextEdit::singleline(new_name).desired_width(340.0));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    !new_name.trim().is_empty(),
                                    Button::new(
                                        RichText::new("Duplicate").strong().color(Color32::WHITE),
                                    )
                                    .fill(ACCENT_CRYSTAL),
                                )
                                .clicked()
                            {
                                self.worker.send(WorkerCommand::DuplicateInstance {
                                    source_id: source_id.clone(),
                                    new_name: new_name.clone(),
                                });
                                keep_open = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep_open = false;
                            }
                        });
                    });
            }
            ModalDialog::ConfirmDelete { id, name } => {
                egui::Window::new("Confirm Delete")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(360.0);
                        ui.label(format!(
                            "Move instance '{name}' (including its Mods and Saves) to the Recycle Bin?"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    Button::new(
                                        RichText::new("Move to Recycle Bin")
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(ACCENT_DANGER),
                                )
                                .clicked()
                            {
                                self.worker
                                    .send(WorkerCommand::DeleteInstance { id: id.clone() });
                                keep_open = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep_open = false;
                            }
                        });
                    });
            }
            ModalDialog::ConfirmRemoveMod {
                instance_id,
                file_name,
                display_name,
            } => {
                egui::Window::new("Confirm Remove Mod")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(360.0);
                        ui.label(format!(
                            "Move '{display_name}' ({file_name}) to the Recycle Bin?"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    Button::new(
                                        RichText::new("Move to Recycle Bin")
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(ACCENT_DANGER),
                                )
                                .clicked()
                            {
                                self.worker.send(WorkerCommand::RemoveMod {
                                    instance_id: instance_id.clone(),
                                    file_name: file_name.clone(),
                                });
                                keep_open = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep_open = false;
                            }
                        });
                    });
            }
            ModalDialog::ConfirmRestoreOriginal => {
                egui::Window::new("Restore Original Folders")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(400.0);
                        ui.label(
                            "This removes Hyxium's junctions in Hytale UserData and copies real Mods and Saves folders back into place. Your instances inside HyxiumLauncher remain untouched.",
                        );
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    Button::new(
                                        RichText::new("Restore Now")
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(ACCENT_WARNING),
                                )
                                .clicked()
                            {
                                self.worker.send(WorkerCommand::RestoreOriginalFolders);
                                keep_open = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep_open = false;
                            }
                        });
                    });
            }
            ModalDialog::ShareInstance {
                instance_id,
                instance_name,
                game_version,
            } => {
                egui::Window::new(format!("Share '{instance_name}'"))
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(420.0);
                        ui.label(
                            RichText::new("Choose how you want to share this instance as a modpack:")
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(10.0);

                        // 1. Export .zip (fully working offline)
                        Frame::new()
                            .fill(BG_CARD)
                            .stroke(Stroke::new(1.0, ACCENT_CRYSTAL))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new("1. Export .zip Modpack")
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.label(
                                    RichText::new(
                                        "Works offline without any server. Choose mods, configs, and optional worlds, review every file, and scan for secrets before exporting.",
                                    )
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(6.0);
                                let btn = Button::new(
                                    RichText::new("Open Export Wizard...")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(ACCENT_CRYSTAL);
                                if ui.add(btn).clicked() {
                                    self.export_wizard = Some(ExportWizardState::new(
                                        ExportMode::LocalZip,
                                        instance_id.clone(),
                                        instance_name.clone(),
                                        game_version.clone(),
                                    ));
                                    self.worker.send(WorkerCommand::ScanExportCandidates {
                                        instance_id: instance_id.clone(),
                                    });
                                    keep_open = false;
                                }
                            });

                        ui.add_space(8.0);

                        // 2. Share Code (live!)
                        Frame::new()
                            .fill(BG_CARD)
                            .stroke(Stroke::new(1.0, ACCENT_PLAY))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new("2. Create 8-Character Share Code")
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.label(
                                    RichText::new(
                                        "Uploads modpack.json, optional icon, and scanned text configs to your share server (no .jar files or worlds). Expires in 7 days unless 'Keep' is checked.",
                                    )
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(6.0);
                                let btn = Button::new(
                                    RichText::new("Create Share Code...")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(ACCENT_PLAY);
                                if ui.add(btn).clicked() {
                                    self.export_wizard = Some(ExportWizardState::new(
                                        ExportMode::ShareCode,
                                        instance_id.clone(),
                                        instance_name.clone(),
                                        game_version.clone(),
                                    ));
                                    self.worker.send(WorkerCommand::ScanExportCandidates {
                                        instance_id: instance_id.clone(),
                                    });
                                    keep_open = false;
                                }
                            });

                        ui.add_space(8.0);

                        // 3. Publish Publicly / Update Published Pack
                        let existing_pub = self.published_packs.get(instance_id.as_str()).cloned();
                        Frame::new()
                            .fill(BG_CARD)
                            .stroke(Stroke::new(1.0, ACCENT_CRYSTAL))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new("3. Publish to Public Modpacks Browser")
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                if let Some(ref pub_rec) = existing_pub {
                                    ui.label(
                                        RichText::new(format!(
                                            "Currently linked to code {} (v{}, {}). Only you can update or delete it using your OS keyring owner key.",
                                            pub_rec.code,
                                            pub_rec.version,
                                            if pub_rec.is_public { "Public" } else { "Unlisted" }
                                        ))
                                        .size(12.0)
                                        .color(ACCENT_PLAY),
                                    );
                                    ui.add_space(6.0);
                                    ui.horizontal(|ui| {
                                        let upd_btn = Button::new(
                                            RichText::new("Publish New Version...")
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(ACCENT_CRYSTAL);
                                        if ui.add(upd_btn).clicked() {
                                            let mut wiz = ExportWizardState::new(
                                                ExportMode::UpdatePublished {
                                                    code: pub_rec.code.clone(),
                                                    is_public: true,
                                                },
                                                instance_id.clone(),
                                                instance_name.clone(),
                                                game_version.clone(),
                                            );
                                            wiz.pack_id = pub_rec.pack_id.clone();
                                            wiz.version = bump_patch_version(&pub_rec.version);
                                            self.export_wizard = Some(wiz);
                                            self.worker.send(WorkerCommand::ScanExportCandidates {
                                                instance_id: instance_id.clone(),
                                            });
                                            keep_open = false;
                                        }

                                        if ui
                                            .button(
                                                RichText::new("Delete from Server")
                                                    .color(ACCENT_DANGER),
                                            )
                                            .clicked()
                                        {
                                            self.modal = Some(ModalDialog::ConfirmDeletePublished {
                                                instance_id: instance_id.clone(),
                                                code: pub_rec.code.clone(),
                                                name: instance_name.clone(),
                                            });
                                            keep_open = false;
                                        }
                                    });
                                } else {
                                    ui.label(
                                        RichText::new(
                                            "List this modpack publicly in Hyxium Launcher's Public Modpacks browser. Anyone can preview and install it; you can publish version updates later.",
                                        )
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                    );
                                    ui.add_space(6.0);
                                    let pub_btn = Button::new(
                                        RichText::new("Publish Publicly...")
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(ACCENT_CRYSTAL);
                                    if ui.add(pub_btn).clicked() {
                                        self.export_wizard = Some(ExportWizardState::new(
                                            ExportMode::PublishPublic,
                                            instance_id.clone(),
                                            instance_name.clone(),
                                            game_version.clone(),
                                        ));
                                        self.worker.send(WorkerCommand::ScanExportCandidates {
                                            instance_id: instance_id.clone(),
                                        });
                                        keep_open = false;
                                    }
                                }
                            });

                        ui.add_space(12.0);
                        if ui.button("Close").clicked() {
                            keep_open = false;
                        }
                    });
            }
            ModalDialog::ReportPack { code, name, reason } => {
                egui::Window::new(format!("Report Modpack — {name}"))
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(400.0);
                        ui.label(
                            RichText::new(format!(
                                "Report pack '{name}' (code {code}) to the server operator. Reports are anonymous — no IP address or email is collected."
                            ))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(8.0);
                        ui.label("Reason (1–500 characters):");
                        ui.add(
                            egui::TextEdit::multiline(reason)
                                .hint_text("Describe why this pack should be reviewed (e.g. spam, leaked secrets, malicious configs)...")
                                .desired_rows(4)
                                .desired_width(380.0),
                        );
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            let can_send =
                                !reason.trim().is_empty() && reason.trim().len() <= 500;
                            let send_btn = Button::new(
                                RichText::new("Submit Report")
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACCENT_WARNING);
                            if ui.add_enabled(can_send, send_btn).clicked() {
                                self.worker.send(WorkerCommand::ReportSharedPack {
                                    code: code.clone(),
                                    reason: reason.trim().to_owned(),
                                });
                                keep_open = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep_open = false;
                            }
                        });
                    });
            }
            ModalDialog::ConfirmDeletePublished {
                instance_id,
                code,
                name,
            } => {
                egui::Window::new("Delete Published Modpack")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(390.0);
                        ui.label(format!(
                            "Remove '{name}' (code {code}) from the share server? Your local instance will NOT be affected."
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            let del_btn = Button::new(
                                RichText::new("Delete from Server")
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACCENT_DANGER);
                            if ui.add(del_btn).clicked() {
                                self.worker.send(WorkerCommand::DeletePublishedPack {
                                    instance_id: instance_id.clone(),
                                    code: code.clone(),
                                });
                                keep_open = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep_open = false;
                            }
                        });
                    });
            }
            ModalDialog::ShareCodeCreated { pack } => {
                egui::Window::new("Share Code Ready!")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(400.0);
                        ui.label(
                            RichText::new(format!(
                                "Shared '{}' v{} successfully.",
                                pack.name, pack.version
                            ))
                            .color(Color32::WHITE),
                        );
                        ui.add_space(10.0);

                        Frame::new()
                            .fill(BG_CARD_ACTIVE)
                            .stroke(Stroke::new(1.5, ACCENT_PLAY))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(14))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&pack.code)
                                            .monospace()
                                            .size(26.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let copy_btn = Button::new(
                                            RichText::new("Copy Code")
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(ACCENT_CRYSTAL);
                                        if ui.add(copy_btn).clicked() {
                                            ui.ctx().copy_text(pack.code.clone());
                                            self.set_info_banner(format!(
                                                "Copied share code '{}' to clipboard.",
                                                pack.code
                                            ));
                                        }
                                    });
                                });
                            });

                        ui.add_space(8.0);
                        let expiry_note = if pack.expires_at.is_some() {
                            "Expires automatically in 7 days."
                        } else {
                            "Kept permanently on the share server."
                        };
                        ui.label(RichText::new(expiry_note).size(12.0).color(TEXT_MUTED));
                        ui.label(
                            RichText::new(
                                "Your secret owner key was saved securely in your OS credential store (only you can update or delete this pack).",
                            )
                            .size(11.5)
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(12.0);
                        if ui.button("Done").clicked() {
                            keep_open = false;
                        }
                    });
            }
        }

        if keep_open {
            self.modal = Some(modal);
        }
    }
}

fn bump_patch_version(current: &str) -> String {
    let parts: Vec<&str> = current.trim().split('.').collect();
    if parts.len() == 3
        && let (Ok(maj), Ok(min), Ok(patch)) = (
            parts[0].parse::<u64>(),
            parts[1].parse::<u64>(),
            parts[2].parse::<u64>(),
        )
    {
        return format!("{maj}.{min}.{}", patch + 1);
    }
    format!("{}.1", current.trim())
}

fn non_empty_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn render_game_version_picker(
    ui: &mut egui::Ui,
    id_salt: &str,
    value: &mut String,
    known_versions: &[String],
) {
    ui.horizontal(|ui| {
        if !known_versions.is_empty() {
            let selected_label = if value.trim().is_empty() {
                "Any / Not set"
            } else {
                value.trim()
            };
            egui::ComboBox::from_id_salt(id_salt)
                .selected_text(selected_label)
                .width(175.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(value.trim().is_empty(), "Any / Not set")
                        .clicked()
                    {
                        value.clear();
                    }
                    for ver in known_versions {
                        if ui.selectable_label(value.trim() == ver, ver).clicked() {
                            *value = ver.clone();
                        }
                    }
                });
        }
        ui.add(
            egui::TextEdit::singleline(value)
                .hint_text(if known_versions.is_empty() {
                    "e.g. Early Access (optional)"
                } else {
                    "Or type custom version..."
                })
                .desired_width(if known_versions.is_empty() {
                    360.0
                } else {
                    195.0
                }),
        );
    });
}

fn non_empty_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn describe_link_kind(kind: &LinkKind) -> String {
    match kind {
        LinkKind::Missing => "Missing".to_owned(),
        LinkKind::RealDirectory => "Real folder".to_owned(),
        LinkKind::Link { target } => format!("Linked -> {}", redact_home_path(target)),
        LinkKind::OtherFile => "File (unexpected)".to_owned(),
    }
}
