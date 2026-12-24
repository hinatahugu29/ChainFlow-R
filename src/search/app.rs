use eframe::egui;
use rfd::FileDialog;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use crate::drag_handler;
use crate::file_ops;
use crate::instance;
use crate::search::engine::{apply_view, spawn_snapshot_worker};
use crate::search::types::{KindFilter, SearchEntry, SearchMessage, SearchTab, SortKey};
use crate::shortcuts::{format_paths_for_copy, PathCopyKind};
use crate::ui::lane_view::compute_row_scroll_offset;
use crate::ui::theme::format_size;

/// `(タブ ID, 絞り込みの番号, 結果)`
type FilterResultMsg = (usize, u64, Vec<Arc<SearchEntry>>);

const ROW_HEIGHT: f32 = 20.0;

pub struct SearchApp {
    tabs: Vec<SearchTab>,
    active_tab_idx: usize,
    next_tab_id: usize,
    rx: Receiver<SearchMessage>,
    tx: Sender<SearchMessage>,
    filter_tx: Sender<FilterResultMsg>,
    filter_rx: Receiver<FilterResultMsg>,
    focus_search_input: bool,
    scroll_to_row: Option<usize>,
    last_error: Option<String>,
}

/// 描画中に要求された処理（描画後にまとめて行う）
#[derive(Default)]
struct ResultActions {
    refilter: bool,
    rescan: bool,
    drag: Option<Vec<PathBuf>>,
    copy_files: Option<Vec<PathBuf>>,
    copy_text: Option<Vec<PathBuf>>,
    open: Option<PathBuf>,
    reveal: Option<PathBuf>,
    open_in_filer: Option<PathBuf>,
}

impl SearchApp {
    pub fn new(initial_path: PathBuf) -> Self {
        let (tx, rx) = channel();
        let (ftx, frx) = channel();

        let first_id = 0;
        let first_tab = SearchTab::new(first_id, initial_path.clone());
        spawn_snapshot_worker(
            (first_id, first_tab.scan_gen),
            initial_path,
            tx.clone(),
            first_tab.cancel.clone(),
            None,
        );

        Self {
            tabs: vec![first_tab],
            active_tab_idx: 0,
            next_tab_id: 1,
            tx,
            rx,
            filter_tx: ftx,
            filter_rx: frx,
            focus_search_input: true,
            scroll_to_row: None,
            last_error: None,
        }
    }

    fn add_tab(&mut self) {
        if let Some(path) = FileDialog::new().pick_folder() {
            let tab_id = self.next_tab_id;
            self.next_tab_id += 1;
            let new_tab = SearchTab::new(tab_id, path.clone());
            let cancel = new_tab.cancel.clone();
            let scan = new_tab.scan_gen;
            self.tabs.push(new_tab);
            self.active_tab_idx = self.tabs.len() - 1;
            self.focus_search_input = true;
            spawn_snapshot_worker((tab_id, scan), path, self.tx.clone(), cancel, None);
        }
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() > 1 && idx < self.tabs.len() {
            // 閉じたタブの走査を止める（巨大なドライブでも裏で走り続けないように）
            let removed = self.tabs.remove(idx);
            removed.cancel.store(true, Ordering::Relaxed);
            if self.active_tab_idx >= self.tabs.len() {
                self.active_tab_idx = self.tabs.len() - 1;
            }
        }
    }

    /// アクティブタブのフォルダを最新の状態で取り直す（F5 / 🔄）
    fn rescan_tab(&mut self, idx: usize, ctx: &egui::Context) {
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        tab.cancel.store(true, Ordering::Relaxed);
        tab.cancel = Arc::new(AtomicBool::new(false));
        tab.scan_gen += 1;
        tab.is_scanning = true;
        tab.scanned_count = 0;
        tab.last_error = None;
        spawn_snapshot_worker(
            (tab.id, tab.scan_gen),
            tab.root_path.clone(),
            self.tx.clone(),
            tab.cancel.clone(),
            Some(ctx.clone()),
        );
    }

