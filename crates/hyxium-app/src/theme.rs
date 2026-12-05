use egui::{Color32, CornerRadius, Stroke, Visuals};

pub const BG_PRIMARY: Color32 = Color32::from_rgb(14, 14, 21);
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(19, 18, 29);
pub const BG_CARD: Color32 = Color32::from_rgb(25, 24, 38);
pub const BG_CARD_ACTIVE: Color32 = Color32::from_rgb(31, 28, 49);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(47, 43, 72);
pub const ACCENT_CRYSTAL: Color32 = Color32::from_rgb(138, 108, 255);
pub const ACCENT_PLAY: Color32 = Color32::from_rgb(46, 168, 114);
pub const ACCENT_DANGER: Color32 = Color32::from_rgb(198, 72, 84);
pub const ACCENT_WARNING: Color32 = Color32::from_rgb(228, 168, 66);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(154, 152, 178);

/// Applies the Hyxium Launcher dark obsidian & crystal theme.
pub fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG_PRIMARY;
    visuals.window_fill = BG_SIDEBAR;
    visuals.extreme_bg_color = Color32::from_rgb(10, 10, 16);
    visuals.faint_bg_color = BG_CARD;
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(138, 108, 255, 70);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT_CRYSTAL);

    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = Color32::from_rgb(34, 32, 50);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(7);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(48, 44, 72);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_CRYSTAL);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(7);

    visuals.widgets.active.bg_fill = Color32::from_rgb(66, 56, 104);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5, ACCENT_CRYSTAL);
    visuals.widgets.active.corner_radius = CornerRadius::same(7);

    ctx.set_visuals(visuals);
}
