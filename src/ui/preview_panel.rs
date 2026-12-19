use eframe::egui;

use crate::app::FilerApp;
use crate::preview::PreviewContent;
use crate::ui::theme::format_size;

fn render_preview_body(ui: &mut egui::Ui, ctx: &egui::Context, app: &mut FilerApp) {
    let mut select_sheet: Option<usize> = None;

    let content_arc = app.preview_cache.content();
    match &*content_arc {
        PreviewContent::Empty => {
            ui.vertical_centered(|ui| {
                ui.label("プレビュー対象のファイルが選択されていません。");
            });
        }
        PreviewContent::Loading => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("読み込み中...");
            });
        }
        PreviewContent::Directory => {
            ui.label("📁 ディレクトリが選択されています");
        }
        PreviewContent::Thumbnail {
            ext, original_size, ..
        } => {
            if let Some(tex) = app.preview_cache.thumbnail_texture(ctx) {
                let tex_size = tex.resolution_vec2();
                let max_w = ui.available_width().max(64.0);
                let scale = (max_w / tex_size.x.max(1.0)).min(1.0);
                let display_size = tex_size * scale;
                egui::ScrollArea::both().show(ui, |ui| {
                    ui.image((tex.id(), display_size));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        match original_size {
                            Some((w, h)) => ui.weak(format!(".{}  {} × {} px", ext, w, h)),
                            None => ui.weak(format!(".{} サムネイル表示", ext)),
                        };
                        if let Some(path) = &app.preview_path {
                            if ui.small_button("🚀 システムで開く").clicked() {
                                let _ = crate::file_ops::open_path(path);
                            }
                        }
                    });
                });
            }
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
                ui.add(egui::Label::new(egui::RichText::new(content).monospace()).wrap());
            });
        }
        PreviewContent::Table {
            sheets,
            active_sheet,
        } => {
            let active_sheet = *active_sheet;
            if sheets.len() > 1 {
                egui::ScrollArea::horizontal()
                    .id_salt("preview_sheet_tabs")
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (idx, s) in sheets.iter().enumerate() {
                                if ui.selectable_label(idx == active_sheet, &s.name).clicked() {
                                    select_sheet = Some(idx);
                                }
                            }
                        });
                    });
                ui.separator();
            }
            if sheets.get(active_sheet).is_some_and(|s| !s.loaded) {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("シートを読み込み中...");
                });
            } else if let Some(sheet) = sheets.get(active_sheet) {
                ui.label(
                    egui::RichText::new(format!(
                        "{} 行 × {} 列（先頭 {} 行を表示）",
                        sheet.total_rows,
                        sheet.total_cols,
                        sheet.rows.len()
                    ))
                    .small()
                    .weak(),
                );
                ui.separator();

                let col_count = sheet.rows.iter().map(|r| r.len()).max().unwrap_or(1).max(1);
                egui::ScrollArea::both()
                    .id_salt(("preview_table", active_sheet))
                    .show(ui, |ui| {
                        egui::Grid::new(("preview_grid", active_sheet))
                            .num_columns(col_count)
                            .striped(true)
                            .spacing([10.0, 4.0])
                            .show(ui, |ui| {
                                for (r_idx, row) in sheet.rows.iter().enumerate() {
                                    for c_idx in 0..col_count {
                                        let text = row.get(c_idx).map(String::as_str).unwrap_or("");
                                        if r_idx == 0 {
                                            ui.label(egui::RichText::new(text).strong().small());
                                        } else {
                                            ui.label(egui::RichText::new(text).small());
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            }
        }
        PreviewContent::Zip {
            entries,
            total_entries,
            total_size,
        } => {
            let (total_entries, total_size) = (*total_entries, *total_size);
            ui.label(
                egui::RichText::new(format!(
                    "📦 {} 項目 / 展開後合計 {}",
                    total_entries,
                    format_size(total_size)
                ))
                .small()
                .color(egui::Color32::LIGHT_BLUE),
            );
            if total_entries > entries.len() {
                ui.label(
                    egui::RichText::new(format!("※ 先頭 {} 件のみ表示しています", entries.len()))
                        .small()
                        .weak(),
                );
            }
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt("preview_zip_entries")
                .show(ui, |ui| {
                    for entry in entries.iter() {
                        ui.horizontal(|ui| {
                            let icon = if entry.is_dir { "📁" } else { "📄" };
                            ui.label(
                                egui::RichText::new(format!("{} {}", icon, entry.name)).small(),
                            );
                            if !entry.is_dir {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(format_size(entry.size))
                                                .small()
                                                .weak(),
                                        );
                                    },
                                );
                            }
                        });
                    }
                });
        }
        PreviewContent::Unsupported { ext } => {
            ui.label(format!(".{} ファイルはプレビュー非対応です。", ext));
            if let Some(path) = &app.preview_path {
                if ui.button("🚀 システムで開く").clicked() {
                    let _ = crate::file_ops::open_path(path);
                }
            }
        }
        PreviewContent::Error(msg) => {
            ui.label(egui::RichText::new(msg).color(egui::Color32::LIGHT_RED));
        }
    }

    if let Some(idx) = select_sheet {
        let ctx = ui.ctx().clone();
        app.preview_cache.set_active_sheet(idx, &app.rt, &ctx);
    }
}

pub fn show_preview_panel(app: &mut FilerApp, ctx: &egui::Context, root: &mut egui::Ui) {
    if app.show_preview || app.show_quick_look {
        let preview_path = app.preview_path.clone();
        app.preview_cache
            .request_update(preview_path.as_deref(), &app.rt, ctx);
    } else {
        app.preview_cache.poll();
    }

    let mut close_clicked = false;
    let mut shown = app.show_preview;
    egui::Panel::right("preview_panel")
        .resizable(true)
        .default_size(320.0)
        .show_collapsible(root, &mut shown, |ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.heading("📄 Preview");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button("❌")
                            .on_hover_text("プレビューを閉じる (Alt+P)")
                            .clicked()
                        {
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
                render_preview_body(ui, ctx, app);
            });
        });

    if close_clicked || (app.show_preview && !shown) {
        app.show_preview = false;
        app.mark_session_dirty();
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

    app.preview_cache
        .request_update(Some(path.as_path()), &app.rt, ctx);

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
            render_preview_body(ui, ctx, app);
        });

    app.show_quick_look = open;
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.show_quick_look = false;
    }
}
