use std::collections::BTreeMap;

use egui::{
    Align, Button, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke, Vec2,
};
use hyxium_core::{InstanceModsReport, WorldInfo};

use crate::theme::{
    ACCENT_CRYSTAL, ACCENT_PLAY, ACCENT_WARNING, BG_CARD, BG_CARD_ACTIVE, BORDER_SUBTLE, TEXT_MUTED,
};

/// User actions produced by the Worlds tab.
#[derive(Debug)]
pub enum WorldsUiAction {
    SetWorldModsBatch {
        world_folder: String,
        updates: Vec<(String, bool)>,
    },
    OpenSavesFolder,
    OpenWorldFolder(String),
    Refresh,
}

/// Renders the per-world list and `config.json` mod toggle editor for an instance.
pub fn render_worlds_panel(
    ui: &mut egui::Ui,
    worlds: Option<&[WorldInfo]>,
    mods_report: Option<&InstanceModsReport>,
    selected_world: &mut Option<String>,
    filter: &mut String,
    is_busy: bool,
    blocked_by_hytale: bool,
) -> Option<WorldsUiAction> {
    let mut action = None;

    ui.horizontal(|ui| {
        if ui.button("Open Saves Folder").clicked() {
            action = Some(WorldsUiAction::OpenSavesFolder);
        }
        if ui.add_enabled(!is_busy, Button::new("Refresh")).clicked() {
            action = Some(WorldsUiAction::Refresh);
        }
        ui.label(
            RichText::new(
                "Changes back up config.json automatically and keep all unknown fields intact.",
            )
            .size(12.0)
            .color(TEXT_MUTED),
        );
    });

    ui.add_space(10.0);

    let Some(worlds) = worlds else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Scanning instance worlds...").color(TEXT_MUTED));
        });
        return action;
    };

    if worlds.is_empty() {
        Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(22))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(
                        "No worlds found in this instance's Saves/ folder yet. Launch Hytale to create a world, then return here to toggle mods per world.",
                    )
                    .color(TEXT_MUTED),
                );
            });
        return action;
    }

    // Auto-select the first world if current selection is missing.
    let valid_selection = selected_world
        .as_deref()
        .is_some_and(|name| worlds.iter().any(|w| w.folder_name == name));
    if !valid_selection {
        *selected_world = worlds.first().map(|w| w.folder_name.clone());
    }

    let current_world = selected_world
        .as_deref()
        .and_then(|name| worlds.iter().find(|w| w.folder_name == name));

    ui.horizontal_top(|ui| {
        // Left column: world list
        ui.vertical(|ui| {
            ui.set_width(230.0);
            ui.label(RichText::new(format!("Worlds ({})", worlds.len())).strong());
            ui.add_space(6.0);

            ScrollArea::vertical()
                .id_salt("worlds_list_scroll")
                .show(ui, |ui| {
                    for world in worlds {
                        let is_sel = selected_world.as_deref() == Some(world.folder_name.as_str());
                        let fill = if is_sel { BG_CARD_ACTIVE } else { BG_CARD };
                        let stroke = if is_sel {
                            Stroke::new(1.5, ACCENT_CRYSTAL)
                        } else {
                            Stroke::new(1.0, BORDER_SUBTLE)
                        };

                        let resp = Frame::new()
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width(205.0);
                                ui.label(
                                    RichText::new(&world.folder_name)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                let enabled_in_world =
                                    world.mod_toggles.values().filter(|&&v| v).count();
                                let mode = world.game_mode.as_deref().unwrap_or("Unknown mode");
                                ui.label(
                                    RichText::new(format!("{mode} • {enabled_in_world} enabled"))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                            })
                            .response
                            .interact(egui::Sense::click());

                        if resp.clicked() {
                            *selected_world = Some(world.folder_name.clone());
                        }
                        ui.add_space(6.0);
                    }
                });
        });

        ui.add_space(14.0);

        // Right column: per-world mod toggles
        ui.vertical(|ui| {
            let Some(world) = current_world else {
                return;
            };

            if let Some(detail_action) =
                render_selected_world(ui, world, mods_report, filter, is_busy, blocked_by_hytale)
            {
                action = Some(detail_action);
            }
        });
    });

    action
}

