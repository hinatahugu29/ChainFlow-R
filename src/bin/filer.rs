#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chainflow_r::app::FilerApp;
use chainflow_r::runtime::Runtime;
use chainflow_r::win_chrome;
use std::path::PathBuf;

fn main() -> eframe::Result<()> {
    chainflow_r::applog::install_panic_hook();
    let initial_path = std::env::args().nth(1).map(PathBuf::from);
    let rt = Runtime::new().expect("Failed to create worker runtime");

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1300.0, 900.0])
        .with_title("ChainFlow-R Filer");
    if let Some(icon) = win_chrome::load_app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        wgpu_options: win_chrome::default_wgpu_options(),
        ..Default::default()
    };

    eframe::run_native(
        "chainflow_r_filer",
        native_options,
        Box::new(move |cc| {
            win_chrome::apply_dark_title_bar(cc);
            let mut visuals = eframe::egui::Visuals::dark();
            visuals.window_corner_radius = 8.into();
            cc.egui_ctx.set_visuals(visuals);

            Ok(Box::new(FilerApp::new_with_initial_path(
                cc,
                rt,
                initial_path,
            )))
        }),
    )
}
