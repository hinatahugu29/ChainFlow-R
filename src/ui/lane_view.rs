use eframe::egui;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::archive;
use crate::drag_handler;
use crate::pdf_convert;
use crate::shortcuts::{
    format_paths_for_copy, normalize_address_input, FrameActions, PathCopyKind,
};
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
    let mut refresh_lane_idx: Option<usize> = None;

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
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .selectable_label(app.show_preview, "📄 Preview")
                    .on_hover_text("プレビューペイン切替 (Alt+P)")
                    .clicked()
                {
                    app.toggle_preview();
                }
                if ui
                    .button("🔄")
                    .on_hover_text("すべて更新 (F5)")
                    .clicked()
                {
                    app.force_refresh_all();
                }
            });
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

                let last_active_lane_idx = tab.last_active_lane_idx;
                for (lane_idx, lane) in tab.lanes.iter_mut().enumerate() {
                    let is_lane_hovered = prev_hovered_lane == Some(lane_idx);
                    let is_lane_active = last_active_lane_idx == lane_idx;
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
                                            if ui
                                                .small_button("🔄")
                                                .on_hover_text("このレーンを更新")
                                                .clicked()
                                            {
                                                refresh_lane_idx = Some(lane_idx);
                                            }
                                            let addr_id = ui.make_persistent_id(("lane_addr", lane.id));
                                            if prev_hovered_lane == Some(lane_idx) {
                                                if let Some(hc) = prev_hovered_col.filter(|&c| c < lane.columns.len()) {
                                                    lane.last_hovered_col_idx = Some(hc);
                                                }
                                            }
                                            let target_col_for_addr = if prev_hovered_lane == Some(lane_idx) {
                                                prev_hovered_col
                                                    .filter(|&c| c < lane.columns.len())
                                                    .or_else(|| {
                                                        lane.last_hovered_col_idx
                                                            .filter(|&c| c < lane.columns.len())
                                                    })
                                            } else {
                                                lane.last_hovered_col_idx
                                                    .filter(|&c| c < lane.columns.len())
                                                    .or_else(|| {
                                                        if app.active_lane_idx == Some(lane_idx) {
                                                            app.active_col_idx
                                                                .filter(|&c| c < lane.columns.len())
                                                        } else {
                                                            None
                                                        }
                                                    })
                                            };
                                            let canonical_path = lane.display_path(target_col_for_addr);
                                            let canonical_addr =
                                                canonical_path.to_string_lossy().to_string();
                                            let had_focus = ctx.memory(|m| m.has_focus(addr_id));
                                            let want_focus_now =
                                                app.focus_address_bar_lane_idx == Some(lane_idx);
                                            if !had_focus || want_focus_now {
                                                lane.path_input = canonical_addr.clone();
                                            }
                                            let addr_w = (ui.available_width() - 30.0).max(80.0);
                                            let p_resp = ui.add(
                                                egui::TextEdit::singleline(&mut lane.path_input)
                                                    .id(addr_id)
                                                    .desired_width(addr_w)
                                                    .hint_text("パスを入力 (Alt+D)"),
                                            );
                                            let is_fav = app.quick_access.is_favorite(&canonical_path);
                                            let star_text = if is_fav {
                                                egui::RichText::new("★")
                                                    .color(egui::Color32::from_rgb(245, 200, 60))
                                            } else {
                                                egui::RichText::new("☆").weak()
                                            };
                                            let star_tip = if is_fav {
                                                "お気に入りから削除 (F)"
                                            } else {
                                                "お気に入りに追加 (F)"
                                            };
                                            if ui.small_button(star_text).on_hover_text(star_tip).clicked() {
                                                app.quick_access.toggle_favorite(canonical_path);
                                                app.quick_access.save();
                                            }
                                            if want_focus_now {
                                                app.focus_address_bar_lane_idx = None;
                                                p_resp.request_focus();
                                                let char_len = lane.path_input.chars().count();
                                                let mut state = egui::TextEdit::load_state(ctx, addr_id)
                                                    .unwrap_or_default();
                                                state.cursor.set_char_range(Some(
                                                    egui::text::CCursorRange::two(
                                                        egui::text::CCursor::new(0),
                                                        egui::text::CCursor::new(char_len),
                                                    ),
                                                ));
                                                state.store(ctx, addr_id);
                                            }
                                            if p_resp.has_focus()
                                                && ui.input(|i| i.key_pressed(egui::Key::Escape))
                                            {
                                                lane.path_input = canonical_addr;
                                                p_resp.surrender_focus();
                                            } else if p_resp.lost_focus() {
                                                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                                    let p = normalize_address_input(&lane.path_input);
                                                    if p.exists() {
                                                        app.next_path_change = Some((lane_idx, p));
                                                    } else {
                                                        if !lane.path_input.trim().is_empty() {
                                                            app.last_errors = vec![format!(
                                                                "パスが見つかりません: {}",
                                                                p.display()
                                                            )];
                                                        }
                                                        lane.path_input = canonical_addr;
                                                    }
                                                } else {
                                                    lane.path_input = canonical_addr;
                                                }
                                            }
                                        });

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

                                        // 縮小時に右端カラムが画面内へ自然に戻るよう水平スクロール上限をクランプ
                                        let estimated_total_w: f32 = lane
                                            .columns
                                            .iter()
                                            .map(|c| {
                                                if c.is_manual_width {
                                                    c.width
                                                } else {
                                                    auto_w
                                                }
                                            })
                                            .sum::<f32>()
                                            + total_separator_w;
                                        let max_h_scroll = (estimated_total_w - inner_lane_w).max(0.0);
                                        lane.h_scroll_offset =
                                            lane.h_scroll_offset.clamp(0.0, max_h_scroll);

                                        let h_scroll_out = egui::ScrollArea::horizontal()
                                            .id_source((lane.id, "h_scroll"))
                                            .horizontal_scroll_offset(lane.h_scroll_offset)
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
                                                                    column.width.clamp(80.0, 1200.0);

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
                                                                                egui::Color32::from_gray(
                                                                                    35,
                                                                                );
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
                                                                        let sort_mode =
                                                                            column.sort_mode;
                                                                        let sort_desc =
                                                                            column.sort_desc;
                                                                        let filter_mode =
                                                                            column.filter_mode;
                                                                        let view_mode =
                                                                            column.view_mode;
                                                                        let col_filter_query =
                                                                            column.filter_query.clone();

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
                                                                                            &col_filter_query,
                                                                                        )
                                                                                        .to_vec();

                                                                                    // セクションヘッダ
                                                                                    ui.horizontal(
                                                                                        |ui| {
                                                                                            let show_sort_label = column.width >= 150.0;
                                                                                            let right_reserve = if sec_idx == 0 {
                                                                                                if show_sort_label { 84.0 } else { 28.0 }
                                                                                            } else if show_sort_label {
                                                                                                58.0
                                                                                            } else {
                                                                                                0.0
                                                                                            };
                                                                                            let title_w = (ui.available_width() - right_reserve - 4.0).max(24.0);
                                                                                            let title_str = section
                                                                                                .path
                                                                                                .file_name()
                                                                                                .and_then(|n| n.to_str())
                                                                                                .unwrap_or("/");
                                                                                            ui.add_sized(
                                                                                                [title_w, 18.0],
                                                                                                egui::Label::new(
                                                                                                    egui::RichText::new(title_str)
                                                                                                        .strong()
                                                                                                        .color(egui::Color32::LIGHT_BLUE),
                                                                                                )
                                                                                                .truncate(true),
                                                                                            )
                                                                                            .on_hover_text(title_str);
                                                                                            if section.is_loading {
                                                                                                ui.spinner();
                                                                                            }
                                                                                            ui.with_layout(
                                                                                                egui::Layout::right_to_left(
                                                                                                    egui::Align::Center,
                                                                                                ),
                                                                                                |ui| {
                                                                                                    if sec_idx == 0 {
                                                                                                        let filter_active = column.filter_open
                                                                                                            || !column.filter_query.is_empty();
                                                                                                        if ui
                                                                                                            .selectable_label(filter_active, "🔍")
                                                                                                            .on_hover_text("このペインを絞り込む (/)")
                                                                                                            .clicked()
                                                                                                        {
                                                                                                            if column.filter_open {
                                                                                                                column.filter_open = false;
                                                                                                                column.filter_query.clear();
                                                                                                            } else {
                                                                                                                column.filter_open = true;
                                                                                                                app.focus_col_filter = Some((lane_idx, col_idx));
                                                                                                            }
                                                                                                        }
                                                                                                    }
                                                                                                    if show_sort_label {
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
                                                                                                    }
                                                                                                },
                                                                                            );
                                                                                        },
                                                                                    );
                                                                                    if sec_idx == 0
                                                                                        && (column.filter_open
                                                                                            || !column.filter_query.is_empty())
                                                                                    {
                                                                                        ui.horizontal(|ui| {
                                                                                            let filter_id = ui.make_persistent_id((
                                                                                                "col_filter",
                                                                                                lane.id,
                                                                                                col_idx,
                                                                                            ));
                                                                                            let edit_w = (ui.available_width() - 62.0).max(60.0);
                                                                                            let f_resp = ui.add(
                                                                                                egui::TextEdit::singleline(&mut column.filter_query)
                                                                                                    .id(filter_id)
                                                                                                    .desired_width(edit_w)
                                                                                                    .hint_text("絞り込み... (Esc)"),
                                                                                            );
                                                                                            if app.focus_col_filter == Some((lane_idx, col_idx)) {
                                                                                                app.focus_col_filter = None;
                                                                                                f_resp.request_focus();
                                                                                            }
                                                                                            if f_resp.has_focus() {
                                                                                                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                                                                                    column.filter_query.clear();
                                                                                                    column.filter_open = false;
                                                                                                    f_resp.surrender_focus();
                                                                                                } else if ui.input(|i| {
                                                                                                    i.key_pressed(egui::Key::Enter)
                                                                                                        || i.key_pressed(egui::Key::ArrowDown)
                                                                                                }) {
                                                                                                    f_resp.surrender_focus();
                                                                                                    app.active_lane_idx = Some(lane_idx);
                                                                                                    app.active_col_idx = Some(col_idx);
                                                                                                }
                                                                                            }
                                                                                            ui.label(
                                                                                                egui::RichText::new(format!(
                                                                                                    "{}/{}",
                                                                                                    display_indices.len(),
                                                                                                    section.entries.len()
                                                                                                ))
                                                                                                .small()
                                                                                                .weak(),
                                                                                            );
                                                                                            if ui
                                                                                                .small_button("×")
                                                                                                .on_hover_text("絞り込みを解除 (Esc)")
                                                                                                .clicked()
                                                                                            {
                                                                                                column.filter_query.clear();
                                                                                                column.filter_open = false;
                                                                                            }
                                                                                        });
                                                                                    }
                                                                                    ui.separator();

                                                                                    let row_h = 22.0;
                                                                                    let alt_held = ctx.input(|i| i.modifiers.alt);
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
                                                                                        .enable_scrolling(!alt_held)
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

                                                                                                        if let Some((p, input, needs_focus)) = &mut app.renaming_path {
                                                                                                            if p == &entry.path {
                                                                                                                is_renaming = true;
                                                                                                                let rename_id = ui.make_persistent_id(("inline_rename", lane.id, col_idx, &entry.path));
                                                                                                                let edit_resp = ui.add(
                                                                                                                    egui::TextEdit::singleline(input)
                                                                                                                        .id(rename_id)
                                                                                                                        .desired_width(ui.available_width()),
                                                                                                                );
                                                                                                                if *needs_focus {
                                                                                                                    *needs_focus = false;
                                                                                                                    edit_resp.request_focus();
                                                                                                                    // 拡張子を除いたファイル名部分（フォルダは全体）を選択
                                                                                                                    let select_end = if entry.is_dir {
                                                                                                                        input.chars().count()
                                                                                                                    } else {
                                                                                                                        p.file_stem()
                                                                                                                            .and_then(|s| s.to_str())
                                                                                                                            .map(|s| s.chars().count())
                                                                                                                            .filter(|&len| len > 0)
                                                                                                                            .unwrap_or_else(|| input.chars().count())
                                                                                                                    };
                                                                                                                    let mut state = egui::TextEdit::load_state(ctx, rename_id)
                                                                                                                        .unwrap_or_default();
                                                                                                                    state.cursor.set_char_range(Some(
                                                                                                                        egui::text::CCursorRange::two(
                                                                                                                            egui::text::CCursor::new(0),
                                                                                                                            egui::text::CCursor::new(select_end),
                                                                                                                        ),
                                                                                                                    ));
                                                                                                                    state.store(ctx, rename_id);
                                                                                                                } else if ui.input(|inp| inp.key_pressed(egui::Key::Escape)) {
                                                                                                                    edit_resp.surrender_focus();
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
                                                                                                            let show_detailed_meta =
                                                                                                                view_mode == ViewMode::Detailed && column.width >= 260.0;
                                                                                                            let meta_w = if show_detailed_meta { 158.0 } else { 0.0 };
                                                                                                            let name_max_w = (ui.available_width() - meta_w - 6.0).max(40.0);
                                                                                                            let (name_rect, mut resp) = ui.allocate_exact_size(
                                                                                                                egui::vec2(name_max_w, 20.0),
                                                                                                                egui::Sense::click_and_drag(),
                                                                                                            );
                                                                                                            if is_selected {
                                                                                                                ui.painter().rect_filled(
                                                                                                                    name_rect,
                                                                                                                    2.0_f32,
                                                                                                                    ui.visuals().selection.bg_fill,
                                                                                                                );
                                                                                                            } else if resp.hovered() {
                                                                                                                ui.painter().rect_filled(
                                                                                                                    name_rect,
                                                                                                                    2.0_f32,
                                                                                                                    ui.visuals().widgets.hovered.bg_fill,
                                                                                                                );
                                                                                                            }
                                                                                                            ui.allocate_ui_at_rect(
                                                                                                                name_rect.shrink2(egui::vec2(4.0, 0.0)),
                                                                                                                |ui| {
                                                                                                                    let text_color = if is_selected {
                                                                                                                        egui::Color32::WHITE
                                                                                                                    } else {
                                                                                                                        ui.visuals().text_color()
                                                                                                                    };
                                                                                                                    ui.add(
                                                                                                                        egui::Label::new(
                                                                                                                            egui::RichText::new(&display_label)
                                                                                                                                .color(text_color),
                                                                                                                        )
                                                                                                                        .truncate(true)
                                                                                                                        .selectable(false),
                                                                                                                    );
                                                                                                                },
                                                                                                            );
                                                                                                            resp = resp.on_hover_text(&entry.name);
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
                                                                                                                let target_paths: Vec<PathBuf> = if is_selected {
                                                                                                                    let mut ps: Vec<PathBuf> = lane
                                                                                                                        .selected_paths
                                                                                                                        .get(col_idx)
                                                                                                                        .map(|s| s.iter().cloned().collect())
                                                                                                                        .unwrap_or_else(|| vec![entry.path.clone()]);
                                                                                                                    ps.sort();
                                                                                                                    ps
                                                                                                                } else {
                                                                                                                    vec![entry.path.clone()]
                                                                                                                };
                                                                                                                let office_targets =
                                                                                                                    pdf_convert::filter_convertible_files(&target_paths);
                                                                                                                let zip_targets =
                                                                                                                    archive::filter_zip_files(&target_paths);

                                                                                                                if !entry.is_dir_like()
                                                                                                                    && ui.button("🚀 開く (Enter)").clicked()
                                                                                                                {
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::Open(entry.path.clone()));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                if !office_targets.is_empty() {
                                                                                                                    let label = if office_targets.len() > 1 {
                                                                                                                        format!(
                                                                                                                            "📄 選択した {} 件を PDF に変換",
                                                                                                                            office_targets.len()
                                                                                                                        )
                                                                                                                    } else {
                                                                                                                        "📄 PDF に変換".to_string()
                                                                                                                    };
                                                                                                                    if ui.button(label).clicked() {
                                                                                                                        actions.deferred_file_op =
                                                                                                                            Some(FileOpAction::ConvertToPdf(office_targets));
                                                                                                                        ui.close_menu();
                                                                                                                    }
                                                                                                                }
                                                                                                                let compress_label = if target_paths.len() > 1 {
                                                                                                                    format!(
                                                                                                                        "📦 選択した {} 件を ZIP に圧縮",
                                                                                                                        target_paths.len()
                                                                                                                    )
                                                                                                                } else {
                                                                                                                    "📦 ZIP に圧縮".to_string()
                                                                                                                };
                                                                                                                if ui.button(compress_label).clicked() {
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::CompressToZip(target_paths.clone()));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                if !zip_targets.is_empty() {
                                                                                                                    let extract_label = if zip_targets.len() > 1 {
                                                                                                                        format!(
                                                                                                                            "📂 選択した {} 件の ZIP を展開",
                                                                                                                            zip_targets.len()
                                                                                                                        )
                                                                                                                    } else {
                                                                                                                        "📂 ここに展開（スマート展開）".to_string()
                                                                                                                    };
                                                                                                                    if ui.button(extract_label).clicked() {
                                                                                                                        actions.deferred_file_op = Some(FileOpAction::ExtractZip(zip_targets));
                                                                                                                        ui.close_menu();
                                                                                                                    }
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
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::Cut(target_paths.clone()));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                if ui.button("📋 コピー (Ctrl+C)").clicked() {
                                                                                                                    actions.deferred_file_op = Some(FileOpAction::Copy(target_paths.clone()));
                                                                                                                    ui.close_menu();
                                                                                                                }
                                                                                                                ui.menu_button("📋 パスをコピー", |ui| {
                                                                                                                    if ui.button("フルパスをコピー (Ctrl+Shift+C)").clicked() {
                                                                                                                        ctx.copy_text(format_paths_for_copy(&target_paths, PathCopyKind::Full));
                                                                                                                        ui.close_menu();
                                                                                                                    }
                                                                                                                    if ui.button("引用符付きでコピー (\"...\")").clicked() {
                                                                                                                        ctx.copy_text(format_paths_for_copy(&target_paths, PathCopyKind::Quoted));
                                                                                                                        ui.close_menu();
                                                                                                                    }
                                                                                                                    if ui.button("ファイル名 / フォルダ名をコピー").clicked() {
                                                                                                                        ctx.copy_text(format_paths_for_copy(&target_paths, PathCopyKind::FileName));
                                                                                                                        ui.close_menu();
                                                                                                                    }
                                                                                                                    if ui.button("親フォルダのパスをコピー").clicked() {
                                                                                                                        ctx.copy_text(format_paths_for_copy(&target_paths, PathCopyKind::ParentDir));
                                                                                                                        ui.close_menu();
                                                                                                                    }
                                                                                                                    if ui.button("POSIX 形式 (/) でコピー").clicked() {
                                                                                                                        ctx.copy_text(format_paths_for_copy(&target_paths, PathCopyKind::Posix));
                                                                                                                        ui.close_menu();
                                                                                                                    }
                                                                                                                });
                                                                                                                ui.separator();
                                                                                                                if ui.button("✏ 名前変更 (F2)").clicked() {
                                                                                                                    app.renaming_path = Some((entry.path.clone(), entry.name.clone(), true));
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

                                                                                                            // アプリ内ドロップ先（フォルダ行：ドラッグ中は resp.hovered() が false になるため矩形で判定）
                                                                                                            if let Some(src_paths) = app.dragging_paths.clone() {
                                                                                                                let ptr_over_row = ctx
                                                                                                                    .pointer_latest_pos()
                                                                                                                    .is_some_and(|p| resp.rect.contains(p));
                                                                                                                if entry.is_dir && ptr_over_row && !src_paths.contains(&entry.path) {
                                                                                                                    ui.painter().rect_stroke(
                                                                                                                        resp.rect,
                                                                                                                        2.0_f32,
                                                                                                                        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(80, 180, 255)),
                                                                                                                    );
                                                                                                                    if !ctx.input(|inp| inp.pointer.any_down()) {
                                                                                                                        let dest = entry.path.clone();
                                                                                                                        let action = if ctx.input(|inp| inp.modifiers.shift) {
                                                                                                                            ClipboardAction::Move
                                                                                                                        } else {
                                                                                                                            ClipboardAction::Copy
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
                                                                                                                    let allow_move = ctx.input(|inp| inp.modifiers.shift);
                                                                                                                    drag_handler::start_drag_out(paths, allow_move);
                                                                                                                } else if app.dragging_paths.is_none() && app.fav_drag_idx.is_none() {
                                                                                                                    app.dragging_paths = Some(paths);
                                                                                                                }
                                                                                                            }

                                                                                                            if let Some(paths) = &app.dragging_paths {
                                                                                                                if paths.contains(&entry.path) {
                                                                                                                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                                                                                                                }
                                                                                                            }

                                                                                                            if show_detailed_meta {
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
                                                                    if let Some(sec) = column.sections.first() {
                                                                        ui.separator();
                                                                        if ui.button("📋 このフォルダのパスをコピー").clicked() {
                                                                            ctx.copy_text(format_paths_for_copy(
                                                                                &[sec.path.clone()],
                                                                                PathCopyKind::Full,
                                                                            ));
                                                                            ui.close_menu();
                                                                        }
                                                                    }
                                                                });

                                                                if let Some(src_paths) =
                                                                    app.dragging_paths.clone()
                                                                {
                                                                    let ptr_over_col = ctx
                                                                        .pointer_latest_pos()
                                                                        .is_some_and(|p| col_resp.rect.contains(p));
                                                                    if ptr_over_col {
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
                                                                                let action = if ctx.input(|i| i.modifiers.shift) {
                                                                                    ClipboardAction::Move
                                                                                } else {
                                                                                    ClipboardAction::Copy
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
                                                                if col_idx + 1 < col_count {
                                                                    ui.add(egui::Separator::default().vertical());
                                                                }
                                                            });
                                                        }
                                                    },
                                                );
                                            });
                                        lane.h_scroll_offset = h_scroll_out.state.offset.x;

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
            if let Some(hovered_l) = next_hovered_lane {
                if hovered_l < t.lanes.len() && t.last_active_lane_idx != hovered_l {
                    t.last_active_lane_idx = hovered_l;
                    t.update_name();
                }
            }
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
    if let Some(l_idx) = refresh_lane_idx {
        app.refresh_lane(l_idx);
    }

    // ドラッグしたままウィンドウ外へ出た／Altを押した（Alt+Tab含む）／ウィンドウからフォーカスが外れた場合、
    // 自動的に Windows OLE 外部ドラッグへシームレス切替
    if app.dragging_paths.is_some() && ctx.input(|i| i.pointer.primary_down()) {
        let out_of_window = ctx
            .pointer_latest_pos()
            .is_none_or(|pos| !ctx.screen_rect().contains(pos));
        let alt_pressed = ctx.input(|i| i.modifiers.alt);
        let unfocused = !ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if out_of_window || alt_pressed || unfocused {
            if let Some(paths) = app.dragging_paths.take() {
                let allow_move = ctx.input(|i| i.modifiers.shift);
                drag_handler::start_drag_out(paths, allow_move);
            }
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
