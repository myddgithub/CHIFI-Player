//! UI themes: Black (DarkOne), Warm, Blue — with readable type sizes.

#![allow(non_snake_case)] // BG()/TEXT() keep SCREAMING names for call-site clarity

use eframe::egui::{self, Color32, FontFamily, FontId, Rounding, Stroke, TextStyle, Visuals};
use std::sync::RwLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemeId {
    #[default]
    Black,
    Warm,
    Blue,
}

impl ThemeId {
    pub fn all() -> [ThemeId; 3] {
        [ThemeId::Black, ThemeId::Warm, ThemeId::Blue]
    }

    pub fn key(self) -> &'static str {
        match self {
            ThemeId::Black => "theme_black",
            ThemeId::Warm => "theme_warm",
            ThemeId::Blue => "theme_blue",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg: Color32,
    pub bg_panel: Color32,
    pub bg_raised: Color32,
    pub bg_selected: Color32,
    pub bg_hover: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_bright: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub meter: Color32,
    pub wave: Color32,
    pub wave_played: Color32,
    pub body_pt: f32,
    pub small_pt: f32,
    pub title_pt: f32,
    pub heading_pt: f32,
}

impl Palette {
    pub fn black() -> Self {
        Self {
            bg: Color32::from_rgb(28, 30, 34),
            bg_panel: Color32::from_rgb(22, 24, 28),
            bg_raised: Color32::from_rgb(36, 39, 45),
            bg_selected: Color32::from_rgb(48, 78, 110),
            bg_hover: Color32::from_rgb(42, 48, 58),
            border: Color32::from_rgb(58, 62, 70),
            text: Color32::from_rgb(236, 240, 246),
            text_dim: Color32::from_rgb(210, 216, 226),
            text_bright: Color32::from_rgb(252, 253, 255),
            accent: Color32::from_rgb(100, 168, 230),
            accent_soft: Color32::from_rgb(80, 140, 190),
            meter: Color32::from_rgb(70, 160, 220),
            wave: Color32::from_rgb(90, 130, 180),
            wave_played: Color32::from_rgb(120, 190, 255),
            body_pt: 14.0,
            small_pt: 12.0,
            title_pt: 17.0,
            heading_pt: 15.0,
        }
    }

    /// Warm-bright: cream / apricot surfaces with dark brown text (readable light theme).
    pub fn warm() -> Self {
        Self {
            bg: Color32::from_rgb(250, 240, 228),
            bg_panel: Color32::from_rgb(245, 230, 210),
            bg_raised: Color32::from_rgb(255, 248, 238),
            bg_selected: Color32::from_rgb(232, 186, 140),
            bg_hover: Color32::from_rgb(240, 214, 186),
            border: Color32::from_rgb(210, 176, 140),
            text: Color32::from_rgb(72, 48, 32),
            text_dim: Color32::from_rgb(110, 82, 58),
            text_bright: Color32::from_rgb(42, 28, 18),
            accent: Color32::from_rgb(196, 108, 42),
            accent_soft: Color32::from_rgb(210, 140, 78),
            meter: Color32::from_rgb(210, 120, 50),
            wave: Color32::from_rgb(180, 120, 80),
            wave_played: Color32::from_rgb(200, 100, 40),
            body_pt: 14.5,
            small_pt: 12.5,
            title_pt: 17.5,
            heading_pt: 15.5,
        }
    }

    pub fn is_light(self) -> bool {
        // Warm theme is the light one; luminance heuristic for future themes.
        let [r, g, b, _] = self.bg.to_array();
        (u16::from(r) + u16::from(g) + u16::from(b)) > 500
    }

    pub fn blue() -> Self {
        Self {
            bg: Color32::from_rgb(18, 28, 42),
            bg_panel: Color32::from_rgb(12, 22, 34),
            bg_raised: Color32::from_rgb(28, 42, 62),
            bg_selected: Color32::from_rgb(36, 86, 140),
            bg_hover: Color32::from_rgb(32, 52, 78),
            border: Color32::from_rgb(48, 72, 102),
            text: Color32::from_rgb(230, 240, 255),
            text_dim: Color32::from_rgb(186, 206, 232),
            text_bright: Color32::from_rgb(248, 252, 255),
            accent: Color32::from_rgb(80, 170, 255),
            accent_soft: Color32::from_rgb(60, 140, 220),
            meter: Color32::from_rgb(70, 180, 255),
            wave: Color32::from_rgb(60, 120, 190),
            wave_played: Color32::from_rgb(100, 200, 255),
            body_pt: 14.0,
            small_pt: 12.0,
            title_pt: 17.0,
            heading_pt: 15.0,
        }
    }

