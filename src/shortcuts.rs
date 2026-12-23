use eframe::egui;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::lane::Lane;
use crate::types::{FileOpAction, FilterMode, PaletteMode, SortMode, ViewMode};
use crate::undo::UndoDirection;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathCopyKind {
    Full,
    Quoted,
    FileName,
    ParentDir,
    Posix,
}

/// 選択パス群を指定形式のクリップボード用文字列に整形する
pub fn format_paths_for_copy(paths: &[PathBuf], kind: PathCopyKind) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(paths.len());
    for p in paths {
        let s = match kind {
            PathCopyKind::Full => p.to_string_lossy().into_owned(),
            PathCopyKind::Quoted => format!("\"{}\"", p.to_string_lossy()),
            PathCopyKind::FileName => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.to_string_lossy().into_owned()),
            PathCopyKind::ParentDir => p
                .parent()
                .map(|d| d.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.to_string_lossy().into_owned()),
            PathCopyKind::Posix => p.to_string_lossy().replace('\\', "/"),
        };
        if kind == PathCopyKind::ParentDir && lines.contains(&s) {
            continue;
        }
        lines.push(s);
    }
    lines.join("\n")
}

/// アドレスバー入力の前後空白と引用符 `"` を取り除いて PathBuf 化する
pub fn normalize_address_input(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed)
        .trim();
    PathBuf::from(unquoted)
}

#[derive(Default)]
pub struct FrameActions {
    pub deferred_load: Option<(usize, PathBuf)>,
    pub deferred_column_resize: Option<(usize, usize, f32)>,
    pub deferred_file_op: Option<FileOpAction>,
}

/// カラム幅のリサイズを対象カラムへ直接適用する（最小80px・最大1200px）
/// ペインが 1 列だけの時は常にレーン幅いっぱいを使うため変更しない。
pub fn apply_column_resize(lane: &mut Lane, c_idx: usize, delta: f32) {
    if lane.columns.len() < 2 {
        return;
    }
    if let Some(col) = lane.columns.get_mut(c_idx) {
        col.width = (col.width + delta).clamp(80.0, 1200.0);
        col.is_manual_width = true;
    }
}

/// 現在の操作対象となる (lane_idx, col_idx) を解決する（Delete / F2 / Ctrl+C / Ctrl+X など）。
///
/// 最後にクリック・キー操作したペイン（active）の選択を最優先する。Miller Columns では
/// 右ペインを開くために左ペインのフォルダが選択されたまま残るため、マウスが偶然そこに
/// 乗っているだけで親フォルダが削除対象にならないようにする。
/// 優先順: 選択のある active → 選択のある hover → active → hover
fn resolve_target_column(app: &FilerApp) -> Option<(usize, usize)> {
    resolve_target_column_in(
        &app.tabs,
        app.active_tab_idx,
        app.active_lane_idx.zip(app.active_col_idx),
        app.hovered_lane_idx.zip(app.hovered_col_idx),
    )
}

fn resolve_target_column_in(
    tabs: &[crate::lane::Tab],
    tab_idx: usize,
    active: Option<(usize, usize)>,
    hovered: Option<(usize, usize)>,
) -> Option<(usize, usize)> {
    let tab = tabs.get(tab_idx)?;
    let valid = |pair: Option<(usize, usize)>| {
        pair.filter(|&(l, c)| tab.lanes.get(l).is_some_and(|lane| c < lane.columns.len()))
    };
    let has_selection = |pair: Option<(usize, usize)>| {
        valid(pair).filter(|&(l, c)| {
            tab.lanes[l]
                .selected_paths
                .get(c)
                .is_some_and(|s| !s.is_empty())
        })
    };
    has_selection(active)
        .or_else(|| has_selection(hovered))
        .or_else(|| valid(active))
        .or_else(|| valid(hovered))
}

