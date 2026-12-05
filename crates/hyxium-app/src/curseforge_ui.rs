use egui::{
    Align, Button, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke,
    TextureHandle, Vec2,
};
use hyxium_core::{
    AvailableModUpdate, CURSEFORGE_CONSOLE_URL, CfCategory, CfMod, CfModFile, CfPagination,
    CfSortField, ManualDownloadItem, redact_home_path,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::theme::{
    ACCENT_CRYSTAL, ACCENT_DANGER, ACCENT_PLAY, ACCENT_WARNING, BG_CARD, BG_CARD_ACTIVE,
    BORDER_SUBTLE, TEXT_MUTED,
};

/// Actions emitted by the CurseForge key setup screen.
#[derive(Debug)]
pub enum KeySetupAction {
    TestKey,
    SaveKey,
    Skip,
}

/// Renders the CurseForge API key setup screen when no key is configured or the key was rejected.
pub fn render_key_setup_screen(
    ui: &mut egui::Ui,
    key_input: &mut String,
    key_rejected: bool,
    test_feedback: Option<&(bool, String)>,
    is_busy: bool,
) -> Option<KeySetupAction> {
    let mut action = None;

    Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(
            1.5,
            if key_rejected {
                ACCENT_DANGER
            } else {
                ACCENT_CRYSTAL
            },
        ))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(22))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().min(640.0));

            let heading = if key_rejected {
                "CurseForge API Key Rejected"
            } else {
                "CurseForge API Key Setup"
            };
            ui.label(
                RichText::new(heading)
                    .size(20.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.add_space(8.0);

            if key_rejected {
                ui.label(
                    RichText::new(
                        "CurseForge returned HTTP 401/403 for your current key. Please check your key or enter a new one below.",
                    )
                    .color(ACCENT_WARNING),
                );
                ui.add_space(6.0);
            }

            ui.label(
                RichText::new(
                    "Why is a key needed? The official CurseForge API requires a personal API key to search, view details, and download Hytale mods. Builds from source do not include a built-in key.\n\nYour key is stored ONLY in your operating system's credential store (never in config files or logs) and is sent only over HTTPS to api.curseforge.com.",
                )
                .color(TEXT_MUTED),
            );

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui
                    .button(RichText::new("Open CurseForge Developer Console ↗").color(ACCENT_CRYSTAL))
                    .clicked()
                {
                    let _ = open::that(CURSEFORGE_CONSOLE_URL);
                }
                ui.label(
                    RichText::new(CURSEFORGE_CONSOLE_URL)
                        .monospace()
                        .size(11.5)
                        .color(TEXT_MUTED),
                );
            });

            ui.add_space(14.0);
            ui.label(RichText::new("Paste your CurseForge API key (hidden):").strong());
            ui.add_space(4.0);
            ui.add(
                egui::TextEdit::singleline(key_input)
                    .password(true)
                    .hint_text("Paste API key here...")
                    .desired_width(480.0),
            );

            if let Some((ok, msg)) = test_feedback {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(msg)
                        .color(if *ok { ACCENT_PLAY } else { ACCENT_DANGER }),
                );
            }

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let has_input = !key_input.trim().is_empty();
                if ui
                    .add_enabled(!is_busy && has_input, Button::new("Test"))
                    .clicked()
                {
                    action = Some(KeySetupAction::TestKey);
                }

                let save_btn =
                    Button::new(RichText::new("Save").strong().color(Color32::WHITE))
                        .fill(ACCENT_PLAY)
                        .min_size(Vec2::new(90.0, 30.0));
                if ui.add_enabled(!is_busy && has_input, save_btn).clicked() {
                    action = Some(KeySetupAction::SaveKey);
                }

                if ui.button("Skip for now").clicked() {
                    action = Some(KeySetupAction::Skip);
                }
            });

            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "Without a key, instances, local .jar/.zip mods, world toggles, and .zip packs still work.",
                )
                .size(11.5)
                .color(TEXT_MUTED),
            );
        });

    action
}

/// Actions emitted by the CurseForge mod browser view.
#[derive(Debug)]
pub enum CfBrowseAction {
    Search {
        index: u32,
    },
    SelectMod(CfMod),
    CloseDetails,
    InstallMod {
        project_id: u64,
        file_id: Option<u64>,
    },
    OpenOnCurseForge(String),
}

