#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chainflow_r::search::SearchApp;
use chainflow_r::ui::theme::setup_fonts;
use chainflow_r::win_chrome;
use std::path::PathBuf;

fn main() -> eframe::Result<()> {
    chainflow_r::applog::install_panic_hook();
    // 引数から開始パスを取得。なければカレントディレクトリ。
    let args: Vec<String> = std::env::args().collect();
    let initial_path = if args.len() > 1 {
        PathBuf::from(&args[1])
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([900.0, 600.0])
        .with_title("ChainFlow-R Search");
    if let Some(icon) = win_chrome::load_app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        wgpu_options: win_chrome::default_wgpu_options(),
        ..Default::default()
    };

    eframe::run_native(
        "chainflow_r_search",
        options,
        Box::new(|cc| {
            win_chrome::apply_dark_title_bar(cc);
            setup_fonts(&cc.egui_ctx);
            Ok(Box::new(SearchApp::new(initial_path)))
        }),
    )
}