/// ホバー中のペイン（未ホバー時はアクティブペイン、さらに未設定時は既定ペイン）を返す。
/// `Alt+D` / `Ctrl+A` / `Ctrl+V` / `Alt+←→` / `Backspace` などペイン単位の操作に使用する。
fn resolve_hovered_or_active_column(app: &FilerApp) -> Option<(usize, usize)> {
    if let (Some(l), Some(c)) = (app.hovered_lane_idx, app.hovered_col_idx) {
        if let Some(tab) = app.tabs.get(app.active_tab_idx) {
            if let Some(lane) = tab.lanes.get(l) {
                if c < lane.columns.len() {
                    return Some((l, c));
                }
            }
        }
    }
    if let Some(l) = app.hovered_lane_idx {
        if let Some(tab) = app.tabs.get(app.active_tab_idx) {
            if let Some(lane) = tab.lanes.get(l) {
                if !lane.columns.is_empty() {
                    let c = lane
                        .last_hovered_col_idx
                        .filter(|&ci| ci < lane.columns.len())
                        .unwrap_or(0);
                    return Some((l, c));
                }
            }
        }
    }
    resolve_or_default_column(app)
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

/// egui-winit は Ctrl+C / Ctrl+X / Ctrl+V / Shift+Delete をキー入力（`key_pressed`）ではなく
/// `Copy` / `Cut` / `Paste` イベントへ変換するため、それらを解釈してファイル操作に対応付ける。
/// （0.38 以降、Ctrl+Shift+C は `Copy` にならず通常のキー入力として届くので、そちらも見る）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipboardInput {
    pub copy: bool,
    pub cut: bool,
    pub paste: bool,
    pub ctrl: bool,
    pub shift: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardShortcut {
    /// Ctrl+C
    CopyFiles,
    /// Ctrl+Shift+C（パス文字列のコピー）
    CopyPaths,
    /// Ctrl+X
    CutFiles,
    /// Shift+Delete（Windows では「切り取り」イベントとして届く）
    DeletePermanently,
    /// Ctrl+V
    Paste,
}

/// Ctrl+Shift+C の押下（egui-winit 0.38 以降は `Event::Copy` ではなくキー入力として届く）
pub fn is_ctrl_shift_c(e: &egui::Event) -> bool {
    matches!(
        e,
        egui::Event::Key {
            key: egui::Key::C,
            pressed: true,
            modifiers,
            ..
        } if (modifiers.ctrl || modifiers.command) && modifiers.shift
    )
}

pub fn interpret_clipboard_input(input: ClipboardInput) -> Vec<ClipboardShortcut> {
    let mut out = Vec::new();
    if input.copy {
        out.push(if input.shift {
            ClipboardShortcut::CopyPaths
        } else {
            ClipboardShortcut::CopyFiles
        });
    }
    if input.cut {
        if input.ctrl {
            out.push(ClipboardShortcut::CutFiles);
        } else if input.shift {
            out.push(ClipboardShortcut::DeletePermanently);
        }
    }
    if input.paste {
        out.push(ClipboardShortcut::Paste);
    }
    out
}

fn read_clipboard_input(ctx: &egui::Context, ctrl_v_pressed: bool) -> ClipboardInput {
    ctx.input(|i| {
        let mut input = ClipboardInput {
            ctrl: i.modifiers.ctrl,
            shift: i.modifiers.shift,
            paste: ctrl_v_pressed,
            ..Default::default()
        };
        for e in &i.events {
            match e {
                egui::Event::Copy => input.copy = true,
                egui::Event::Cut => input.cut = true,
                egui::Event::Paste(_) => input.paste = true,
                e if is_ctrl_shift_c(e) => input.copy = true,
                _ => {}
            }
        }
        input
    })
}

/// グローバルショートカットおよびホバーカラム操作を一元的に処理する
pub fn handle_global_shortcuts(
    app: &mut FilerApp,
    ctx: &egui::Context,
    actions: &mut FrameActions,
) {
    // Ctrl+V の押下状態は毎フレーム追従させる（早期 return より前に行う）
    let window_focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
    let ctrl_v_pressed =
        crate::drag_handler::poll_ctrl_v(&mut app.ctrl_v_was_down) && window_focused;

    handle_always_available(app, ctx);

    // モーダルダイアログ・パレット・リネーム中は以下のショートカットを抑制
    if app.has_modal_dialog() || app.palette_open || app.renaming_path.is_some() {
        return;
    }
    if handle_view_toggles(app, ctx) {
        return;
    }
    // テキスト入力中はファイル操作・単一キーを抑制
    if ctx.egui_wants_keyboard_input() {
        return;
    }
    if handle_tabs_and_lanes(app, ctx) || handle_undo_redo(app, ctx) || handle_history(app, ctx) {
        return;
    }
    handle_navigation(app, ctx);
    handle_file_operations(app, ctx, ctrl_v_pressed, actions);
    toggle_favorite(app, ctx);
    if open_column_filter(app, ctx) {
        return;
    }
    handle_hovered_column(app, ctx, actions);
}

/// パレット・検索・セッション保存など、いつでも効くもの
fn handle_always_available(app: &mut FilerApp, ctx: &egui::Context) {
    // コマンドパレット / 検索パレット / セッション保存（常に有効）
    if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::P)) {
        app.palette_open = !app.palette_open;
        if app.palette_open {
            app.palette_input.clear();
            app.palette_mode = PaletteMode::Command;
            app.palette_selected_idx = 0;
            app.palette_target_col = resolve_hovered_or_active_column(app);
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
        app.show_toast("💾 セッションを保存しました");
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
}

/// プレビュー開閉とアドレスバー。処理したら `true`（残りのショートカットを見ない）
fn handle_view_toggles(app: &mut FilerApp, ctx: &egui::Context) -> bool {
    // プレビューペイン開閉 (Alt+P) / アドレスバーへフォーカス (Alt+D)
    if ctx.input_mut(|i| {
        i.consume_shortcut(&egui::KeyboardShortcut::new(
            egui::Modifiers::ALT,
            egui::Key::P,
        ))
    }) {
        app.toggle_preview();
        return true;
    }
    if ctx.input_mut(|i| {
        i.consume_shortcut(&egui::KeyboardShortcut::new(
            egui::Modifiers::ALT,
            egui::Key::D,
        ))
    }) {
        if let Some((l_idx, _)) = resolve_hovered_or_active_column(app) {
            app.focus_address_bar_lane_idx = Some(l_idx);
        }
        return true;
    }
    false
}

fn handle_tabs_and_lanes(app: &mut FilerApp, ctx: &egui::Context) -> bool {
    let active_tab_idx = app.active_tab_idx;
    // タブ・レーン操作
    if ctx.input_mut(|i| {
        i.modifiers.ctrl
            && i.modifiers.shift
            && i.consume_key(
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                egui::Key::Tab,
            )
    }) {
        app.prev_tab();
        return true;
    }
    if ctx.input_mut(|i| {
        i.modifiers.ctrl
            && !i.modifiers.shift
            && i.consume_key(egui::Modifiers::CTRL, egui::Key::Tab)
    }) {
        app.next_tab();
        return true;
    }
    if ctx.input(|i| i.key_pressed(egui::Key::T) && i.modifiers.ctrl && i.modifiers.shift) {
        app.reopen_closed_tab();
    } else if ctx.input(|i| i.key_pressed(egui::Key::T) && i.modifiers.ctrl) {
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
            .map(|l| l.root_path())
            .unwrap_or_else(|| PathBuf::from("C:\\"));
        app.add_lane_to_active_tab(path);
    }
    if ctx.input(|i| i.key_pressed(egui::Key::W) && !i.modifiers.ctrl) {
        app.delete_target();
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
        app.show_quick_look = !app.show_quick_look;
    }
    false
}

/// 取り消し (Ctrl+Z) / やり直し (Ctrl+Y, Ctrl+Shift+Z)
fn handle_undo_redo(app: &mut FilerApp, ctx: &egui::Context) -> bool {
    let direction = ctx.input(|i| {
        if !i.modifiers.ctrl {
            None
        } else if i.key_pressed(egui::Key::Y) || (i.modifiers.shift && i.key_pressed(egui::Key::Z))
        {
            Some(UndoDirection::Redo)
        } else if i.key_pressed(egui::Key::Z) {
            Some(UndoDirection::Undo)
        } else {
            None
        }
    });
    if let Some(direction) = direction {
        app.trigger_undo(direction);
    }
    direction.is_some()
}

fn handle_history(app: &mut FilerApp, ctx: &egui::Context) -> bool {
    // 強制リフレッシュ (F5)
    if ctx.input(|i| i.key_pressed(egui::Key::F5)) {
        app.force_refresh_all();
    }

    // 履歴の戻る / 進む (Alt + ← / →)
    if ctx.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowLeft)) {
        if let Some((l_idx, _)) = resolve_hovered_or_active_column(app) {
            app.lane_go_back(l_idx);
        }
        return true;
    }
    if ctx.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowRight)) {
        if let Some((l_idx, _)) = resolve_hovered_or_active_column(app) {
            app.lane_go_forward(l_idx);
        }
        return true;
    }
    false
}

