mod column;
mod entry_row;
mod header;

use eframe::egui;
use egui::scroll_area::ScrollSource;
use std::collections::HashSet;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::drag_handler;
use crate::lane::Lane;
use crate::shortcuts::FrameActions;
use crate::types::{FileOpAction, FileTheme, PendingSelection, QuickAccessConfig};

use self::column::{show_column, ColumnLayout, LaneInfo};
use self::header::show_lane_header;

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
        if app.last_errors.len() > 1 {
            let label = if app.errors_expanded {
                "一覧をたたむ"
            } else {
                "すべて表示"
            };
            if ui.small_button(label).clicked() {
                app.errors_expanded = !app.errors_expanded;
            }
            if ui.small_button("すべてコピー").clicked() {
                ui.ctx().copy_text(app.last_errors.join("\n"));
            }
        }
        if ui.small_button("閉じる").clicked() {
            dismiss = true;
        }
    });
    if app.errors_expanded && app.last_errors.len() > 1 {
        egui::ScrollArea::vertical()
            .id_salt("error_list")
            .max_height(160.0)
            .show(ui, |ui| {
                for e in &app.last_errors[1..] {
                    ui.label(
                        egui::RichText::new(e)
                            .small()
                            .color(egui::Color32::LIGHT_RED),
                    );
                }
            });
    }
    ui.separator();
    if dismiss {
        app.last_errors.clear();
        app.errors_expanded = false;
    }
}

/// 1 フレームの間、全レーンで共通の読み取り専用の情報
pub(super) struct LaneFrame<'a> {
    ctx: &'a egui::Context,
    active_tab_idx: usize,
    theme: &'a FileTheme,
    bucket_snapshot: &'a HashSet<PathBuf>,
    prev_hovered_lane: Option<usize>,
    prev_hovered_col: Option<usize>,
    /// 外部からファイルをドラッグ中の Win32 実カーソル位置
    ext_cursor_pos: Option<egui::Pos2>,
    clipboard_can_paste: bool,
    /// 縦スクロール：Ctrl / Shift / Alt を押している間はホイールを他の操作（ズーム・横スクロール等）に使う
    vertical_scroll_source: ScrollSource,
    /// 横スクロール：Ctrl / Shift を押している間はホイールを他の操作に使う
    horizontal_scroll_source: ScrollSource,
}

/// レーンの描画で決まり、描画後にまとめて反映する結果
#[derive(Default)]
struct LaneOutputs {
    session_dirty: bool,
    history_nav: Option<(usize, bool)>,
    refresh_lane_idx: Option<usize>,
    next_hovered_lane: Option<usize>,
    next_hovered_col: Option<usize>,
    ext_drop_target: Option<PathBuf>,
    bucket_toggle_path: Option<PathBuf>,
    rename_selected: Option<(usize, usize)>,
}

/// レーンの描画中に書き換える状態（`FilerApp` のうちタブ以外のフィールドと、描画結果）
pub(super) struct LaneFrameState<'a> {
    active_lane_idx: &'a mut Option<usize>,
    active_col_idx: &'a mut Option<usize>,
    focus_address_bar_lane_idx: &'a mut Option<usize>,
    focus_col_filter: &'a mut Option<(usize, usize)>,
    quick_access: &'a mut QuickAccessConfig,
    last_errors: &'a mut Vec<String>,
    scroll_to_row: &'a mut Option<(usize, usize, usize)>,
    renaming_path: &'a mut Option<(PathBuf, String, bool)>,
    rename_unseen_frames: &'a mut u8,
    dragging_paths: &'a mut Option<Vec<PathBuf>>,
    fav_drag_idx: Option<usize>,
    next_selection: &'a mut Option<PendingSelection>,
    next_path_change: &'a mut Option<(usize, PathBuf)>,
    actions: &'a mut FrameActions,
    out: &'a mut LaneOutputs,
}

