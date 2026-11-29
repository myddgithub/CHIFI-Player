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

fn main() -> eframe::Result<()> {
    let engine = match PlaybackEngine::start() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("engine failed: {e:#}");
            std::process::exit(1);
        }
    };

    engine.send(EngineCommand::SetDsp(DspSettings::default()));

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([1024.0, 680.0])
            .with_title("HiFi Player"),
        ..Default::default()
    };

    eframe::run_native(
        "HiFi Player",
        native_options,
        Box::new(|cc| {
            let font_name = fonts::install_cjk_fonts(&cc.egui_ctx);
            let app = HiFiApp::new(engine, font_name);
            // Apply restored (or default) theme after fonts are installed.
            theme::apply(&cc.egui_ctx, app.theme_id);
            Ok(Box::new(app))
        }),
    )
}
