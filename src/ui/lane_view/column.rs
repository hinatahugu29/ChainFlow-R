//! レーン内の 1 カラム（とその中のセクション）の描画と、カラム単位の操作
//! （クリック選択・ホバー・ドロップ先・右クリックメニュー・幅のリサイズ）

use eframe::egui;
use std::collections::HashSet;
use std::path::PathBuf;

use super::entry_row::{show_entry_row, EntryRowContext, EntryRowState};
use super::header::{show_column_context_menu, show_section_header};
use super::{compute_row_scroll_offset, LaneFrame, LaneFrameState};
use crate::lane::{Column, Section};
use crate::types::{ClipboardAction, FileOpAction, FilterMode, SortMode, ViewMode};

/// 1 行の高さ
const ROW_HEIGHT: f32 = 22.0;

/// カラムが属するレーンの情報
pub(super) struct LaneInfo {
    pub id: usize,
    pub idx: usize,
    pub height: f32,
    pub hovered: bool,
}

/// レーン内のカラム幅の割り当て
pub(super) struct ColumnLayout {
    pub col_count: usize,
    /// 区切り線を除いたレーン内の幅（1 列だけの時はこれがカラム幅）
    pub net_width: f32,
    /// 自動幅のカラム 1 本あたりの幅
    pub auto_width: f32,
}

/// セクション描画中に変わらないカラムの設定
struct ColumnView {
    sort_mode: SortMode,
    sort_desc: bool,
    filter_mode: FilterMode,
    view_mode: ViewMode,
    width: f32,
    filter_query: String,
    /// セクション 1 つ分のスクロール領域の高さ
    scroll_height: f32,
}

/// セクションの描画で書き換えるカラムのフィールド
struct ColumnFields<'a> {
    filter_open: &'a mut bool,
    filter_query: &'a mut String,
    last_selected_idx: &'a mut Option<usize>,
}

/// カラム 1 本を描画し、カラム単位の操作を処理する
#[allow(clippy::too_many_arguments)]
pub(super) fn show_column(
    ui: &mut egui::Ui,
    column: &mut Column,
    col_idx: usize,
    lane: &LaneInfo,
    selected_paths: &[HashSet<PathBuf>],
    layout: &ColumnLayout,
    f: &LaneFrame,
    st: &mut LaneFrameState,
) {
    // 1列だけの時は常にレーン幅いっぱいに広げる。
    // 2列以上では自動幅は上限なし、手動幅のみ 80〜1200px に制限する。
    if layout.col_count == 1 {
        column.width = layout.net_width;
        // 1列時の全幅は自動扱いにしておき、2列目を開いた時に手動幅（最大1200px）として固まらないようにする
        column.is_manual_width = false;
    } else if column.is_manual_width {
        column.width = column.width.clamp(80.0, 1200.0);
    } else {
        column.width = layout.auto_width;
    }

    let is_hovered = lane.hovered && f.prev_hovered_col == Some(col_idx);
    let col_resp = ui
        .vertical(|ui| {
            ui.set_min_width(column.width);
            ui.set_max_width(column.width);
            if is_hovered {
                ui.style_mut().visuals.widgets.noninteractive.bg_fill =
                    egui::Color32::from_gray(35);
            }
            show_sections(
                ui,
                column,
                col_idx,
                lane,
                selected_paths.get(col_idx),
                f,
                st,
            );
        })
        .response;

    handle_column_response(
        ui,
        &col_resp,
        column,
        col_idx,
        lane,
        layout.col_count,
        f,
        st,
    );

    if col_idx + 1 < layout.col_count {
        ui.add(egui::Separator::default().vertical());
    }
}

