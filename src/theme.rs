//! DarkOne-inspired foobar2000 palette (charcoal / cool gray, blue selection).
//! Interactive labels stay near-white even when not hovered (inactive ≠ dim).

use eframe::egui::{self, Color32, Rounding, Stroke, Visuals};

pub const BG: Color32 = Color32::from_rgb(28, 30, 34);
pub const BG_PANEL: Color32 = Color32::from_rgb(22, 24, 28);
pub const BG_RAISED: Color32 = Color32::from_rgb(36, 39, 45);
pub const BG_SELECTED: Color32 = Color32::from_rgb(48, 78, 110);
pub const BG_HOVER: Color32 = Color32::from_rgb(42, 48, 58);
pub const BORDER: Color32 = Color32::from_rgb(58, 62, 70);
/// Body / control text — always bright enough without hover.
pub const TEXT: Color32 = Color32::from_rgb(236, 240, 246);
pub const TEXT_DIM: Color32 = Color32::from_rgb(200, 208, 220);
pub const TEXT_BRIGHT: Color32 = Color32::from_rgb(250, 252, 255);
pub const ACCENT: Color32 = Color32::from_rgb(100, 168, 230);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(80, 140, 190);
pub const METER: Color32 = Color32::from_rgb(70, 160, 220);

fn stroke(color: Color32) -> Stroke {
    Stroke::new(1.0_f32, color)
}

fn widget(
    bg: Color32,
    weak: Color32,
    border: Color32,
    fg: Color32,
) -> egui::style::WidgetVisuals {
    egui::style::WidgetVisuals {
        bg_fill: bg,
        weak_bg_fill: weak,
        bg_stroke: stroke(border),
        rounding: Rounding::same(2.0),
        fg_stroke: stroke(fg),
        expansion: 0.0,
    }
}

pub fn apply_darkone(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.dark_mode = true;
    v.override_text_color = Some(TEXT_BRIGHT);
    // Critical: inactive/noninteractive must stay bright — egui SelectableLabel /
    // Slider / Checkbox paint with fg_stroke, and only hover used to look readable.
    v.widgets.noninteractive = widget(BG_PANEL, BG_PANEL, BORDER, TEXT_BRIGHT);
    v.widgets.inactive = widget(BG_RAISED, BG_RAISED, BORDER, TEXT_BRIGHT);
    v.widgets.hovered = widget(BG_HOVER, BG_HOVER, ACCENT_SOFT, TEXT_BRIGHT);
    v.widgets.active = widget(BG_SELECTED, BG_SELECTED, ACCENT, TEXT_BRIGHT);
    v.widgets.open = widget(BG_RAISED, BG_RAISED, BORDER, TEXT_BRIGHT);
    v.selection.bg_fill = BG_SELECTED;
    v.selection.stroke = stroke(TEXT_BRIGHT);
    v.panel_fill = BG_PANEL;
    v.window_fill = BG;
    v.extreme_bg_color = Color32::from_rgb(16, 17, 20);
    v.faint_bg_color = BG_RAISED;
    v.window_stroke = stroke(BORDER);
    v.window_rounding = Rounding::ZERO;
    v.menu_rounding = Rounding::same(2.0);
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
