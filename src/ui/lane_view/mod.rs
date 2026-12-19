mod entry_row;
mod header;

use eframe::egui;
use std::collections::HashSet;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::drag_handler;
use crate::shortcuts::FrameActions;
use crate::types::{ClipboardAction, FileOpAction};

use self::entry_row::{show_entry_row, EntryRowContext, EntryRowState};
use self::header::{show_column_context_menu, show_lane_header, show_section_header};

/// キーボード移動で対象行が可視範囲外に出た場合だけ最小移動後のスクロールオフセットを返す
pub fn compute_row_scroll_offset(
    current_offset: f32,
    viewport_h: f32,
    row_idx: usize,
    row_pitch: f32,
) -> Option<f32> {
    if viewport_h <= 0.0 || row_pitch <= 0.0 {
        return None;
    }
    let row_top = row_idx as f32 * row_pitch;
    let row_bottom = row_top + row_pitch;
    if row_top < current_offset {
        Some(row_top.max(0.0))
    } else if row_bottom > current_offset + viewport_h {
        Some((row_bottom - viewport_h).max(0.0))
    } else {
        None
    }
}

fn show_tab_bar(app: &mut FilerApp, ui: &mut egui::Ui, session_dirty: &mut bool) {
    let active_tab_idx = app.active_tab_idx;
    ui.horizontal(|ui| {
        let mut switch_tab = None;
        let mut close_tab_idx = None;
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
                let resp = ui.selectable_label(is_active, text);
                if resp.clicked() {
                    switch_tab = Some(idx);
                }
                if resp.middle_clicked() {
                    close_tab_idx = Some(idx);
                }
            });
        }
        if let Some(idx) = switch_tab {
            app.switch_tab(idx);
            *session_dirty = true;
        }
        if let Some(idx) = close_tab_idx {
            app.close_tab(idx);
        }
        if ui.button("+").on_hover_text("Ctrl + T").clicked() {
            app.add_tab(std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\")));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .selectable_label(app.show_preview, "📄 Preview")
                .on_hover_text("プレビューペイン切替 (Alt+P)")
                .clicked()
            {
                app.toggle_preview();
            }
            if ui.button("🔄").on_hover_text("すべて更新 (F5)").clicked() {
                app.force_refresh_all();
            }
        });
    });
    ui.separator();
}