/// カラム内の全セクションを縦に並べて描画する
fn show_sections(
    ui: &mut egui::Ui,
    column: &mut Column,
    col_idx: usize,
    lane: &LaneInfo,
    selected_set: Option<&HashSet<PathBuf>>,
    f: &LaneFrame,
    st: &mut LaneFrameState,
) {
    let sec_count = column.sections.len().max(1);
    let filter_bar_h = if column.filter_open || !column.filter_query.is_empty() {
        26.0
    } else {
        0.0
    };
    let view = ColumnView {
        sort_mode: column.sort_mode,
        sort_desc: column.sort_desc,
        filter_mode: column.filter_mode,
        view_mode: column.view_mode,
        width: column.width,
        filter_query: column.filter_query.clone(),
        scroll_height: ((lane.height - 70.0 - filter_bar_h) / sec_count as f32).max(50.0),
    };

    for (sec_idx, section) in column.sections.iter_mut().enumerate() {
        let mut fields = ColumnFields {
            filter_open: &mut column.filter_open,
            filter_query: &mut column.filter_query,
            last_selected_idx: &mut column.last_selected_idx,
        };
        ui.push_id(sec_idx, |ui| {
            show_section(
                ui,
                section,
                sec_idx,
                col_idx,
                lane,
                &view,
                &mut fields,
                selected_set,
                f,
                st,
            );
        });
    }
}

/// セクション 1 つ（見出し＋行のスクロール一覧）を描画する
#[allow(clippy::too_many_arguments)]
fn show_section(
    ui: &mut egui::Ui,
    section: &mut Section,
    sec_idx: usize,
    col_idx: usize,
    lane: &LaneInfo,
    view: &ColumnView,
    fields: &mut ColumnFields,
    selected_set: Option<&HashSet<PathBuf>>,
    f: &LaneFrame,
    st: &mut LaneFrameState,
) {
    let display_indices = section
        .display_indices(
            view.sort_mode,
            view.sort_desc,
            view.filter_mode,
            &view.filter_query,
        )
        .to_vec();

    show_section_header(
        ui,
        lane.id,
        lane.idx,
        col_idx,
        sec_idx,
        section,
        view.width,
        view.sort_mode,
        view.sort_desc,
        display_indices.len(),
        fields.filter_open,
        fields.filter_query,
        st.focus_col_filter,
        st.active_lane_idx,
        st.active_col_idx,
    );

    let sec_scroll_id_src = (lane.id, col_idx, sec_idx, &section.path);
    let mut sec_scroll = egui::ScrollArea::vertical()
        .id_salt(sec_scroll_id_src)
        .max_height(view.scroll_height)
        .min_scrolled_height(view.scroll_height)
        .auto_shrink([false, false])
        .scroll_source(f.vertical_scroll_source);

    // キーボード移動で選択行が見えなくなった時だけ、最小限スクロールして見えるようにする
    if sec_idx == 0 {
        if let Some((tl, tc, tr)) = *st.scroll_to_row {
            if tl == lane.idx && tc == col_idx {
                let scroll_id = ui.make_persistent_id(sec_scroll_id_src);
                let cur_y = egui::scroll_area::State::load(f.ctx, scroll_id)
                    .map_or(0.0, |s| s.clamped_offset().y);
                let row_pitch = ROW_HEIGHT + ui.spacing().item_spacing.y;
                if let Some(new_y) =
                    compute_row_scroll_offset(cur_y, view.scroll_height, tr, row_pitch)
                {
                    sec_scroll = sec_scroll.vertical_scroll_offset(new_y);
                }
                *st.scroll_to_row = None;
            }
        }
    }

    sec_scroll.show_rows(ui, ROW_HEIGHT, display_indices.len(), |ui, row_range| {
        let rctx = EntryRowContext {
            active_tab_idx: f.active_tab_idx,
            lane_id: lane.id,
            lane_idx: lane.idx,
            col_idx,
            column_width: view.width,
            view_mode: view.view_mode,
            theme: f.theme,
            bucket_snapshot: f.bucket_snapshot,
            selected_set,
            display_indices: &display_indices,
            section_entries: &section.entries,
            ext_cursor_pos: f.ext_cursor_pos,
        };
        let mut rstate = EntryRowState {
            renaming_path: st.renaming_path,
            rename_unseen_frames: st.rename_unseen_frames,
            rename_selected: &mut st.out.rename_selected,
            dragging_paths: st.dragging_paths,
            fav_drag_idx: st.fav_drag_idx,
            active_lane_idx: st.active_lane_idx,
            active_col_idx: st.active_col_idx,
            last_selected_idx: fields.last_selected_idx,
            next_selection: st.next_selection,
            next_path_change: st.next_path_change,
            bucket_toggle_path: &mut st.out.bucket_toggle_path,
            ext_drop_target: &mut st.out.ext_drop_target,
            actions: st.actions,
        };
        for row_i in row_range {
            let Some(&entry_idx) = display_indices.get(row_i) else {
                continue;
            };
            let Some(entry) = section.entries.get(entry_idx) else {
                continue;
            };
            show_entry_row(ui, f.ctx, row_i, entry, &rctx, &mut rstate);
        }
    });
}