fn handle_navigation(app: &mut FilerApp, ctx: &egui::Context) {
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
}

fn handle_file_operations(
    app: &mut FilerApp,
    ctx: &egui::Context,
    ctrl_v_pressed: bool,
    actions: &mut FrameActions,
) {
    // ペイン単位ショートカット（Ctrl+A / Ctrl+V はホバー中ペインを最優先）
    if ctx.input(|i| i.modifiers.ctrl && !i.modifiers.shift && i.key_pressed(egui::Key::A)) {
        if let Some((l_idx, c_idx)) = resolve_hovered_or_active_column(app) {
            select_all_in_column(app, l_idx, c_idx);
        }
    }
    let clipboard_shortcuts = interpret_clipboard_input(read_clipboard_input(ctx, ctrl_v_pressed));
    if clipboard_shortcuts.contains(&ClipboardShortcut::Paste) {
        if let Some((l_idx, c_idx)) = resolve_hovered_or_active_column(app) {
            if let Some(dest) = first_section_path(app, l_idx, c_idx) {
                actions.deferred_file_op = Some(FileOpAction::Paste(dest));
            }
        }
    }

    // ファイル操作ショートカット（重複を解消して一本化）
    if let Some((l_idx, c_idx)) = resolve_target_column(app) {
        for shortcut in clipboard_shortcuts {
            match shortcut {
                ClipboardShortcut::CopyPaths => {
                    let mut paths = collect_selected_paths(app, l_idx, c_idx);
                    paths.sort();
                    if paths.is_empty() {
                        if let Some(dir) = first_section_path(app, l_idx, c_idx) {
                            paths.push(dir);
                        }
                    }
                    if !paths.is_empty() {
                        let count = paths.len();
                        let text = format_paths_for_copy(&paths, PathCopyKind::Full);
                        ctx.copy_text(text);
                        app.show_toast(format!("📝 {} 件のパスをコピーしました", count));
                    }
                }
                ClipboardShortcut::CopyFiles => {
                    let paths = collect_selected_paths(app, l_idx, c_idx);
                    if !paths.is_empty() {
                        actions.deferred_file_op = Some(FileOpAction::Copy(paths));
                    }
                }
                ClipboardShortcut::CutFiles => {
                    let paths = collect_selected_paths(app, l_idx, c_idx);
                    if !paths.is_empty() {
                        actions.deferred_file_op = Some(FileOpAction::Cut(paths));
                    }
                }
                ClipboardShortcut::DeletePermanently => {
                    let paths = collect_selected_paths(app, l_idx, c_idx);
                    if !paths.is_empty() {
                        actions.deferred_file_op = Some(FileOpAction::DeletePermanently(paths));
                    }
                }
                ClipboardShortcut::Paste => {}
            }
        }
        // Shift なしの Delete は通常のキー入力として届く
        if ctx.input(|i| i.key_pressed(egui::Key::Delete) && !i.modifiers.shift) {
            let paths = collect_selected_paths(app, l_idx, c_idx);
            if !paths.is_empty() {
                actions.deferred_file_op = Some(FileOpAction::DeleteToTrash(paths));
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F2)) {
            app.begin_rename(l_idx, c_idx);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
            open_selected(app, l_idx, c_idx, actions);
        }
    }
}