    /// 走査の結果を受け取るタブ（再スキャンで追い越された走査の結果なら None）
    fn scanning_tab(&mut self, tab_id: usize, scan: u64) -> Option<&mut SearchTab> {
        self.tabs
            .iter_mut()
            .find(|t| t.id == tab_id && t.scan_gen == scan)
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            let mut filter_req = None;

            match msg {
                SearchMessage::SnapshotProgress {
                    tab_id,
                    scan,
                    count,
                } => {
                    if let Some(tab) = self.scanning_tab(tab_id, scan) {
                        tab.scanned_count = count;
                    }
                }
                SearchMessage::SnapshotFinished {
                    tab_id,
                    scan,
                    entries,
                } => {
                    if let Some(tab) = self.scanning_tab(tab_id, scan) {
                        tab.snapshot = Arc::new(entries.into_iter().map(Arc::new).collect());
                        tab.is_scanning = false;
                        filter_req = Some(tab_id);
                    }
                }
                SearchMessage::SearchError {
                    tab_id,
                    scan,
                    error,
                } => {
                    if let Some(tab) = self.scanning_tab(tab_id, scan) {
                        tab.last_error = Some(error);
                        tab.is_scanning = false;
                    }
                }
            }

            if let Some(tab_id) = filter_req {
                self.request_filter(tab_id, ctx);
            }
        }

        while let Ok((tab_id, gen, results)) = self.filter_rx.try_recv() {
            let tab = self.tabs.iter_mut().find(|t| t.id == tab_id);
            // 番号はタブごとに数える（他のタブの絞り込みで、このタブの結果を捨てないように）
            if let Some(tab) = tab.filter(|t| t.filter_gen == gen) {
                tab.filtered_results = results;
                tab.selected_indices.clear();
                tab.last_selected = None;
            }
        }
    }

    fn request_filter(&mut self, tab_id: usize, ctx: &egui::Context) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return;
        };
        tab.filter_gen += 1;
        let (gen, view, snapshot) = (tab.filter_gen, tab.view.clone(), tab.snapshot.clone());
        let tx = self.filter_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let found = apply_view(&snapshot, &view);
            let _ = tx.send((tab_id, gen, found));
            ctx.request_repaint();
        });
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let Some(tab) = self.tabs.get(self.active_tab_idx) else {
            return Vec::new();
        };
        let mut indices: Vec<usize> = tab.selected_indices.iter().copied().collect();
        indices.sort_unstable();
        indices
            .into_iter()
            .filter_map(|idx| tab.filtered_results.get(idx))
            .map(|e| e.path.clone())
            .collect()
    }

    fn copy_selected(&self) {
        let paths = self.selected_paths();
        if !paths.is_empty() {
            drag_handler::copy_to_clipboard(paths);
        }
    }

    fn copy_selected_paths_text(&self, ctx: &egui::Context) {
        let paths = self.selected_paths();
        if !paths.is_empty() {
            ctx.copy_text(format_paths_for_copy(&paths, PathCopyKind::Full));
        }
    }

    fn open_selected(&mut self) {
        const MAX_OPEN: usize = 15;
        let paths = self.selected_paths();
        if paths.len() > MAX_OPEN {
            self.last_error = Some(format!("一度に開けるのは {} 件までです", MAX_OPEN));
            return;
        }
        for path in paths {
            self.report(file_ops::open_path(&path));
        }
    }

    fn report(&mut self, result: Result<(), String>) {
        if let Err(e) = result {
            self.last_error = Some(e);
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let Some(tab) = self.tabs.get_mut(self.active_tab_idx) else {
            return;
        };
        let len = tab.filtered_results.len();
        if len == 0 {
            return;
        }
        let next = match tab.last_selected.filter(|&i| i < len) {
            Some(cur) => (cur as isize + delta).clamp(0, (len - 1) as isize) as usize,
            None => {
                if delta >= 0 {
                    0
                } else {
                    len - 1
                }
            }
        };
        tab.selected_indices.clear();
        tab.selected_indices.insert(next);
        tab.last_selected = Some(next);
        self.scroll_to_row = Some(next);
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::T,
            ))
        }) {
            self.add_tab();
        }
        if ctx.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::W,
            ))
        }) {
            self.close_tab(self.active_tab_idx);
        }
        if ctx.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::F,
            ))
        }) {
            self.focus_search_input = true;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F5)) {
            self.rescan_tab(self.active_tab_idx, ctx);
        }

        // 上下矢印キーは検索入力中でもそのまま候補選択に使えるようにする
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
            self.move_selection(1);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
            self.move_selection(-1);
        }

        // 選択は検索語を変えると消えるため、入力欄にいても「↓ で選んで Enter」で開ける
        if !self.selected_paths().is_empty() {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
                self.open_selected();
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::Enter)) {
                if let Some(path) = self.selected_paths().into_iter().next() {
                    self.report(instance::open_in_filer(&path));
                }
            }
        }

        // 検索ボックス入力中はコピーを奪わない
        if !ctx.egui_wants_keyboard_input() {
            // Ctrl+C は Copy イベント、Ctrl+Shift+C は（egui-winit 0.38 以降）通常のキー入力として届く
            let (has_copy, shift_down) = ctx.input(|i| {
                (
                    i.events.iter().any(|e| {
                        matches!(e, egui::Event::Copy) || crate::shortcuts::is_ctrl_shift_c(e)
                    }),
                    i.modifiers.shift,
                )
            });
            if has_copy {
                if shift_down {
                    self.copy_selected_paths_text(ctx);
                } else {
                    self.copy_selected();
                }
            }
        }
    }

    fn show_tab_bar(&mut self, root: &mut egui::Ui) {
        egui::Panel::top("search_top").show(root, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let mut close_idx = None;
                for i in 0..self.tabs.len() {
                    let title = &self.tabs[i].title;
                    let resp = ui.selectable_label(self.active_tab_idx == i, title);
                    if resp.clicked() {
                        self.active_tab_idx = i;
                    }
                    if resp.middle_clicked() {
                        close_idx = Some(i);
                    }
                }
                if let Some(idx) = close_idx {
                    self.close_tab(idx);
                }
                if ui.button("+").on_hover_text("New Tab (Ctrl+T)").clicked() {
                    self.add_tab();
                }
            });
            ui.add_space(4.0);
        });
    }

    fn apply_actions(&mut self, ctx: &egui::Context, actions: ResultActions) {
        if actions.refilter {
            if let Some(id) = self.tabs.get(self.active_tab_idx).map(|t| t.id) {
                self.request_filter(id, ctx);
            }
        }
        if actions.rescan {
            self.rescan_tab(self.active_tab_idx, ctx);
        }
        if let Some(paths) = actions.drag {
            drag_handler::start_drag_out(paths, false);
        }
        if let Some(paths) = actions.copy_files {
            drag_handler::copy_to_clipboard(paths);
        }
        if let Some(paths) = actions.copy_text {
            ctx.copy_text(format_paths_for_copy(&paths, PathCopyKind::Full));
        }
        if let Some(path) = actions.open {
            self.report(file_ops::open_path(&path));
        }
        if let Some(path) = actions.reveal {
            file_ops::reveal_path(&path);
        }
        if let Some(path) = actions.open_in_filer {
            self.report(instance::open_in_filer(&path));
        }
    }
}

