//! Load a CJK-capable system font so Chinese titles are not tofu boxes (□□).
//!
//! Heavy work (reading multi‑MB TTC/TTF) is done off the UI thread so the window
//! can appear immediately. Prefer smaller fonts first — Microsoft YaHei TTC is
//! ~17 MB and, combined with Defender scanning, can stall startup for a minute+.

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

pub type FontLoadRx = mpsc::Receiver<FontLoadResult>;

pub struct FontLoadResult {
    pub bytes: Vec<u8>,
    pub name: String,
    pub index: u32,
    pub path: PathBuf,
    pub read_ms: u128,
}

/// Start reading a CJK font in the background. Apply with [`apply_cjk_font`] on the UI thread.
pub fn start_cjk_font_load() -> FontLoadRx {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("cjk-font-load".into())
        .spawn(move || {
            let t0 = Instant::now();
            match load_cjk_font_bytes() {
                Some((bytes, name, index, path)) => {
                    let read_ms = t0.elapsed().as_millis();
                    eprintln!(
                        "CJK font read {} in {read_ms} ms ({} bytes)",
                        path.display(),
                        bytes.len()
                    );
                    let _ = tx.send(FontLoadResult {
                        bytes,
                        name,
                        index,
                        path,
                        read_ms,
                    });
                }
                None => {
                    eprintln!(
                        "warning: no CJK system font found after {} ms; Chinese may show as □",
                        t0.elapsed().as_millis()
                    );
                }
            }
        })
        .expect("spawn cjk-font-load");
    rx
}

/// Install loaded CJK bytes into egui (call on UI thread only).
pub fn apply_cjk_font(ctx: &egui::Context, loaded: FontLoadResult) -> String {
    let t0 = Instant::now();
    let mut fonts = FontDefinitions::default();
    let mut data = FontData::from_owned(loaded.bytes);
    data.index = loaded.index;
    let name = loaded.name.clone();
    fonts.font_data.insert(name.clone(), data);

    if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
        prop.insert(0, name.clone());
    }
    if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
        mono.push(name.clone());
    }

    ctx.set_fonts(fonts);
    eprintln!(
        "CJK font apply {} in {} ms",
        loaded.path.display(),
        t0.elapsed().as_millis()
    );
    name
}

fn load_cjk_font_bytes() -> Option<(Vec<u8>, String, u32, PathBuf)> {
    // Prefer smaller files first. YaHei TTC is last-resort because it is huge.
    let mut found: Vec<(PathBuf, String, u32, u64)> = Vec::new();
    for (path, name, index) in candidate_fonts() {
        if let Ok(meta) = fs::metadata(&path) {
            if meta.len() > 1024 {
                found.push((path, name, index, meta.len()));
            }
        }
    }
    if found.is_empty() {
        return None;
    }
    // Soft cap: skip fonts > 10 MB when a smaller candidate exists (YaHei TTC is ~17 MB).
    const SOFT_MAX: u64 = 10 * 1024 * 1024;
    let has_small = found.iter().any(|(_, _, _, len)| *len <= SOFT_MAX);
    if has_small {
        found.retain(|(_, _, _, len)| *len <= SOFT_MAX);
    }
    found.sort_by_key(|(_, _, _, len)| *len);

    let (path, name, index, _) = found.into_iter().next()?;
    let bytes = fs::read(&path).ok()?;
    if bytes.len() > 1024 {
        Some((bytes, name, index, path))
    } else {
        None
    }
}

fn candidate_fonts() -> Vec<(PathBuf, String, u32)> {
    let mut list = Vec::new();

    #[cfg(windows)]
    {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        let fonts = PathBuf::from(windir).join("Fonts");
        // Smaller / lighter faces first. Full YaHei TTC is intentionally near the end.
        list.extend([
            (fonts.join("simhei.ttf"), "simhei".into(), 0),
            (fonts.join("Deng.ttf"), "dengxian".into(), 0),
            (fonts.join("Dengb.ttf"), "dengxian_bold".into(), 0),
            (fonts.join("msyhbd.ttc"), "microsoft_yahei_bold".into(), 0),
            (fonts.join("msyhl.ttc"), "microsoft_yahei_light".into(), 0),
            (fonts.join("simkai.ttf"), "simkai".into(), 0),
            (fonts.join("NotoSansSC-Regular.otf"), "noto_sans_sc".into(), 0),
            (fonts.join("SourceHanSansSC-Regular.otf"), "source_han_sans".into(), 0),
            // Large — only used if nothing ≤ 12 MB exists.
            (fonts.join("msyh.ttc"), "microsoft_yahei".into(), 0),
            (fonts.join("simsun.ttc"), "simsun".into(), 0),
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
        ]);
    }

    list
}
