#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chainflow_r::runtime::Runtime;
use chainflow_r::app::FilerApp;
use chainflow_r::win_chrome;

fn main() -> eframe::Result<()> {
    // Tokio ランタイムの初期化
    let rt = Runtime::new().expect("Failed to create worker runtime");

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1300.0, 900.0])
        .with_title("ChainFlow-R Filer");
    if let Some(icon) = win_chrome::load_app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "chainflow_r_filer",
        native_options,
        Box::new(move |cc| {
            win_chrome::apply_dark_title_bar(cc);
            let mut visuals = eframe::egui::Visuals::dark();
            visuals.window_rounding = 8.0.into();
            cc.egui_ctx.set_visuals(visuals);

            Box::new(FilerApp::new(cc, rt))
        }),
    )
}