/// 選択中の項目を開く。複数ある時は、並んでいる順にファイルだけを開く
fn open_selected(app: &mut FilerApp, l_idx: usize, c_idx: usize, actions: &mut FrameActions) {
    /// エクスプローラーと同じ上限（誤って大量のアプリを起動しないため）
    const MAX_OPEN: usize = 15;

    let entries = app.selected_entries_in_order(l_idx, c_idx);
    if let [only] = entries.as_slice() {
        if only.is_dir_like() {
            navigate_right(app);
        } else {
            actions.deferred_file_op = Some(FileOpAction::Open(only.path.clone()));
        }
        return;
    }
    let files: Vec<PathBuf> = entries
        .into_iter()
        .filter(|e| !e.is_dir_like())
        .map(|e| e.path)
        .collect();
    if files.len() > MAX_OPEN {
        app.show_toast(format!("一度に開けるのは {} 件までです", MAX_OPEN));
    } else if !files.is_empty() {
        actions.deferred_file_op = Some(FileOpAction::OpenMany(files));
    }
}

fn toggle_favorite(app: &mut FilerApp, ctx: &egui::Context) {
    // お気に入りトグル (F): ホバー中またはアクティブなカラムのフォルダを登録/解除
    if ctx.input(|i| !i.modifiers.ctrl && !i.modifiers.alt && i.key_pressed(egui::Key::F)) {
        if let Some((l_idx, c_idx)) = app
            .hovered_lane_idx
            .zip(app.hovered_col_idx)
            .or_else(|| resolve_or_default_column(app))
        {
            if let Some(dir) = first_section_path(app, l_idx, c_idx) {
                app.quick_access.toggle_favorite(dir);
                app.quick_access.save();
            }
        }
    }
}