/// UI state for the CurseForge mod browser (in-memory only; never written to disk).
pub struct CfBrowseState {
    pub game_id: Option<u64>,
    pub categories: Vec<CfCategory>,
    pub game_versions: Vec<String>,
    pub search_text: String,
    pub selected_category_id: Option<u64>,
    pub selected_game_version: Option<String>,
    pub sort_field: CfSortField,
    pub results: Vec<CfMod>,
    pub pagination: CfPagination,
    pub has_searched: bool,
    pub selected_mod: Option<CfMod>,
    pub selected_mod_description: Option<String>,
    pub selected_mod_files: Vec<CfModFile>,
    pub loading_details: bool,
}

impl Default for CfBrowseState {
    fn default() -> Self {
        Self {
            game_id: None,
            categories: Vec::new(),
            game_versions: Vec::new(),
            search_text: String::new(),
            selected_category_id: None,
            selected_game_version: None,
            sort_field: CfSortField::Popularity,
            results: Vec::new(),
            pagination: CfPagination::default(),
            has_searched: false,
            selected_mod: None,
            selected_mod_description: None,
            selected_mod_files: Vec::new(),
            loading_details: false,
        }
    }
}

/// Renders the CurseForge Hytale mod browser and optional mod details panel.
pub fn render_curseforge_browser(
    ui: &mut egui::Ui,
    state: &mut CfBrowseState,
    remote_icons: &HashMap<u64, TextureHandle>,
    is_busy: bool,
    blocked_by_hytale: bool,
) -> Option<CfBrowseAction> {
    let mut action = None;

    // If a mod is selected, show its Details & Versions view.
    if let Some(cf_mod) = state.selected_mod.clone() {
        return render_mod_details(
            ui,
            &cf_mod,
            state.selected_mod_description.as_deref(),
            &state.selected_mod_files,
            state.loading_details,
            remote_icons.get(&cf_mod.id),
            is_busy,
            blocked_by_hytale,
        );
    }

    // Search & filter bar
    ui.horizontal_wrapped(|ui| {
        let enter_pressed = ui
            .add(
                egui::TextEdit::singleline(&mut state.search_text)
                    .hint_text("Search Hytale mods on CurseForge...")
                    .desired_width(260.0),
            )
            .lost_focus()
            && ui.input(|i| i.key_pressed(egui::Key::Enter));

        // Category filter dropdown (dynamically loaded from API)
        let current_cat_label = state
            .selected_category_id
            .and_then(|id| state.categories.iter().find(|c| c.id == id))
            .map(|c| c.name.as_str())
            .unwrap_or("All Categories");

        let prev_cat = state.selected_category_id;
        egui::ComboBox::from_id_salt("cf_category_filter")
            .selected_text(current_cat_label)
            .width(160.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.selected_category_id, None, "All Categories");
                for cat in &state.categories {
                    ui.selectable_value(&mut state.selected_category_id, Some(cat.id), &cat.name);
                }
            });

        // Game version filter dropdown (auto-synced to target instance, overrideable here)
        let current_ver_label = state
            .selected_game_version
            .as_deref()
            .unwrap_or("All Versions")
            .to_owned();
        let prev_ver = state.selected_game_version.clone();
        egui::ComboBox::from_id_salt("cf_game_version_filter")
            .selected_text(current_ver_label)
            .width(150.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.selected_game_version, None, "All Versions");
                if let Some(ref cur) = prev_ver
                    && !state.game_versions.iter().any(|v| v == cur)
                {
                    ui.selectable_value(&mut state.selected_game_version, Some(cur.clone()), cur);
                }
                for ver in &state.game_versions {
                    ui.selectable_value(&mut state.selected_game_version, Some(ver.clone()), ver);
                }
            });

        // Sort dropdown
        let prev_sort = state.sort_field;
        egui::ComboBox::from_id_salt("cf_sort_filter")
            .selected_text(state.sort_field.label())
            .width(140.0)
            .show_ui(ui, |ui| {
                for &field in CfSortField::all() {
                    ui.selectable_value(&mut state.sort_field, field, field.label());
                }
            });

        let search_btn = Button::new(RichText::new("Search").strong().color(Color32::WHITE))
            .fill(ACCENT_CRYSTAL);
        if (ui.add_enabled(!is_busy, search_btn).clicked()
            || enter_pressed
            || prev_cat != state.selected_category_id
            || prev_ver != state.selected_game_version
            || prev_sort != state.sort_field)
            && !is_busy
        {
            action = Some(CfBrowseAction::Search { index: 0 });
        }
    });

    ui.add_space(10.0);

    if !state.has_searched {
        Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Loading Hytale mods from CurseForge, or click Search above.")
                        .color(TEXT_MUTED),
                );
            });
        return action;
    }

    if state.results.is_empty() {
        Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("No matching Hytale mods found on CurseForge.").color(TEXT_MUTED),
                );
            });
        return action;
    }

    ScrollArea::vertical()
        .id_salt("cf_search_results")
        .show(ui, |ui| {
            for cf_mod in &state.results {
                Frame::new()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            if let Some(tex) = remote_icons.get(&cf_mod.id) {
                                ui.image((tex.id(), Vec2::splat(48.0)));
                            } else {
                                Frame::new()
                                    .fill(BG_CARD_ACTIVE)
                                    .corner_radius(CornerRadius::same(8))
                                    .show(ui, |ui| {
                                        ui.allocate_exact_size(Vec2::splat(48.0), egui::Sense::hover());
                                    });
                            }

                            ui.add_space(8.0);

                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(&cf_mod.name)
                                            .size(15.5)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    if !cf_mod.allows_third_party_download() {
                                        Frame::new()
                                            .fill(Color32::from_rgba_unmultiplied(228, 168, 66, 36))
                                            .stroke(Stroke::new(1.0, ACCENT_WARNING))
                                            .corner_radius(CornerRadius::same(5))
                                            .inner_margin(Margin::symmetric(6, 1))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new("Manual Download")
                                                        .size(10.5)
                                                        .strong()
                                                        .color(ACCENT_WARNING),
                                                );
                                            });
                                    }
                                });

                                ui.label(
                                    RichText::new(format!(
                                        "by {}  •  {} downloads",
                                        cf_mod.author_names(),
                                        format_downloads(cf_mod.download_count)
                                    ))
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                                );

                                if !cf_mod.summary.trim().is_empty() {
                                    ui.label(
                                        RichText::new(&cf_mod.summary)
                                            .size(12.5)
                                            .color(Color32::from_gray(208)),
                                    );
                                }
                            });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let install_label = if cf_mod.allows_third_party_download() {
                                    "Install"
                                } else {
                                    "Manual..."
                                };
                                let install_btn = Button::new(
                                    RichText::new(install_label)
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(if cf_mod.allows_third_party_download() {
                                    ACCENT_PLAY
                                } else {
                                    ACCENT_WARNING
                                })
                                .min_size(Vec2::new(84.0, 30.0));

                                let resp =
                                    ui.add_enabled(!is_busy && !blocked_by_hytale, install_btn);
                                if resp.clicked() {
                                    action = Some(CfBrowseAction::InstallMod {
                                        project_id: cf_mod.id,
                                        file_id: None,
                                    });
                                }
                                if blocked_by_hytale {
                                    resp.on_disabled_hover_text(
                                        "Close Hytale before installing mods into the active instance.",
                                    );
                                }

                                if ui.button("Details").clicked() {
                                    action = Some(CfBrowseAction::SelectMod(cf_mod.clone()));
                                }
                            });
                        });
                    });
                ui.add_space(8.0);
            }

            // Pagination controls
            let page_size = state.pagination.page_size.max(20);
            let current_idx = state.pagination.index;
            let total = state.pagination.total_count;
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let can_prev = current_idx >= page_size && !is_busy;
                if ui.add_enabled(can_prev, Button::new("← Previous")).clicked() {
                    action = Some(CfBrowseAction::Search {
                        index: current_idx.saturating_sub(page_size),
                    });
                }

                let shown_start = current_idx + 1;
                let shown_end = (current_idx + state.results.len() as u32).min(total.max(state.results.len() as u32));
                ui.label(
                    RichText::new(format!("Showing {shown_start}–{shown_end} of {total}"))
                        .size(12.0)
                        .color(TEXT_MUTED),
                );

                let can_next = current_idx + page_size < total && !is_busy;
                if ui.add_enabled(can_next, Button::new("Next →")).clicked() {
                    action = Some(CfBrowseAction::Search {
                        index: current_idx + page_size,
                    });
                }
            });
        });

    action
}