impl eframe::App for SearchApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        drag_handler::inject_pending_pointer_release(ctx, raw_input);
    }

    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        self.handle_messages(ctx);
        self.handle_shortcuts(ctx);
        self.show_tab_bar(root);

        let mut actions = ResultActions::default();
        egui::CentralPanel::default().show(root, |ui| {
            let Some(tab) = self.tabs.get_mut(self.active_tab_idx) else {
                return;
            };
            show_query_bar(ui, tab, &mut self.focus_search_input, &mut actions);
            show_status_line(ui, tab, &mut self.last_error, &mut actions);
            ui.separator();
            show_results(ui, tab, self.scroll_to_row.take(), &mut actions);
        });
        self.apply_actions(ctx, actions);

        // スキャン中は進捗表示のため定期的に再描画する（毎フレームの空回しで CPU を食わないよう間隔を空ける）
        if self.tabs.iter().any(|t| t.is_scanning) {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

fn show_query_bar(
    ui: &mut egui::Ui,
    tab: &mut SearchTab,
    focus: &mut bool,
    actions: &mut ResultActions,
) {
    ui.horizontal(|ui| {
        ui.label("🔍");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for (kind, label) in [
                (KindFilter::Folders, "フォルダ"),
                (KindFilter::Files, "ファイル"),
                (KindFilter::All, "すべて"),
            ] {
                actions.refilter |= ui
                    .selectable_value(&mut tab.view.kind, kind, label)
                    .changed();
            }
            let resp = ui.add(
                egui::TextEdit::singleline(&mut tab.view.query).desired_width(ui.available_width()),
            );
            if std::mem::take(focus) {
                resp.request_focus();
            }
            actions.refilter |= resp.changed();
        });
    });
}

