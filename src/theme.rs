//! DarkOne-inspired foobar2000 palette (charcoal / cool gray, blue selection).

use eframe::egui::{self, Color32, Rounding, Stroke, Visuals};

pub const BG: Color32 = Color32::from_rgb(28, 30, 34);
pub const BG_PANEL: Color32 = Color32::from_rgb(22, 24, 28);
pub const BG_RAISED: Color32 = Color32::from_rgb(36, 39, 45);
pub const BG_SELECTED: Color32 = Color32::from_rgb(48, 78, 110);
pub const BG_HOVER: Color32 = Color32::from_rgb(42, 48, 58);
pub const BORDER: Color32 = Color32::from_rgb(50, 54, 62);
pub const TEXT: Color32 = Color32::from_rgb(220, 224, 230);
pub const TEXT_DIM: Color32 = Color32::from_rgb(140, 148, 160);
pub const TEXT_BRIGHT: Color32 = Color32::from_rgb(245, 247, 250);
pub const ACCENT: Color32 = Color32::from_rgb(90, 150, 210);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(70, 120, 170);
pub const METER: Color32 = Color32::from_rgb(70, 160, 220);

fn stroke(color: Color32) -> Stroke {
    Stroke::new(1.0_f32, color)
}

pub fn apply_darkone(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.dark_mode = true;
    v.override_text_color = Some(TEXT);
    v.widgets.noninteractive.bg_fill = BG_PANEL;
    v.widgets.noninteractive.fg_stroke = stroke(TEXT_DIM);
    v.widgets.inactive.bg_fill = BG_RAISED;
    v.widgets.inactive.fg_stroke = stroke(TEXT);
    v.widgets.inactive.bg_stroke = stroke(BORDER);
    v.widgets.hovered.bg_fill = BG_HOVER;
    v.widgets.hovered.bg_stroke = stroke(ACCENT_SOFT);
    v.widgets.hovered.fg_stroke = stroke(TEXT_BRIGHT);
    v.widgets.active.bg_fill = BG_SELECTED;
    v.widgets.active.bg_stroke = stroke(ACCENT);
    v.widgets.active.fg_stroke = stroke(TEXT_BRIGHT);
    v.widgets.open.bg_fill = BG_RAISED;
    v.selection.bg_fill = BG_SELECTED;
    v.selection.stroke = stroke(ACCENT);
    v.panel_fill = BG_PANEL;
    v.window_fill = BG;
    v.extreme_bg_color = Color32::from_rgb(16, 17, 20);
    v.faint_bg_color = BG_RAISED;
    v.window_stroke = stroke(BORDER);
    v.window_rounding = Rounding::ZERO;
    v.menu_rounding = Rounding::same(2.0);
    v.widgets.noninteractive.rounding = Rounding::same(2.0);
    v.widgets.inactive.rounding = Rounding::same(2.0);
    v.widgets.hovered.rounding = Rounding::same(2.0);
    v.widgets.active.rounding = Rounding::same(2.0);
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = Color32::from_rgb(220, 170, 80);
    v.error_fg_color = Color32::from_rgb(210, 90, 90);
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(6.0, 4.0);
    style.spacing.window_margin = egui::Margin::same(0.0);
    style.spacing.button_padding = egui::vec2(8.0, 4.0);
    style.visuals = ctx.style().visuals.clone();
    ctx.set_style(style);
}
