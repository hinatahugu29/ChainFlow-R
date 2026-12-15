use eframe::egui;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::lane::Lane;
use crate::types::{FileOpAction, FilterMode, PaletteMode, SortMode, ViewMode};

#[derive(Default)]
pub struct FrameActions {
    pub deferred_load: Option<(usize, PathBuf)>,
    pub deferred_column_resize: Option<(usize, usize, f32)>,
    pub deferred_file_op: Option<FileOpAction>,
}

/// カラム幅のリサイズを隣接カラムと調和させて適用する純粋関数
pub fn apply_column_resize(lane: &mut Lane, c_idx: usize, delta: f32) {
    if lane.columns.len() < 2 || c_idx >= lane.columns.len() {
        return;
    }
    if delta > 0.0 {
        let mut d = delta;
        let mut i = c_idx + 1;
        while i < lane.columns.len() && d > 0.0 {
            let space = (lane.columns[i].width - 50.0).max(0.0);
            let consume = d.min(space);
            lane.columns[i].width -= consume;
            lane.columns[i].is_manual_width = true;
            d -= consume;
            i += 1;
        }
        if c_idx > 0 {
            let mut i = (c_idx as i32) - 1;
            while i >= 0 && d > 0.0 {
                let space = (lane.columns[i as usize].width - 50.0).max(0.0);
                let consume = d.min(space);
                lane.columns[i as usize].width -= consume;
                lane.columns[i as usize].is_manual_width = true;
                d -= consume;
                i -= 1;
            }
        }
        let actual_expand = delta - d;
        if actual_expand > 0.0 {
            lane.columns[c_idx].width += actual_expand;
            lane.columns[c_idx].is_manual_width = true;
        }
    } else if delta < 0.0 {
        let can_shrink = (lane.columns[c_idx].width - 50.0).max(0.0);
        let actual_shrink = (-delta).min(can_shrink);
        if actual_shrink > 0.0 {
            lane.columns[c_idx].width -= actual_shrink;
            lane.columns[c_idx].is_manual_width = true;
            if c_idx + 1 < lane.columns.len() {
                lane.columns[c_idx + 1].width += actual_shrink;
                lane.columns[c_idx + 1].is_manual_width = true;
            } else if c_idx > 0 {
                lane.columns[c_idx - 1].width += actual_shrink;
                lane.columns[c_idx - 1].is_manual_width = true;
            }
        }
    }
}

/// 現在の操作対象となる (lane_idx, col_idx) を解決する。
/// 明示選択（active）を優先し、未設定時のみホバー位置をフォールバックする。
fn resolve_target_column(app: &FilerApp) -> Option<(usize, usize)> {
    if let (Some(l), Some(c)) = (app.active_lane_idx, app.active_col_idx) {
        if let Some(tab) = app.tabs.get(app.active_tab_idx) {
            if let Some(lane) = tab.lanes.get(l) {
                if c < lane.columns.len() {
                    return Some((l, c));
                }
            }
        }
    }
    if let (Some(l), Some(c)) = (app.hovered_lane_idx, app.hovered_col_idx) {
        if let Some(tab) = app.tabs.get(app.active_tab_idx) {
            if let Some(lane) = tab.lanes.get(l) {
                if c < lane.columns.len() {
                    return Some((l, c));
                }
            }
        }
    }
    None
}

fn collect_selected_paths(app: &FilerApp, l_idx: usize, c_idx: usize) -> Vec<PathBuf> {
    app.tabs
        .get(app.active_tab_idx)
        .and_then(|t| t.lanes.get(l_idx))
        .and_then(|l| l.selected_paths.get(c_idx))
        .map(|set| set.iter().cloned().collect())
        .unwrap_or_default()
}

fn first_section_path(app: &FilerApp, l_idx: usize, c_idx: usize) -> Option<PathBuf> {
    app.tabs
        .get(app.active_tab_idx)
        .and_then(|t| t.lanes.get(l_idx))
        .and_then(|l| l.columns.get(c_idx))
        .and_then(|c| c.sections.first())
        .map(|s| s.path.clone())
}

