use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use egui::{
    Align, Button, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke,
    TextureHandle, Vec2,
};
use hyxium_core::{
    ExportPlanRequest, ExportReview, ExportScanCandidates, FindingResolution, InstanceMeta,
    ModpackOrigin, ModpackPreview, ModpackUpdateDiff, PlannedEntryKind, SharedPackInfo,
    redact_home_path,
};

use crate::theme::{
    ACCENT_CRYSTAL, ACCENT_DANGER, ACCENT_PLAY, ACCENT_WARNING, BG_CARD, BG_CARD_ACTIVE,
    BORDER_SUBTLE, TEXT_MUTED,
};

/// Destination mode for the Modpack Export wizard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportMode {
    LocalZip,
    ShareCode,
    PublishPublic,
    UpdatePublished { code: String, is_public: bool },
}

impl ExportMode {
    pub fn is_server_upload(&self) -> bool {
        !matches!(self, Self::LocalZip)
    }
}

/// Step of the modpack export wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportStep {
    Configure,
    ReviewAndScan,
}

/// Interactive state for the `.zip` Modpack Export / Share Code wizard window.
pub struct ExportWizardState {
    pub mode: ExportMode,
    pub keep_forever: bool,
    pub instance_id: String,
    pub instance_name: String,
    pub candidates: Option<ExportScanCandidates>,
    pub step: ExportStep,

    // Metadata (author is NEVER defaulted to OS username)
    pub pack_id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub changelog: String,
    pub game_version: String,
    pub icon_path: Option<PathBuf>,

    // Selections
    pub selected_cf_mods: HashMap<String, (bool, bool)>, // file_name -> (included, required)
    pub selected_local_mods: HashMap<String, (bool, bool)>,
    pub local_mods_permission_confirmed: bool,
    pub selected_configs: HashSet<String>,
    pub selected_worlds: HashSet<String>, // Always empty (OFF) by default!

    // Review & Secret Scanner results
    pub review: Option<ExportReview>,
    pub resolutions: HashMap<String, FindingResolution>,
}

impl ExportWizardState {
    pub fn new(
        mode: ExportMode,
        instance_id: String,
        instance_name: String,
        game_version: Option<String>,
    ) -> Self {
        let keep_forever = matches!(
            mode,
            ExportMode::PublishPublic | ExportMode::UpdatePublished { .. }
        );
        Self {
            mode,
            keep_forever,
            instance_id,
            name: instance_name.clone(),
            instance_name,
            candidates: None,
            step: ExportStep::Configure,
            pack_id: String::new(),
            version: "1.0.0".to_owned(),
            author: String::new(),
            description: String::new(),
            changelog: String::new(),
            game_version: game_version.unwrap_or_default(),
            icon_path: None,
            selected_cf_mods: HashMap::new(),
            selected_local_mods: HashMap::new(),
            local_mods_permission_confirmed: false,
            selected_configs: HashSet::new(),
            selected_worlds: HashSet::new(),
            review: None,
            resolutions: HashMap::new(),
        }
    }

    pub fn apply_candidates(&mut self, cand: ExportScanCandidates) {
        if let Some(ref existing_id) = cand.existing_pack_id
            && self.pack_id.is_empty()
        {
            self.pack_id = existing_id.clone();
        }
        if let Some(ref gv) = cand.game_version
            && self.game_version.is_empty()
        {
            self.game_version = gv.clone();
        }

        self.selected_cf_mods.clear();
        self.selected_local_mods.clear();
        for m in &cand.mods {
            if m.curseforge.is_some() {
                self.selected_cf_mods
                    .insert(m.file_name.clone(), (true, true));
            } else {
                // Local mods default OFF so the user explicitly opts in and confirms permission.
                self.selected_local_mods
                    .insert(m.file_name.clone(), (false, true));
            }
        }

        self.selected_configs.clear();
        for c in &cand.configs {
            // Share server never accepts files under Saves/.
            if self.mode.is_server_upload() && c.rel_path.to_ascii_lowercase().starts_with("saves/")
            {
                continue;
            }
            self.selected_configs.insert(c.rel_path.clone());
        }

        // Worlds are strictly OFF by default.
        self.selected_worlds.clear();
        self.candidates = Some(cand);
    }

    pub fn apply_review(&mut self, review: ExportReview) {
        self.resolutions.clear();
        for f in &review.findings {
            self.resolutions
                .insert(f.id.clone(), FindingResolution::Unresolved);
        }
        self.review = Some(review);
        self.step = ExportStep::ReviewAndScan;
    }

    pub fn build_plan_request(&self) -> ExportPlanRequest {
        let mut selected_cf_mods = Vec::new();
        for (fname, &(inc, req)) in &self.selected_cf_mods {
            if inc {
                selected_cf_mods.push((fname.clone(), req));
            }
        }
        selected_cf_mods.sort_by(|a, b| a.0.cmp(&b.0));

        let mut selected_local_mods = Vec::new();
        if self.mode == ExportMode::LocalZip {
            for (fname, &(inc, req)) in &self.selected_local_mods {
                if inc {
                    selected_local_mods.push((fname.clone(), req));
                }
            }
            selected_local_mods.sort_by(|a, b| a.0.cmp(&b.0));
        }

        let mut selected_configs: Vec<String> = self
            .selected_configs
            .iter()
            .filter(|rel| {
                self.mode == ExportMode::LocalZip || !rel.to_ascii_lowercase().starts_with("saves/")
            })
            .cloned()
            .collect();
        selected_configs.sort();

        let mut selected_worlds: Vec<String> = if self.mode == ExportMode::LocalZip {
            self.selected_worlds.iter().cloned().collect()
        } else {
            Vec::new()
        };
        selected_worlds.sort();

        ExportPlanRequest {
            pack_id: if self.pack_id.trim().is_empty() {
                None
            } else {
                Some(self.pack_id.trim().to_owned())
            },
            name: self.name.trim().to_owned(),
            version: self.version.trim().to_owned(),
            author: self.author.trim().to_owned(),
            description: self.description.trim().to_owned(),
            changelog: self.changelog.trim().to_owned(),
            game_version: if self.game_version.trim().is_empty() {
                None
            } else {
                Some(self.game_version.trim().to_owned())
            },
            icon_path: self.icon_path.clone(),
            selected_cf_mods,
            selected_local_mods,
            local_mods_permission_confirmed: self.local_mods_permission_confirmed,
            selected_configs,
            selected_worlds,
        }
    }

