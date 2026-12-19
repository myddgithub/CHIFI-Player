#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Helper APIs are kept for tests and experiments; keep the build log clean.
#![allow(dead_code)]

mod align;
mod app;
mod brand;
mod cast;
mod cue;
mod autoeq;
mod cover;
mod engine;
mod fonts;
mod i18n;
mod library;
mod lyrics;
mod m3u;
mod media_keys;
mod network;
mod persist;
mod score;
mod score_export;
mod study;
mod queue;
mod separate;
mod textfix;
mod transcode;
mod theme;
#[cfg(target_os = "windows")]
mod tray;
#[cfg(target_os = "windows")]
mod win_icon;

use app::HiFiApp;
use engine::dsp::DspSettings;
use engine::{EngineCommand, PlaybackEngine};
use std::fs;
use std::io::Write;
use std::time::Instant;

fn export_score_cli(score_json: &str) -> Result<std::path::PathBuf, String> {
    let path = std::path::PathBuf::from(score_json);
    let score = score::load(&path)?.ok_or_else(|| format!("missing {}", path.display()))?;
    let html = score_export::html_path(&path);
    let title = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "score".into());
    let align = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".score.json"))
        .and_then(|stem| {
            path.parent()
                .map(|parent| parent.join(format!("{stem}.align.json")))
        })
        .and_then(|align_path| crate::align::load(&align_path).ok().flatten());
    score_export::write_html_aligned(
        &html,
        &score,
        &score_export::StaffExport {
            title,
            show_notes: true,
            show_jianpu: false,
            row_secs: 10,
            ..score_export::StaffExport::default()
        },
        align.as_ref(),
    )?;
    Ok(html)
}

fn startup_log(msg: &str) {
    let dir = persist::data_dir();
    let _ = fs::create_dir_all(&dir);
    match fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("startup.log"))
    {
        Ok(mut f) => {
            if let Err(e) = writeln!(f, "{msg}") {
                eprintln!("[startup] write {} failed: {e}", dir.display());
            }
        }
        Err(e) => eprintln!("[startup] open {} failed: {e}", dir.display()),
    }
    eprintln!("{msg}");
}

/// Window / dock icon (option E · HiFi fidelity mark). Falls back to default if decode fails.
fn load_app_icon() -> Option<eframe::egui::IconData> {
    const PNG: &[u8] = include_bytes!("../assets/icon.png");
    let img = image::load_from_memory(PNG).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Some(eframe::egui::IconData {
        rgba: img.into_raw(),
        width: w,
        height: h,
    })
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--export-score" {
        match export_score_cli(&args[2]) {
            Ok(path) => {
                println!("{}", path.display());
                return Ok(());
            }
            Err(err) => {
                eprintln!("{err}");
                std::process::exit(1);
            }
        }
    }

    let t0 = Instant::now();
    // `panic = "abort"` in release: a panic otherwise exits without a trace.
    std::panic::set_hook(Box::new(|info| {
        let dir = std::env::var_os("APPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("HiFiPlayer");
        let _ = fs::create_dir_all(&dir);
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("panic.log"))
        {
            let _ = writeln!(f, "{info}");
        }
    }));
    startup_log(&format!("=== start pid={} ===", std::process::id()));

    // Before the first HWND: pin a stable AppUserModelID so the taskbar does not
    // keep a generic icon cached against an older same-path build.
    #[cfg(target_os = "windows")]
    win_icon::set_app_user_model_id();

    let engine = match PlaybackEngine::start() {
        Ok(e) => e,
        Err(e) => {
            startup_log(&format!("engine failed: {e:#}"));
            std::process::exit(1);
        }
    };
    startup_log(&format!("engine thread spawned {} ms", t0.elapsed().as_millis()));

    engine.send(EngineCommand::SetDsp(DspSettings::default()));

    let app_icon = load_app_icon();
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([1024.0, 680.0])
        .with_title(brand::APP_TITLE);
    if let Some(icon) = app_icon {
        viewport = viewport.with_icon(icon);
    }
    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    // Do NOT load multi‑MB CJK fonts / probe audio in the creation callback —
    // that blocks the first window paint. Library path checks also run later.
    eframe::run_native(
        brand::APP_TITLE,
        native_options,
        Box::new(move |cc| {
            startup_log(&format!("window create callback {} ms", t0.elapsed().as_millis()));
            let t1 = Instant::now();
            let app = HiFiApp::new(engine, None);
            startup_log(&format!("HiFiApp::new {} ms", t1.elapsed().as_millis()));
            theme::apply(&cc.egui_ctx, app.theme_id);
            startup_log(&format!("ready to paint {} ms", t0.elapsed().as_millis()));
            Ok(Box::new(app))
        }),
    )
}