/// グローバルショートカットおよびホバーカラム操作を一元的に処理する
pub fn handle_global_shortcuts(
    app: &mut FilerApp,
    ctx: &egui::Context,
    actions: &mut FrameActions,
) {
    let active_tab_idx = app.active_tab_idx;

    // 外部ファイルドロップ処理
    if !ctx.input(|i| i.raw.dropped_files.is_empty()) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        let mut target_path = app
            .hovered_lane_idx
            .zip(app.hovered_col_idx)
            .and_then(|(l, c)| first_section_path(app, l, c));

        if target_path.is_none() {
            if let Some(tab) = app.tabs.get(active_tab_idx) {
                let l_idx = tab
                    .last_active_lane_idx
                    .min(tab.lanes.len().saturating_sub(1));
                target_path = first_section_path(app, l_idx, 0);
            }
        }
        if let Some(dest) = target_path {
            let paths: Vec<PathBuf> = dropped.iter().filter_map(|f| f.path.clone()).collect();
            if !paths.is_empty() {
                actions.deferred_file_op = Some(FileOpAction::CopyTo(paths, dest));
            }
        }
    }

    // コマンドパレット / 検索パレット / セッション保存（常に有効）
    if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::P)) {
        app.palette_open = !app.palette_open;
        if app.palette_open {
            app.palette_input.clear();
            app.palette_mode = PaletteMode::Command;
            app.palette_selected_idx = 0;
        }
    }
    if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::F)) {
        app.palette_open = true;
        app.palette_input.clear();
        app.palette_mode = PaletteMode::Search;
        app.palette_selected_idx = 0;
    }
    if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::S)) {
        app.save_session_now();
    }
    if ctx.input(|i| i.key_pressed(egui::Key::R) && i.modifiers.ctrl && i.modifiers.shift) {
        for tab in &mut app.tabs {
            for lane in &mut tab.lanes {
                for col in &mut lane.columns {
                    col.is_manual_width = false;
                }
            }
        }
        app.mark_session_dirty();
    }

    // モーダルダイアログ・パレット・リネーム・テキスト入力中はファイル操作・単一キーを抑制
    if app.has_modal_dialog()
        || app.palette_open
        || app.renaming_path.is_some()
        || ctx.wants_keyboard_input()
    {
        return;
    }

    // タブ・レーン操作
    if ctx.input(|i| i.key_pressed(egui::Key::T) && i.modifiers.ctrl) {
        app.add_tab(std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\")));
    }
    if ctx.input(|i| i.key_pressed(egui::Key::W) && i.modifiers.ctrl) {
        app.close_active_tab();
    }
    if ctx.input(|i| i.key_pressed(egui::Key::V) && !i.modifiers.ctrl) {
        let path = app
            .tabs
            .get(active_tab_idx)
            .and_then(|t| t.lanes.last())
            .map(|l| PathBuf::from(&l.path_input))
            .unwrap_or_else(|| PathBuf::from("C:\\"));
        app.add_lane_to_active_tab(path);
    }
    if ctx.input(|i| i.key_pressed(egui::Key::W) && !i.modifiers.ctrl) {
        app.delete_target();
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
        app.show_quick_look = !app.show_quick_look;
    }

    // Undo (Ctrl+Z)
    if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Z)) {
        app.trigger_undo();
        return;
    }

    // 強制リフレッシュ (F5)
    if ctx.input(|i| i.key_pressed(egui::Key::F5)) {
        app.force_refresh_all();
    }

    // 履歴の戻る / 進む (Alt + ← / →)
    if ctx.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowLeft)) {
        if let Some((l_idx, _)) = resolve_or_default_column(app) {
            app.lane_go_back(l_idx);
        }
        return;
    }
    if ctx.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowRight)) {
        if let Some((l_idx, _)) = resolve_or_default_column(app) {
            app.lane_go_forward(l_idx);
        }
        return;
    }

    // キーボード駆動ナビゲーション (↑↓←→ / Backspace / Esc)
    if ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
        navigate_vertical(app, 1);
    }
    if ctx.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
        navigate_vertical(app, -1);
    }
    if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
        navigate_right(app);
    }
    if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
        navigate_left(app);
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Backspace)) {
        navigate_parent_dir(app);
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !app.show_quick_look {
        clear_active_selection(app);
    }

    // ファイル操作ショートカット（重複を解消して一本化）
    if let Some((l_idx, c_idx)) = resolve_target_column(app) {
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::C)) {
            let paths = collect_selected_paths(app, l_idx, c_idx);
            if !paths.is_empty() {
                actions.deferred_file_op = Some(FileOpAction::Copy(paths));
            }
        }
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::X)) {
            let paths = collect_selected_paths(app, l_idx, c_idx);
            if !paths.is_empty() {
                actions.deferred_file_op = Some(FileOpAction::Cut(paths));
            }
        }
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::V)) {
            if let Some(dest) = first_section_path(app, l_idx, c_idx) {
                actions.deferred_file_op = Some(FileOpAction::Paste(dest));
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Delete)) {
            let paths = collect_selected_paths(app, l_idx, c_idx);
            if !paths.is_empty() {
                if ctx.input(|i| i.modifiers.shift) {
                    actions.deferred_file_op = Some(FileOpAction::DeletePermanently(paths));
                } else {
                    actions.deferred_file_op = Some(FileOpAction::DeleteToTrash(paths));
                }
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F2)) {
            let paths = collect_selected_paths(app, l_idx, c_idx);
            if let Some(path) = paths.into_iter().next() {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                app.renaming_path = Some((path, name));
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
            let paths = collect_selected_paths(app, l_idx, c_idx);
            if let Some(path) = paths.into_iter().next() {
                if path.is_file() {
                    actions.deferred_file_op = Some(FileOpAction::Open(path));
                } else if path.is_dir() {
                    navigate_right(app);
                }
            }
        }
    }

    // ホバー中カラムに対するホイールリサイズ・ソート/フィルタ切替
    if let (Some(l_idx), Some(c_idx)) = (app.hovered_lane_idx, app.hovered_col_idx) {
        let is_ctrl = ctx.input(|i| i.modifiers.ctrl);
        let is_shift = ctx.input(|i| i.modifiers.shift);
        let scroll_delta = ctx.input(|i| i.smooth_scroll_delta);
        let zoom_delta = ctx.input(|i| i.zoom_delta());

        if is_ctrl {
            let raw_scroll = ctx.input(|i| i.raw_scroll_delta);
            let delta = if zoom_delta != 1.0 {
                (zoom_delta - 1.0) * 300.0
            } else if scroll_delta.y != 0.0 {
                scroll_delta.y
            } else {
                raw_scroll.y
            };
            if delta != 0.0 {
                actions.deferred_column_resize = Some((l_idx, c_idx, delta));
            }
        } else if is_shift {
            if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
                if let Some(lane) = tab.lanes.get_mut(l_idx) {
                    let delta = if scroll_delta.x != 0.0 {
                        scroll_delta.x
                    } else {
                        scroll_delta.y
                    };
                    if delta != 0.0 {
                        lane.height = (lane.height + delta).max(100.0);
                        app.mark_session_dirty();
                    }
                }
            }
        } else {
            let mut changed = false;
            if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
                if let Some(lane) = tab.lanes.get_mut(l_idx) {
                    let lane_id = lane.id;
                    if let Some(col) = lane.columns.get_mut(c_idx) {
                        if ctx.input(|i| i.key_pressed(egui::Key::Q)) {
                            if let Some(sec) = col.sections.get_mut(0) {
                                if let Some(parent) = sec.path.parent().map(PathBuf::from) {
                                    sec.clear_for_reload(Some(parent.clone()));
                                    actions.deferred_load = Some((lane_id, parent));
                                    changed = true;
                                }
                            }
                        }
                        if ctx.input(|i| i.key_pressed(egui::Key::A)) {
                            col.sort_mode = SortMode::Name;
                            col.sort_desc = !col.sort_desc;
                            changed = true;
                        }
                        if ctx.input(|i| i.key_pressed(egui::Key::S)) {
                            col.sort_mode = SortMode::Extension;
                            col.sort_desc = !col.sort_desc;
                            changed = true;
                        }
                        if ctx.input(|i| i.key_pressed(egui::Key::Z)) {
                            col.sort_mode = SortMode::Date;
                            col.sort_desc = !col.sort_desc;
                            changed = true;
                        }
                        if ctx.input(|i| i.key_pressed(egui::Key::D)) {
                            col.filter_mode = match col.filter_mode {
                                FilterMode::All => FilterMode::FoldersOnly,
                                FilterMode::FoldersOnly => FilterMode::FilesOnly,
                                FilterMode::FilesOnly => FilterMode::All,
                            };
                            changed = true;
                        }
                        if ctx.input(|i| i.key_pressed(egui::Key::E)) {
                            col.view_mode = match col.view_mode {
                                ViewMode::Compact => ViewMode::Detailed,
                                ViewMode::Detailed => ViewMode::Compact,
                            };
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                app.mark_session_dirty();
            }
        }
    }
}