fn show_error_bar(app: &mut FilerApp, ui: &mut egui::Ui) {
    if app.last_errors.is_empty() {
        return;
    }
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

pub fn show_central_lanes(
    app: &mut FilerApp,
    ctx: &egui::Context,
    root: &mut egui::Ui,
    prev_hovered_lane: Option<usize>,
    prev_hovered_col: Option<usize>,
    actions: &mut FrameActions,
) {
    let active_tab_idx = app.active_tab_idx;
    let theme_snapshot = app.theme.clone();
    let mut session_dirty = false;
    let mut history_nav: Option<(usize, bool)> = None;
    let mut refresh_lane_idx: Option<usize> = None;

    // 外部からのファイルドラッグ／ドロップ時は Win32 実カーソル座標を取得して正確にペイン・フォルダを狙う
    let ext_hovering = !ctx.input(|i| i.raw.hovered_files.is_empty());
    let ext_dropped_paths: Vec<PathBuf> = ctx.input(|i| {
        i.raw
            .dropped_files
            .iter()
            .map(|f| f.path().to_path_buf())
            .collect()
    });
    let ext_cursor_pos = if ext_hovering || !ext_dropped_paths.is_empty() {
        crate::win_chrome::cursor_pos_in_window(app.window_hwnd, ctx)
    } else {
        None
    };
    let mut ext_drop_target: Option<PathBuf> = None;
    let clipboard_can_paste = app.clipboard.is_some() || drag_handler::clipboard_has_files();

    egui::CentralPanel::default().show(root, |ui| {
        show_tab_bar(app, ui, &mut session_dirty);
        show_error_bar(app, ui);

        let scroll_offset = app
            .tabs
            .get(active_tab_idx)
            .map(|t| t.scroll_offset)
            .unwrap_or(0.0);
        let mut next_hovered_lane = None;
        let mut next_hovered_col = None;

        let (ctrl_held, shift_held, alt_held) =
            ctx.input(|i| (i.modifiers.ctrl, i.modifiers.shift, i.modifiers.alt));
        let scroll_output = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .vertical_scroll_offset(scroll_offset)
            .scroll_source(if !ctrl_held && !shift_held && !alt_held { egui::scroll_area::ScrollSource::ALL } else { egui::scroll_area::ScrollSource::SCROLL_BAR })
            .show(ui, |ui| {
                let mut bucket_toggle_path: Option<PathBuf> = None;
                let Some(tab) = app.tabs.get_mut(active_tab_idx) else {
                    return;
                };
                let bucket_snapshot: HashSet<PathBuf> = tab.bucket.iter().cloned().collect();
                let last_active_lane_idx = tab.last_active_lane_idx;
                // 各レーンの幅をビューポート幅に固定する。あるレーンが少しはみ出しても
                // 次のレーンの available_width に持ち越されて幅が累積しないようにする。
                let lane_area_w = ui.available_width();

                for (lane_idx, lane) in tab.lanes.iter_mut().enumerate() {
                    let is_lane_hovered = prev_hovered_lane == Some(lane_idx);
                    let is_lane_active = last_active_lane_idx == lane_idx;
                    ui.push_id(lane.id, |ui| {
                        ui.set_max_width(lane_area_w);
                        ui.horizontal(|ui| {
                            let (bar_rect, _) = ui.allocate_at_least(
                                egui::vec2(4.0, lane.height),
                                egui::Sense::hover(),
                            );
                            if is_lane_hovered {
                                ui.painter().rect_filled(
                                    bar_rect,
                                    0.0_f32,
                                    egui::Color32::from_rgb(0, 140, 230),
                                );
                            } else if is_lane_active {
                                ui.painter().rect_filled(
                                    bar_rect,
                                    0.0_f32,
                                    egui::Color32::from_rgb(0, 85, 150),
                                );
                            }

                            ui.vertical(|ui| {
                                let lane_resp = ui
                                    .group(|ui| {
                                        ui.set_min_height(lane.height);
                                        ui.set_max_height(lane.height);

                                        let header_ev = show_lane_header(
                                            ui,
                                            ctx,
                                            lane,
                                            lane_idx,
                                            prev_hovered_lane,
                                            prev_hovered_col,
                                            app.active_lane_idx,
                                            app.active_col_idx,
                                            &mut app.focus_address_bar_lane_idx,
                                            &mut app.quick_access,
                                        );
                                        if let Some(nav) = header_ev.history_nav {
                                            history_nav = Some(nav);
                                        }
                                        if header_ev.refresh_lane {
                                            refresh_lane_idx = Some(lane_idx);
                                        }
                                        if let Some(p) = header_ev.next_path_change {
                                            app.next_path_change = Some((lane_idx, p));
                                        }
                                        if let Some(err) = header_ev.error {
                                            app.last_errors = vec![err];
                                        }

                                        let col_count = lane.columns.len().max(1);
                                        let inner_lane_w = ui.available_width().max(200.0);
                                        let per_sep_w = ui.spacing().item_spacing.x * 2.0 + 6.0;
                                        let total_separator_w =
                                            (col_count.saturating_sub(1) as f32) * per_sep_w;
                                        let final_net_w =
                                            (inner_lane_w - total_separator_w - 4.0).max(120.0);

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
                                                .max(180.0)
                                        } else {
                                            180.0
                                        };

                                        if col_count == 1 {
                                            lane.h_scroll_offset = 0.0;
                                        }

                                        let h_scroll_out = egui::ScrollArea::horizontal()
                                            .id_salt((lane.id, "h_scroll"))
                                            .horizontal_scroll_offset(lane.h_scroll_offset)
                                            .scroll_source(if !ctrl_held && !shift_held { egui::scroll_area::ScrollSource::ALL } else { egui::scroll_area::ScrollSource::SCROLL_BAR })
                                            .show(ui, |ui| {
                                                ui.with_layout(
                                                    egui::Layout::left_to_right(egui::Align::TOP),
                                                    |ui| {
                                                        for (col_idx, column) in
                                                            lane.columns.iter_mut().enumerate()
                                                        {
                                                            ui.push_id(col_idx, |ui| {
                                                                // 1列だけの時は常にレーン幅いっぱいに広げる。
                                                                // 2列以上では自動幅は上限なし、手動幅のみ 80〜1200px に制限する。
                                                                if col_count == 1 {
                                                                    column.width = final_net_w;
                                                                    // 1列時の全幅は自動扱いにしておき、2列目を開いた時に手動幅（最大1200px）として固まらないようにする
                                                                    column.is_manual_width = false;
                                                                } else if column.is_manual_width {
                                                                    column.width =
                                                                        column.width.clamp(80.0, 1200.0);
                                                                } else {
                                                                    column.width = auto_w;
                                                                }

                                                                let is_col_hovered_current =
                                                                    is_lane_hovered
                                                                        && prev_hovered_col
                                                                            == Some(col_idx);

                                                                let col_resp = ui
                                                                    .vertical(|ui| {
                                                                        ui.set_min_width(column.width);
                                                                        ui.set_max_width(column.width);
                                                                        if is_col_hovered_current {
                                                                            ui.style_mut()
                                                                                .visuals
                                                                                .widgets
                                                                                .noninteractive
                                                                                .bg_fill =
                                                                                egui::Color32::from_gray(35);
                                                                        }

                                                                        let sec_count =
                                                                            column.sections.len().max(1);
                                                                        let filter_bar_h = if column.filter_open
                                                                            || !column.filter_query.is_empty()
                                                                        {
                                                                            26.0
                                                                        } else {
                                                                            0.0
                                                                        };
                                                                        let scroll_h = ((lane.height
                                                                            - 70.0
                                                                            - filter_bar_h)
                                                                            / sec_count as f32)
                                                                            .max(50.0);
                                                                        let sort_mode = column.sort_mode;
                                                                        let sort_desc = column.sort_desc;
                                                                        let filter_mode = column.filter_mode;
                                                                        let view_mode = column.view_mode;
                                                                        let col_width = column.width;
                                                                        let col_filter_query =
                                                                            column.filter_query.clone();

                                                                        for (sec_idx, section) in column
                                                                            .sections
                                                                            .iter_mut()
                                                                            .enumerate()
                                                                        {
                                                                            ui.push_id(sec_idx, |ui| {
                                                                                let display_indices = section
                                                                                    .display_indices(
                                                                                        sort_mode,
                                                                                        sort_desc,
                                                                                        filter_mode,
                                                                                        &col_filter_query,
                                                                                    )
                                                                                    .to_vec();

                                                                                show_section_header(
                                                                                    ui,
                                                                                    lane.id,
                                                                                    lane_idx,
                                                                                    col_idx,
                                                                                    sec_idx,
                                                                                    section,
                                                                                    col_width,
                                                                                    sort_mode,
                                                                                    sort_desc,
                                                                                    display_indices.len(),
                                                                                    &mut column.filter_open,
                                                                                    &mut column.filter_query,
                                                                                    &mut app.focus_col_filter,
                                                                                    &mut app.active_lane_idx,
                                                                                    &mut app.active_col_idx,
                                                                                );

                                                                                let row_h = 22.0;
                                                                                let sec_scroll_id_src = (
                                                                                    lane.id,
                                                                                    col_idx,
                                                                                    sec_idx,
                                                                                    &section.path,
                                                                                );
                                                                                let mut sec_scroll = egui::ScrollArea::vertical()
                                                                                    .id_salt(sec_scroll_id_src)
                                                                                    .max_height(scroll_h)
                                                                                    .min_scrolled_height(scroll_h)
                                                                                    .auto_shrink([false, false])
                                                                                    .scroll_source(
                                                                                        if !ctrl_held && !shift_held && !alt_held {
                                                                                            egui::scroll_area::ScrollSource::ALL
                                                                                        } else {
                                                                                            egui::scroll_area::ScrollSource::SCROLL_BAR
                                                                                        },
                                                                                    );
                                                                                if sec_idx == 0 {
                                                                                    if let Some((tl, tc, tr)) = app.scroll_to_row {
                                                                                        if tl == lane_idx && tc == col_idx {
                                                                                            let scroll_id = ui.make_persistent_id(sec_scroll_id_src);
                                                                                            let cur_y = egui::scroll_area::State::load(ctx, scroll_id)
                                                                                                .map_or(0.0, |s| s.clamped_offset().y);
                                                                                            let row_pitch = row_h + ui.spacing().item_spacing.y;
                                                                                            if let Some(new_y) = compute_row_scroll_offset(
                                                                                                cur_y,
                                                                                                scroll_h,
                                                                                                tr,
                                                                                                row_pitch,
                                                                                            ) {
                                                                                                sec_scroll = sec_scroll.vertical_scroll_offset(new_y);
                                                                                            }
                                                                                            app.scroll_to_row = None;
                                                                                        }
                                                                                    }
                                                                                }
                                                                                sec_scroll
                                                                                    .show_rows(
                                                                                        ui,
                                                                                        row_h,
                                                                                        display_indices.len(),
                                                                                        |ui, row_range| {
                                                                                            let rctx = EntryRowContext {
                                                                                                active_tab_idx,
                                                                                                lane_id: lane.id,
                                                                                                lane_idx,
                                                                                                col_idx,
                                                                                                column_width: col_width,
                                                                                                view_mode,
                                                                                                theme: &theme_snapshot,
                                                                                                bucket_snapshot: &bucket_snapshot,
                                                                                                selected_set: lane
                                                                                                    .selected_paths
                                                                                                    .get(col_idx),
                                                                                                display_indices: &display_indices,
                                                                                                section_entries: &section.entries,
                                                                                                ext_cursor_pos,
                                                                                            };
                                                                                            let mut rstate = EntryRowState {
                                                                                                renaming_path: &mut app.renaming_path,
                                                                                                dragging_paths: &mut app.dragging_paths,
                                                                                                fav_drag_idx: app.fav_drag_idx,
                                                                                                active_lane_idx: &mut app.active_lane_idx,
                                                                                                active_col_idx: &mut app.active_col_idx,
                                                                                                last_selected_idx: &mut column.last_selected_idx,
                                                                                                next_selection: &mut app.next_selection,
                                                                                                next_path_change: &mut app.next_path_change,
                                                                                                bucket_toggle_path: &mut bucket_toggle_path,
                                                                                                ext_drop_target: &mut ext_drop_target,
                                                                                                actions,
                                                                                            };
                                                                                            for row_i in row_range {
                                                                                                let Some(&entry_idx) = display_indices.get(row_i) else {
                                                                                                    continue;
                                                                                                };
                                                                                                let Some(entry) = section.entries.get(entry_idx) else {
                                                                                                    continue;
                                                                                                };
                                                                                                show_entry_row(
                                                                                                    ui,
                                                                                                    ctx,
                                                                                                    row_i,
                                                                                                    entry,
                                                                                                    &rctx,
                                                                                                    &mut rstate,
                                                                                                );
                                                                                            }
                                                                                        },
                                                                                    );
                                                                            });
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
                                                                }

                                                                if let Some(ext_pos) = ext_cursor_pos {
                                                                    if col_resp.rect.contains(ext_pos)
                                                                        && ext_drop_target.is_none()
                                                                    {
                                                                        if let Some(sec) =
                                                                            column.sections.first()
                                                                        {
                                                                            ext_drop_target =
                                                                                Some(sec.path.clone());
                                                                        }
                                                                        ui.painter().rect_stroke(
                                                                            col_resp.rect,
                                                                            2.0_f32,
                                                                            egui::Stroke::new(
                                                                                3.0_f32,
                                                                                egui::Color32::from_rgb(
                                                                                    0, 200, 255,
                                                                                ),
                                                                            ),
                                                                            egui::StrokeKind::Middle,
                                                                        );
                                                                        ui.painter().text(
                                                                            col_resp.rect.center(),
                                                                            egui::Align2::CENTER_CENTER,
                                                                            "📥 Drop to Copy",
                                                                            egui::FontId::proportional(
                                                                                16.0,
                                                                            ),
                                                                            egui::Color32::WHITE,
                                                                        );
                                                                    }
                                                                }

                                                                show_column_context_menu(
                                                                    &col_resp,
                                                                    ctx,
                                                                    column,
                                                                    clipboard_can_paste,
                                                                    actions,
                                                                );

                                                                // アプリ内ドロップ先（カラム領域）
                                                                if let Some(src_paths) =
                                                                    app.dragging_paths.clone()
                                                                {
                                                                    let ptr_over_col = ctx
                                                                        .pointer_latest_pos()
                                                                        .is_some_and(|p| {
                                                                            col_resp.rect.contains(p)
                                                                        });
                                                                    if ptr_over_col {
                                                                        ui.painter().rect_stroke(
                                                                            col_resp.rect,
                                                                            0.0_f32,
                                                                            egui::Stroke::new(
                                                                                2.0_f32,
                                                                                egui::Color32::from_rgb(
                                                                                    80, 180, 255,
                                                                                ),
                                                                            ),
                                                                            egui::StrokeKind::Middle,
                                                                        );
                                                                        if !ctx.input(|i| {
                                                                            i.pointer.any_down()
                                                                        }) {
                                                                            if let Some(sec) = column
                                                                                .sections
                                                                                .first()
                                                                            {
                                                                                let dest =
                                                                                    sec.path.clone();
                                                                                let action = if ctx
                                                                                    .input(|i| {
                                                                                        i.modifiers
                                                                                            .shift
                                                                                    }) {
                                                                                    ClipboardAction::Move
                                                                                } else {
                                                                                    ClipboardAction::Copy
                                                                                };
                                                                                actions.deferred_file_op =
                                                                                    match action {
                                                                                        ClipboardAction::Copy => Some(FileOpAction::CopyTo(src_paths, dest)),
                                                                                        ClipboardAction::Move => Some(FileOpAction::MoveTo(src_paths, dest)),
                                                                                    };
                                                                                app.dragging_paths =
                                                                                    None;
                                                                            }
                                                                        }
                                                                    }
                                                                }

                                                                // カラム幅リサイズハンドル（2列以上ある時のみ有効）
                                                                if col_count > 1 {
                                                                    let res_rect =
                                                                        egui::Rect::from_min_max(
                                                                            egui::pos2(
                                                                                col_resp.rect.max.x
                                                                                    - 4.0,
                                                                                col_resp.rect.min.y,
                                                                            ),
                                                                            egui::pos2(
                                                                                col_resp.rect.max.x
                                                                                    + 4.0,
                                                                                col_resp.rect.max.y,
                                                                            ),
                                                                        );
                                                                    let res_resp = ui.interact(
                                                                        res_rect,
                                                                        ui.scope_id().with(("res", col_idx)),
                                                                        egui::Sense::drag(),
                                                                    );
                                                                    if res_resp.dragged() {
                                                                        actions.deferred_column_resize =
                                                                            Some((
                                                                                lane_idx,
                                                                                col_idx,
                                                                                res_resp.drag_delta().x,
                                                                            ));
                                                                    }
                                                                    if res_resp.hovered()
                                                                        || res_resp.dragged()
                                                                    {
                                                                        ctx.set_cursor_icon(
                                                                            egui::CursorIcon::ResizeHorizontal,
                                                                        );
                                                                        ui.painter().vline(
                                                                            res_rect.center().x,
                                                                            res_rect.y_range(),
                                                                            egui::Stroke::new(
                                                                                1.0_f32,
                                                                                egui::Color32::WHITE,
                                                                            ),
                                                                        );
                                                                    }
                                                                }
                                                                if col_idx + 1 < col_count {
                                                                    ui.add(
                                                                        egui::Separator::default()
                                                                            .vertical(),
                                                                    );
                                                                }
                                                            });
                                                        }
                                                    },
                                                );
                                            });
                                        lane.h_max_scroll = (h_scroll_out.content_size.x
                                            - h_scroll_out.inner_rect.width())
                                        .max(0.0);
                                        lane.h_scroll_offset = h_scroll_out
                                            .state
                                            .clamped_offset()
                                            .x
                                            .clamp(0.0, lane.h_max_scroll);

                                        // レーン高さリサイズハンドル
                                        let l_res_rect = egui::Rect::from_min_max(
                                            egui::pos2(
                                                ui.min_rect().min.x,
                                                ui.min_rect().max.y - 4.0,
                                            ),
                                            egui::pos2(
                                                ui.min_rect().max.x,
                                                ui.min_rect().max.y + 4.0,
                                            ),
                                        );
                                        let l_res_resp = ui.interact(
                                            l_res_rect,
                                            ui.scope_id().with("lh_res"),
                                            egui::Sense::drag(),
                                        );
                                        if l_res_resp.dragged() {
                                            lane.height = (lane.height + l_res_resp.drag_delta().y)
                                                .max(100.0);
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
            if let Some(hovered_l) = next_hovered_lane {
                if hovered_l < t.lanes.len() && t.last_active_lane_idx != hovered_l {
                    t.last_active_lane_idx = hovered_l;
                    t.update_name();
                }
            }
            // ミニマップ（中央パネルより先に描画される）が次フレームで使う実測値
            t.content_height = scroll_output.content_size.y;
            t.viewport_height = scroll_output.inner_rect.height();
            if (t.scroll_offset - scroll_output.state.clamped_offset().y).abs() > 0.5 {
                t.scroll_offset = scroll_output.state.clamped_offset().y;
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
    if let Some(l_idx) = refresh_lane_idx {
        app.refresh_lane(l_idx);
    }

    // ドラッグしたままウィンドウ外へ出た／Altを押した（Alt+Tab含む）／ウィンドウからフォーカスが外れた場合、
    // 自動的に Windows OLE 外部ドラッグへシームレス切替
    if app.dragging_paths.is_some() && ctx.input(|i| i.pointer.primary_down()) {
        let out_of_window = ctx
            .pointer_latest_pos()
            .is_none_or(|pos| !ctx.content_rect().contains(pos));
        let alt_pressed = ctx.input(|i| i.modifiers.alt);
        let unfocused = !ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if out_of_window || alt_pressed || unfocused {
            if let Some(paths) = app.dragging_paths.take() {
                let allow_move = ctx.input(|i| i.modifiers.shift);
                drag_handler::start_drag_out(paths, allow_move);
            }
        }
    }

    if ext_hovering {
        ctx.request_repaint();
    }
    if !ext_dropped_paths.is_empty() {
        let dest = ext_drop_target.or_else(|| {
            app.tabs.get(active_tab_idx).and_then(|tab| {
                let l_idx = tab
                    .last_active_lane_idx
                    .min(tab.lanes.len().saturating_sub(1));
                tab.lanes
                    .get(l_idx)
                    .and_then(|l| l.columns.first())
                    .and_then(|c| c.sections.first())
                    .map(|s| s.path.clone())
            })
        });
        if let Some(dest_dir) = dest {
            actions.deferred_file_op = Some(FileOpAction::CopyTo(ext_dropped_paths, dest_dir));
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

    egui::Area::new(egui::Id::unique("drag_ghost"))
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
                let is_dir = app
                    .path_is_dir_cache
                    .get(first)
                    .copied()
                    .unwrap_or_else(|| first.extension().is_none());
                let icon = if is_dir { "📁" } else { "📄" };
                let action_text = if ctx.input(|i| i.modifiers.shift) {
                    "📦 Move"
                } else {
                    "📋 Copy"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_row_scroll_offset_only_moves_when_row_is_out_of_view() {
        // 可視範囲内 (0..250) の行 3 (75..100) は移動不要
        assert_eq!(compute_row_scroll_offset(0.0, 250.0, 3, 25.0), None);
        // 下にはみ出た行 12 (300..325) は 325 - 250 = 75 へスクロール
        assert_eq!(compute_row_scroll_offset(0.0, 250.0, 12, 25.0), Some(75.0));
        // 上にはみ出た行 2 (50..75) は 50 へスクロール
        assert_eq!(compute_row_scroll_offset(100.0, 250.0, 2, 25.0), Some(50.0));
    }
}