    pub fn unresolved_finding_count(&self) -> usize {
        let Some(ref review) = self.review else {
            return 0;
        };
        review
            .findings
            .iter()
            .filter(|f| {
                self.resolutions
                    .get(&f.id)
                    .copied()
                    .unwrap_or(FindingResolution::Unresolved)
                    == FindingResolution::Unresolved
            })
            .count()
    }
}

/// Actions emitted by the Export Modpack wizard window.
#[derive(Debug)]
pub enum ExportWizardAction {
    PrepareReview(Box<ExportPlanRequest>),
    ExecuteExport {
        output_zip: PathBuf,
    },
    UploadShareCode {
        keep: bool,
        is_public: bool,
    },
    UpdatePublished {
        code: String,
        keep: bool,
        is_public: bool,
    },
    Close,
}

/// Renders the multi-step Export `.zip` Modpack / Create Share Code / Publish wizard window.
pub fn render_export_wizard_window(
    ctx: &egui::Context,
    state: &mut ExportWizardState,
    is_busy: bool,
) -> Option<ExportWizardAction> {
    let mut action = None;

    let window_title = match &state.mode {
        ExportMode::LocalZip => format!("Export .zip Modpack — {}", state.instance_name),
        ExportMode::ShareCode => format!("Create Share Code — {}", state.instance_name),
        ExportMode::PublishPublic => {
            format!("Publish to Public Modpacks — {}", state.instance_name)
        }
        ExportMode::UpdatePublished { code, .. } => {
            format!("Publish Update ({code}) — {}", state.instance_name)
        }
    };

    egui::Window::new(window_title)
        .collapsible(false)
        .resizable(true)
        .default_width(720.0)
        .default_height(600.0)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            let Some(cand) = state.candidates.clone() else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Scanning instance mods, configs, and worlds...");
                });
                ui.add_space(12.0);
                if ui.button("Cancel").clicked() {
                    action = Some(ExportWizardAction::Close);
                }
                return;
            };

            // Step indicator
            ui.horizontal(|ui| {
                let s1_color = if state.step == ExportStep::Configure {
                    ACCENT_CRYSTAL
                } else {
                    TEXT_MUTED
                };
                let s2_color = if state.step == ExportStep::ReviewAndScan {
                    ACCENT_CRYSTAL
                } else {
                    TEXT_MUTED
                };
                ui.label(RichText::new("1. Select Content & Info").strong().color(s1_color));
                ui.label(RichText::new("  →  ").color(TEXT_MUTED));
                ui.label(RichText::new("2. Review Files & Secret Scan").strong().color(s2_color));
            });
            ui.separator();
            ui.add_space(6.0);

            match state.step {
                ExportStep::Configure => {
                    ScrollArea::vertical()
                        .max_height(460.0)
                        .show(ui, |ui| {
                            // Pack Info
                            Frame::new()
                                .fill(BG_CARD)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(RichText::new("Pack Info").strong().color(Color32::WHITE));
                                    ui.add_space(6.0);

                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.label("Pack Name *");
                                            ui.add(
                                                egui::TextEdit::singleline(&mut state.name)
                                                    .desired_width(240.0),
                                            );
                                        });
                                        ui.add_space(10.0);
                                        ui.vertical(|ui| {
                                            ui.label("Version *");
                                            ui.add(
                                                egui::TextEdit::singleline(&mut state.version)
                                                    .hint_text("1.0.0")
                                                    .desired_width(110.0),
                                            );
                                        });
                                        ui.add_space(10.0);
                                        ui.vertical(|ui| {
                                            ui.label("Author (never auto-uses PC username)");
                                            ui.add(
                                                egui::TextEdit::singleline(&mut state.author)
                                                    .hint_text("Your display name")
                                                    .desired_width(200.0),
                                            );
                                        });
                                    });
                                    ui.add_space(6.0);
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.label("Game Version (optional)");
                                            ui.add(
                                                egui::TextEdit::singleline(&mut state.game_version)
                                                    .hint_text("e.g. Early Access")
                                                    .desired_width(180.0),
                                            );
                                        });
                                        ui.add_space(10.0);
                                        ui.vertical(|ui| {
                                            ui.label("Pack Icon (optional)");
                                            ui.horizontal(|ui| {
                                                if ui.button("Choose Image...").clicked()
                                                    && let Some(p) = rfd::FileDialog::new()
                                                        .add_filter(
                                                            "Images",
                                                            &["png", "jpg", "jpeg", "webp"],
                                                        )
                                                        .pick_file()
                                                {
                                                    state.icon_path = Some(p);
                                                }
                                                if let Some(ref p) = state.icon_path {
                                                    ui.label(
                                                        RichText::new(redact_home_path(p))
                                                            .size(11.0)
                                                            .color(TEXT_MUTED),
                                                    );
                                                    if ui.small_button("Clear").clicked() {
                                                        state.icon_path = None;
                                                    }
                                                }
                                            });
                                        });
                                    });
                                    ui.add_space(6.0);
                                    ui.label("Description");
                                    ui.add(
                                        egui::TextEdit::multiline(&mut state.description)
                                            .desired_rows(2)
                                            .desired_width(ui.available_width()),
                                    );
                                    ui.add_space(4.0);
                                    ui.label("Changelog");
                                    ui.add(
                                        egui::TextEdit::multiline(&mut state.changelog)
                                            .desired_rows(2)
                                            .desired_width(ui.available_width()),
                                    );
                                    if state.mode.is_server_upload() {
                                        ui.add_space(6.0);
                                        if matches!(state.mode, ExportMode::ShareCode) {
                                            ui.checkbox(
                                                &mut state.keep_forever,
                                                "Keep share code permanently (unchecked = expires after 7 days)",
                                            );
                                        } else {
                                            ui.label(
                                                RichText::new(
                                                    "Publicly published modpacks remain listed until updated or deleted by you.",
                                                )
                                                .size(11.5)
                                                .color(ACCENT_PLAY),
                                            );
                                        }
                                        ui.label(
                                            RichText::new(
                                                "Share server accepts only modpack.json, optional icon, and allowlisted text configs (no .jar binaries or worlds).",
                                            )
                                            .size(11.5)
                                            .color(TEXT_MUTED),
                                        );
                                    }
                                });

                            ui.add_space(10.0);

                            // CurseForge Mods (referenced by ID, never bundled)
                            let cf_mods: Vec<_> =
                                cand.mods.iter().filter(|m| m.curseforge.is_some()).collect();
                            let local_mods: Vec<_> =
                                cand.mods.iter().filter(|m| m.curseforge.is_none()).collect();

                            Frame::new()
                                .fill(BG_CARD)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(format!(
                                            "CurseForge Mods ({}) — referenced by ID, never bundled",
                                            cf_mods.len()
                                        ))
                                        .strong()
                                        .color(Color32::WHITE),
                                    );
                                    if cf_mods.is_empty() {
                                        ui.label(
                                            RichText::new("No CurseForge-linked mods installed.")
                                                .size(12.0)
                                                .color(TEXT_MUTED),
                                        );
                                    } else {
                                        for m in &cf_mods {
                                            let entry = state
                                                .selected_cf_mods
                                                .entry(m.file_name.clone())
                                                .or_insert((true, true));
                                            ui.horizontal(|ui| {
                                                ui.checkbox(&mut entry.0, &m.display_name);
                                                ui.label(
                                                    RichText::new(&m.file_name)
                                                        .size(11.5)
                                                        .color(TEXT_MUTED),
                                                );
                                                if entry.0 {
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            ui.checkbox(&mut entry.1, "Required");
                                                        },
                                                    );
                                                }
                                            });
                                        }
                                    }
                                });

                            ui.add_space(10.0);

                            // Local Mods (permission-gated bundling in .zip only)
                            if state.mode == ExportMode::LocalZip && !local_mods.is_empty() {
                                Frame::new()
                                    .fill(BG_CARD)
                                    .stroke(Stroke::new(1.0, ACCENT_WARNING))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::same(12))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new(format!(
                                                "Local Mods ({}) — .zip export only, requires permission",
                                                local_mods.len()
                                            ))
                                            .strong()
                                            .color(ACCENT_WARNING),
                                        );
                                        for m in &local_mods {
                                            let entry = state
                                                .selected_local_mods
                                                .entry(m.file_name.clone())
                                                .or_insert((false, true));
                                            ui.horizontal(|ui| {
                                                ui.checkbox(&mut entry.0, &m.display_name);
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{} ({})",
                                                        m.file_name,
                                                        format_bytes(m.size_bytes)
                                                    ))
                                                    .size(11.5)
                                                    .color(TEXT_MUTED),
                                                );
                                            });
                                        }
                                        let any_local_selected = state
                                            .selected_local_mods
                                            .values()
                                            .any(|(inc, _)| *inc);
                                        if any_local_selected {
                                            ui.add_space(6.0);
                                            ui.checkbox(
                                                &mut state.local_mods_permission_confirmed,
                                                RichText::new(
                                                    "I confirm I have permission from the author(s) to bundle and redistribute these local mod files in this .zip.",
                                                )
                                                .color(Color32::WHITE),
                                            );
                                        }
                                    });
                                ui.add_space(10.0);
                            }

                            // Allowlisted Config Files
                            Frame::new()
                                .fill(BG_CARD)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(format!(
                                            "Config Files ({}) — allowlisted text configs only (logs/backups/auth excluded)",
                                            cand.configs.len()
                                        ))
                                        .strong()
                                        .color(Color32::WHITE),
                                    );
                                    if cand.configs.is_empty() {
                                        ui.label(
                                            RichText::new("No allowlisted config files found.")
                                                .size(12.0)
                                                .color(TEXT_MUTED),
                                        );
                                    } else {
                                        for cfg in &cand.configs {
                                            let mut checked =
                                                state.selected_configs.contains(&cfg.rel_path);
                                            if ui
                                                .checkbox(
                                                    &mut checked,
                                                    format!(
                                                        "{} ({})",
                                                        cfg.rel_path,
                                                        format_bytes(cfg.size_bytes)
                                                    ),
                                                )
                                                .changed()
                                            {
                                                if checked {
                                                    state
                                                        .selected_configs
                                                        .insert(cfg.rel_path.clone());
                                                } else {
                                                    state.selected_configs.remove(&cfg.rel_path);
                                                }
                                            }
                                        }
                                    }
                                });

                            ui.add_space(10.0);

                            // Worlds (OFF by default, with player-data warning; Local .zip export only)
                            if state.mode == ExportMode::LocalZip {
                                Frame::new()
                                    .fill(BG_CARD)
                                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::same(12))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new(format!(
                                                "Worlds ({}) — off by default",
                                                cand.worlds.len()
                                            ))
                                            .strong()
                                            .color(Color32::WHITE),
                                        );
                                        ui.label(
                                            RichText::new(
                                                "Warning: Worlds can contain personal player data (usernames, signs, chat, coordinates, or passwords). Auth/token files are always excluded.",
                                            )
                                            .size(11.5)
                                            .color(ACCENT_WARNING),
                                        );
                                        for w in &cand.worlds {
                                            let mut checked =
                                                state.selected_worlds.contains(&w.folder_name);
                                            if ui
                                                .checkbox(
                                                    &mut checked,
                                                    format!(
                                                        "{} ({} files, {})",
                                                        w.folder_name,
                                                        w.file_count,
                                                        format_bytes(w.total_bytes)
                                                    ),
                                                )
                                                .changed()
                                            {
                                                if checked {
                                                    state
                                                        .selected_worlds
                                                        .insert(w.folder_name.clone());
                                                } else {
                                                    state.selected_worlds.remove(&w.folder_name);
                                                }
                                            }
                                        }
                                    });
                            }
                        });

                    ui.add_space(10.0);
                    let any_local_selected = state.mode == ExportMode::LocalZip
                        && state.selected_local_mods.values().any(|(inc, _)| *inc);
                    let perm_ok = !any_local_selected || state.local_mods_permission_confirmed;
                    let can_review = !is_busy
                        && !state.name.trim().is_empty()
                        && !state.version.trim().is_empty()
                        && perm_ok;

                    ui.horizontal(|ui| {
                        let next_btn = Button::new(
                            RichText::new("Review Files & Scan for Secrets →")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(ACCENT_CRYSTAL);
                        if ui.add_enabled(can_review, next_btn).clicked() {
                            action = Some(ExportWizardAction::PrepareReview(Box::new(
                                state.build_plan_request(),
                            )));
                        }
                        if ui.button("Cancel").clicked() {
                            action = Some(ExportWizardAction::Close);
                        }
                        if !perm_ok {
                            ui.label(
                                RichText::new(
                                    "Confirm local mod redistribution permission above to continue.",
                                )
                                .size(11.5)
                                .color(ACCENT_WARNING),
                            );
                        }
                    });
                }
                ExportStep::ReviewAndScan => {
                    let Some(review) = state.review.clone() else {
                        ui.label("Preparing export review...");
                        return;
                    };
                    let unresolved = state.unresolved_finding_count();

                    ScrollArea::vertical()
                        .max_height(460.0)
                        .show(ui, |ui| {
                            if !review.warnings.is_empty() {
                                Frame::new()
                                    .fill(Color32::from_rgb(48, 36, 18))
                                    .stroke(Stroke::new(1.0, ACCENT_WARNING))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        for w in &review.warnings {
                                            ui.label(RichText::new(w).color(ACCENT_WARNING));
                                        }
                                    });
                                ui.add_space(8.0);
                            }

                            // Secret & Personal Data Scanner Panel
                            let scanner_border = if unresolved > 0 {
                                ACCENT_DANGER
                            } else {
                                ACCENT_PLAY
                            };
                            Frame::new()
                                .fill(BG_CARD)
                                .stroke(Stroke::new(1.5, scanner_border))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let title = if review.findings.is_empty() {
                                            "Secret & Privacy Scan: Clean (0 findings)".to_owned()
                                        } else {
                                            format!(
                                                "Secret & Privacy Scan: {} finding(s) — {} unresolved",
                                                review.findings.len(),
                                                unresolved
                                            )
                                        };
                                        ui.label(
                                            RichText::new(title).strong().color(if unresolved > 0 {
                                                ACCENT_DANGER
                                            } else {
                                                ACCENT_PLAY
                                            }),
                                        );
                                        if !review.findings.is_empty() {
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui
                                                        .button("Redact All in Pack Copy")
                                                        .clicked()
                                                    {
                                                        for f in &review.findings {
                                                            state.resolutions.insert(
                                                                f.id.clone(),
                                                                FindingResolution::RedactInPack,
                                                            );
                                                        }
                                                    }
                                                },
                                            );
                                        }
                                    });

                                    if review.findings.is_empty() {
                                        ui.label(
                                            RichText::new(
                                                "No tokens, passwords, webhooks, emails, IPs, or personal paths were detected.",
                                            )
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new(
                                                "Export is blocked until every finding is resolved. Redaction edits ONLY the copy inside the exported .zip — your real files are never touched.",
                                            )
                                            .size(11.5)
                                            .color(TEXT_MUTED),
                                        );
                                        ui.add_space(6.0);

                                        for f in &review.findings {
                                            let cur = state
                                                .resolutions
                                                .entry(f.id.clone())
                                                .or_insert(FindingResolution::Unresolved);
                                            Frame::new()
                                                .fill(BG_CARD_ACTIVE)
                                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(Margin::same(8))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal_wrapped(|ui| {
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "[{}]",
                                                                f.kind.label()
                                                            ))
                                                            .strong()
                                                            .color(ACCENT_WARNING),
                                                        );
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "{}:{}",
                                                                f.rel_path, f.line_number
                                                            ))
                                                            .monospace()
                                                            .size(11.5)
                                                            .color(Color32::WHITE),
                                                        );
                                                    });
                                                    ui.label(
                                                        RichText::new(&f.preview)
                                                            .monospace()
                                                            .size(11.5)
                                                            .color(TEXT_MUTED),
                                                    );
                                                    ui.horizontal(|ui| {
                                                        ui.selectable_value(
                                                            cur,
                                                            FindingResolution::RedactInPack,
                                                            "Redact in Pack Copy",
                                                        );
                                                        ui.selectable_value(
                                                            cur,
                                                            FindingResolution::ExcludeFile,
                                                            "Exclude File",
                                                        );
                                                        ui.selectable_value(
                                                            cur,
                                                            FindingResolution::ConfirmedSafe,
                                                            "Confirm Safe",
                                                        );
                                                    });
                                                });
                                            ui.add_space(4.0);
                                        }
                                    }
                                });

                            ui.add_space(10.0);

                            // Every file that will be shared
                            let excluded_files: HashSet<&str> = review
                                .findings
                                .iter()
                                .filter(|f| {
                                    state.resolutions.get(&f.id).copied()
                                        == Some(FindingResolution::ExcludeFile)
                                })
                                .map(|f| f.rel_path.as_str())
                                .collect();

                            Frame::new()
                                .fill(BG_CARD)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(format!(
                                            "Files to Be Included in .zip ({} entries; {} CurseForge mod refs)",
                                            review.planned_entries.len(),
                                            review.manifest.curseforge_mods.len()
                                        ))
                                        .strong()
                                        .color(Color32::WHITE),
                                    );
                                    ui.add_space(4.0);
                                    for entry in &review.planned_entries {
                                        let is_excluded = entry
                                            .source_rel_path
                                            .as_deref()
                                            .is_some_and(|r| excluded_files.contains(r));
                                        let tag = match entry.kind {
                                            PlannedEntryKind::Manifest => "manifest",
                                            PlannedEntryKind::Icon => "icon",
                                            PlannedEntryKind::BundledLocalMod => "local mod",
                                            PlannedEntryKind::ConfigOverride => "config",
                                            PlannedEntryKind::WorldFile => "world",
                                        };
                                        ui.horizontal(|ui| {
                                            let mut text = RichText::new(&entry.zip_path)
                                                .monospace()
                                                .size(11.5);
                                            if is_excluded {
                                                text = text.strikethrough().color(ACCENT_DANGER);
                                            } else {
                                                text = text.color(Color32::WHITE);
                                            }
                                            ui.label(text);
                                            ui.label(
                                                RichText::new(format!(
                                                    "[{tag} • {}]{}",
                                                    format_bytes(entry.size_bytes),
                                                    if is_excluded { " (excluded)" } else { "" }
                                                ))
                                                .size(11.0)
                                                .color(TEXT_MUTED),
                                            );
                                        });
                                    }
                                });
                        });

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("← Back").clicked() {
                            state.step = ExportStep::Configure;
                        }
                        let can_export = !is_busy && unresolved == 0;
                        match &state.mode {
                            ExportMode::LocalZip => {
                                let export_btn = Button::new(
                                    RichText::new("Export .zip Modpack...")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(ACCENT_PLAY);
                                if ui.add_enabled(can_export, export_btn).clicked() {
                                    let default_file = format!(
                                        "{}-{}.zip",
                                        sanitize_filename_for_dialog(&state.name),
                                        sanitize_filename_for_dialog(&state.version)
                                    );
                                    if let Some(dest) = rfd::FileDialog::new()
                                        .set_file_name(&default_file)
                                        .add_filter("Hyxium Modpack (.zip)", &["zip"])
                                        .save_file()
                                    {
                                        action = Some(ExportWizardAction::ExecuteExport {
                                            output_zip: dest,
                                        });
                                    }
                                }
                            }
                            ExportMode::ShareCode => {
                                let upload_btn = Button::new(
                                    RichText::new("Upload & Get Share Code")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(ACCENT_PLAY);
                                if ui.add_enabled(can_export, upload_btn).clicked() {
                                    action = Some(ExportWizardAction::UploadShareCode {
                                        keep: state.keep_forever,
                                        is_public: false,
                                    });
                                }
                            }
                            ExportMode::PublishPublic => {
                                let pub_btn = Button::new(
                                    RichText::new("Publish to Public Modpacks")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(ACCENT_PLAY);
                                if ui.add_enabled(can_export, pub_btn).clicked() {
                                    action = Some(ExportWizardAction::UploadShareCode {
                                        keep: true,
                                        is_public: true,
                                    });
                                }
                            }
                            ExportMode::UpdatePublished { code, is_public } => {
                                let upd_btn = Button::new(
                                    RichText::new(format!("Publish Update ({code})"))
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(ACCENT_PLAY);
                                if ui.add_enabled(can_export, upd_btn).clicked() {
                                    action = Some(ExportWizardAction::UpdatePublished {
                                        code: code.clone(),
                                        keep: true,
                                        is_public: *is_public,
                                    });
                                }
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            action = Some(ExportWizardAction::Close);
                        }
                        if unresolved > 0 {
                            ui.label(
                                RichText::new(format!(
                                    "Resolve {unresolved} finding(s) above to continue."
                                ))
                                .size(11.5)
                                .color(ACCENT_DANGER),
                            );
                        }
                    });
                }
            }
        });

    action
}