/// アクティブ（未設定時は最後のアクティブレーンの先頭カラム）を返す
fn resolve_or_default_column(app: &FilerApp) -> Option<(usize, usize)> {
    if let Some(pair) = resolve_target_column(app) {
        return Some(pair);
    }
    let tab = app.tabs.get(app.active_tab_idx)?;
    if tab.lanes.is_empty() {
        return None;
    }
    let l_idx = tab.last_active_lane_idx.min(tab.lanes.len() - 1);
    if tab.lanes[l_idx].columns.is_empty() {
        return None;
    }
    Some((l_idx, 0))
}

fn navigate_vertical(app: &mut FilerApp, delta: isize) {
    let Some((l_idx, c_idx)) = resolve_or_default_column(app) else {
        return;
    };
    let active_tab_idx = app.active_tab_idx;

    let next_target: Option<(PathBuf, usize)> = (|| {
        let tab = app.tabs.get_mut(active_tab_idx)?;
        let lane = tab.lanes.get_mut(l_idx)?;
        let col = lane.columns.get_mut(c_idx)?;
        let sort_mode = col.sort_mode;
        let sort_desc = col.sort_desc;
        let filter_mode = col.filter_mode;
        let sec = col.sections.first_mut()?;
        let indices = sec.display_indices(sort_mode, sort_desc, filter_mode).to_vec();
        if indices.is_empty() {
            return None;
        }

        let current_idx = col.last_selected_idx.filter(|&i| i < indices.len());

        let new_row = match current_idx {
            Some(cur) => {
                let next = (cur as isize + delta).clamp(0, (indices.len() - 1) as isize);
                next as usize
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    indices.len() - 1
                }
            }
        };

        let entry_idx = indices[new_row];
        let path = sec.entries.get(entry_idx)?.path.clone();
        col.last_selected_idx = Some(new_row);
        Some((path, new_row))
    })();

    if let Some((path, _)) = next_target {
        app.active_lane_idx = Some(l_idx);
        app.active_col_idx = Some(c_idx);
        app.select_entries(active_tab_idx, l_idx, c_idx, vec![path], false, false);
    }
}

