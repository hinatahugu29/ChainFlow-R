use eframe::egui;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::drag_handler;
use crate::shortcuts::FrameActions;
use crate::types::{ClipboardAction, FileOpAction, SortMode, ViewMode};
use crate::ui::theme::{format_size, get_extension_color, paint_dir_icon, paint_file_icon};

pub fn show_central_lanes(
    app: &mut FilerApp,
    ctx: &egui::Context,
    prev_hovered_lane: Option<usize>,
    prev_hovered_col: Option<usize>,
    actions: &mut FrameActions,
) {
    let active_tab_idx = app.active_tab_idx;
    let theme_snapshot = app.theme.clone();
    let mut session_dirty = false;
    let mut history_nav: Option<(usize, bool)> = None; // (lane_idx, is_back)

    egui::CentralPanel::default().show(ctx, |ui| {
        // タブバー
        ui.horizontal(|ui| {
            let mut switch_tab = None;
            for (idx, tab) in app.tabs.iter().enumerate() {
                let is_active = idx == active_tab_idx;
                let text = if is_active {
                    egui::RichText::new(&tab.name)
                        .strong()
                        .color(egui::Color32::WHITE)
                } else {
                    egui::RichText::new(&tab.name).weak()
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if ui.selectable_label(is_active, text).clicked() {
                        switch_tab = Some(idx);
                    }
                });
            }
            if let Some(idx) = switch_tab {
                app.active_tab_idx = idx;
                session_dirty = true;
            }
            if ui.button("+").on_hover_text("Ctrl + T").clicked() {
                app.add_tab(std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\")));
            }
        });
        ui.separator();

        // エラー通知バー（直近のファイル操作エラーがある場合）
        if !app.last_errors.is_empty() {
            let mut dismiss = false;
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("⚠ {}", app.last_errors[0]))
                        .color(egui::Color32::LIGHT_RED),
                );
                if app.last_errors.len() > 1 {
                    ui.weak(format!("（他 {} 件）", app.last_errors.len() - 1));
                }
                if ui.small_button("閉じる").clicked() {
                    dismiss = true;
                }
            });
            ui.separator();
            if dismiss {
                app.last_errors.clear();
            }
        }

        let group_padding = 16.0;
        let scrollbar_margin = 16.0;
        let net_available_w = (ui.available_width() - group_padding - scrollbar_margin).max(200.0);

        let scroll_offset = app
            .tabs
            .get(active_tab_idx)
            .map(|t| t.scroll_offset)
            .unwrap_or(0.0);
        let mut next_hovered_lane = None;
        let mut next_hovered_col = None;

        let scroll_output = egui::ScrollArea::vertical()
            .vertical_scroll_offset(scroll_offset)
            .show(ui, |ui| {
                let mut bucket_toggle_path: Option<PathBuf> = None;
                let Some(tab) = app.tabs.get_mut(active_tab_idx) else {
                    return;
                };
                let bucket_snapshot: std::collections::HashSet<PathBuf> =
                    tab.bucket.iter().cloned().collect();

                for (lane_idx, lane) in tab.lanes.iter_mut().enumerate() {
                    let is_lane_hovered = prev_hovered_lane == Some(lane_idx);
                    ui.push_id(lane.id, |ui| {
                        ui.horizontal(|ui| {
                            let (bar_rect, _) = ui.allocate_at_least(
                                egui::vec2(4.0, lane.height),
                                egui::Sense::hover(),
                            );
                            if is_lane_hovered {
                                ui.painter().rect_filled(
                                    bar_rect,
                                    0.0_f32,
                                    egui::Color32::from_rgb(0, 100, 180),
                                );
                            }

                            ui.vertical(|ui| {
                                let lane_resp = ui
                                    .group(|ui| {
                                        ui.set_min_height(lane.height);
                                        ui.set_max_height(lane.height);

                                        // レーンヘッダ（履歴戻る/進む＋パス入力）
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(format!("Lane #{}", lane.id + 1))
                                                    .weak(),
                                            );
                                            if ui
                                                .add_enabled(
                                                    !lane.history_back.is_empty(),
                                                    egui::Button::new("◀").small(),
                                                )
                                                .on_hover_text("戻る (Alt+←)")
                                                .clicked()
                                            {
                                                history_nav = Some((lane_idx, true));
                                            }
                                            if ui
                                                .add_enabled(
                                                    !lane.history_forward.is_empty(),
                                                    egui::Button::new("▶").small(),
                                                )
                                                .on_hover_text("進む (Alt+→)")
                                                .clicked()
                                            {
                                                history_nav = Some((lane_idx, false));
                                            }
                                            let p_resp = ui.text_edit_singleline(&mut lane.path_input);
                                            if p_resp.lost_focus()
                                                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                            {
                                                let p = PathBuf::from(&lane.path_input);
                                                if p.exists() {
                                                    app.next_path_change = Some((lane_idx, p));
                                                }
                                            }
                                        });

                                        let col_count = lane.columns.len().max(1);
                                        let total_separator_w = (col_count as f32 - 1.0) * 9.0;
                                        let final_net_w = net_available_w - total_separator_w;

                                        let manual_sum: f32 = lane
                                            .columns
                                            .iter()
                                            .filter(|c| c.is_manual_width)
                                            .map(|c| c.width)
                                            .sum();
                                        let auto_count = lane
                                            .columns
                                            .iter()
                                            .filter(|c| !c.is_manual_width)
                                            .count();
                                        let auto_w = if auto_count > 0 {
                                            ((final_net_w - manual_sum) / auto_count as f32)
                                                .max(100.0)
                                        } else {
                                            100.0
                                        };

                                        egui::ScrollArea::horizontal()
                                            .id_source((lane.id, "h_scroll"))
                                            .show(ui, |ui| {
                                                ui.with_layout(
                                                    egui::Layout::left_to_right(egui::Align::TOP),
                                                    |ui| {
                                                        for (col_idx, column) in
                                                            lane.columns.iter_mut().enumerate()
                                                        {
                                                            ui.push_id(col_idx, |ui| {
                                                                if !column.is_manual_width {
                                                                    column.width = auto_w;
                                                                }
                                                                column.width =
                                                                    column.width.min(net_available_w);

                                                                let is_col_hovered_current =
                                                                    is_lane_hovered
                                                                        && prev_hovered_col
                                                                            == Some(col_idx);

                                                                let col_resp = ui
                                                                    .vertical(|ui| {
                                                                        ui.set_width(column.width);
                                                                        if is_col_hovered_current {
                                                                            ui.style_mut()
                                                                                .visuals
                                                                                .widgets
                                                                                .noninteractive
                                                                                .bg_fill =
                                                                                egui::Color32::from_gray(
                                                                                    35,
                                                                                );
                                                                        }

                                                                        let sec_count =
                                                                            column.sections.len().max(1);
                                                                        let scroll_h = ((lane.height
                                                                            - 70.0)
                                                                            / sec_count as f32)
                                                                            .max(50.0);
                                                                        let sort_mode =
                                                                            column.sort_mode;
                                                                        let sort_desc =
                                                                            column.sort_desc;
                                                                        let filter_mode =
                                                                            column.filter_mode;
                                                                        let view_mode =
                                                                            column.view_mode;

                                                                        for (sec_idx, section) in
                                                                            column
                                                                                .sections
                                                                                .iter_mut()
                                                                                .enumerate()
                                                                        {
                                                                            ui.push_id(
                                                                                sec_idx,
                                                                                |ui| {
                                                                                    // キャッシュ済み表示インデックスを使用（毎フレームソート廃止）
                                                                                    let display_indices = section
                                                                                        .display_indices(
                                                                                            sort_mode,
                                                                                            sort_desc,
                                                                                            filter_mode,
                                                                                        )
                                                                                        .to_vec();

                                                                                    // セクションヘッダ
                                                                                    ui.horizontal(
                                                                                        |ui| {
                                                                                            ui.label(
                                                                                                egui::RichText::new(
                                                                                                    section
                                                                                                        .path
                                                                                                        .file_name()
                                                                                                        .and_then(|n| n.to_str())
                                                                                                        .unwrap_or("/"),
                                                                                                )
                                                                                                .strong()
                                                                                                .color(
                                                                                                    egui::Color32::LIGHT_BLUE,
                                                                                                ),
                                                                                            );
                                                                                            ui.with_layout(
                                                                                                egui::Layout::right_to_left(
                                                                                                    egui::Align::Center,
                                                                                                ),
                                                                                                |ui| {
                                                                                                    let sort_icon =
                                                                                                        if sort_desc {
                                                                                                            "🔽"
                                                                                                        } else {
                                                                                                            "🔼"
                                                                                                        };
                                                                                                    let mode_text =
                                                                                                        match sort_mode {
                                                                                                            SortMode::Name => "Name",
                                                                                                            SortMode::Extension => "Ext",
                                                                                                            SortMode::Date => "Date",
                                                                                                        };
                                                                                                    ui.label(
                                                                                                        egui::RichText::new(
                                                                                                            format!(
                                                                                                                "{} {}",
                                                                                                                sort_icon,
                                                                                                                mode_text
                                                                                                            ),
                                                                                                        )
                                                                                                        .small()
                                                                                                        .weak(),
                                                                                                    );
                                                                                                },
                                                                                            );
                                                                                        },
                                                                                    );
                                                                                    ui.separator();

                                                                                    let row_h = 22.0;
                                                                                    egui::ScrollArea::vertical()
                                                                                        .id_source((
                                                                                            lane.id,
                                                                                            col_idx,
                                                                                            sec_idx,
                                                                                            &section.path,
                                                                                        ))
                                                                                        .max_height(scroll_h)
                                                                                        .min_scrolled_height(scroll_h)
                                                                                        .auto_shrink([false, false])
                                                                                        .show_rows(
                                                                                            ui,
                                                                                            row_h,
                                                                                            display_indices.len(),
                                                                                            |ui, row_range| {
                                                                                                for i in row_range {
                                                                                                    let Some(&entry_idx) = display_indices.get(i) else {
                                                                                                        continue;
                                                                                                    };
                                                                                                    let Some(entry) = section.entries.get(entry_idx) else {
                                                                                                        continue;
                                                                                                    };
                                                                                                    let is_selected = lane
                                                                                                        .selected_paths
                                                                                                        .get(col_idx)
                                                                                                        .is_some_and(|set| set.contains(&entry.path));

                                                                                                    ui.horizontal(|ui| {
                                                                                                        let (icon_rect, _) = ui.allocate_at_least(
                                                                                                            egui::vec2(16.0, 16.0),
                                                                                                            egui::Sense::hover(),
                                                                                                        );
                                                                                                        let icon_color = if entry.is_dir {
                                                                                                            egui::Color32::from_rgb(200, 200, 100)
                                                                                                        } else if entry.resolved_dir_target.is_some() {
                                                                                                            egui::Color32::from_rgb(100, 210, 255)
                                                                                                        } else {
                                                                                                            get_extension_color(&theme_snapshot, &entry.name)
                                                                                                        };
                                                                                                        if entry.is_dir_like() {
                                                                                                            paint_dir_icon(ui, icon_rect, icon_color);
                                                                                                        } else {
                                                                                                            paint_file_icon(ui, icon_rect, icon_color);
                                                                                                        }

                                                                                                        let mut is_renaming = false;
                                                                                                        let mut rename_action: Option<(PathBuf, String)> = None;
                                                                                                        let mut rename_cancel = false;

                                                                                                        if let Some((p, input)) = &mut app.renaming_path {
                                                                                                            if p == &entry.path {
                                                                                                                is_renaming = true;
                                                                                                                let edit_resp = ui.add(
                                                                                                                    egui::TextEdit::singleline(input)
                                                                                                                        .desired_width(ui.available_width()),
                                                                                                                );
                                                                                                                edit_resp.request_focus();
                                                                                                                if ui.input(|inp| inp.key_pressed(egui::Key::Escape)) {
                                                                                                                    rename_cancel = true;
                                                                                                                } else if edit_resp.lost_focus() {
                                                                                                                    if !input.trim().is_empty() {
                                                                                                                        rename_action = Some((p.clone(), input.clone()));
                                                                                                                    } else {
                                                                                                                        rename_cancel = true;
                                                                                                                    }
                                                                                                                }
                                                                                                            }
                                                                                                        }
                                                                                                        if let Some((path, new_name)) = rename_action {
                                                                                                            actions.deferred_file_op = Some(FileOpAction::Rename(path, new_name));
                                                                                                            app.renaming_path = None;
                                                                                                        }
                                                                                                        if rename_cancel {
                                                                                                            app.renaming_path = None;
                                                                                                        }

                                                                                                        if !is_renaming {
                                                                                                            let in_bucket = bucket_snapshot.contains(&entry.path);
                                                                                                            let display_label = match (in_bucket, entry.resolved_dir_target.is_some()) {
                                                                                                                (true, true) => format!("🧺🔗 {}", entry.name),
                                                                                                                (true, false) => format!("🧺 {}", entry.name),
                                                                                                                (false, true) => format!("🔗 {}", entry.name),
                                                                                                                (false, false) => entry.name.clone(),
                                                                                                            };
                                                                                                            let mut resp = ui.selectable_label(is_selected, &display_label);
                                                                                                            resp = ui.interact(
                                                                                                                resp.rect,
                                                                                                                resp.id,
                                                                                                                egui::Sense::click_and_drag(),
                                                                                                            );
                                                                                                            if resp.clicked() {
                                                                                                                if ui.input(|inp| inp.modifiers.alt) {
                                                                                                                    bucket_toggle_path = Some(entry.path.clone());
                                                                                                                } else {
                                                                                                                    app.active_lane_idx = Some(lane_idx);
                                                                                                                    app.active_col_idx = Some(col_idx);
                                                                                                                    let multi = ui.input(|inp| inp.modifiers.command || inp.modifiers.ctrl);
                                                                                                                    let shift = ui.input(|inp| inp.modifiers.shift);
                                                                                                                    if shift {
                                                                                                                        if let Some(start) = column.last_selected_idx {
                                                                                                                            let range = if start < i { start..=i } else { i..=start };
                                                                                                                            let paths: Vec<_> = range
                                                                                                                                .filter_map(|row_i| {
                                                                                                                                    display_indices
                                                                                                                                        .get(row_i)
                                                                                                                                        .and_then(|&ei| section.entries.get(ei))
                                                                                                                                        .map(|e| e.path.clone())
                                                                                                                                })
                                                                                                                                .collect();
                                                                                                                            app.next_selection = Some((active_tab_idx, lane_idx, col_idx, paths, multi, false));
                                                                                                                        } else {
                                                                                                                            app.next_selection = Some((active_tab_idx, lane_idx, col_idx, vec![entry.path.clone()], multi, true));
                                                                                                                        }
                                                                                                                    } else {
                                                                                                                        app.next_selection = Some((active_tab_idx, lane_idx, col_idx, vec![entry.path.clone()], multi, true));
                                                                                                                    }
                                                                                                                    column.last_selected_idx = Some(i);
                                                                                                                }
                                                                                                            }

                                                                                                            if resp.double_clicked() {
                                                                                                                if let Some(target_dir) = &entry.resolved_dir_target {
                                                                                                                    app.next_path_change = Some((lane_idx, target_dir.clone()));
                                                                                                                } else if !entry.is_dir {
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::Open(entry.path.clone()));
                                                                                                                }
                                                                                                            }

                                                                                                            resp.context_menu(|ui| {
                                                                                                                if !entry.is_dir_like()
                                                                                                                    && ui.button("🚀 開く (Enter)").clicked()
                                                                                                                {
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::Open(entry.path.clone()));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                if let Some(target_dir) = &entry.resolved_dir_target {
                                                                                                                    if ui.button("🔗 リンク先フォルダへ移動").clicked() {
                                                                                                                        app.next_path_change = Some((lane_idx, target_dir.clone()));
                                                                                                                        ui.close_menu();
                                                                                                                    }
                                                                                                                }
                                                                                                                if ui.button(if in_bucket { "🧺 BUCKET から外す (Alt+Click)" } else { "🧺 BUCKET に追加 (Alt+Click)" }).clicked() {
                                                                                                                    bucket_toggle_path = Some(entry.path.clone());
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                if ui.button("🔍 エクスプローラーで表示").clicked() {
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::Reveal(entry.path.clone()));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                ui.separator();
                                                                                                                if ui.button("✂ 切り取り (Ctrl+X)").clicked() {
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::Cut(vec![entry.path.clone()]));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                if ui.button("📋 コピー (Ctrl+C)").clicked() {
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::Copy(vec![entry.path.clone()]));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                ui.separator();
                                                                                                                if ui.button("✏ 名前変更 (F2)").clicked() {
                                                                                                                    app.renaming_path = Some((entry.path.clone(), entry.name.clone()));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                if ui.button("🗑 ゴミ箱へ移動 (Del)").clicked() {
                                                                                                                    let del_paths = if is_selected {
                                                                                                                        lane.selected_paths
                                                                                                                            .get(col_idx)
                                                                                                                            .map(|s| s.iter().cloned().collect())
                                                                                                                            .unwrap_or_else(|| vec![entry.path.clone()])
                                                                                                                    } else {
                                                                                                                        vec![entry.path.clone()]
                                                                                                                    };
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::DeleteToTrash(del_paths));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                if ui.button("⚠ 完全に削除 (Shift+Del)").clicked() {
                                                                                                                    let del_paths = if is_selected {
                                                                                                                        lane.selected_paths
                                                                                                                            .get(col_idx)
                                                                                                                            .map(|s| s.iter().cloned().collect())
                                                                                                                            .unwrap_or_else(|| vec![entry.path.clone()])
                                                                                                                    } else {
                                                                                                                        vec![entry.path.clone()]
                                                                                                                    };
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::DeletePermanently(del_paths));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                            });

                                                                                                            // アプリ内ドロップ先（フォルダ行）
                                                                                                            if let Some(src_paths) = app.dragging_paths.clone() {
                                                                                                                if entry.is_dir && resp.hovered() {
                                                                                                                    ui.painter().rect_stroke(
                                                                                                                        resp.rect,
                                                                                                                        2.0_f32,
                                                                                                                        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(80, 180, 255)),
                                                                                                                    );
                                                                                                                    if !ctx.input(|inp| inp.pointer.any_down()) {
                                                                                                                        let dest = entry.path.clone();
                                                                                                                        let action = if ctx.input(|inp| inp.modifiers.ctrl) {
                                                                                                                            ClipboardAction::Copy
                                                                                                                        } else {
                                                                                                                            ClipboardAction::Move
                                                                                                                        };
                                                                                                                        actions.deferred_file_op = match action {
                                                                                                                            ClipboardAction::Copy => Some(FileOpAction::CopyTo(src_paths, dest)),
                                                                                                                            ClipboardAction::Move => Some(FileOpAction::MoveTo(src_paths, dest)),
                                                                                                                        };
                                                                                                                        app.dragging_paths = None;
                                                                                                                    }
                                                                                                                }
                                                                                                            }

                                                                                                            if resp.drag_started() {
                                                                                                                let mut paths = vec![entry.path.clone()];
                                                                                                                if is_selected {
                                                                                                                    if let Some(set) = lane.selected_paths.get(col_idx) {
                                                                                                                        paths = set.iter().cloned().collect();
                                                                                                                    }
                                                                                                                }
                                                                                                                if ctx.input(|inp| inp.modifiers.alt) {
                                                                                                                    drag_handler::start_drag_out(paths);
                                                                                                                } else if app.dragging_paths.is_none() && app.fav_drag_idx.is_none() {
                                                                                                                    app.dragging_paths = Some(paths);
                                                                                                                }
                                                                                                            }

                                                                                                            if let Some(paths) = &app.dragging_paths {
                                                                                                                if paths.contains(&entry.path) {
                                                                                                                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                                                                                                                }
                                                                                                            }

                                                                                                            if view_mode == ViewMode::Detailed {
                                                                                                                ui.with_layout(
                                                                                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                                                                                    |ui| {
                                                                                                                        ui.label(egui::RichText::new(&entry.modified).small().weak());
                                                                                                                        if !entry.is_dir {
                                                                                                                            ui.label(egui::RichText::new(format_size(entry.size)).small().weak());
                                                                                                                        }
                                                                                                                    },
                                                                                                                );
                                                                                                            }
                                                                                                        }
                                                                                                    });
                                                                                                }
                                                                                            },
                                                                                        );
                                                                                },
                                                                            );
                                                                        }
                                                                    })
                                                                    .response;

                                                                if col_resp.clicked() {
                                                                    app.active_lane_idx = Some(lane_idx);
                                                                    app.active_col_idx = Some(col_idx);
                                                                    if !ui.input(|i| i.modifiers.any()) {
                                                                        app.next_selection = Some((
                                                                            active_tab_idx,
                                                                            lane_idx,
                                                                            col_idx,
                                                                            Vec::new(),
                                                                            false,
                                                                            false,
                                                                        ));
                                                                    }
                                                                }

                                                                let pointer_pos = ctx
                                                                    .pointer_latest_pos()
                                                                    .unwrap_or_default();
                                                                if col_resp.rect.contains(pointer_pos) {
                                                                    next_hovered_lane = Some(lane_idx);
                                                                    next_hovered_col = Some(col_idx);

                                                                    if !ctx.input(|i| i.raw.hovered_files.is_empty()) {
                                                                        ui.painter().rect_stroke(
                                                                            col_resp.rect,
                                                                            2.0_f32,
                                                                            egui::Stroke::new(
                                                                                3.0_f32,
                                                                                egui::Color32::from_rgb(0, 200, 255),
                                                                            ),
                                                                        );
                                                                        ui.painter().text(
                                                                            col_resp.rect.center(),
                                                                            egui::Align2::CENTER_CENTER,
                                                                            "📥 Drop to Copy",
                                                                            egui::FontId::proportional(16.0),
                                                                            egui::Color32::WHITE,
                                                                        );
                                                                    }
                                                                }

                                                                col_resp.context_menu(|ui| {
                                                                    let paste_enabled =
                                                                        app.clipboard.is_some();
                                                                    if ui
                                                                        .add_enabled(
                                                                            paste_enabled,
                                                                            egui::Button::new("📋 貼り付け (Ctrl+V)"),
                                                                        )
                                                                        .clicked()
                                                                    {
                                                                        if let Some(sec) =
                                                                            column.sections.first()
                                                                        {
                                                                            actions.deferred_file_op =
                                                                                Some(FileOpAction::Paste(
                                                                                    sec.path.clone(),
                                                                                ));
                                                                        }
                                                                        ui.close_menu();
                                                                    }
                                                                });

                                                                if let Some(src_paths) =
                                                                    app.dragging_paths.clone()
                                                                {
                                                                    if col_resp.hovered() {
                                                                        ui.painter().rect_stroke(
                                                                            col_resp.rect,
                                                                            0.0_f32,
                                                                            egui::Stroke::new(
                                                                                2.0_f32,
                                                                                egui::Color32::from_rgb(80, 180, 255),
                                                                            ),
                                                                        );
                                                                        if !ctx.input(|i| i.pointer.any_down()) {
                                                                            if let Some(sec) =
                                                                                column.sections.first()
                                                                            {
                                                                                let dest = sec.path.clone();
                                                                                let action = if ctx.input(|i| i.modifiers.ctrl) {
                                                                                    ClipboardAction::Copy
                                                                                } else {
                                                                                    ClipboardAction::Move
                                                                                };
                                                                                actions.deferred_file_op = match action {
                                                                                    ClipboardAction::Copy => Some(FileOpAction::CopyTo(src_paths, dest)),
                                                                                    ClipboardAction::Move => Some(FileOpAction::MoveTo(src_paths, dest)),
                                                                                };
                                                                                app.dragging_paths = None;
                                                                            }
                                                                        }
                                                                    }
                                                                }

                                                                // カラム幅リサイズハンドル
                                                                let res_rect = egui::Rect::from_min_max(
                                                                    egui::pos2(col_resp.rect.max.x - 4.0, col_resp.rect.min.y),
                                                                    egui::pos2(col_resp.rect.max.x + 4.0, col_resp.rect.max.y),
                                                                );
                                                                let res_resp = ui.interact(
                                                                    res_rect,
                                                                    ui.id().with(("res", col_idx)),
                                                                    egui::Sense::drag(),
                                                                );
                                                                if res_resp.dragged() {
                                                                    actions.deferred_column_resize = Some((
                                                                        lane_idx,
                                                                        col_idx,
                                                                        res_resp.drag_delta().x,
                                                                    ));
                                                                }
                                                                if res_resp.hovered() || res_resp.dragged() {
                                                                    ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                                                                    ui.painter().vline(
                                                                        res_rect.center().x,
                                                                        res_rect.y_range(),
                                                                        egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
                                                                    );
                                                                }
                                                                ui.add(egui::Separator::default().vertical());
                                                            });
                                                        }
                                                    },
                                                );
                                            });

                                        // レーン高さリサイズハンドル
                                        let l_res_rect = egui::Rect::from_min_max(
                                            egui::pos2(ui.min_rect().min.x, ui.min_rect().max.y - 4.0),
                                            egui::pos2(ui.min_rect().max.x, ui.min_rect().max.y + 4.0),
                                        );
                                        let l_res_resp = ui.interact(
                                            l_res_rect,
                                            ui.id().with("lh_res"),
                                            egui::Sense::drag(),
                                        );
                                        if l_res_resp.dragged() {
                                            lane.height =
                                                (lane.height + l_res_resp.drag_delta().y).max(100.0);
                                            session_dirty = true;
                                        }
                                        if l_res_resp.hovered() || l_res_resp.dragged() {
                                            ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
                                            ui.painter().hline(
                                                ui.min_rect().x_range(),
                                                l_res_rect.center().y,
                                                egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
                                            );
                                        }
                                    })
                                    .response;

                                if lane_resp.hovered() && next_hovered_lane.is_none() {
                                    next_hovered_lane = Some(lane_idx);
                                }
                            });
                        });
                    });
                    ui.add_space(8.0);
                }

                if let Some(p) = bucket_toggle_path {
                    tab.toggle_bucket(p);
                    session_dirty = true;
                }
            });

        app.hovered_lane_idx = next_hovered_lane;
        app.hovered_col_idx = next_hovered_col;

        if let Some(t) = app.tabs.get_mut(active_tab_idx) {
            if (t.scroll_offset - scroll_output.state.offset.y).abs() > 0.5 {
                t.scroll_offset = scroll_output.state.offset.y;
                session_dirty = true;
            }
        }
    });

    if session_dirty {
        app.mark_session_dirty();
    }

    if let Some((l_idx, is_back)) = history_nav {
        if is_back {
            app.lane_go_back(l_idx);
        } else {
            app.lane_go_forward(l_idx);
        }
    }

    // 遅延選択・遅延パス変更を適用
    if let Some((t_idx, l_idx, c_idx, paths, multi, toggle)) = app.next_selection.take() {
        app.select_entries(t_idx, l_idx, c_idx, paths, multi, toggle);
    }
    if let Some((l_idx, new_p)) = app.next_path_change.take() {
        app.change_lane_path(l_idx, new_p);
    }
}

pub fn show_drag_ghost(app: &FilerApp, ctx: &egui::Context) {
    let Some(paths) = &app.dragging_paths else {
        return;
    };
    let Some(pos) = ctx.pointer_latest_pos() else {
        return;
    };
    let Some(first) = paths.first() else {
        return;
    };

    egui::Area::new(egui::Id::new("drag_ghost"))
        .fixed_pos(pos + egui::vec2(16.0, 16.0))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.style_mut().visuals.widgets.noninteractive.bg_fill =
                    egui::Color32::from_rgba_premultiplied(40, 40, 40, 200);
                let count = paths.len();
                let first_name = first
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Unknown");
                let icon = if first.is_dir() { "📁" } else { "📄" };
                let action_text = if ctx.input(|i| i.modifiers.ctrl) {
                    "📋 Copy"
                } else {
                    "📦 Move"
                };

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(action_text)
                            .strong()
                            .color(egui::Color32::LIGHT_BLUE),
                    );
                    ui.label(format!("{} {}", icon, first_name));
                    if count > 1 {
                        ui.label(egui::RichText::new(format!("+{} files", count - 1)).weak());
                    }
                });
            });
        });
    ctx.request_repaint();
}