fn show_status_line(
    ui: &mut egui::Ui,
    tab: &SearchTab,
    app_error: &mut Option<String>,
    actions: &mut ResultActions,
) {
    ui.horizontal(|ui| {
        if tab.is_scanning {
            ui.spinner();
            ui.weak(format!("スキャン中... {} 件", tab.scanned_count));
        } else {
            ui.weak(format!("全 {} 件", tab.snapshot.len()));
            actions.rescan |= ui
                .small_button("🔄")
                .on_hover_text("フォルダを再スキャン (F5)")
                .clicked();
        }
        ui.separator();
        ui.label(format!("該当 {} 件", tab.filtered_results.len()));
        if let Some(err) = &tab.last_error {
            ui.separator();
            ui.label(egui::RichText::new(err).color(egui::Color32::LIGHT_RED));
        }
        if let Some(err) = app_error.clone() {
            ui.separator();
            ui.label(egui::RichText::new(err).color(egui::Color32::LIGHT_RED));
            if ui.small_button("閉じる").clicked() {
                *app_error = None;
            }
        }
    });
}

/// 結果一覧の列の左端と幅
struct Columns {
    name: egui::Rangef,
    folder: egui::Rangef,
    size: egui::Rangef,
    date: egui::Rangef,
}

impl Columns {
    fn new(rect: egui::Rect) -> Self {
        const SIZE_W: f32 = 80.0;
        const DATE_W: f32 = 120.0;
        const GAP: f32 = 8.0;
        let left = rect.left() + 4.0;
        // 右端はスクロールバーと重ならないよう空ける
        let right = rect.right() - 12.0;
        let date = right - DATE_W;
        let size = date - GAP - SIZE_W;
        let folder = left + ((size - left) * 0.45).max(60.0);
        Self {
            name: egui::Rangef::new(left, folder - GAP),
            folder: egui::Rangef::new(folder, size - GAP),
            size: egui::Rangef::new(size, size + SIZE_W),
            date: egui::Rangef::new(date, right),
        }
    }
}

fn cell(ui: &mut egui::Ui, x: egui::Rangef, y: egui::Rangef, text: egui::RichText) {
    if x.span() <= 0.0 {
        return;
    }
    let rect = egui::Rect::from_x_y_ranges(x, y);
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| ui.add(egui::Label::new(text).truncate().selectable(false)),
    );
}

/// 見出し。クリックで 昇順 → 降順 → 見つかった順 と切り替わる
fn show_header(ui: &mut egui::Ui, tab: &mut SearchTab, actions: &mut ResultActions) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), ROW_HEIGHT),
        egui::Sense::hover(),
    );
    let cols = Columns::new(rect);
    for (key, label, x) in [
        (SortKey::Name, "名前", cols.name),
        (SortKey::Folder, "場所", cols.folder),
        (SortKey::Size, "サイズ", cols.size),
        (SortKey::Date, "更新日時", cols.date),
    ] {
        let mark = match tab.view.sort {
            Some((k, false)) if k == key => " ▲",
            Some((k, true)) if k == key => " ▼",
            _ => "",
        };
        let area = egui::Rect::from_x_y_ranges(x, rect.y_range());
        let resp = ui.interact(
            area,
            ui.scope_id().with(("sort", label)),
            egui::Sense::click(),
        );
        let mut text = egui::RichText::new(format!("{}{}", label, mark)).strong();
        if resp.hovered() {
            text = text.underline();
        }
        cell(ui, x, rect.y_range(), text);
        if resp.clicked() {
            tab.view.sort = match tab.view.sort {
                Some((k, false)) if k == key => Some((key, true)),
                Some((k, true)) if k == key => None,
                _ => Some((key, false)),
            };
            actions.refilter = true;
        }
    }
}

