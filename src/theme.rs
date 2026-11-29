//! DarkOne-inspired foobar2000 palette (charcoal / cool gray, blue selection).
//! Text colors are kept high-contrast so labels stay readable on dark panels.

use eframe::egui::{self, Color32, Rounding, Stroke, Visuals};

pub const BG: Color32 = Color32::from_rgb(28, 30, 34);
pub const BG_PANEL: Color32 = Color32::from_rgb(22, 24, 28);
pub const BG_RAISED: Color32 = Color32::from_rgb(36, 39, 45);
pub const BG_SELECTED: Color32 = Color32::from_rgb(48, 78, 110);
pub const BG_HOVER: Color32 = Color32::from_rgb(42, 48, 58);
pub const BORDER: Color32 = Color32::from_rgb(58, 62, 70);
/// Primary body text — near-white for readability on charcoal.
pub const TEXT: Color32 = Color32::from_rgb(232, 236, 242);
/// Secondary / muted text — still clearly visible (was ~140 and too dark).
pub const TEXT_DIM: Color32 = Color32::from_rgb(188, 196, 208);
pub const TEXT_BRIGHT: Color32 = Color32::from_rgb(250, 252, 255);
pub const ACCENT: Color32 = Color32::from_rgb(100, 168, 230);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(80, 140, 190);
pub const METER: Color32 = Color32::from_rgb(70, 160, 220);

fn stroke(color: Color32) -> Stroke {
    Stroke::new(1.0_f32, color)
}

pub fn apply_darkone(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.dark_mode = true;
    v.override_text_color = Some(TEXT);
    v.widgets.noninteractive.bg_fill = BG_PANEL;
    // Labels / static text must not use the old dim stroke.
    v.widgets.noninteractive.fg_stroke = stroke(TEXT);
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
    v.widgets.open.fg_stroke = stroke(TEXT);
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
    v.warn_fg_color = Color32::from_rgb(230, 190, 100);
    v.error_fg_color = Color32::from_rgb(220, 100, 100);
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(6.0, 4.0);
    style.spacing.window_margin = egui::Margin::same(0.0);
    style.spacing.button_padding = egui::vec2(8.0, 4.0);
    style.visuals = ctx.style().visuals.clone();
    ctx.set_style(style);
}
