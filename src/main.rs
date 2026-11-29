#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cover;
mod engine;
mod fonts;
mod i18n;
mod library;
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
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([960.0, 600.0])
            .with_title("HiFi Player"),
        ..Default::default()
    };

    eframe::run_native(
        "HiFi Player",
        native_options,
        Box::new(|cc| {
            theme::apply_darkone(&cc.egui_ctx);
            let font_name = fonts::install_cjk_fonts(&cc.egui_ctx);
            // Re-apply theme after fonts (set_fonts can reset some style state)
            theme::apply_darkone(&cc.egui_ctx);
            Ok(Box::new(HiFiApp::new(engine, font_name)))
        }),
    )
}