fn show_results(
    ui: &mut egui::Ui,
    tab: &mut SearchTab,
    scroll_to: Option<usize>,
    actions: &mut ResultActions,
) {
    show_header(ui, tab, actions);

    // 仮想スクロール＋キーボード追従
    let scroll_id_src = ("search_results", tab.id);
    let mut scroll_area = egui::ScrollArea::vertical()
        .id_salt(scroll_id_src)
        .auto_shrink([false; 2]);
    if let Some(target_row) = scroll_to {
        let scroll_id = ui.make_persistent_id(scroll_id_src);
        let cur_y = egui::scroll_area::State::load(ui.ctx(), scroll_id)
            .map_or(0.0, |s| s.clamped_offset().y);
        let row_pitch = ROW_HEIGHT + ui.spacing().item_spacing.y;
        if let Some(y) =
            compute_row_scroll_offset(cur_y, ui.available_height(), target_row, row_pitch)
        {
            scroll_area = scroll_area.vertical_scroll_offset(y);
        }
    }
    scroll_area.show_rows(ui, ROW_HEIGHT, tab.filtered_results.len(), |ui, rows| {
        ui.set_width(ui.available_width());
        for idx in rows {
            if let Some(entry) = tab.filtered_results.get(idx).cloned() {
                ui.push_id(idx, |ui| show_result_row(ui, tab, idx, &entry, actions));
            }
        }
    });
}

fn format_mtime(mtime: i64) -> String {
    chrono::DateTime::from_timestamp(mtime, 0)
        .filter(|_| mtime > 0)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y/%m/%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn show_result_row(
    ui: &mut egui::Ui,
    tab: &mut SearchTab,
    idx: usize,
    entry: &SearchEntry,
    actions: &mut ResultActions,
) {
    let is_selected = tab.selected_indices.contains(&idx);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), ROW_HEIGHT),
        egui::Sense::click_and_drag(),
    );
    let visuals = ui.visuals();
    let text_color = if is_selected {
        egui::Color32::WHITE
    } else {
        visuals.text_color()
    };
    if is_selected {
        ui.painter()
            .rect_filled(rect, 2.0_f32, visuals.selection.bg_fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, 2.0_f32, visuals.widgets.hovered.bg_fill);
    }

    let cols = Columns::new(rect);
    let y = rect.y_range();
    let icon = if entry.is_dir { "📁" } else { "📄" };
    cell(
        ui,
        cols.name,
        y,
        egui::RichText::new(format!("{} {}", icon, entry.name)).color(text_color),
    );
    // 全行に共通する検索元の部分は省く（フルパスはツールチップで見られる）
    let parent = entry.path.parent().unwrap_or(&entry.path);
    let folder = parent
        .strip_prefix(&tab.root_path)
        .unwrap_or(parent)
        .to_string_lossy();
    cell(ui, cols.folder, y, egui::RichText::new(folder).weak());
    if !entry.is_dir {
        cell(
            ui,
            cols.size,
            y,
            egui::RichText::new(format_size(entry.size)).weak(),
        );
    }
    cell(
        ui,
        cols.date,
        y,
        egui::RichText::new(format_mtime(entry.mtime)).weak(),
    );

    let response = response.on_hover_text(entry.path.to_string_lossy());
    if response.clicked() {
        select_row(tab, idx, ui.input(|i| i.modifiers));
    }
    if response.double_clicked() {
        actions.open = Some(entry.path.clone());
    }
    if response.drag_started() {
        actions.drag = Some(paths_including(tab, idx));
    }
    response.context_menu(|ui| {
        let mut picked = true;
        if ui.button("🚀 開く (Enter)").clicked() {
            actions.open = Some(entry.path.clone());
        } else if ui.button("📂 ChainFlow-R で開く (Ctrl+Enter)").clicked() {
            actions.open_in_filer = Some(entry.path.clone());
        } else if ui.button("🔍 エクスプローラーで表示").clicked() {
            actions.reveal = Some(entry.path.clone());
        } else if ui.button("📋 コピー (Ctrl+C)").clicked() {
            actions.copy_files = Some(paths_including(tab, idx));
        } else if ui.button("📝 フルパスをコピー (Ctrl+Shift+C)").clicked() {
            actions.copy_text = Some(paths_including(tab, idx));
        } else {
            picked = false;
        }
        if picked {
            ui.close();
        }
    });
}

