//! Load a CJK-capable system font so Chinese titles are not tofu boxes (□□).

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::fs;
use std::path::PathBuf;

pub fn install_cjk_fonts(ctx: &egui::Context) -> Option<String> {
    let (bytes, name, index) = load_cjk_font()?;
    let mut fonts = FontDefinitions::default();
    let mut data = FontData::from_owned(bytes);
    data.index = index;
    fonts.font_data.insert(name.clone(), data);

    // Prefer CJK font first so Han characters resolve; Latin still falls through.
    if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
        prop.insert(0, name.clone());
    }
    if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
        mono.push(name.clone());
    }

    ctx.set_fonts(fonts);
    Some(name)
}

fn load_cjk_font() -> Option<(Vec<u8>, String, u32)> {
    for (path, name, index) in candidate_fonts() {
        if let Ok(bytes) = fs::read(&path) {
            if bytes.len() > 1024 {
                eprintln!("loaded CJK font: {} ({})", path.display(), name);
                return Some((bytes, name, index));
            }
        }
    }
    eprintln!("warning: no CJK system font found; Chinese may show as □");
    None
}

fn candidate_fonts() -> Vec<(PathBuf, String, u32)> {
    let mut list = Vec::new();

    #[cfg(windows)]
    {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        let fonts = PathBuf::from(windir).join("Fonts");
        // Prefer TTF when available; TTC works via FontData.index.
        list.extend([
            (fonts.join("msyh.ttc"), "microsoft_yahei".into(), 0),
            (fonts.join("msyhbd.ttc"), "microsoft_yahei_bold".into(), 0),
            (fonts.join("msyhl.ttc"), "microsoft_yahei_light".into(), 0),
            (fonts.join("simhei.ttf"), "simhei".into(), 0),
            (fonts.join("simsun.ttc"), "simsun".into(), 0),
            (fonts.join("simkai.ttf"), "simkai".into(), 0),
            (fonts.join("Deng.ttf"), "dengxian".into(), 0),
            (fonts.join("Dengb.ttf"), "dengxian_bold".into(), 0),
            (fonts.join("NotoSansSC-Regular.otf"), "noto_sans_sc".into(), 0),
            (fonts.join("SourceHanSansSC-Regular.otf"), "source_han_sans".into(), 0),
        ]);
    }

    #[cfg(target_os = "macos")]
    {
        list.extend([
            (
                PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
                "pingfang".into(),
                0,
            ),
            (
                PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
                "stheiti".into(),
                0,
            ),
            (
                PathBuf::from("/Library/Fonts/Arial Unicode.ttf"),
                "arial_unicode".into(),
                0,
            ),
        ]);
    }

    #[cfg(target_os = "linux")]
    {
        list.extend([
            (
                PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
                "noto_cjk".into(),
                0,
            ),
            (
                PathBuf::from("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc"),
                "noto_cjk".into(),
                0,
            ),
            (
                PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc"),
                "wqy_microhei".into(),
                0,
            ),
            (
                PathBuf::from("/usr/share/fonts/truetype/arphic/uming.ttc"),
                "arphic_uming".into(),
                0,
            ),
            (
                PathBuf::from("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf"),
                "droid_fallback".into(),
                0,
            ),
        ]);
    }

    list
}
