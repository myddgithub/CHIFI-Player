//! UI themes: Black / Warm / 炫蓝 / 森绿 / 玫红 / 素白 / 深空.

#![allow(non_snake_case)] // BG()/TEXT() keep SCREAMING names for call-site clarity

use eframe::egui::{self, Color32, FontFamily, FontId, Rounding, Stroke, TextStyle, Visuals};
use std::sync::RwLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemeId {
    #[default]
    Black,
    Warm,
    /// Electric neon blue — intentionally flashier than Black.
    Blue,
    /// Spotify-like near-black + vivid green.
    Forest,
    /// Apple Music-like dark + rose/magenta.
    Rose,
    /// Clean cool light (Apple-ish gray).
    Mist,
    /// OLED true-black + coral brand accent.
    Oled,
}

impl ThemeId {
    pub fn all() -> [ThemeId; 7] {
        [
            ThemeId::Black,
            ThemeId::Warm,
            ThemeId::Blue,
            ThemeId::Forest,
            ThemeId::Rose,
            ThemeId::Mist,
            ThemeId::Oled,
        ]
    }

    pub fn key(self) -> &'static str {
        match self {
            ThemeId::Black => "theme_black",
            ThemeId::Warm => "theme_warm",
            ThemeId::Blue => "theme_blue",
            ThemeId::Forest => "theme_forest",
            ThemeId::Rose => "theme_rose",
            ThemeId::Mist => "theme_mist",
            ThemeId::Oled => "theme_oled",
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
    /// Neutral dark (Foobar / AIMP classic). Mild steel-blue accent — calm baseline.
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

    /// Warm-bright: cream / apricot surfaces with dark brown text.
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

    /// 炫蓝：深海军底 + 电光青，和黑色主题明显拉开。
    pub fn blue() -> Self {
        Self {
            bg: Color32::from_rgb(6, 14, 32),
            bg_panel: Color32::from_rgb(4, 10, 26),
            bg_raised: Color32::from_rgb(14, 36, 72),
            bg_selected: Color32::from_rgb(0, 120, 200),
            bg_hover: Color32::from_rgb(18, 48, 96),
            border: Color32::from_rgb(40, 110, 190),
            text: Color32::from_rgb(210, 236, 255),
            text_dim: Color32::from_rgb(140, 190, 230),
            text_bright: Color32::from_rgb(240, 252, 255),
            accent: Color32::from_rgb(0, 220, 255),
            accent_soft: Color32::from_rgb(0, 160, 230),
            meter: Color32::from_rgb(0, 230, 255),
            wave: Color32::from_rgb(30, 100, 200),
            wave_played: Color32::from_rgb(80, 240, 255),
            body_pt: 14.0,
            small_pt: 12.0,
            title_pt: 17.0,
            heading_pt: 15.0,
        }
    }

    /// 森绿：近黑底 + 鲜绿点缀（主流流媒体暗色风格）。
    pub fn forest() -> Self {
        Self {
            bg: Color32::from_rgb(18, 18, 18),
            bg_panel: Color32::from_rgb(12, 12, 12),
            bg_raised: Color32::from_rgb(32, 32, 32),
            bg_selected: Color32::from_rgb(24, 90, 52),
            bg_hover: Color32::from_rgb(36, 48, 40),
            border: Color32::from_rgb(48, 56, 50),
            text: Color32::from_rgb(236, 240, 236),
            text_dim: Color32::from_rgb(170, 180, 170),
            text_bright: Color32::from_rgb(255, 255, 255),
            accent: Color32::from_rgb(30, 215, 96),
            accent_soft: Color32::from_rgb(24, 170, 78),
            meter: Color32::from_rgb(50, 220, 120),
            wave: Color32::from_rgb(60, 120, 80),
            wave_played: Color32::from_rgb(80, 230, 140),
            body_pt: 14.0,
            small_pt: 12.0,
            title_pt: 17.0,
            heading_pt: 15.0,
        }
    }

    /// 玫红：深灰底 + 品红强调（常见于现代流媒体暗色）。
    pub fn rose() -> Self {
        Self {
            bg: Color32::from_rgb(22, 18, 24),
            bg_panel: Color32::from_rgb(16, 12, 18),
            bg_raised: Color32::from_rgb(40, 28, 40),
            bg_selected: Color32::from_rgb(120, 36, 70),
            bg_hover: Color32::from_rgb(52, 34, 48),
            border: Color32::from_rgb(78, 52, 70),
            text: Color32::from_rgb(245, 232, 240),
            text_dim: Color32::from_rgb(200, 170, 190),
            text_bright: Color32::from_rgb(255, 250, 252),
            accent: Color32::from_rgb(255, 45, 100),
            accent_soft: Color32::from_rgb(210, 40, 90),
            meter: Color32::from_rgb(255, 90, 140),
            wave: Color32::from_rgb(140, 70, 100),
            wave_played: Color32::from_rgb(255, 110, 160),
            body_pt: 14.0,
            small_pt: 12.0,
            title_pt: 17.0,
            heading_pt: 15.0,
        }
    }

    /// 素白：冷灰浅色，干净偏系统原生观感。
    pub fn mist() -> Self {
        Self {
            bg: Color32::from_rgb(245, 246, 248),
            bg_panel: Color32::from_rgb(236, 238, 242),
            bg_raised: Color32::from_rgb(255, 255, 255),
            bg_selected: Color32::from_rgb(190, 214, 245),
            bg_hover: Color32::from_rgb(220, 228, 238),
            border: Color32::from_rgb(196, 202, 212),
            text: Color32::from_rgb(40, 44, 52),
            text_dim: Color32::from_rgb(100, 108, 120),
            text_bright: Color32::from_rgb(16, 18, 24),
            accent: Color32::from_rgb(0, 122, 255),
            accent_soft: Color32::from_rgb(50, 140, 240),
            meter: Color32::from_rgb(40, 140, 255),
            wave: Color32::from_rgb(120, 150, 190),
            wave_played: Color32::from_rgb(0, 110, 240),
            body_pt: 14.5,
            small_pt: 12.5,
            title_pt: 17.5,
            heading_pt: 15.5,
        }
    }

    /// 深空：真黑 OLED + 品牌珊瑚强调色。
    pub fn oled() -> Self {
        Self {
            bg: Color32::from_rgb(0, 0, 0),
            bg_panel: Color32::from_rgb(8, 8, 10),
            bg_raised: Color32::from_rgb(22, 18, 20),
            bg_selected: Color32::from_rgb(96, 40, 40),
            bg_hover: Color32::from_rgb(32, 24, 26),
            border: Color32::from_rgb(56, 40, 42),
            text: Color32::from_rgb(236, 232, 230),
            text_dim: Color32::from_rgb(160, 148, 146),
            text_bright: Color32::from_rgb(255, 252, 250),
            accent: Color32::from_rgb(216, 91, 84),
            accent_soft: Color32::from_rgb(180, 70, 66),
            meter: Color32::from_rgb(232, 120, 110),
            wave: Color32::from_rgb(110, 70, 68),
            wave_played: Color32::from_rgb(240, 140, 120),
            body_pt: 14.0,
            small_pt: 12.0,
            title_pt: 17.0,
            heading_pt: 15.0,
        }
    }

    pub fn is_light(self) -> bool {
        let [r, g, b, _] = self.bg.to_array();
        (u16::from(r) + u16::from(g) + u16::from(b)) > 500
    }

    pub fn from_id(id: ThemeId) -> Self {
        match id {
            ThemeId::Black => Self::black(),
            ThemeId::Warm => Self::warm(),
            ThemeId::Blue => Self::blue(),
            ThemeId::Forest => Self::forest(),
            ThemeId::Rose => Self::rose(),
            ThemeId::Mist => Self::mist(),
            ThemeId::Oled => Self::oled(),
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
    if p.is_light() {
        v.widgets.inactive = widget(p.accent, p.accent, p.border, Color32::from_rgb(255, 252, 248));
        v.widgets.hovered =
            widget(p.accent_soft, p.accent_soft, p.accent, Color32::from_rgb(255, 255, 255));
        v.override_text_color = Some(p.text_bright);
    } else {
        v.widgets.inactive =
            widget(p.accent_soft, p.accent_soft, p.border, Color32::from_rgb(255, 255, 255));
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