fn navigate_right(app: &mut FilerApp) {
    let Some((l_idx, c_idx)) = resolve_or_default_column(app) else {
        return;
    };
    let active_tab_idx = app.active_tab_idx;
    let next_c = c_idx + 1;

    let first_child: Option<PathBuf> = (|| {
        let tab = app.tabs.get_mut(active_tab_idx)?;
        let lane = tab.lanes.get_mut(l_idx)?;
        let col = lane.columns.get_mut(next_c)?;
        let sort_mode = col.sort_mode;
        let sort_desc = col.sort_desc;
        let filter_mode = col.filter_mode;
        let sec = col.sections.first_mut()?;
        let indices = sec.display_indices(sort_mode, sort_desc, filter_mode).to_vec();
        let entry_idx = *indices.first()?;
        col.last_selected_idx = Some(0);
        Some(sec.entries.get(entry_idx)?.path.clone())
    })();

    let has_next_col = app
        .tabs
        .get(active_tab_idx)
        .and_then(|t| t.lanes.get(l_idx))
        .is_some_and(|l| next_c < l.columns.len());

    if has_next_col {
        app.active_lane_idx = Some(l_idx);
        app.active_col_idx = Some(next_c);
        if let Some(path) = first_child {
            app.select_entries(active_tab_idx, l_idx, next_c, vec![path], false, false);
        }
    }
}

fn navigate_left(app: &mut FilerApp) {
    let Some((l_idx, c_idx)) = resolve_or_default_column(app) else {
        return;
    };
    if c_idx > 0 {
        app.active_lane_idx = Some(l_idx);
        app.active_col_idx = Some(c_idx - 1);
    }
}

fn navigate_parent_dir(app: &mut FilerApp) {
    let Some((l_idx, _)) = resolve_or_default_column(app) else {
        return;
    };
    let parent = app
        .tabs
        .get(app.active_tab_idx)
        .and_then(|t| t.lanes.get(l_idx))
        .and_then(|l| PathBuf::from(&l.path_input).parent().map(PathBuf::from));
    if let Some(p) = parent {
        app.change_lane_path(l_idx, p);
        app.active_lane_idx = Some(l_idx);
        app.active_col_idx = Some(0);
    }
}

fn clear_active_selection(app: &mut FilerApp) {
    let Some((l_idx, c_idx)) = resolve_target_column(app) else {
        return;
    };
    app.select_entries(app.active_tab_idx, l_idx, c_idx, Vec::new(), false, false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lane::{Column, Section};

    #[test]
    fn column_resize_preserves_total_width_and_min_bound() {
        let mut lane = Lane::new(0, PathBuf::from("C:\\"));
        let mut c0 = Column::new(vec![Section::new(PathBuf::from("C:\\"))]);
        let mut c1 = Column::new(vec![Section::new(PathBuf::from("C:\\a"))]);
        c0.width = 200.0;
        c1.width = 200.0;
        lane.columns.push(c0);
        lane.columns.push(c1);

        apply_column_resize(&mut lane, 0, 50.0);
        assert_eq!(lane.columns[0].width, 250.0);
        assert_eq!(lane.columns[1].width, 150.0);

        // 下限50pxを割らないこと
        apply_column_resize(&mut lane, 0, 500.0);
        assert_eq!(lane.columns[1].width, 50.0);
        assert_eq!(lane.columns[0].width, 350.0);
    }
}