    pub fn from_id(id: ThemeId) -> Self {
        match id {
            ThemeId::Black => Self::black(),
            ThemeId::Warm => Self::warm(),
            ThemeId::Blue => Self::blue(),
        }
    }
}

static CURRENT: RwLock<Palette> = RwLock::new(Palette {
    bg: Color32::from_rgb(28, 30, 34),
    bg_panel: Color32::from_rgb(22, 24, 28),
    bg_raised: Color32::from_rgb(36, 39, 45),
    bg_selected: Color32::from_rgb(48, 78, 110),
    bg_hover: Color32::from_rgb(42, 48, 58),
    border: Color32::from_rgb(58, 62, 70),
    text: Color32::from_rgb(236, 240, 246),
    text_dim: Color32::from_rgb(210, 216, 226),
    text_bright: Color32::from_rgb(252, 253, 255),
    accent: Color32::from_rgb(100, 168, 230),
    accent_soft: Color32::from_rgb(80, 140, 190),
    meter: Color32::from_rgb(70, 160, 220),
    wave: Color32::from_rgb(90, 130, 180),
    wave_played: Color32::from_rgb(120, 190, 255),
    body_pt: 14.0,
    small_pt: 12.0,
    title_pt: 17.0,
    heading_pt: 15.0,
});

pub fn palette() -> Palette {
    *CURRENT.read().unwrap_or_else(|e| e.into_inner())
}

// Convenience accessors matching former constants.
pub fn BG() -> Color32 {
    palette().bg
}
pub fn BG_PANEL() -> Color32 {
    palette().bg_panel
}
pub fn BG_RAISED() -> Color32 {
    palette().bg_raised
}
#[allow(dead_code)]
pub fn BG_SELECTED() -> Color32 {
    palette().bg_selected
}
pub fn BORDER() -> Color32 {
    palette().border
}
pub fn TEXT() -> Color32 {
    palette().text
}
pub fn TEXT_DIM() -> Color32 {
    palette().text_dim
}
pub fn TEXT_BRIGHT() -> Color32 {
    palette().text_bright
}
pub fn ACCENT() -> Color32 {
    palette().accent
}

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

pub fn apply(ctx: &egui::Context, id: ThemeId) {
    let p = Palette::from_id(id);
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = p;

    let mut v = if p.is_light() {
        Visuals::light()
    } else {
        Visuals::dark()
    };
    v.dark_mode = !p.is_light();
    v.override_text_color = Some(p.text_bright);
    // Buttons: raised fill + bright text so EQ presets stay readable.
    v.widgets.noninteractive = widget(p.bg_panel, p.bg_panel, p.border, p.text_bright);
    v.widgets.inactive = widget(p.accent_soft, p.accent_soft, p.border, p.text_bright);
    v.widgets.hovered = widget(p.accent, p.accent, p.accent, Color32::from_rgb(255, 255, 255));
    v.widgets.active = widget(p.bg_selected, p.bg_selected, p.accent, Color32::from_rgb(255, 255, 255));
    v.widgets.open = widget(p.bg_raised, p.bg_raised, p.border, p.text_bright);
    // On light warm theme, inactive button text must be dark-on-accent, not white-on-white.
    if p.is_light() {
        v.widgets.inactive = widget(p.accent, p.accent, p.border, Color32::from_rgb(255, 252, 248));
        v.widgets.hovered = widget(p.accent_soft, p.accent_soft, p.accent, Color32::from_rgb(255, 255, 255));
        v.override_text_color = Some(p.text_bright);
    } else {
        // Dark themes: accent-tinted buttons with near-white labels.
        v.widgets.inactive = widget(p.accent_soft, p.accent_soft, p.border, Color32::from_rgb(255, 255, 255));
    }
    v.selection.bg_fill = p.bg_selected;
    v.selection.stroke = stroke(p.text_bright);
    v.panel_fill = p.bg_panel;
    v.window_fill = p.bg;
    let [br, bgc, bb, _] = p.bg.to_array();
    v.extreme_bg_color = if p.is_light() {
        Color32::from_rgb(
            br.saturating_add(5).min(255),
            bgc.saturating_add(5).min(255),
            bb.saturating_add(5).min(255),
        )
    } else {
        Color32::from_rgb(
            br.saturating_sub(8),
            bgc.saturating_sub(8),
            bb.saturating_sub(8),
        )
    };
    v.faint_bg_color = p.bg_raised;
    v.window_stroke = stroke(p.border);
    v.window_rounding = Rounding::ZERO;
    v.menu_rounding = Rounding::same(2.0);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = Color32::from_rgb(180, 110, 30);
    v.error_fg_color = Color32::from_rgb(190, 60, 50);
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(6.0, 5.0);
    style.spacing.window_margin = egui::Margin::same(0.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.text_styles.insert(
        TextStyle::Body,
        FontId::new(p.body_pt, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(p.body_pt, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(p.small_pt, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(p.heading_pt, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(p.small_pt, FontFamily::Monospace),
    );
    style.visuals = ctx.style().visuals.clone();
    ctx.set_style(style);
}

/// Back-compat entry used at startup.
pub fn apply_darkone(ctx: &egui::Context) {
    apply(ctx, ThemeId::Black);
}