fn scroll_source(wheel_enabled: bool) -> ScrollSource {
    if wheel_enabled {
        ScrollSource::ALL
    } else {
        ScrollSource::SCROLL_BAR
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
    let mut out = LaneOutputs::default();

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
    let clipboard_can_paste = app.clipboard.is_some() || drag_handler::clipboard_has_files();
    let (ctrl_held, shift_held, alt_held) =
        ctx.input(|i| (i.modifiers.ctrl, i.modifiers.shift, i.modifiers.alt));

    egui::CentralPanel::default().show(root, |ui| {
        show_tab_bar(app, ui, &mut out.session_dirty);
        show_error_bar(app, ui);

        let scroll_offset = app
            .tabs
            .get(active_tab_idx)
            .map(|t| t.scroll_offset)
            .unwrap_or(0.0);

        let scroll_output = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .vertical_scroll_offset(scroll_offset)
            .scroll_source(scroll_source(!ctrl_held && !shift_held && !alt_held))
            .show(ui, |ui| {
                let Some(tab) = app.tabs.get_mut(active_tab_idx) else {
                    return;
                };
                let bucket_snapshot: HashSet<PathBuf> = tab.bucket.iter().cloned().collect();
                let frame = LaneFrame {
                    ctx,
                    active_tab_idx,
                    theme: &theme_snapshot,
                    bucket_snapshot: &bucket_snapshot,
                    prev_hovered_lane,
                    prev_hovered_col,
                    ext_cursor_pos,
                    clipboard_can_paste,
                    vertical_scroll_source: scroll_source(!ctrl_held && !shift_held && !alt_held),
                    horizontal_scroll_source: scroll_source(!ctrl_held && !shift_held),
                };
                let mut st = LaneFrameState {
                    active_lane_idx: &mut app.active_lane_idx,
                    active_col_idx: &mut app.active_col_idx,
                    focus_address_bar_lane_idx: &mut app.focus_address_bar_lane_idx,
                    focus_col_filter: &mut app.focus_col_filter,
                    quick_access: &mut app.quick_access,
                    last_errors: &mut app.last_errors,
                    scroll_to_row: &mut app.scroll_to_row,
                    renaming_path: &mut app.renaming_path,
                    rename_unseen_frames: &mut app.rename_unseen_frames,
                    dragging_paths: &mut app.dragging_paths,
                    fav_drag_idx: app.fav_drag_idx,
                    next_selection: &mut app.next_selection,
                    next_path_change: &mut app.next_path_change,
                    actions: &mut *actions,
                    out: &mut out,
                };

                let last_active_lane_idx = tab.last_active_lane_idx;
                // 各レーンの幅をビューポート幅に固定する。あるレーンが少しはみ出しても
                // 次のレーンの available_width に持ち越されて幅が累積しないようにする。
                let lane_area_w = ui.available_width();
                for (lane_idx, lane) in tab.lanes.iter_mut().enumerate() {
                    show_lane(
                        ui,
                        lane,
                        lane_idx,
                        last_active_lane_idx == lane_idx,
                        lane_area_w,
                        &frame,
                        &mut st,
                    );
                    ui.add_space(8.0);
                }

                if let Some(p) = st.out.bucket_toggle_path.take() {
                    tab.toggle_bucket(p);
                    st.out.session_dirty = true;
                }
            });

        app.hovered_lane_idx = out.next_hovered_lane;
        app.hovered_col_idx = out.next_hovered_col;

        if let Some(t) = app.tabs.get_mut(active_tab_idx) {
            if let Some(hovered_l) = out.next_hovered_lane {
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
                out.session_dirty = true;
            }
        }
    });

    if out.session_dirty {
        app.mark_session_dirty();
    }

    if let Some((l_idx, is_back)) = out.history_nav {
        if is_back {
            app.lane_go_back(l_idx);
        } else {
            app.lane_go_forward(l_idx);
        }
    }
    if let Some((l_idx, c_idx)) = out.rename_selected {
        app.begin_rename(l_idx, c_idx);
    }
    if let Some(l_idx) = out.refresh_lane_idx {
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
        let dest = out.ext_drop_target.or_else(|| {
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

/// レーン 1 本（左端の色帯＋枠の中身）を描画する
fn show_lane(
    ui: &mut egui::Ui,
    lane: &mut Lane,
    lane_idx: usize,
    is_active: bool,
    lane_area_w: f32,
    f: &LaneFrame,
    st: &mut LaneFrameState,
) {
    let is_hovered = f.prev_hovered_lane == Some(lane_idx);
    ui.push_id(lane.id, |ui| {
        ui.set_max_width(lane_area_w);
        ui.horizontal(|ui| {
            // 左端の色帯：ホバー中は明るい青、最後に触ったレーンは暗い青
            let (bar_rect, _) =
                ui.allocate_at_least(egui::vec2(4.0, lane.height), egui::Sense::hover());
            if is_hovered {
                ui.painter()
                    .rect_filled(bar_rect, 0.0_f32, egui::Color32::from_rgb(0, 140, 230));
            } else if is_active {
                ui.painter()
                    .rect_filled(bar_rect, 0.0_f32, egui::Color32::from_rgb(0, 85, 150));
            }

            ui.vertical(|ui| {
                let lane_resp = ui
                    .group(|ui| {
                        ui.set_min_height(lane.height);
                        ui.set_max_height(lane.height);
                        show_lane_body(ui, lane, lane_idx, is_hovered, f, st);
                    })
                    .response;

                if lane_resp.hovered() && st.out.next_hovered_lane.is_none() {
                    st.out.next_hovered_lane = Some(lane_idx);
                }
            });
        });
    });
}

/// レーンの枠内：ヘッダ、横スクロールするカラム列、高さリサイズハンドル
fn show_lane_body(
    ui: &mut egui::Ui,
    lane: &mut Lane,
    lane_idx: usize,
    is_hovered: bool,
    f: &LaneFrame,
    st: &mut LaneFrameState,
) {
    let header_ev = show_lane_header(
        ui,
        f.ctx,
        lane,
        lane_idx,
        f.prev_hovered_lane,
        f.prev_hovered_col,
        *st.active_lane_idx,
        *st.active_col_idx,
        st.focus_address_bar_lane_idx,
        st.quick_access,
    );
    if let Some(nav) = header_ev.history_nav {
        st.out.history_nav = Some(nav);
    }
    if header_ev.refresh_lane {
        st.out.refresh_lane_idx = Some(lane_idx);
    }
    if let Some(p) = header_ev.next_path_change {
        *st.next_path_change = Some((lane_idx, p));
    }
    if let Some(err) = header_ev.error {
        *st.last_errors = vec![err];
    }

    let layout = column_layout(ui, lane);
    if layout.col_count == 1 {
        lane.h_scroll_offset = 0.0;
    }

    let info = LaneInfo {
        id: lane.id,
        idx: lane_idx,
        height: lane.height,
        hovered: is_hovered,
    };
    let h_scroll_out = egui::ScrollArea::horizontal()
        .id_salt((lane.id, "h_scroll"))
        .horizontal_scroll_offset(lane.h_scroll_offset)
        .scroll_source(f.horizontal_scroll_source)
        .show(ui, |ui| {
            ui.with_layout(egui::Layout::left_to_right(egui::Align::TOP), |ui| {
                for (col_idx, column) in lane.columns.iter_mut().enumerate() {
                    ui.push_id(col_idx, |ui| {
                        show_column(
                            ui,
                            column,
                            col_idx,
                            &info,
                            &lane.selected_paths,
                            &layout,
                            f,
                            st,
                        );
                    });
                }
            });
        });
    lane.h_max_scroll = (h_scroll_out.content_size.x - h_scroll_out.inner_rect.width()).max(0.0);
    lane.h_scroll_offset = h_scroll_out
        .state
        .clamped_offset()
        .x
        .clamp(0.0, lane.h_max_scroll);

    // レーン高さリサイズハンドル
    let l_res_rect = egui::Rect::from_min_max(
        egui::pos2(ui.min_rect().min.x, ui.min_rect().max.y - 4.0),
        egui::pos2(ui.min_rect().max.x, ui.min_rect().max.y + 4.0),
    );
    let l_res_resp = ui.interact(
        l_res_rect,
        ui.scope_id().with("lh_res"),
        egui::Sense::drag(),
    );
    if l_res_resp.dragged() {
        lane.height = (lane.height + l_res_resp.drag_delta().y).max(100.0);
        st.out.session_dirty = true;
    }
    if l_res_resp.hovered() || l_res_resp.dragged() {
        f.ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
        ui.painter().hline(
            ui.min_rect().x_range(),
            l_res_rect.center().y,
            egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
        );
    }
}

/// レーンの残り幅をカラムへ割り当てる（手動幅のカラムを除いた分を自動幅のカラムで等分）
fn column_layout(ui: &egui::Ui, lane: &Lane) -> ColumnLayout {
    let col_count = lane.columns.len().max(1);
    let inner_lane_w = ui.available_width().max(200.0);
    let per_sep_w = ui.spacing().item_spacing.x * 2.0 + 6.0;
    let total_separator_w = (col_count.saturating_sub(1) as f32) * per_sep_w;
    let net_width = (inner_lane_w - total_separator_w - 4.0).max(120.0);

    let manual_sum: f32 = lane
        .columns
        .iter()
        .filter(|c| c.is_manual_width)
        .map(|c| c.width)
        .sum();
    let auto_count = lane.columns.iter().filter(|c| !c.is_manual_width).count();
    let auto_width = if auto_count > 0 {
        ((net_width - manual_sum) / auto_count as f32).max(180.0)
    } else {
        180.0
    };
    ColumnLayout {
        col_count,
        net_width,
        auto_width,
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