#[allow(clippy::too_many_arguments)]
fn render_mod_details(
    ui: &mut egui::Ui,
    cf_mod: &CfMod,
    description_text: Option<&str>,
    files: &[CfModFile],
    loading_details: bool,
    icon_tex: Option<&TextureHandle>,
    is_busy: bool,
    blocked_by_hytale: bool,
) -> Option<CfBrowseAction> {
    let mut action = None;

    ui.horizontal(|ui| {
        if ui.button("← Back to Search").clicked() {
            action = Some(CfBrowseAction::CloseDetails);
        }
        ui.add_space(8.0);
        if let Some(tex) = icon_tex {
            ui.image((tex.id(), Vec2::splat(36.0)));
        }
        ui.label(
            RichText::new(&cf_mod.name)
                .size(19.0)
                .strong()
                .color(Color32::WHITE),
        );

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Open on CurseForge ↗").clicked() {
                action = Some(CfBrowseAction::OpenOnCurseForge(cf_mod.website_url()));
            }
            let install_btn = Button::new(
                RichText::new("Install Latest")
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(ACCENT_PLAY);
            if ui
                .add_enabled(!is_busy && !blocked_by_hytale, install_btn)
                .clicked()
            {
                action = Some(CfBrowseAction::InstallMod {
                    project_id: cf_mod.id,
                    file_id: None,
                });
            }
        });
    });

    ui.label(
        RichText::new(format!(
            "by {}  •  {} downloads  •  Project ID {}",
            cf_mod.author_names(),
            format_downloads(cf_mod.download_count),
            cf_mod.id
        ))
        .size(12.0)
        .color(TEXT_MUTED),
    );
    ui.add_space(10.0);

    ScrollArea::vertical()
        .id_salt("cf_mod_details_scroll")
        .show(ui, |ui| {
            // Plain formatted description
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Description").size(15.0).strong());
                    ui.add_space(6.0);
                    if loading_details && description_text.is_none() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("Loading description...").color(TEXT_MUTED));
                        });
                    } else {
                        let text = description_text
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(&cf_mod.summary);
                        ui.label(RichText::new(text).color(Color32::from_gray(215)));
                    }
                });

            ui.add_space(12.0);

            // Versions / Files list
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("Available Versions ({})", files.len()))
                            .size(15.0)
                            .strong(),
                    );
                    ui.add_space(8.0);

                    if loading_details && files.is_empty() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("Loading files...").color(TEXT_MUTED));
                        });
                    } else if files.is_empty() {
                        ui.label(
                            RichText::new("No files listed for this project.").color(TEXT_MUTED),
                        );
                    } else {
                        for file in files {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        let label = if file.display_name.trim().is_empty() {
                                            &file.file_name
                                        } else {
                                            &file.display_name
                                        };
                                        ui.label(
                                            RichText::new(label).strong().color(Color32::WHITE),
                                        );
                                        ui.label(
                                            RichText::new(file.release_label())
                                                .size(11.0)
                                                .color(ACCENT_CRYSTAL),
                                        );
                                        if file.download_url.is_none()
                                            || !cf_mod.allows_third_party_download()
                                        {
                                            ui.label(
                                                RichText::new("Manual Download")
                                                    .size(11.0)
                                                    .color(ACCENT_WARNING),
                                            );
                                        }
                                    });
                                    let versions = if file.game_versions.is_empty() {
                                        "Any version".to_owned()
                                    } else {
                                        file.game_versions.join(", ")
                                    };
                                    let date_short =
                                        file.file_date.get(..10).unwrap_or(&file.file_date);
                                    ui.label(
                                        RichText::new(format!(
                                            "{}  •  {}  •  {}",
                                            file.file_name, versions, date_short
                                        ))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                    );
                                });

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add_enabled(
                                            !is_busy && !blocked_by_hytale,
                                            Button::new("Install"),
                                        )
                                        .clicked()
                                    {
                                        action = Some(CfBrowseAction::InstallMod {
                                            project_id: cf_mod.id,
                                            file_id: Some(file.id),
                                        });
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

/// Renders the available updates panel with "Update All" and per-mod update buttons.
pub fn render_updates_banner(
    ui: &mut egui::Ui,
    updates: &[AvailableModUpdate],
    is_busy: bool,
    blocked_by_hytale: bool,
) -> Option<Vec<AvailableModUpdate>> {
    if updates.is_empty() {
        return None;
    }

    let mut to_apply = None;

    Frame::new()
        .fill(Color32::from_rgb(24, 38, 48))
        .stroke(Stroke::new(1.0, ACCENT_CRYSTAL))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} CurseForge Mod Update(s) Available",
                        updates.len()
                    ))
                    .strong()
                    .color(Color32::WHITE),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let btn =
                        Button::new(RichText::new("Update All").strong().color(Color32::WHITE))
                            .fill(ACCENT_PLAY);
                    if ui
                        .add_enabled(!is_busy && !blocked_by_hytale, btn)
                        .clicked()
                    {
                        to_apply = Some(updates.to_vec());
                    }
                });
            });

            ui.add_space(6.0);
            for upd in updates {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&upd.mod_name).strong().color(Color32::WHITE));
                    ui.label(
                        RichText::new(format!(
                            "{}  →  {}",
                            upd.installed_file_name, upd.latest_file_name
                        ))
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    if !upd.allow_third_party_download {
                        ui.label(RichText::new("(Manual)").size(11.0).color(ACCENT_WARNING));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(!is_busy && !blocked_by_hytale, Button::new("Update"))
                            .clicked()
                        {
                            to_apply = Some(vec![upd.clone()]);
                        }
                    });
                });
            }
        });

    to_apply
}