struct WorldModRow {
    mod_id: String,
    display_name: String,
    version: Option<String>,
    installed_in_instance: bool,
    globally_enabled: bool,
    world_enabled: Option<bool>,
}

fn render_selected_world(
    ui: &mut egui::Ui,
    world: &WorldInfo,
    mods_report: Option<&InstanceModsReport>,
    filter: &mut String,
    is_busy: bool,
    blocked_by_hytale: bool,
) -> Option<WorldsUiAction> {
    let mut action = None;

    // Header
    Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(&world.folder_name)
                            .size(18.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    let mut subtitle = Vec::new();
                    if let Some(ref server) = world.server_name {
                        subtitle.push(server.clone());
                    }
                    if let Some(ref mode) = world.game_mode {
                        subtitle.push(format!("GameMode: {mode}"));
                    }
                    if !world.mod_config_dirs.is_empty() {
                        subtitle.push(format!(
                            "{} mod config folder(s)",
                            world.mod_config_dirs.len()
                        ));
                    }
                    if !subtitle.is_empty() {
                        ui.label(
                            RichText::new(subtitle.join("  •  "))
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    }
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Open World Folder").clicked() {
                        action = Some(WorldsUiAction::OpenWorldFolder(world.folder_name.clone()));
                    }
                });
            });
        });

    ui.add_space(10.0);

    // Combine installed mods with any mod IDs already stored in config.json.
    let mut rows_map: BTreeMap<String, WorldModRow> = BTreeMap::new();

    if let Some(report) = mods_report {
        for m in &report.mods {
            let Some(ref mod_id) = m.mod_id else {
                continue;
            };
            let world_enabled = world.mod_toggles.get(mod_id).copied();
            rows_map.insert(
                mod_id.clone(),
                WorldModRow {
                    mod_id: mod_id.clone(),
                    display_name: m.display_name().to_owned(),
                    version: m.manifest.as_ref().map(|mf| mf.version.clone()),
                    installed_in_instance: true,
                    globally_enabled: m.enabled,
                    world_enabled,
                },
            );
        }
    }

    for (mod_id, &enabled) in &world.mod_toggles {
        rows_map
            .entry(mod_id.clone())
            .or_insert_with(|| WorldModRow {
                mod_id: mod_id.clone(),
                display_name: mod_id
                    .split_once(':')
                    .map(|(_, n)| n.to_owned())
                    .unwrap_or_else(|| mod_id.clone()),
                version: None,
                installed_in_instance: false,
                globally_enabled: false,
                world_enabled: Some(enabled),
            });
    }

    let rows: Vec<WorldModRow> = rows_map.into_values().collect();
    let installed_ids: Vec<String> = rows
        .iter()
        .filter(|r| r.installed_in_instance && r.globally_enabled)
        .map(|r| r.mod_id.clone())
        .collect();

    // Batch actions & filter
    ui.horizontal(|ui| {
        let can_edit = !is_busy && !blocked_by_hytale;
        if ui
            .add_enabled(
                can_edit && !installed_ids.is_empty(),
                Button::new(RichText::new("Enable All Installed").color(ACCENT_PLAY)),
            )
            .clicked()
        {
            let updates = installed_ids.iter().map(|id| (id.clone(), true)).collect();
            action = Some(WorldsUiAction::SetWorldModsBatch {
                world_folder: world.folder_name.clone(),
                updates,
            });
        }

        if ui
            .add_enabled(can_edit && !rows.is_empty(), Button::new("Disable All"))
            .clicked()
        {
            let updates = rows.iter().map(|r| (r.mod_id.clone(), false)).collect();
            action = Some(WorldsUiAction::SetWorldModsBatch {
                world_folder: world.folder_name.clone(),
                updates,
            });
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(
                egui::TextEdit::singleline(filter)
                    .hint_text("Filter world mods...")
                    .desired_width(190.0),
            );
        });
    });

    ui.add_space(8.0);

    let query = filter.trim().to_lowercase();
    let visible: Vec<&WorldModRow> = rows
        .iter()
        .filter(|r| {
            query.is_empty()
                || r.display_name.to_lowercase().contains(&query)
                || r.mod_id.to_lowercase().contains(&query)
        })
        .collect();

    ScrollArea::vertical()
        .id_salt("world_mods_scroll")
        .show(ui, |ui| {
            if visible.is_empty() {
                ui.label(
                    RichText::new("No mods to toggle for this world yet.")
                        .color(TEXT_MUTED),
                );
            } else {
                for row in visible {
                    Frame::new()
                        .fill(BG_CARD)
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let mut checked = row.world_enabled.unwrap_or(false);
                                let resp = ui.add_enabled(
                                    !is_busy && !blocked_by_hytale,
                                    egui::Checkbox::without_text(&mut checked),
                                );
                                if resp.changed() {
                                    action = Some(WorldsUiAction::SetWorldModsBatch {
                                        world_folder: world.folder_name.clone(),
                                        updates: vec![(row.mod_id.clone(), checked)],
                                    });
                                }
                                if blocked_by_hytale {
                                    resp.on_disabled_hover_text(
                                        "Close Hytale before editing active instance world configs.",
                                    );
                                }

                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(&row.display_name)
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                        ui.label(
                                            RichText::new(&row.mod_id)
                                                .monospace()
                                                .size(11.5)
                                                .color(TEXT_MUTED),
                                        );
                                        if let Some(ref ver) = row.version
                                            && !ver.is_empty()
                                        {
                                            ui.label(
                                                RichText::new(format!("v{ver}"))
                                                    .size(11.0)
                                                    .color(ACCENT_CRYSTAL),
                                            );
                                        }
                                    });

                                    let mut status_notes = Vec::new();
                                    if row.world_enabled.is_none() {
                                        status_notes.push("Not yet listed in config.json");
                                    }
                                    if !row.installed_in_instance {
                                        status_notes.push("Not installed in this instance");
                                    } else if !row.globally_enabled {
                                        status_notes.push("Disabled globally in Mods tab");
                                    }
                                    if !status_notes.is_empty() {
                                        ui.label(
                                            RichText::new(status_notes.join(" • "))
                                                .size(11.0)
                                                .color(ACCENT_WARNING),
                                        );
                                    }
                                });
                            });
                        });
                    ui.add_space(6.0);
                }
            }

            // Show world-local mods & mod config directories for visibility.
            if !world.world_local_mod_files.is_empty() || !world.mod_config_dirs.is_empty() {
                ui.add_space(10.0);
                egui::CollapsingHeader::new(
                    RichText::new(format!(
                        "World-Local Mods ({}) & Config Folders ({})",
                        world.world_local_mod_files.len(),
                        world.mod_config_dirs.len()
                    ))
                    .color(TEXT_MUTED),
                )
                .show(ui, |ui| {
                    if !world.world_local_mod_files.is_empty() {
                        ui.label(RichText::new("World-local archives (Saves/<World>/mods/):").strong().size(12.0));
                        for f in &world.world_local_mod_files {
                            ui.label(RichText::new(format!("  • {f}")).monospace().size(11.5).color(TEXT_MUTED));
                        }
                        ui.add_space(6.0);
                    }
                    if !world.mod_config_dirs.is_empty() {
                        ui.label(RichText::new("Mod config folders:").strong().size(12.0));
                        for d in &world.mod_config_dirs {
                            ui.label(RichText::new(format!("  • {d}")).monospace().size(11.5).color(TEXT_MUTED));
                        }
                    }
                });
            }

            ui.add_space(Vec2::splat(6.0).y);
        });

    action
}
