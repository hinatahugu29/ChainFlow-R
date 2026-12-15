use eframe::egui;

use crate::app::FilerApp;
use crate::preview::PreviewContent;

fn render_preview_body(ui: &mut egui::Ui, app: &FilerApp) {
    match app.preview_cache.content() {
        PreviewContent::Empty => {
            ui.vertical_centered(|ui| {
                ui.label("プレビュー対象のファイルが選択されていません。");
            });
        }
        PreviewContent::Directory => {
            ui.label("📁 ディレクトリが選択されています");
        }
        PreviewContent::Image { uri } => {
            egui::ScrollArea::both().show(ui, |ui| {
                ui.add(egui::Image::new(uri.clone()).max_width(ui.available_width()));
            });
        }
        PreviewContent::Text { content, truncated } => {
            if *truncated {
                ui.label(
                    egui::RichText::new("※ ファイルが大きいため先頭 512KB のみ表示しています")
                        .small()
                        .color(egui::Color32::YELLOW),
                );
                ui.separator();
            }
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add(egui::Label::new(egui::RichText::new(content).monospace()).wrap(true));
            });
        }
        PreviewContent::Unsupported { ext } => {
            ui.label(format!(".{} ファイルはプレビュー非対応です。", ext));
            if let Some(path) = &app.preview_path {
                if ui.button("🚀 システムで開く").clicked() {
                    let _ = open::that(path);
                }
            }
        }
        PreviewContent::Error(msg) => {
            ui.label(egui::RichText::new(msg).color(egui::Color32::LIGHT_RED));
        }
    }
}

pub fn show_preview_panel(app: &mut FilerApp, ctx: &egui::Context) {
    app.preview_cache.update(app.preview_path.as_deref());

    let mut close_clicked = false;
    egui::SidePanel::right("preview_panel")
        .resizable(true)
        .default_width(300.0)
        .show_animated(ctx, app.show_preview, |ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.heading("📄 Preview");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("❌").clicked() {
                            close_clicked = true;
                        }
                    });
                });
                ui.separator();
                if let Some(path) = &app.preview_path {
                    ui.label(
                        egui::RichText::new(
                            path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                        )
                        .strong(),
                    );
                    ui.separator();
                }
                render_preview_body(ui, app);
            });
        });

    if close_clicked {
        app.show_preview = false;
    }
}

pub fn show_quick_look(app: &mut FilerApp, ctx: &egui::Context) {
    if !app.show_quick_look {
        return;
    }
    let Some(path) = app.preview_path.clone() else {
        app.show_quick_look = false;
        return;
    };

    app.preview_cache.update(Some(path.as_path()));

    let title = format!(
        "Quick Look - {}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("")
    );
    let mut open = app.show_quick_look;
    egui::Window::new(title)
        .open(&mut open)
        .resizable(true)
        .default_width(800.0)
        .default_height(600.0)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ctx, |ui| {
            render_preview_body(ui, app);
        });

    app.show_quick_look = open;
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.show_quick_look = false;
    }
}
