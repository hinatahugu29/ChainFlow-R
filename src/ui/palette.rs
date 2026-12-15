use eframe::egui;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::shortcuts::FrameActions;
use crate::types::{FileOpAction, PaletteMode};

pub fn show_palette(app: &mut FilerApp, ctx: &egui::Context, actions: &mut FrameActions) {
    if !app.palette_open {
        return;
    }

    let active_tab_idx = app.active_tab_idx;
    let mut close_palette = false;
    let mut execute_op = None;

    egui::Window::new("Palette")
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 100.0))
        .default_width(500.0)
        .show(ctx, |ui| {
            ui.vertical(|ui| {
                let edit_resp = ui.add(
                    egui::TextEdit::singleline(&mut app.palette_input)
                        .hint_text("コマンドを入力...")
                        .desired_width(ui.available_width()),
                );
                edit_resp.request_focus();
                ui.separator();

                match app.palette_mode.clone() {
                    PaletteMode::Command => {
                        let all_commands = [
                            ("📄 新規ファイル作成", "create_file"),
                            ("📁 新規フォルダ作成", "create_folder"),
                            ("✏ 名前変更 (F2)", "rename"),
                            ("🗑 削除 (Del)", "delete"),
                            ("📋 コピー (Ctrl+C)", "copy"),
                            ("✂ 切り取り (Ctrl+X)", "cut"),
                        ];
                        let query_lower = app.palette_input.to_lowercase();
                        let filtered: Vec<_> = all_commands
                            .into_iter()
                            .filter(|(n, _)| n.to_lowercase().contains(&query_lower))
                            .collect();

                        if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                            app.palette_selected_idx =
                                (app.palette_selected_idx + 1) % filtered.len().max(1);
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                            app.palette_selected_idx = if app.palette_selected_idx == 0 {
                                filtered.len().saturating_sub(1)
                            } else {
                                app.palette_selected_idx - 1
                            };
                        }
                        if app.palette_selected_idx >= filtered.len() && !filtered.is_empty() {
                            app.palette_selected_idx = 0;
                        }

                        for (i, (name, id)) in filtered.iter().enumerate() {
                            let is_selected = i == app.palette_selected_idx;
                            let resp = ui.selectable_label(is_selected, *name);
                            if resp.clicked()
                                || (is_selected && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            {
                                let target_col = app
                                    .active_lane_idx
                                    .zip(app.active_col_idx)
                                    .or_else(|| app.hovered_lane_idx.zip(app.hovered_col_idx));

                                let current_path = target_col
                                    .and_then(|(l_idx, c_idx)| {
                                        app.tabs
                                            .get(active_tab_idx)?
                                            .lanes
                                            .get(l_idx)?
                                            .columns
                                            .get(c_idx)?
                                            .sections
                                            .first()
                                            .map(|s| s.path.clone())
                                    })
                                    .or_else(|| {
                                        app.tabs
                                            .get(active_tab_idx)?
                                            .lanes
                                            .last()
                                            .map(|l| PathBuf::from(&l.path_input))
                                    })
                                    .unwrap_or_default();

                                let selected_paths: Vec<PathBuf> = target_col
                                    .and_then(|(l_idx, c_idx)| {
                                        app.tabs
                                            .get(active_tab_idx)?
                                            .lanes
                                            .get(l_idx)?
                                            .selected_paths
                                            .get(c_idx)
                                            .map(|s| s.iter().cloned().collect())
                                    })
                                    .unwrap_or_default();

                                match *id {
                                    "create_file" => {
                                        app.palette_mode = PaletteMode::InputFileName {
                                            is_dir: false,
                                            parent_path: current_path,
                                        };
                                        app.palette_input.clear();
                                    }
                                    "create_folder" => {
                                        app.palette_mode = PaletteMode::InputFileName {
                                            is_dir: true,
                                            parent_path: current_path,
                                        };
                                        app.palette_input.clear();
                                    }
                                    "rename" => {
                                        if let Some(path) = selected_paths.into_iter().next() {
                                            let name = path
                                                .file_name()
                                                .and_then(|n| n.to_str())
                                                .unwrap_or("")
                                                .to_string();
                                            app.renaming_path = Some((path, name));
                                        }
                                        close_palette = true;
                                    }
                                    "delete" => {
                                        if !selected_paths.is_empty() {
                                            execute_op =
                                                Some(FileOpAction::DeleteFromDisk(selected_paths));
                                        }
                                        close_palette = true;
                                    }
                                    "copy" => {
                                        if !selected_paths.is_empty() {
                                            execute_op = Some(FileOpAction::Copy(selected_paths));
                                        }
                                        close_palette = true;
                                    }
                                    "cut" => {
                                        if !selected_paths.is_empty() {
                                            execute_op = Some(FileOpAction::Cut(selected_paths));
                                        }
                                        close_palette = true;
                                    }
                                    _ => {}
                                }
                            }
                        }

                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            close_palette = true;
                        }
                    }
                    PaletteMode::Search => {
                        let mut all_entries = Vec::new();
                        if let Some(tab) = app.tabs.get(active_tab_idx) {
                            for lane in &tab.lanes {
                                for col in &lane.columns {
                                    for sec in &col.sections {
                                        for entry in &sec.entries {
                                            all_entries.push(entry.clone());
                                        }
                                    }
                                }
                            }
                        }
                        let query = app.palette_input.to_lowercase();
                        let filtered: Vec<_> = all_entries
                            .into_iter()
                            .filter(|e| e.name.to_lowercase().contains(&query))
                            .collect();

                        if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                            app.palette_selected_idx =
                                (app.palette_selected_idx + 1) % filtered.len().max(1);
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                            app.palette_selected_idx = if app.palette_selected_idx == 0 {
                                filtered.len().saturating_sub(1)
                            } else {
                                app.palette_selected_idx - 1
                            };
                        }
                        if app.palette_selected_idx >= filtered.len() && !filtered.is_empty() {
                            app.palette_selected_idx = 0;
                        }

                        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                            for (i, entry) in filtered.iter().enumerate() {
                                let is_selected = i == app.palette_selected_idx;
                                let resp = ui.selectable_label(is_selected, &entry.name);
                                if resp.clicked()
                                    || (is_selected
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                                {
                                    if entry.is_dir {
                                        let target_lane = app
                                            .tabs
                                            .get(active_tab_idx)
                                            .map(|t| t.last_active_lane_idx)
                                            .unwrap_or(0);
                                        app.next_path_change =
                                            Some((target_lane, entry.path.clone()));
                                    } else {
                                        actions.deferred_file_op =
                                            Some(FileOpAction::Open(entry.path.clone()));
                                    }
                                    close_palette = true;
                                }
                            }
                        });

                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            close_palette = true;
                        }
                    }
                    PaletteMode::InputFileName {
                        is_dir,
                        parent_path,
                    } => {
                        ui.label(if is_dir {
                            "新しいフォルダ名を入力:"
                        } else {
                            "新しいファイル名を入力:"
                        });
                        if ui.input(|i| i.key_pressed(egui::Key::Enter))
                            && !app.palette_input.trim().is_empty()
                        {
                            let target = parent_path.join(app.palette_input.trim());
                            execute_op = Some(FileOpAction::CreateEntry { is_dir, target });
                            close_palette = true;
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            app.palette_mode = PaletteMode::Command;
                            app.palette_input.clear();
                        }
                    }
                }
            });
        });

    if close_palette {
        app.palette_open = false;
    }
    if let Some(op) = execute_op {
        actions.deferred_file_op = Some(op);
    }
}