fn select_row(tab: &mut SearchTab, idx: usize, modifiers: egui::Modifiers) {
    if modifiers.command {
        if !tab.selected_indices.remove(&idx) {
            tab.selected_indices.insert(idx);
        }
        tab.last_selected = Some(idx);
    } else if modifiers.shift {
        let from = tab.last_selected.unwrap_or(idx);
        tab.selected_indices.extend(from.min(idx)..=from.max(idx));
    } else {
        tab.selected_indices.clear();
        tab.selected_indices.insert(idx);
        tab.last_selected = Some(idx);
    }
}

/// 操作の対象：`idx` が選択に含まれていれば選択全体、そうでなければ `idx` だけを選び直す
fn paths_including(tab: &mut SearchTab, idx: usize) -> Vec<PathBuf> {
    if !tab.selected_indices.contains(&idx) {
        tab.selected_indices.clear();
        tab.selected_indices.insert(idx);
        tab.last_selected = Some(idx);
    }
    let mut indices: Vec<usize> = tab.selected_indices.iter().copied().collect();
    indices.sort_unstable();
    indices
        .into_iter()
        .filter_map(|i| tab.filtered_results.get(i))
        .map(|e| e.path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_tab() -> SearchTab {
        let mut tab = SearchTab::new(1, PathBuf::from(r"C:\root"));
        tab.is_scanning = false;
        tab.filtered_results = ["a.txt", "b.txt"]
            .iter()
            .map(|name| {
                Arc::new(SearchEntry {
                    name: name.to_string(),
                    path: tab.root_path.join(name),
                    is_dir: false,
                    size: 1,
                    mtime: 1,
                    norm_name: name.to_string(),
                })
            })
            .collect();
        tab
    }

    /// ウィンドウなしで画面を描き、`pos` をクリックした結果の要求を返す
    fn click(
        ctx: &egui::Context,
        tab: &mut SearchTab,
        pos: egui::Pos2,
        button: egui::PointerButton,
    ) -> ResultActions {
        let mut actions = ResultActions::default();
        let press = |pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let frames = [
            vec![egui::Event::PointerMoved(pos)],
            vec![press(true)],
            vec![press(false)],
            vec![],
        ];
        for events in frames {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 400.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                show_query_bar(ui, tab, &mut false, &mut actions);
                show_results(ui, tab, None, &mut actions);
            });
            output.textures_delta.clear();
        }
        actions
    }

    #[test]
    fn header_click_cycles_sort_and_rows_are_selectable() {
        let ctx = egui::Context::default();
        let mut tab = test_tab();
        let left = egui::PointerButton::Primary;
        let (mut header_y, mut row_y) = (None, None);
        // 見出しと先頭行の高さはフォントに依存するため、上から探す
        for y in (30..120).step_by(4) {
            let pos = egui::pos2(20.0, y as f32);
            if click(&ctx, &mut tab, pos, left).refilter {
                header_y.get_or_insert(pos.y);
                tab.view.sort = None;
            } else if tab.selected_indices.contains(&0) {
                row_y.get_or_insert(pos.y);
            }
        }
        let header = egui::pos2(20.0, header_y.expect("header"));
        let row = egui::pos2(20.0, row_y.expect("first row"));

        for expected in [
            Some((SortKey::Name, false)),
            Some((SortKey::Name, true)),
            None,
        ] {
            assert!(click(&ctx, &mut tab, header, left).refilter);
            assert_eq!(tab.view.sort, expected);
        }

        tab.selected_indices.clear();
        click(&ctx, &mut tab, row, left);
        assert_eq!(tab.selected_indices.iter().collect::<Vec<_>>(), [&0]);

        // 右端の「フォルダ」ボタン
        let kind = egui::pos2(880.0, 12.0);
        assert!(click(&ctx, &mut tab, kind, left).refilter);
        assert_eq!(tab.view.kind, KindFilter::Folders);
    }
}