fn open_column_filter(app: &mut FilerApp, ctx: &egui::Context) -> bool {
    let active_tab_idx = app.active_tab_idx;
    // ホバー中（またはアクティブ）カラムの絞り込み窓を開く (/)
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Slash)) {
        if let Some((l_idx, c_idx)) = app
            .hovered_lane_idx
            .zip(app.hovered_col_idx)
            .or_else(|| resolve_or_default_column(app))
        {
            if let Some(col) = app
                .tabs
                .get_mut(active_tab_idx)
                .and_then(|t| t.lanes.get_mut(l_idx))
                .and_then(|l| l.columns.get_mut(c_idx))
            {
                col.filter_open = true;
                app.focus_col_filter = Some((l_idx, c_idx));
                return true;
            }
        }
    }
    false
}

fn handle_hovered_column(app: &mut FilerApp, ctx: &egui::Context, actions: &mut FrameActions) {
    let active_tab_idx = app.active_tab_idx;
    // ホバー中カラムに対するホイールリサイズ・左右スクロール・ソート/フィルタ切替
    if let (Some(l_idx), Some(c_idx)) = (app.hovered_lane_idx, app.hovered_col_idx) {
        let is_ctrl = ctx.input(|i| i.modifiers.ctrl);
        let is_shift = ctx.input(|i| i.modifiers.shift);
        let is_alt = ctx.input(|i| i.modifiers.alt);
        let scroll_delta = ctx.input(|i| i.smooth_scroll_delta);
        let zoom_delta = ctx.input(|i| i.zoom_delta());

        if is_alt && !is_ctrl && !is_shift {
            let raw_scroll = ctx.input(raw_wheel_delta);
            let delta = if scroll_delta.y != 0.0 {
                scroll_delta.y
            } else if raw_scroll.y != 0.0 {
                raw_scroll.y
            } else {
                scroll_delta.x
            };
            if delta != 0.0 {
                if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get_mut(l_idx) {
                        // ホイール下で右へ、ホイール上で左へスクロール（実測の右端上限でクランプ）
                        lane.h_scroll_offset =
                            (lane.h_scroll_offset - delta * 1.5).clamp(0.0, lane.h_max_scroll);
                    }
                }
            }
        } else if is_ctrl {
            let raw_scroll = ctx.input(raw_wheel_delta);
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
            handle_column_keys(app, ctx, l_idx, c_idx, actions);
        }
    }
}

