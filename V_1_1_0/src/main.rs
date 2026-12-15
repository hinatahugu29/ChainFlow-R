mod types;
mod lane;
mod app;

use tokio::runtime::Runtime;
use crate::app::FilerApp;

fn main() -> eframe::Result<()> {
    // Tokio ランタイムの初期化
    let rt = Runtime::new().expect("Failed to create Tokio runtime");

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1300.0, 900.0])
            .with_title("ChainFlow GPU Filer - Modular Architecture"),
        ..Default::default()
    };

    eframe::run_native(
        "rust_gpu_filer",
        native_options,
        Box::new(|cc| {
            let mut visuals = eframe::egui::Visuals::dark();
            visuals.window_rounding = 8.0.into();
            cc.egui_ctx.set_visuals(visuals);

            Box::new(FilerApp::new(cc, rt))
        }),
    )
}
