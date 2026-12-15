use std::path::PathBuf;
use rust_gpu_filer::search::SearchApp;

fn main() -> eframe::Result<()> {
    // 引数から開始パスを取得。なければカレントディレクトリ。
    let args: Vec<String> = std::env::args().collect();
    let initial_path = if args.len() > 1 {
        PathBuf::from(&args[1])
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([900.0, 600.0])
            .with_title("ChainFlow Search (Rust)"),
        ..Default::default()
    };

    eframe::run_native(
        "chainflow_search_rust",
        options,
        Box::new(|_cc| {
            Box::new(SearchApp::new(initial_path))
        }),
    )
}
