use eframe::egui;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::types::{ClipboardAction, QuickAccessItem};

pub fn show_sidebar(app: &mut FilerApp, ctx: &egui::Context) {
    let mut qa_action: Option<PathBuf> = None;
    let mut fav_changed = false;
    let mut bucket_remove_idx: Option<usize> = None;
    let mut bucket_clear = false;
    let mut bucket_transfer: Option<ClipboardAction> = None;
    let active_tab_idx = app.active_tab_idx;

    egui::SidePanel::left("quick_access")
        .resizable(true)
        .default_width(200.0)
        .show(ctx, |ui| {
            let panel_rect = ui.max_rect();
            let pointer_pos = ctx.pointer_latest_pos();
            let pointer_in_panel = pointer_pos.is_some_and(|p| panel_rect.contains(p));

            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("STANDARD")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(100, 160, 220)),
                );
                ui.add_space(2.0);
                for folder in &app.standard_folders {
                    let icon = match folder.name.as_str() {
                        "Desktop" => "🖥",
                        "Downloads" => "📥",
                        "Documents" => "📄",
                        "Music" => "🎵",
                        "Videos" => "🎬",
                        _ => "📁",
                    };
                    if ui
                        .selectable_label(false, format!("{} {}", icon, folder.name))
                        .clicked()
                    {
                        qa_action = Some(folder.path.clone());
                    }
                }

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(4.0);

                ui.label(
                    egui::RichText::new("FAVORITES")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(100, 160, 220)),
                );
                ui.add_space(2.0);

                if app.quick_access.favorites.is_empty()
                    && app.dragging_paths.is_some()
                    && pointer_in_panel
                {
                    ui.label(
                        egui::RichText::new("  ここにドロップして追加  ")
                            .italics()
                            .weak(),
                    );
                } else if app.quick_access.favorites.is_empty() {
                    ui.label(egui::RichText::new("  (ドラッグで追加)").weak().italics());
                }

                let mut fav_remove_idx: Option<usize> = None;
                let fav_len = app.quick_access.favorites.len();
                for i in 0..fav_len {
                    let (fav_name, fav_path) = {
                        let fav = &app.quick_access.favorites[i];
                        (fav.name.clone(), fav.path.clone())
                    };
                    let icon = if app.cached_is_dir(&fav_path) { "📁" } else { "📌" };
                    let label_text = format!("{} {}", icon, fav_name);

                    if app.fav_drop_target_idx == Some(i) && app.fav_drag_idx.is_some() {
                        let (indicator_rect, _) = ui.allocate_at_least(
                            egui::vec2(ui.available_width(), 2.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().rect_filled(
                            indicator_rect,
                            0.0_f32,
                            egui::Color32::from_rgb(80, 180, 255),
                        );
                    }

                    let is_being_dragged = app.fav_drag_idx == Some(i);
                    if is_being_dragged {
                        ui.visuals_mut().override_text_color =
                            Some(egui::Color32::from_rgba_premultiplied(120, 120, 120, 100));
                    }

                    let resp = ui.selectable_label(false, &label_text);

                    if is_being_dragged {
                        ui.visuals_mut().override_text_color = None;
                    }

                    resp.context_menu(|ui| {
                        if ui.button("🗑 お気に入りから削除").clicked() {
                            fav_remove_idx = Some(i);
                            ui.close_menu();
                        }
                    });

                    if resp.clicked() {
                        qa_action = Some(fav_path.clone());
                    }

                    if resp.dragged()
                        && app.fav_drag_idx.is_none()
                        && app.dragging_paths.is_none()
                    {
                        app.fav_drag_idx = Some(i);
                    }

                    if app.fav_drag_idx.is_some() {
                        if let Some(pos) = pointer_pos {
                            if resp.rect.contains(pos) {
                                app.fav_drop_target_idx = Some(i);
                            }
                        }
                    }
                }

                if app.fav_drop_target_idx == Some(fav_len) && app.fav_drag_idx.is_some() {
                    let (indicator_rect, _) = ui.allocate_at_least(
                        egui::vec2(ui.available_width(), 2.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(
                        indicator_rect,
                        0.0_f32,
                        egui::Color32::from_rgb(80, 180, 255),
                    );
                }

                if app.dragging_paths.is_some() && pointer_in_panel {
                    app.sidebar_drop_hover = true;
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new("▶ ドロップして追加")
                            .color(egui::Color32::from_rgb(80, 200, 120)),
                    );
                }

                if let Some(idx) = fav_remove_idx {
                    if idx < app.quick_access.favorites.len() {
                        app.quick_access.favorites.remove(idx);
                        fav_changed = true;
                    }
                }

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(4.0);

                ui.label(
                    egui::RichText::new("DRIVES")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(100, 160, 220)),
                );
                ui.add_space(2.0);
                for drive in &app.drives {
                    let label = drive.to_string_lossy();
                    if ui
                        .selectable_label(false, format!("💾 {}", label))
                        .clicked()
                    {
                        qa_action = Some(drive.clone());
                    }
                }

                // BUCKET セクション（タブ独立・セッション永続化）
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(4.0);

                let bucket_items: Vec<PathBuf> = app
                    .tabs
                    .get(active_tab_idx)
                    .map(|t| t.bucket.clone())
                    .unwrap_or_default();

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("🧺 BUCKET ({})", bucket_items.len()))
                            .small()
                            .strong()
                            .color(egui::Color32::from_rgb(240, 180, 80)),
                    );
                    if !bucket_items.is_empty() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("クリア").clicked() {
                                bucket_clear = true;
                            }
                        });
                    }
                });
                ui.add_space(2.0);

                if bucket_items.is_empty() {
                    ui.label(
                        egui::RichText::new("  (Alt+Click で収集)")
                            .weak()
                            .italics(),
                    );
                } else {
                    ui.horizontal(|ui| {
                        if ui
                            .small_button("📋 コピー")
                            .on_hover_text("アクティブフォルダへ一括コピー")
                            .clicked()
                        {
                            bucket_transfer = Some(ClipboardAction::Copy);
                        }
                        if ui
                            .small_button("📦 移動")
                            .on_hover_text("アクティブフォルダへ一括移動")
                            .clicked()
                        {
                            bucket_transfer = Some(ClipboardAction::Move);
                        }
                    });
                    ui.add_space(4.0);

                    for (idx, path) in bucket_items.iter().enumerate() {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("(不明)");
                        let parent_hint = path
                            .parent()
                            .and_then(|p| p.file_name())
                            .and_then(|n| n.to_str())
                            .unwrap_or("");
                        let is_dir = app.cached_is_dir(path);
                        let icon = if is_dir { "📁" } else { "📄" };
                        let resp = ui
                            .selectable_label(false, format!("{} {}", icon, name))
                            .on_hover_text(path.to_string_lossy());
                        if !parent_hint.is_empty() {
                            ui.label(
                                egui::RichText::new(format!("    ↳ {}", parent_hint))
                                    .small()
                                    .weak(),
                            );
                        }
                        if resp.double_clicked() {
                            let nav = if is_dir {
                                path.clone()
                            } else {
                                path.parent().map(PathBuf::from).unwrap_or_else(|| path.clone())
                            };
                            qa_action = Some(nav);
                        }
                        resp.context_menu(|ui| {
                            if ui.button("🗑 BUCKET から外す").clicked() {
                                bucket_remove_idx = Some(idx);
                                ui.close_menu();
                            }
                        });
                    }
                }

                // RECENT セクション（最近開いたフォルダ履歴）
                if !app.recent_paths.is_empty() {
                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(4.0);

                    ui.label(
                        egui::RichText::new("🕒 RECENT")
                            .small()
                            .strong()
                            .color(egui::Color32::from_rgb(100, 160, 220)),
                    );
                    ui.add_space(2.0);
                    for recent in app.recent_paths.iter().take(8) {
                        let name = recent
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or_else(|| recent.to_str().unwrap_or("/"));
                        if ui
                            .selectable_label(false, format!("📂 {}", name))
                            .on_hover_text(recent.to_string_lossy())
                            .clicked()
                        {
                            qa_action = Some(recent.clone());
                        }
                    }
                }
            });
        });

    if app.fav_drag_idx.is_some() && !ctx.input(|i| i.pointer.any_down()) {
        if let (Some(from), Some(to)) = (app.fav_drag_idx, app.fav_drop_target_idx) {
            if from != to && from < app.quick_access.favorites.len() {
                let item = app.quick_access.favorites.remove(from);
                let insert_at = if to > from {
                    (to - 1).min(app.quick_access.favorites.len())
                } else {
                    to.min(app.quick_access.favorites.len())
                };
                app.quick_access.favorites.insert(insert_at, item);
                fav_changed = true;
            }
        }
        app.fav_drag_idx = None;
        app.fav_drop_target_idx = None;
    }

    if app.dragging_paths.is_some() && !ctx.input(|i| i.pointer.any_down()) {
        if app.sidebar_drop_hover {
            if let Some(paths) = app.dragging_paths.take() {
                for path in paths {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Unknown")
                        .to_string();
                    if !app.quick_access.favorites.iter().any(|f| f.path == path) {
                        app.quick_access
                            .favorites
                            .push(QuickAccessItem { name, path });
                        fav_changed = true;
                    }
                }
            }
            app.sidebar_drop_hover = false;
        }
    }

    if fav_changed {
        app.quick_access.save();
    }
    if let Some(idx) = bucket_remove_idx {
        if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
            if idx < tab.bucket.len() {
                tab.bucket.remove(idx);
                app.mark_session_dirty();
            }
        }
    }
    if bucket_clear {
        if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
            tab.bucket.clear();
            app.mark_session_dirty();
        }
    }
    if let Some(action) = bucket_transfer {
        if let Some(dest) = app.current_active_dir() {
            let paths = app
                .tabs
                .get(active_tab_idx)
                .map(|t| t.bucket.clone())
                .unwrap_or_default();
            if !paths.is_empty() {
                app.start_transfer(paths, dest, action);
                if action == ClipboardAction::Move {
                    if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
                        tab.bucket.clear();
                        app.mark_session_dirty();
                    }
                }
            }
        }
    }
    if let Some(path) = qa_action {
        app.navigate_active_tab_last_active_lane(path);
    }
}
