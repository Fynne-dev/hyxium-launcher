use std::path::PathBuf;

use egui::{
    Align, Button, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke, Vec2,
};
use hyxium_core::{InstalledMod, InstanceModsReport, ModKind, WarningSeverity};

use crate::theme::{
    ACCENT_CRYSTAL, ACCENT_DANGER, ACCENT_PLAY, ACCENT_WARNING, BG_CARD, BORDER_SUBTLE, TEXT_MUTED,
};

/// User actions produced by the Mods panel.
#[derive(Debug)]
pub enum ModsUiAction {
    AddFiles(Vec<PathBuf>),
    ToggleEnabled {
        file_name: String,
        enabled: bool,
    },
    RequestRemove {
        file_name: String,
        display_name: String,
    },
    Refresh,
    OpenModsFolder,
}

/// Renders the local mods list, diagnostics warnings, and add/toggle/remove controls.
pub fn render_mods_panel(
    ui: &mut egui::Ui,
    report: Option<&InstanceModsReport>,
    filter: &mut String,
    is_busy: bool,
    blocked_by_hytale: bool,
) -> Option<ModsUiAction> {
    let mut action = None;

    // Toolbar
    ui.horizontal(|ui| {
        let add_btn = Button::new(
            RichText::new("+ Add Mod Files...")
                .strong()
                .color(Color32::WHITE),
        )
        .fill(ACCENT_CRYSTAL)
        .min_size(Vec2::new(145.0, 30.0));

        let add_resp = ui.add_enabled(!is_busy && !blocked_by_hytale, add_btn);
        if add_resp.clicked()
            && let Some(files) = rfd::FileDialog::new()
                .add_filter("Hytale Mods (.jar, .zip)", &["jar", "zip"])
                .pick_files()
            && !files.is_empty()
        {
            action = Some(ModsUiAction::AddFiles(files));
        }
        if blocked_by_hytale {
            add_resp.on_disabled_hover_text("Close Hytale before modifying active instance mods.");
        }

        if ui.button("Open Mods Folder").clicked() {
            action = Some(ModsUiAction::OpenModsFolder);
        }

        if ui.add_enabled(!is_busy, Button::new("Refresh")).clicked() {
            action = Some(ModsUiAction::Refresh);
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(
                egui::TextEdit::singleline(filter)
                    .hint_text("Filter mods...")
                    .desired_width(210.0),
            );
            if let Some(rep) = report {
                let enabled_count = rep.mods.iter().filter(|m| m.enabled).count();
                ui.label(
                    RichText::new(format!("{enabled_count}/{} enabled", rep.mods.len()))
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
            }
        });
    });

    ui.add_space(10.0);

    let Some(report) = report else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Scanning instance mods...").color(TEXT_MUTED));
        });
        return action;
    };

    // Diagnostic warnings card (missing deps, duplicates, version mismatches, invalid manifests)
    if !report.warnings.is_empty() {
        let has_errors = report
            .warnings
            .iter()
            .any(|w| w.severity() == WarningSeverity::Error);
        let stroke_color = if has_errors {
            ACCENT_DANGER
        } else {
            ACCENT_WARNING
        };
        let bg_color = if has_errors {
            Color32::from_rgb(52, 22, 28)
        } else {
            Color32::from_rgb(48, 38, 18)
        };

        Frame::new()
            .fill(bg_color)
            .stroke(Stroke::new(1.0, stroke_color))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(format!("Mod Diagnostics ({})", report.warnings.len()))
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.add_space(4.0);
                for warn in &report.warnings {
                    let prefix_color = match warn.severity() {
                        WarningSeverity::Error => ACCENT_DANGER,
                        WarningSeverity::Warning => ACCENT_WARNING,
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("•").strong().color(prefix_color));
                        ui.label(
                            RichText::new(warn.message())
                                .size(12.5)
                                .color(Color32::WHITE),
                        );
                    });
                }
            });
        ui.add_space(10.0);
    }

    let query = filter.trim().to_lowercase();
    let visible_mods: Vec<&InstalledMod> = report
        .mods
        .iter()
        .filter(|m| {
            if query.is_empty() {
                return true;
            }
            m.display_name().to_lowercase().contains(&query)
                || m.file_name.to_lowercase().contains(&query)
                || m.mod_id
                    .as_deref()
                    .is_some_and(|id| id.to_lowercase().contains(&query))
                || m.manifest
                    .as_ref()
                    .is_some_and(|mf| mf.description.to_lowercase().contains(&query))
        })
        .collect();

    if visible_mods.is_empty() {
        Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(22))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let msg = if report.mods.is_empty() {
                    "No mods installed in this instance yet. Drag and drop .jar or .zip files onto this window, or click '+ Add Mod Files...'."
                } else {
                    "No mods match your current search filter."
                };
                ui.label(RichText::new(msg).color(TEXT_MUTED));
            });
        return action;
    }

    ScrollArea::vertical().show(ui, |ui| {
        for m in visible_mods {
            if let Some(row_action) = render_mod_row(ui, m, is_busy, blocked_by_hytale) {
                action = Some(row_action);
            }
            ui.add_space(8.0);
        }

        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Tip: Drag and drop .jar or .zip mod files anywhere onto this window to install them into this instance.",
            )
            .size(11.5)
            .color(TEXT_MUTED),
        );
    });

    action
}