/// Actions emitted by the Manual Download window.
#[derive(Debug)]
pub enum ManualWindowAction {
    ScanNow,
    PickFileForItem {
        item: ManualDownloadItem,
        picked: PathBuf,
    },
    ChangeWatchDir(PathBuf),
    Close,
}

/// Renders the Manual Download window for author-opt-out mods or no-key workflows.
#[allow(clippy::too_many_arguments)]
pub fn render_manual_download_window(
    ctx: &egui::Context,
    instance_name: &str,
    pending: &[ManualDownloadItem],
    completed_names: &[String],
    watch_enabled: &mut bool,
    watch_dir: &Path,
    is_busy: bool,
) -> Option<ManualWindowAction> {
    let mut action = None;

    egui::Window::new(format!("Manual Mod Downloads — {instance_name}"))
        .collapsible(false)
        .resizable(true)
        .default_width(580.0)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(
                    "These mods cannot be downloaded automatically (the author disabled third-party downloads or no API key is set). Download each file from CurseForge, then match it safely by hash.",
                )
                .color(TEXT_MUTED),
            );
            ui.add_space(10.0);

            // Opt-in Downloads folder watcher controls
            Frame::new()
                .fill(BG_CARD)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.checkbox(
                        watch_enabled,
                        "Watch Downloads folder ONLY while this window is open (matches by file hash, ignores other files)",
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Folder: {}", redact_home_path(watch_dir)))
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                        if ui.button("Change...").clicked()
                            && let Some(dir) = rfd::FileDialog::new().pick_folder()
                        {
                            action = Some(ManualWindowAction::ChangeWatchDir(dir));
                        }
                        if ui
                            .add_enabled(!is_busy && !pending.is_empty(), Button::new("Scan Now"))
                            .clicked()
                        {
                            action = Some(ManualWindowAction::ScanNow);
                        }
                    });
                });

            ui.add_space(10.0);

            ScrollArea::vertical()
                .max_height(300.0)
                .show(ui, |ui| {
                    for item in pending {
                        Frame::new()
                            .fill(BG_CARD)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(&item.mod_name)
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                        ui.label(
                                            RichText::new(&item.file_name)
                                                .monospace()
                                                .size(11.5)
                                                .color(TEXT_MUTED),
                                        );
                                        if let Some(ref sha1) = item.expected_sha1 {
                                            let short = sha1.get(..12).unwrap_or(sha1);
                                            ui.label(
                                                RichText::new(format!("Expected SHA-1: {short}..."))
                                                    .size(11.0)
                                                    .color(TEXT_MUTED),
                                            );
                                        }
                                    });

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui
                                            .add_enabled(!is_busy, Button::new("Pick File..."))
                                            .clicked()
                                            && let Some(picked) = rfd::FileDialog::new()
                                                .add_filter("Mod archive", &["jar", "zip"])
                                                .pick_file()
                                        {
                                            action = Some(ManualWindowAction::PickFileForItem {
                                                item: item.clone(),
                                                picked,
                                            });
                                        }
                                        if ui.button("Open Page ↗").clicked() {
                                            let _ = open::that(&item.website_url);
                                        }
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }

                    for name in completed_names {
                        ui.label(
                            RichText::new(format!("✓ Matched & installed: {name}"))
                                .color(ACCENT_PLAY),
                        );
                    }
                });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let close_label = if pending.is_empty() { "Done" } else { "Close" };
                if ui.button(close_label).clicked() {
                    action = Some(ManualWindowAction::Close);
                }
            });
        });

    action
}

fn format_downloads(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}K", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}