/// カラム全体へのクリック・ホバー・ドロップ・右クリック・幅リサイズを処理する
#[allow(clippy::too_many_arguments)]
fn handle_column_response(
    ui: &mut egui::Ui,
    col_resp: &egui::Response,
    column: &Column,
    col_idx: usize,
    lane: &LaneInfo,
    col_count: usize,
    f: &LaneFrame,
    st: &mut LaneFrameState,
) {
    let ctx = f.ctx;

    // 空き領域のクリック：このカラムをアクティブにし、修飾キーなしなら選択を解除する
    if col_resp.clicked() {
        *st.active_lane_idx = Some(lane.idx);
        *st.active_col_idx = Some(col_idx);
        if !ui.input(|i| i.modifiers.any()) {
            *st.next_selection = Some((
                f.active_tab_idx,
                lane.idx,
                col_idx,
                Vec::new(),
                false,
                false,
            ));
        }
    }

    let pointer_pos = ctx.pointer_latest_pos().unwrap_or_default();
    if col_resp.rect.contains(pointer_pos) {
        st.out.next_hovered_lane = Some(lane.idx);
        st.out.next_hovered_col = Some(col_idx);
    }

    // 外部ファイルのドロップ先（行より後に判定するので、フォルダ行の上なら行が優先される）
    if let Some(ext_pos) = f.ext_cursor_pos {
        if col_resp.rect.contains(ext_pos) && st.out.ext_drop_target.is_none() {
            if let Some(sec) = column.sections.first() {
                st.out.ext_drop_target = Some(sec.path.clone());
            }
            ui.painter().rect_stroke(
                col_resp.rect,
                2.0_f32,
                egui::Stroke::new(3.0_f32, egui::Color32::from_rgb(0, 200, 255)),
                egui::StrokeKind::Middle,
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

    show_column_context_menu(col_resp, ctx, column, f.clipboard_can_paste, st.actions);

    // アプリ内ドロップ先（カラム領域）
    if let Some(src_paths) = st.dragging_paths.clone() {
        let ptr_over_col = ctx
            .pointer_latest_pos()
            .is_some_and(|p| col_resp.rect.contains(p));
        if ptr_over_col {
            ui.painter().rect_stroke(
                col_resp.rect,
                0.0_f32,
                egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(80, 180, 255)),
                egui::StrokeKind::Middle,
            );
            if !ctx.input(|i| i.pointer.any_down()) {
                if let Some(sec) = column.sections.first() {
                    let dest = sec.path.clone();
                    let action = if ctx.input(|i| i.modifiers.shift) {
                        ClipboardAction::Move
                    } else {
                        ClipboardAction::Copy
                    };
                    st.actions.deferred_file_op = match action {
                        ClipboardAction::Copy => Some(FileOpAction::CopyTo(src_paths, dest)),
                        ClipboardAction::Move => Some(FileOpAction::MoveTo(src_paths, dest)),
                    };
                    *st.dragging_paths = None;
                }
            }
        }
    }

    // カラム幅リサイズハンドル（2列以上ある時のみ有効）
    if col_count > 1 {
        let res_rect = egui::Rect::from_min_max(
            egui::pos2(col_resp.rect.max.x - 4.0, col_resp.rect.min.y),
            egui::pos2(col_resp.rect.max.x + 4.0, col_resp.rect.max.y),
        );
        let res_resp = ui.interact(
            res_rect,
            ui.scope_id().with(("res", col_idx)),
            egui::Sense::drag(),
        );
        if res_resp.dragged() {
            st.actions.deferred_column_resize = Some((lane.idx, col_idx, res_resp.drag_delta().x));
        }
        if res_resp.hovered() || res_resp.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            ui.painter().vline(
                res_rect.center().x,
                res_rect.y_range(),
                egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
            );
        }
    }
}
