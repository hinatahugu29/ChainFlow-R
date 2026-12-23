use eframe::egui;

use crate::app::FilerApp;
use crate::folder_size::FolderSizeJob;
use crate::types::ClipboardAction;
use crate::ui::theme::format_size;

pub struct StatusSummary {
    pub current_path: String,
    pub total_items: usize,
    pub selected_count: usize,
    pub selected_bytes: u64,
}

pub fn compute_status_summary(app: &FilerApp) -> StatusSummary {
    let Some(tab) = app.tabs.get(app.active_tab_idx) else {
        return StatusSummary {
            current_path: String::new(),
            total_items: 0,
            selected_count: 0,
            selected_bytes: 0,
        };
    };

    let (l_idx, c_idx) = app
        .active_lane_idx
        .zip(app.active_col_idx)
        .unwrap_or_else(|| {
            let l = tab
                .last_active_lane_idx
                .min(tab.lanes.len().saturating_sub(1));
            (l, 0)
        });

    let Some(lane) = tab.lanes.get(l_idx) else {
        return StatusSummary {
            current_path: String::new(),
            total_items: 0,
            selected_count: 0,
            selected_bytes: 0,
        };
    };

    let col = lane.columns.get(c_idx).or_else(|| lane.columns.first());
    let current_path = col
        .and_then(|c| c.sections.first())
        .map(|s| s.path.to_string_lossy().to_string())
        .unwrap_or_else(|| lane.path_input.clone());

    let total_items: usize = col
        .map(|c| c.sections.iter().map(|s| s.entries.len()).sum())
        .unwrap_or(0);

    let selected_set = lane.selected_paths.get(c_idx);
    let selected_count = selected_set.map_or(0, |s| s.len());
    let mut selected_bytes = 0u64;
    if let (Some(col), Some(sel)) = (col, selected_set) {
        if !sel.is_empty() && sel.len() >= total_items {
            // 全選択（Ctrl+A）時は 1 件ずつ選択集合を引かずにそのまま合計する
            for sec in &col.sections {
                for entry in sec.entries.iter().filter(|e| !e.is_dir) {
                    selected_bytes = selected_bytes.saturating_add(entry.size);
                }
            }
        } else if !sel.is_empty() {
            for sec in &col.sections {
                for entry in sec.entries.iter() {
                    if !entry.is_dir && sel.contains(&entry.path) {
                        selected_bytes = selected_bytes.saturating_add(entry.size);
                    }
                }
            }
        }
    }

    StatusSummary {
        current_path,
        total_items,
        selected_count,
        selected_bytes,
    }
}

fn folder_size_text(job: &FolderSizeJob) -> String {
    let s = &job.size;
    let mut text = format!(
        "📏 {}{} （ファイル {}・フォルダ {}）",
        if job.done { "合計 " } else { "計算中... " },
        format_size(s.bytes),
        s.files,
        s.dirs
    );
    if s.unreadable > 0 {
        text.push_str(&format!(" ※{} 件は読めず未計上", s.unreadable));
    }
    text
}

pub fn show_status_bar(app: &FilerApp, root: &mut egui::Ui) {
    let summary = compute_status_summary(app);
    let bucket_count = app
        .tabs
        .get(app.active_tab_idx)
        .map_or(0, |t| t.bucket.len());

    egui::Panel::bottom("status_bar")
        .exact_size(24.0)
        .show(root, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(egui::RichText::new(format!("{} 項目", summary.total_items)).small());

                if summary.selected_count > 0 {
                    ui.separator();
                    let sel_text = if summary.selected_bytes > 0 {
                        format!(
                            "{} 件選択 ({})",
                            summary.selected_count,
                            format_size(summary.selected_bytes)
                        )
                    } else {
                        format!("{} 件選択", summary.selected_count)
                    };
                    ui.label(
                        egui::RichText::new(sel_text)
                            .small()
                            .color(egui::Color32::LIGHT_BLUE),
                    );
                }

                if let Some(job) = &app.folder_size {
                    ui.separator();
                    ui.label(
                        egui::RichText::new(folder_size_text(job))
                            .small()
                            .color(egui::Color32::LIGHT_BLUE),
                    );
                }

                if !summary.current_path.is_empty() {
                    ui.separator();
                    ui.label(egui::RichText::new(&summary.current_path).small().weak());
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if app.undo_stack.redo_len() > 0 {
                        ui.label(
                            egui::RichText::new(format!(
                                "↪ Ctrl+Y ({})",
                                app.undo_stack.redo_len()
                            ))
                            .small()
                            .weak(),
                        );
                        ui.separator();
                    }
                    if !app.undo_stack.is_empty() {
                        ui.label(
                            egui::RichText::new(format!("↩ Ctrl+Z ({})", app.undo_stack.len()))
                                .small()
                                .weak(),
                        );
                        ui.separator();
                    }

                    if bucket_count > 0 {
                        ui.label(
                            egui::RichText::new(format!("🧺 {}", bucket_count))
                                .small()
                                .color(egui::Color32::from_rgb(240, 180, 80)),
                        );
                        ui.separator();
                    }

                    if let Some(cb) = &app.clipboard {
                        let label = match cb.action {
                            ClipboardAction::Copy => format!("📋 コピー {}件", cb.paths.len()),
                            ClipboardAction::Move => format!("✂ 切り取り {}件", cb.paths.len()),
                        };
                        ui.label(egui::RichText::new(label).small().weak());
                        ui.separator();
                    }

                    if let Some((msg, shown_at)) = &app.status_toast {
                        let ttl = std::time::Duration::from_secs(3);
                        let elapsed = shown_at.elapsed();
                        if elapsed < ttl {
                            ui.label(
                                egui::RichText::new(msg)
                                    .small()
                                    .color(egui::Color32::from_rgb(120, 220, 150)),
                            );
                            ui.ctx().request_repaint_after(ttl - elapsed);
                        }
                    }
                });
            });
        });
}