/// Sub-tab inside the Modpacks navigation section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModpacksSubTab {
    PublicBrowser,
    ImportAndUpdates,
}

/// UI state for the Public Modpacks browser.
#[derive(Default)]
pub struct PublicBrowserState {
    pub search_query: String,
    pub game_version_filter: Option<String>,
    pub sort_by_downloads: bool,
    pub offset: u32,
    pub packs: Vec<SharedPackInfo>,
    pub has_loaded: bool,
}

/// Actions emitted by the Modpacks navigation section.
#[derive(Debug)]
pub enum ModpacksUiAction {
    SearchPublicPacks {
        offset: u32,
    },
    InstallPublicPack {
        code: String,
    },
    RequestReportPack {
        code: String,
        name: String,
    },
    FetchShareCode(String),
    PickZipToImport(PathBuf),
    ConfirmImport {
        zip_path: PathBuf,
        new_instance_name: String,
        share_code: Option<String>,
    },
    CancelImportPreview,
    CheckSharedPackUpdates,
    PreviewSharedPackUpdate {
        instance_id: String,
        code: String,
    },
    PickUpdateZip {
        instance_id: String,
        zip_path: PathBuf,
    },
    ConfirmApplyUpdate {
        instance_id: String,
        zip_path: PathBuf,
    },
    CancelUpdatePreview,
}