fn render_mod_row(
    ui: &mut egui::Ui,
    m: &InstalledMod,
    is_busy: bool,
    blocked_by_hytale: bool,
) -> Option<ModsUiAction> {
    let mut action = None;
    let card_bg = if m.enabled {
        BG_CARD
    } else {
        Color32::from_rgb(19, 19, 28)
    };

    Frame::new()
        .fill(card_bg)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                // Enable / disable toggle checkbox
                let mut enabled = m.enabled;
                let cb_resp = ui.add_enabled(
                    !is_busy && !blocked_by_hytale,
                    egui::Checkbox::without_text(&mut enabled),
                );
                if cb_resp.changed() {
                    action = Some(ModsUiAction::ToggleEnabled {
                        file_name: m.file_name.clone(),
                        enabled,
                    });
                }
                if blocked_by_hytale {
                    cb_resp.on_disabled_hover_text(
                        "Close Hytale before enabling or disabling active instance mods.",
                    );
                }

                ui.add_space(6.0);

                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        let name_color = if m.enabled {
                            Color32::WHITE
                        } else {
                            TEXT_MUTED
                        };
                        ui.label(
                            RichText::new(m.display_name())
                                .size(15.0)
                                .strong()
                                .color(name_color),
                        );

                        if let Some(ref id) = m.mod_id {
                            ui.label(RichText::new(id).monospace().size(11.5).color(TEXT_MUTED));
                        }

                        // Version badge
                        if m.manifest.is_some() {
                            badge(ui, &format!("v{}", m.version_display()), ACCENT_CRYSTAL);
                        }

                        // Mod kind badge
                        let (kind_label, kind_color) = match &m.kind {
                            ModKind::PluginJar => ("Plugin .jar", ACCENT_PLAY),
                            ModKind::AssetPackZip => ("Asset Pack .zip", ACCENT_CRYSTAL),
                            ModKind::WorldArchive => ("World Archive", ACCENT_WARNING),
                            ModKind::UnknownArchive { .. } => ("No Manifest", ACCENT_DANGER),
                        };
                        badge(ui, kind_label, kind_color);

                        if !m.enabled {
                            badge(ui, "DISABLED", TEXT_MUTED);
                        }
                    });

                    // Subtitle: authors + file info
                    let mut meta_parts = Vec::new();
                    if let Some(ref mf) = m.manifest
                        && !mf.authors.is_empty()
                    {
                        meta_parts.push(format!("by {}", mf.authors.join(", ")));
                    }
                    meta_parts.push(m.base_file_name.clone());
                    meta_parts.push(format_bytes(m.size_bytes));
                    if let Some(ref mf) = m.manifest
                        && let Some(ref sv) = mf.server_version
                        && !sv.trim().is_empty()
                    {
                        meta_parts.push(format!("Server: {sv}"));
                    }
                    ui.label(
                        RichText::new(meta_parts.join("  •  "))
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );

                    // Description snippet
                    if let Some(ref mf) = m.manifest
                        && !mf.description.trim().is_empty()
                    {
                        let mut desc: String = mf.description.chars().take(160).collect();
                        if mf.description.chars().count() > 160 {
                            desc.push_str("...");
                        }
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(desc)
                                .size(12.0)
                                .color(Color32::from_gray(205)),
                        );
                    }

                    // Dependencies summary
                    if let Some(ref mf) = m.manifest
                        && !mf.dependencies.is_empty()
                    {
                        let deps: Vec<String> = mf
                            .dependencies
                            .iter()
                            .map(|(k, v)| format!("{k} ({v})"))
                            .collect();
                        ui.label(
                            RichText::new(format!("Requires: {}", deps.join(", ")))
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                    }
                });

                // Right-aligned Remove button
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let remove_btn = Button::new(RichText::new("Remove").color(
                        if !is_busy && !blocked_by_hytale {
                            ACCENT_DANGER
                        } else {
                            TEXT_MUTED
                        },
                    ));
                    let resp = ui.add_enabled(!is_busy && !blocked_by_hytale, remove_btn);
                    if resp.clicked() {
                        action = Some(ModsUiAction::RequestRemove {
                            file_name: m.file_name.clone(),
                            display_name: m.display_name().to_owned(),
                        });
                    }
                });
            });
        });

    action
}

fn badge(ui: &mut egui::Ui, label: &str, color: Color32) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            36,
        ))
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(10.5).strong().color(color));
        });
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
