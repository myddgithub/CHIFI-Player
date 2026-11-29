#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cover;
mod engine;
mod fonts;
mod i18n;
mod library;
mod lyrics;
mod persist;
mod theme;

use app::HiFiApp;
use engine::dsp::DspSettings;
use engine::{EngineCommand, PlaybackEngine};
use std::time::Instant;

fn main() -> eframe::Result<()> {
    let t0 = Instant::now();
    let engine = match PlaybackEngine::start() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("engine failed: {e:#}");
            std::process::exit(1);
        }
    };
    eprintln!("engine start {} ms", t0.elapsed().as_millis());

    engine.send(EngineCommand::SetDsp(DspSettings::default()));

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([1024.0, 680.0])
            .with_title("HiFi Player"),
        ..Default::default()
    };

    // Do NOT load multi‑MB CJK fonts in the creation callback — that blocks the
    // first window paint for a minute+ on some PCs (font I/O + Defender).
    eframe::run_native(
        "HiFi Player",
        native_options,
        Box::new(move |cc| {
            eprintln!("window create {} ms", t0.elapsed().as_millis());
            let app = HiFiApp::new(engine, None);
            theme::apply(&cc.egui_ctx, app.theme_id);
            Ok(Box::new(app))
        }),
    )
}