/// Renders the main Modpacks section (Public Browser, Share Code import, `.zip` import, safe updates).
#[allow(clippy::too_many_arguments)]
pub fn render_modpacks_section(
    ui: &mut egui::Ui,
    sub_tab: &mut ModpacksSubTab,
    public_browser: &mut PublicBrowserState,
    public_icons: &HashMap<String, TextureHandle>,
    known_game_versions: &[String],
    instances: &[InstanceMeta],
    origins: &HashMap<String, ModpackOrigin>,
    available_pack_updates: &HashMap<String, SharedPackInfo>,
    active_instance_id: Option<&str>,
    hytale_running: bool,
    share_code_input: &mut String,
    import_share_code: Option<&str>,
    import_preview: Option<&ModpackPreview>,
    import_instance_name: &mut String,
    update_diff: Option<&ModpackUpdateDiff>,
    is_busy: bool,
) -> Option<ModpacksUiAction> {
    let mut action = None;

    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new("Modpacks")
                    .size(24.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.label(
                RichText::new(
                    "Browse public modpacks, import by Share Code or .zip, and apply safe updates (preserving Saves & user mods).",
                )
                .size(12.5)
                .color(TEXT_MUTED),
            );
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let import_btn = Button::new(
                RichText::new("Import Modpack .zip...")
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(ACCENT_CRYSTAL)
            .min_size(Vec2::new(175.0, 34.0))
            .corner_radius(CornerRadius::same(8));
            if ui.add_enabled(!is_busy, import_btn).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Modpack (.zip)", &["zip"])
                    .pick_file()
            {
                *sub_tab = ModpacksSubTab::ImportAndUpdates;
                action = Some(ModpacksUiAction::PickZipToImport(path));
            }
        });
    });

    ui.add_space(10.0);

    // Sub-tabs: Public Browser | Import & Updates
    ui.horizontal(|ui| {
        let update_badge = if available_pack_updates.is_empty() {
            "Import & Updates".to_owned()
        } else {
            format!("Import & Updates ({} update)", available_pack_updates.len())
        };
        for (tab, label) in [
            (ModpacksSubTab::PublicBrowser, "Public Modpacks".to_owned()),
            (ModpacksSubTab::ImportAndUpdates, update_badge),
        ] {
            let selected = *sub_tab == tab;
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
                *sub_tab = tab;
                if tab == ModpacksSubTab::PublicBrowser && !public_browser.has_loaded && !is_busy {
                    action = Some(ModpacksUiAction::SearchPublicPacks { offset: 0 });
                }
            }
        }
    });

    ui.separator();
    ui.add_space(10.0);

    if *sub_tab == ModpacksSubTab::PublicBrowser {
        if let Some(browser_action) = render_public_browser(
            ui,
            public_browser,
            public_icons,
            known_game_versions,
            is_busy,
        ) {
            action = Some(browser_action);
        }
        return action;
    }

    ScrollArea::vertical()
        .id_salt("modpacks_main_scroll")
        .show(ui, |ui| {
            // 0. Import by 8-Character Share Code
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Import by Share Code")
                            .size(15.5)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let enter_pressed = ui
                            .add(
                                egui::TextEdit::singleline(share_code_input)
                                    .hint_text("Paste 8-character code (e.g. AB23-CD45)...")
                                    .desired_width(280.0),
                            )
                            .lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));

                        let can_fetch = !is_busy && !share_code_input.trim().is_empty();
                        let fetch_btn = Button::new(
                            RichText::new("Fetch & Preview")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(ACCENT_CRYSTAL);
                        if (ui.add_enabled(can_fetch, fetch_btn).clicked() || enter_pressed)
                            && can_fetch
                        {
                            action = Some(ModpacksUiAction::FetchShareCode(
                                share_code_input.trim().to_owned(),
                            ));
                        }
                    });
                });
            ui.add_space(12.0);

            // 1. Active Import Preview Panel
            if let Some(preview) = import_preview {
                let m = &preview.manifest;
                Frame::new()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.5, ACCENT_CRYSTAL))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!("Import Preview: {} v{}", m.name, m.version))
                                    .size(18.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            if let Some(code) = import_share_code {
                                Frame::new()
                                    .fill(Color32::from_rgba_unmultiplied(138, 108, 255, 44))
                                    .stroke(Stroke::new(1.0, ACCENT_CRYSTAL))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(8, 2))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(format!("Share Code: {code}"))
                                                .monospace()
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                    });
                            }
                        });
                        let author_str = if m.author.trim().is_empty() {
                            "Unknown author"
                        } else {
                            m.author.as_str()
                        };
                        let gv_str = m.game_version.as_deref().unwrap_or("Any Hytale version");
                        ui.label(
                            RichText::new(format!(
                                "by {author_str}  •  {gv_str}  •  {} uncompressed",
                                format_bytes(preview.total_uncompressed_bytes)
                            ))
                            .size(12.0)
                            .color(TEXT_MUTED),
                        );
                        if !m.description.trim().is_empty() {
                            ui.add_space(6.0);
                            ui.label(&m.description);
                        }
                        if !m.changelog.trim().is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("Changelog: {}", m.changelog))
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                            );
                        }

                        // Warnings (including .jar executable code warning!)
                        if !preview.warnings.is_empty() {
                            ui.add_space(8.0);
                            Frame::new()
                                .fill(Color32::from_rgb(52, 34, 18))
                                .stroke(Stroke::new(1.0, ACCENT_WARNING))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    for w in &preview.warnings {
                                        ui.label(RichText::new(w).color(ACCENT_WARNING));
                                    }
                                });
                        }

                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(format!(
                                "CurseForge Mods ({}) — downloaded on import",
                                m.curseforge_mods.len()
                            ))
                            .strong(),
                        );
                        for cf in &m.curseforge_mods {
                            ui.label(
                                RichText::new(format!(
                                    "  • {} (project {}, file {}){}",
                                    cf.file_name,
                                    cf.project_id,
                                    cf.file_id,
                                    if cf.required { "" } else { " [optional]" }
                                ))
                                .size(12.0)
                                .color(TEXT_MUTED),
                            );
                        }

                        if !m.bundled_local_mods.is_empty() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!(
                                    "Bundled Local Mods ({})",
                                    m.bundled_local_mods.len()
                                ))
                                .strong(),
                            );
                            for b in &m.bundled_local_mods {
                                ui.label(
                                    RichText::new(format!("  • {}", b.file_name))
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                            }
                        }

                        if !preview.override_files.is_empty() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!(
                                    "Config & Override Files ({})",
                                    preview.override_files.len()
                                ))
                                .strong(),
                            );
                            for rel in preview.override_files.iter().take(25) {
                                ui.label(
                                    RichText::new(format!("  • {rel}"))
                                        .monospace()
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                            }
                            if preview.override_files.len() > 25 {
                                ui.label(
                                    RichText::new(format!(
                                        "  ... and {} more file(s)",
                                        preview.override_files.len() - 25
                                    ))
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                                );
                            }
                        }

                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.label("New Instance Name:");
                            ui.add(
                                egui::TextEdit::singleline(import_instance_name)
                                    .desired_width(240.0),
                            );
                            let can_import = !is_busy && !import_instance_name.trim().is_empty();
                            let btn = Button::new(
                                RichText::new("Import into New Instance")
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACCENT_PLAY);
                            if ui.add_enabled(can_import, btn).clicked() {
                                action = Some(ModpacksUiAction::ConfirmImport {
                                    zip_path: preview.zip_path.clone(),
                                    new_instance_name: import_instance_name.trim().to_owned(),
                                    share_code: import_share_code.map(ToOwned::to_owned),
                                });
                            }
                            if ui.button("Cancel").clicked() {
                                action = Some(ModpacksUiAction::CancelImportPreview);
                            }
                        });
                    });
                ui.add_space(14.0);
            }

            // 2. Active Safe Update Diff Preview
            if let Some(diff) = update_diff {
                let blocked =
                    active_instance_id == Some(diff.instance_id.as_str()) && hytale_running;
                Frame::new()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.5, ACCENT_PLAY))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(format!(
                                "Safe Modpack Update Preview: {} ({} → {})",
                                diff.pack_name, diff.from_version, diff.to_version
                            ))
                            .size(17.0)
                            .strong()
                            .color(Color32::WHITE),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "Safety guarantee: Saves/ is NEVER touched, user-added mods stay intact, and changed configs are backed up before updating.",
                            )
                            .color(ACCENT_PLAY),
                        );

                        if !diff.warnings.is_empty() {
                            ui.add_space(6.0);
                            for w in &diff.warnings {
                                ui.label(RichText::new(w).size(12.0).color(ACCENT_WARNING));
                            }
                        }

                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!(
                                "Added mods: {}   •   Updated mods: {}   •   Removed pack mods: {}",
                                diff.added_cf_mods.len() + diff.added_bundled_mods.len(),
                                diff.updated_cf_mods.len() + diff.updated_bundled_mods.len(),
                                diff.removed_cf_mods.len() + diff.removed_bundled_mods.len()
                            ))
                            .strong(),
                        );

                        for m in &diff.added_cf_mods {
                            ui.label(
                                RichText::new(format!("  + {}", m.file_name)).color(ACCENT_PLAY),
                            );
                        }
                        for b in &diff.added_bundled_mods {
                            ui.label(
                                RichText::new(format!("  + {} (bundled)", b.file_name))
                                    .color(ACCENT_PLAY),
                            );
                        }
                        for (old, new) in &diff.updated_cf_mods {
                            ui.label(
                                RichText::new(format!("  ~ {} → {}", old.file_name, new.file_name))
                                    .color(ACCENT_CRYSTAL),
                            );
                        }
                        for (old, new) in &diff.updated_bundled_mods {
                            ui.label(
                                RichText::new(format!(
                                    "  ~ {} → {} (bundled)",
                                    old.file_name, new.file_name
                                ))
                                .color(ACCENT_CRYSTAL),
                            );
                        }
                        for m in &diff.removed_cf_mods {
                            ui.label(
                                RichText::new(format!("  - {} (to Recycle Bin)", m.file_name))
                                    .color(ACCENT_DANGER),
                            );
                        }
                        for b in &diff.removed_bundled_mods {
                            ui.label(
                                RichText::new(format!("  - {} (to Recycle Bin)", b.file_name))
                                    .color(ACCENT_DANGER),
                            );
                        }

                        if !diff.preserved_user_mods.is_empty() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!(
                                    "Preserved user-added mods ({}): {}",
                                    diff.preserved_user_mods.len(),
                                    diff.preserved_user_mods.join(", ")
                                ))
                                .size(12.0)
                                .color(ACCENT_PLAY),
                            );
                        }

                        if !diff.configs_to_update_with_backup.is_empty()
                            || !diff.configs_to_add.is_empty()
                        {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Configs: {} new, {} updated (backed up first)",
                                    diff.configs_to_add.len(),
                                    diff.configs_to_update_with_backup.len()
                                ))
                                .size(12.0)
                                .color(TEXT_MUTED),
                            );
                        }

                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            let btn = Button::new(
                                RichText::new("Apply Safe Update")
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACCENT_PLAY);
                            let resp = ui.add_enabled(!is_busy && !blocked, btn);
                            if resp.clicked() {
                                action = Some(ModpacksUiAction::ConfirmApplyUpdate {
                                    instance_id: diff.instance_id.clone(),
                                    zip_path: diff.zip_path.clone(),
                                });
                            }
                            if blocked {
                                resp.on_disabled_hover_text(
                                    "Close Hytale before updating the active instance.",
                                );
                            }
                            if ui.button("Cancel").clicked() {
                                action = Some(ModpacksUiAction::CancelUpdatePreview);
                            }
                        });
                    });
                ui.add_space(14.0);
            }

            // 3. Installed Modpack Instances (Check for Updates & Safe Update launcher)
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Installed Modpacks")
                                .size(16.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(!is_busy, Button::new("Check for Updates"))
                                .clicked()
                            {
                                action = Some(ModpacksUiAction::CheckSharedPackUpdates);
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Drag and drop a modpack .zip anywhere on this tab to import, check for share-server updates, or pick a newer .zip below to safely update.",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(10.0);

                    let tracked: Vec<(&InstanceMeta, &ModpackOrigin)> = instances
                        .iter()
                        .filter_map(|i| origins.get(&i.id).map(|o| (i, o)))
                        .collect();

                    if tracked.is_empty() {
                        ui.label(
                            RichText::new(
                                "No instances were imported from a modpack yet. Browse Public Modpacks, paste a Share Code, or import a .zip above.",
                            )
                            .color(TEXT_MUTED),
                        );
                    } else {
                        for (inst, origin) in tracked {
                            let remote_update = available_pack_updates.get(&inst.id);
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(&inst.name)
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                        if let Some(upd) = remote_update {
                                            Frame::new()
                                                .fill(Color32::from_rgba_unmultiplied(
                                                    46, 168, 114, 48,
                                                ))
                                                .stroke(Stroke::new(1.0, ACCENT_PLAY))
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(Margin::symmetric(6, 1))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "Update available: v{} → v{}",
                                                            origin.installed_version, upd.version
                                                        ))
                                                        .size(11.0)
                                                        .strong()
                                                        .color(ACCENT_PLAY),
                                                    );
                                                });
                                        }
                                    });
                                    let code_suffix = origin
                                        .share_code
                                        .as_deref()
                                        .map(|c| format!("  •  Code: {c}"))
                                        .unwrap_or_default();
                                    ui.label(
                                        RichText::new(format!(
                                            "Pack: {} v{}  •  {} tracked mod(s){code_suffix}",
                                            origin.pack_name,
                                            origin.installed_version,
                                            origin.managed_mod_files.len()
                                        ))
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add_enabled(!is_busy, Button::new("Update from .zip..."))
                                        .clicked()
                                        && let Some(path) = rfd::FileDialog::new()
                                            .add_filter("Modpack (.zip)", &["zip"])
                                            .pick_file()
                                    {
                                        action = Some(ModpacksUiAction::PickUpdateZip {
                                            instance_id: inst.id.clone(),
                                            zip_path: path,
                                        });
                                    }

                                    if let Some(upd) = remote_update {
                                        let upd_btn = Button::new(
                                            RichText::new("Preview & Update")
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(ACCENT_PLAY);
                                        if ui.add_enabled(!is_busy, upd_btn).clicked() {
                                            action =
                                                Some(ModpacksUiAction::PreviewSharedPackUpdate {
                                                    instance_id: inst.id.clone(),
                                                    code: upd.code.clone(),
                                                });
                                        }
                                    }
                                });
                            });
                            ui.separator();
                        }
                    }
                });
        });

    action
}

