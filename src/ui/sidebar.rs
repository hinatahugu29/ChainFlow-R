use eframe::egui;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::file_ops::DiskSpace;
use crate::types::{ClipboardAction, QuickAccessItem};
use crate::ui::theme::format_size;

/// サイドバーの描画中に押されたもの（描画後にまとめて反映する）
#[derive(Default)]
struct SidebarActions {
    navigate: Option<PathBuf>,
    favorites_changed: bool,
    bucket_remove_idx: Option<usize>,
    bucket_clear: bool,
    bucket_transfer: Option<ClipboardAction>,
}

pub fn show_sidebar(app: &mut FilerApp, ctx: &egui::Context, root: &mut egui::Ui) {
    let mut out = SidebarActions::default();

    egui::Panel::left("quick_access")
        .resizable(true)
        .default_size(200.0)
        .show(root, |ui| {
            let pointer_pos = ctx.pointer_latest_pos();
            let pointer_in_panel = pointer_pos.is_some_and(|p| ui.max_rect().contains(p));

            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(4.0);
                section_title(ui, "STANDARD");
                show_standard_folders(app, ui, &mut out);
                section_gap(ui);
                section_title(ui, "FAVORITES");
                show_favorites(app, ui, pointer_pos, pointer_in_panel, &mut out);
                section_gap(ui);
                section_title(ui, "DRIVES");
                show_drives(app, ui, &mut out);
                section_gap(ui);
                show_bucket(app, ui, &mut out);
                if !app.recent_paths.is_empty() {
                    section_gap(ui);
                    section_title(ui, "🕒 RECENT");
                    show_recent(app, ui, &mut out);
                }
            });
        });

    finish_favorite_drags(app, ctx, &mut out);
    if out.favorites_changed {
        app.quick_access.save();
    }
    apply_bucket_actions(app, &out);
    if let Some(path) = out.navigate {
        app.navigate_active_tab_last_active_lane(path);
    }
}

fn section_title(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .small()
            .strong()
            .color(egui::Color32::from_rgb(100, 160, 220)),
    );
    ui.add_space(2.0);
}

fn section_gap(ui: &mut egui::Ui) {
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(4.0);
}

fn show_standard_folders(app: &FilerApp, ui: &mut egui::Ui, out: &mut SidebarActions) {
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
            out.navigate = Some(folder.path.clone());
        }
    }
}

fn show_favorites(
    app: &mut FilerApp,
    ui: &mut egui::Ui,
    pointer_pos: Option<egui::Pos2>,
    pointer_in_panel: bool,
    out: &mut SidebarActions,
) {
    if app.quick_access.favorites.is_empty() && app.dragging_paths.is_some() && pointer_in_panel {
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
        let icon = if app.cached_is_dir(&fav_path) {
            "📁"
        } else {
            "📌"
        };
        let label_text = format!("{} {}", icon, fav_name);

        if app.fav_drop_target_idx == Some(i) && app.fav_drag_idx.is_some() {
            let (indicator_rect, _) =
                ui.allocate_at_least(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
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
                ui.close();
            }
        });

        if resp.clicked() {
            out.navigate = Some(fav_path.clone());
        }

        if resp.dragged() && app.fav_drag_idx.is_none() && app.dragging_paths.is_none() {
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
        let (indicator_rect, _) =
            ui.allocate_at_least(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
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
            egui::RichText::new("▶ ドロップして追加").color(egui::Color32::from_rgb(80, 200, 120)),
        );
    }

    if let Some(idx) = fav_remove_idx {
        if idx < app.quick_access.favorites.len() {
            app.quick_access.favorites.remove(idx);
            out.favorites_changed = true;
        }
    }
}

fn show_drives(app: &FilerApp, ui: &mut egui::Ui, out: &mut SidebarActions) {
    for drive in &app.drives {
        let resp = ui.selectable_label(false, format!("💾 {}", drive.to_string_lossy()));
        if let Some(space) = app.drive_space.get(drive).filter(|s| s.total > 0) {
            show_drive_space(ui, space);
        }
        if resp.clicked() {
            out.navigate = Some(drive.clone());
        }
    }
}

/// 使用率の細い棒と空き容量。残りが少ないドライブは赤くする
fn show_drive_space(ui: &mut egui::Ui, space: &DiskSpace) {
    let used = 1.0 - (space.free as f32 / space.total as f32).clamp(0.0, 1.0);
    let color = if used >= 0.9 {
        egui::Color32::from_rgb(220, 90, 90)
    } else {
        egui::Color32::from_rgb(80, 140, 200)
    };
    let width = (ui.available_width() - 8.0).max(20.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 4.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, 2.0_f32, egui::Color32::from_gray(55));
    let mut filled = rect;
    filled.set_width(rect.width() * used);
    ui.painter().rect_filled(filled, 2.0_f32, color);
    let text = format!(
        "空き {} / {}",
        format_size(space.free),
        format_size(space.total)
    );
    resp.on_hover_text(&text);
    ui.label(egui::RichText::new(text).small().weak());
    ui.add_space(2.0);
}

/// BUCKET（タブ独立・セッション永続化）
fn show_bucket(app: &mut FilerApp, ui: &mut egui::Ui, out: &mut SidebarActions) {
    let bucket_items: Vec<PathBuf> = app
        .tabs
        .get(app.active_tab_idx)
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
                    out.bucket_clear = true;
                }
            });
        }
    });
    ui.add_space(2.0);

    if bucket_items.is_empty() {
        ui.label(egui::RichText::new("  (Alt+Click で収集)").weak().italics());
    } else {
        ui.horizontal(|ui| {
            if ui
                .small_button("📋 コピー")
                .on_hover_text("アクティブフォルダへ一括コピー")
                .clicked()
            {
                out.bucket_transfer = Some(ClipboardAction::Copy);
            }
            if ui
                .small_button("📦 移動")
                .on_hover_text("アクティブフォルダへ一括移動")
                .clicked()
            {
                out.bucket_transfer = Some(ClipboardAction::Move);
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
                    path.parent()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| path.clone())
                };
                out.navigate = Some(nav);
            }
            resp.context_menu(|ui| {
                if ui.button("🗑 BUCKET から外す").clicked() {
                    out.bucket_remove_idx = Some(idx);
                    ui.close();
                }
            });
        }
    }
}

/// 最近開いたフォルダ
fn show_recent(app: &FilerApp, ui: &mut egui::Ui, out: &mut SidebarActions) {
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
            out.navigate = Some(recent.clone());
        }
    }
}

/// お気に入りの並べ替えと、項目をドロップしての追加を確定する
fn finish_favorite_drags(app: &mut FilerApp, ctx: &egui::Context, out: &mut SidebarActions) {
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
                out.favorites_changed = true;
            }
        }
        app.fav_drag_idx = None;
        app.fav_drop_target_idx = None;
    }

    if app.dragging_paths.is_some()
        && !ctx.input(|i| i.pointer.any_down())
        && app.sidebar_drop_hover
    {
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
                    out.favorites_changed = true;
                }
            }
        }
        app.sidebar_drop_hover = false;
    }
}

fn apply_bucket_actions(app: &mut FilerApp, out: &SidebarActions) {
    let active_tab_idx = app.active_tab_idx;
    if let Some(idx) = out.bucket_remove_idx {
        if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
            if idx < tab.bucket.len() {
                tab.bucket.remove(idx);
                app.mark_session_dirty();
            }
        }
    }
    if out.bucket_clear {
        if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
            tab.bucket.clear();
            app.mark_session_dirty();
        }
    }
    if let Some(action) = out.bucket_transfer {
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
}