/// ホバー中カラムの単一キー操作（ソート・フィルタ・表示切替・親フォルダへ）
fn handle_column_keys(
    app: &mut FilerApp,
    ctx: &egui::Context,
    l_idx: usize,
    c_idx: usize,
    actions: &mut FrameActions,
) {
    let active_tab_idx = app.active_tab_idx;
    let mut changed = false;
    if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
        if let Some(lane) = tab.lanes.get_mut(l_idx) {
            let lane_id = lane.id;
            if let Some(col) = lane.columns.get_mut(c_idx) {
                if ctx.input(|i| i.key_pressed(egui::Key::Q)) {
                    if let Some(sec) = col.sections.get_mut(0) {
                        if let Some(parent) = sec.path.parent().map(PathBuf::from) {
                            sec.clear_for_reload(Some(parent.clone()));
                            col.filter_query.clear();
                            col.filter_open = false;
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
                if ctx.input(|i| i.key_pressed(egui::Key::X) && !i.modifiers.ctrl) {
                    col.sort_mode = SortMode::Size;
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
        let filter_query = col.filter_query.clone();
        let sec = col.sections.first_mut()?;
        let indices = sec
            .display_indices(sort_mode, sort_desc, filter_mode, &filter_query)
            .to_vec();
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

    if let Some((path, new_row)) = next_target {
        app.active_lane_idx = Some(l_idx);
        app.active_col_idx = Some(c_idx);
        app.scroll_to_row = Some((l_idx, c_idx, new_row));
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
        let filter_query = col.filter_query.clone();
        let sec = col.sections.first_mut()?;
        let indices = sec
            .display_indices(sort_mode, sort_desc, filter_mode, &filter_query)
            .to_vec();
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
            app.scroll_to_row = Some((l_idx, next_c, 0));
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
    let Some((l_idx, _)) = resolve_hovered_or_active_column(app) else {
        return;
    };
    let parent = app
        .tabs
        .get(app.active_tab_idx)
        .and_then(|t| t.lanes.get(l_idx))
        .and_then(|l| l.root_path().parent().map(PathBuf::from));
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

/// 対象カラムで現在表示中（フィルタ適用後）の全項目を選択する（右ペインの大量展開は行わない）
fn select_all_in_column(app: &mut FilerApp, l_idx: usize, c_idx: usize) {
    let active_tab_idx = app.active_tab_idx;
    if let Some(tab) = app.tabs.get_mut(active_tab_idx) {
        if let Some(lane) = tab.lanes.get_mut(l_idx) {
            if let Some(col) = lane.columns.get_mut(c_idx) {
                let sort_mode = col.sort_mode;
                let sort_desc = col.sort_desc;
                let filter_mode = col.filter_mode;
                let filter_query = col.filter_query.clone();

                let mut all_paths = std::collections::HashSet::new();
                for sec in &mut col.sections {
                    let indices = sec
                        .display_indices(sort_mode, sort_desc, filter_mode, &filter_query)
                        .to_vec();
                    for idx in indices {
                        if let Some(e) = sec.entries.get(idx) {
                            all_paths.insert(e.path.clone());
                        }
                    }
                }

                while lane.selected_paths.len() <= c_idx {
                    lane.selected_paths.push(std::collections::HashSet::new());
                }
                lane.selected_paths[c_idx] = all_paths;
                app.active_lane_idx = Some(l_idx);
                app.active_col_idx = Some(c_idx);
            }
        }
    }
}

/// このフレームのマウスホイール量（スムージング前）。行単位の量は egui の既定に合わせて点へ換算する
pub fn raw_wheel_delta(i: &egui::InputState) -> egui::Vec2 {
    i.raw
        .events
        .iter()
        .filter_map(|e| match e {
            egui::Event::MouseWheel { unit, delta, .. } => Some(match unit {
                egui::MouseWheelUnit::Point => *delta,
                egui::MouseWheelUnit::Line => *delta * 40.0,
                egui::MouseWheelUnit::Page => *delta * i.content_rect().height(),
            }),
            _ => None,
        })
        .fold(egui::Vec2::ZERO, |acc, d| acc + d)
}

#[cfg(test)]
mod tests {
    #[test]
    fn ctrl_shift_c_key_event_counts_as_copy_paths() {
        let key = |key, pressed, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        let ctrl_shift = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        assert!(is_ctrl_shift_c(&key(egui::Key::C, true, ctrl_shift)));
        assert!(!is_ctrl_shift_c(&key(egui::Key::C, false, ctrl_shift)));
        assert!(!is_ctrl_shift_c(&key(
            egui::Key::C,
            true,
            egui::Modifiers::CTRL
        )));
        assert!(!is_ctrl_shift_c(&key(egui::Key::X, true, ctrl_shift)));

        let input = ClipboardInput {
            copy: true,
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            interpret_clipboard_input(input),
            vec![ClipboardShortcut::CopyPaths]
        );
    }

    use super::*;

    #[test]
    fn clipboard_events_map_to_file_operations() {
        let base = ClipboardInput::default();
        // Ctrl+C / Ctrl+Shift+C
        assert_eq!(
            interpret_clipboard_input(ClipboardInput {
                copy: true,
                ctrl: true,
                ..base
            }),
            vec![ClipboardShortcut::CopyFiles]
        );
        assert_eq!(
            interpret_clipboard_input(ClipboardInput {
                copy: true,
                ctrl: true,
                shift: true,
                ..base
            }),
            vec![ClipboardShortcut::CopyPaths]
        );
        // Ctrl+X は切り取り、Shift+Delete（Windows では Cut イベント）は完全削除
        assert_eq!(
            interpret_clipboard_input(ClipboardInput {
                cut: true,
                ctrl: true,
                ..base
            }),
            vec![ClipboardShortcut::CutFiles]
        );
        assert_eq!(
            interpret_clipboard_input(ClipboardInput {
                cut: true,
                shift: true,
                ..base
            }),
            vec![ClipboardShortcut::DeletePermanently]
        );
        // Ctrl+V（Paste イベントまたはキー状態の検知）
        assert_eq!(
            interpret_clipboard_input(ClipboardInput {
                paste: true,
                ctrl: true,
                ..base
            }),
            vec![ClipboardShortcut::Paste]
        );
        assert!(interpret_clipboard_input(base).is_empty());
    }
    use crate::lane::{Column, Section};

    fn tabs_with_selection(left: bool, right: bool) -> Vec<crate::lane::Tab> {
        use std::collections::HashSet;
        let mut lane = Lane::new(0, PathBuf::from(r"C:\Work"));
        lane.columns
            .push(Column::new(vec![Section::new(PathBuf::from(r"C:\Work"))]));
        lane.columns
            .push(Column::new(vec![Section::new(PathBuf::from(
                r"C:\Work\Proj",
            ))]));
        let mut l = HashSet::new();
        if left {
            l.insert(PathBuf::from(r"C:\Work\Proj"));
        }
        let mut r = HashSet::new();
        if right {
            r.insert(PathBuf::from(r"C:\Work\Proj\a.txt"));
        }
        lane.selected_paths = vec![l, r];
        vec![crate::lane::Tab {
            name: "t".into(),
            lanes: vec![lane],
            scroll_offset: 0.0,
            content_height: 0.0,
            viewport_height: 0.0,
            last_active_lane_idx: 0,
            bucket: Vec::new(),
        }]
    }

    #[test]
    fn target_column_prefers_active_selection_over_hovered_parent() {
        // 「左ペインでフォルダ選択 → 右ペインでファイル選択 → マウスは左ペイン上」で Delete
        let tabs = tabs_with_selection(true, true);
        assert_eq!(
            resolve_target_column_in(&tabs, 0, Some((0, 1)), Some((0, 0))),
            Some((0, 1))
        );
        // active に選択が無ければ、選択のある hover を使う
        let tabs = tabs_with_selection(true, false);
        assert_eq!(
            resolve_target_column_in(&tabs, 0, Some((0, 1)), Some((0, 0))),
            Some((0, 0))
        );
        // どちらにも選択が無ければ active
        let tabs = tabs_with_selection(false, false);
        assert_eq!(
            resolve_target_column_in(&tabs, 0, Some((0, 1)), Some((0, 0))),
            Some((0, 1))
        );
        // 範囲外の active は無視して hover を使う
        let tabs = tabs_with_selection(true, true);
        assert_eq!(
            resolve_target_column_in(&tabs, 0, Some((0, 5)), Some((0, 0))),
            Some((0, 0))
        );
    }

    #[test]
    fn column_resize_adjusts_target_within_bounds() {
        let mut lane = Lane::new(0, PathBuf::from("C:\\"));
        let mut c0 = Column::new(vec![Section::new(PathBuf::from("C:\\"))]);
        c0.width = 200.0;
        lane.columns.push(c0);

        // 1列だけの時は幅変更しないこと
        apply_column_resize(&mut lane, 0, 50.0);
        assert_eq!(lane.columns[0].width, 200.0);
        assert!(!lane.columns[0].is_manual_width);

        let mut c1 = Column::new(vec![Section::new(PathBuf::from("C:\\a"))]);
        c1.width = 200.0;
        lane.columns.push(c1);

        apply_column_resize(&mut lane, 0, 50.0);
        assert_eq!(lane.columns[0].width, 250.0);
        assert_eq!(lane.columns[1].width, 200.0);

        // 下限80pxを割らないこと
        apply_column_resize(&mut lane, 0, -500.0);
        assert_eq!(lane.columns[0].width, 80.0);
    }

    #[test]
    fn format_paths_for_copy_supports_all_modes() {
        let paths = vec![
            PathBuf::from(r"C:\Work\My Docs\a.txt"),
            PathBuf::from(r"C:\Work\My Docs\b.rs"),
        ];
        assert_eq!(
            format_paths_for_copy(&paths, PathCopyKind::Full),
            "C:\\Work\\My Docs\\a.txt\nC:\\Work\\My Docs\\b.rs"
        );
        assert_eq!(
            format_paths_for_copy(&paths, PathCopyKind::Quoted),
            "\"C:\\Work\\My Docs\\a.txt\"\n\"C:\\Work\\My Docs\\b.rs\""
        );
        assert_eq!(
            format_paths_for_copy(&paths, PathCopyKind::FileName),
            "a.txt\nb.rs"
        );
        assert_eq!(
            format_paths_for_copy(&paths, PathCopyKind::ParentDir),
            "C:\\Work\\My Docs"
        );
        assert_eq!(
            format_paths_for_copy(&paths, PathCopyKind::Posix),
            "C:/Work/My Docs/a.txt\nC:/Work/My Docs/b.rs"
        );
    }

    #[test]
    fn normalize_address_input_trims_spaces_and_quotes() {
        assert_eq!(
            normalize_address_input("  \"C:\\Program Files\\Test\"  "),
            PathBuf::from("C:\\Program Files\\Test")
        );
        assert_eq!(
            normalize_address_input("  C:\\Work  "),
            PathBuf::from("C:\\Work")
        );
    }
}