fn render_public_browser(
    ui: &mut egui::Ui,
    state: &mut PublicBrowserState,
    public_icons: &HashMap<String, TextureHandle>,
    known_game_versions: &[String],
    is_busy: bool,
) -> Option<ModpacksUiAction> {
    let mut action = None;

    // Search, game-version filter, and sort bar
    ui.horizontal_wrapped(|ui| {
        let enter_pressed = ui
            .add(
                egui::TextEdit::singleline(&mut state.search_query)
                    .hint_text("Search public modpacks...")
                    .desired_width(240.0),
            )
            .lost_focus()
            && ui.input(|i| i.key_pressed(egui::Key::Enter));

        let prev_ver = state.game_version_filter.clone();
        let ver_label = state
            .game_version_filter
            .as_deref()
            .unwrap_or("All Versions");
        egui::ComboBox::from_id_salt("public_modpacks_ver_filter")
            .selected_text(ver_label)
            .width(145.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.game_version_filter, None, "All Versions");
                for v in known_game_versions {
                    ui.selectable_value(&mut state.game_version_filter, Some(v.clone()), v);
                }
            });

        let prev_sort = state.sort_by_downloads;
        egui::ComboBox::from_id_salt("public_modpacks_sort")
            .selected_text(if state.sort_by_downloads {
                "Most Downloaded"
            } else {
                "Recently Updated"
            })
            .width(150.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.sort_by_downloads, false, "Recently Updated");
                ui.selectable_value(&mut state.sort_by_downloads, true, "Most Downloaded");
            });

        let search_btn = Button::new(RichText::new("Search").strong().color(Color32::WHITE))
            .fill(ACCENT_CRYSTAL);
        if (ui.add_enabled(!is_busy, search_btn).clicked()
            || enter_pressed
            || prev_ver != state.game_version_filter
            || prev_sort != state.sort_by_downloads)
            && !is_busy
        {
            action = Some(ModpacksUiAction::SearchPublicPacks { offset: 0 });
        }
        if ui.add_enabled(!is_busy, Button::new("Refresh")).clicked() {
            action = Some(ModpacksUiAction::SearchPublicPacks {
                offset: state.offset,
            });
        }
    });

    ui.add_space(10.0);

    if !state.has_loaded {
        Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(
                        "Click Refresh to browse public modpacks from your configured share server (Settings → Share Server URL).",
                    )
                    .color(TEXT_MUTED),
                );
            });
        return action;
    }

    if state.packs.is_empty() {
        Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(
                        "No public modpacks found. Publish one from any instance's Share button!",
                    )
                    .color(TEXT_MUTED),
                );
            });
        return action;
    }

    ScrollArea::vertical()
        .id_salt("public_modpacks_scroll")
        .show(ui, |ui| {
            for pack in &state.packs {
                Frame::new()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            if let Some(tex) = public_icons.get(&pack.code) {
                                ui.image((tex.id(), Vec2::splat(48.0)));
                            } else {
                                Frame::new()
                                    .fill(BG_CARD_ACTIVE)
                                    .corner_radius(CornerRadius::same(8))
                                    .show(ui, |ui| {
                                        ui.allocate_exact_size(
                                            Vec2::splat(48.0),
                                            egui::Sense::hover(),
                                        );
                                    });
                            }

                            ui.add_space(8.0);

                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(&pack.name)
                                            .size(16.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    ui.label(
                                        RichText::new(format!("v{}", pack.version))
                                            .size(12.0)
                                            .color(ACCENT_CRYSTAL),
                                    );
                                    if let Some(ref gv) = pack.game_version {
                                        Frame::new()
                                            .fill(Color32::from_rgba_unmultiplied(
                                                138, 108, 255, 34,
                                            ))
                                            .stroke(Stroke::new(1.0, ACCENT_CRYSTAL))
                                            .corner_radius(CornerRadius::same(5))
                                            .inner_margin(Margin::symmetric(6, 1))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(gv)
                                                        .size(10.5)
                                                        .color(Color32::WHITE),
                                                );
                                            });
                                    }
                                });

                                let author = if pack.author.trim().is_empty() {
                                    "Anonymous"
                                } else {
                                    pack.author.as_str()
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "by {author}  •  {} mods  •  {} downloads  •  Code: {}",
                                        pack.mod_count, pack.downloads, pack.code
                                    ))
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                                );

                                if !pack.description.trim().is_empty() {
                                    ui.label(
                                        RichText::new(&pack.description)
                                            .size(12.5)
                                            .color(Color32::from_gray(208)),
                                    );
                                }
                                if !pack.changelog.trim().is_empty() {
                                    ui.label(
                                        RichText::new(format!("Latest: {}", pack.changelog))
                                            .size(11.5)
                                            .color(TEXT_MUTED),
                                    );
                                }
                            });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let install_btn = Button::new(
                                    RichText::new("Install").strong().color(Color32::WHITE),
                                )
                                .fill(ACCENT_PLAY)
                                .min_size(Vec2::new(84.0, 30.0));
                                if ui.add_enabled(!is_busy, install_btn).clicked() {
                                    action = Some(ModpacksUiAction::InstallPublicPack {
                                        code: pack.code.clone(),
                                    });
                                }

                                if ui
                                    .add_enabled(
                                        !is_busy,
                                        Button::new(RichText::new("Report").color(ACCENT_WARNING)),
                                    )
                                    .clicked()
                                {
                                    action = Some(ModpacksUiAction::RequestReportPack {
                                        code: pack.code.clone(),
                                        name: pack.name.clone(),
                                    });
                                }
                            });
                        });
                    });
                ui.add_space(8.0);
            }

            // Pagination controls
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let can_prev = state.offset >= 20 && !is_busy;
                if ui
                    .add_enabled(can_prev, Button::new("← Previous"))
                    .clicked()
                {
                    action = Some(ModpacksUiAction::SearchPublicPacks {
                        offset: state.offset.saturating_sub(20),
                    });
                }
                let can_next = state.packs.len() >= 20 && !is_busy;
                if ui.add_enabled(can_next, Button::new("Next →")).clicked() {
                    action = Some(ModpacksUiAction::SearchPublicPacks {
                        offset: state.offset + 20,
                    });
                }
            });
        });

    action
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn sanitize_filename_for_dialog(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('-');
    if trimmed.is_empty() {
        "modpack".to_owned()
    } else {
        trimmed.to_owned()
    }
}
