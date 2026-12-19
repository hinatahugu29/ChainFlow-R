use eframe::egui;
use rfd::FileDialog;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use crate::drag_handler;
use crate::search::engine::{filter_snapshot, spawn_snapshot_worker};
use crate::search::types::{SearchEntry, SearchMessage, SearchTab};
use crate::shortcuts::{format_paths_for_copy, PathCopyKind};
use crate::ui::lane_view::compute_row_scroll_offset;

type FilterResultMsg = (usize, u64, String, Vec<Arc<SearchEntry>>);

pub struct SearchApp {
    tabs: Vec<SearchTab>,
    active_tab_idx: usize,
    next_tab_id: usize,
    rx: Receiver<SearchMessage>,
    tx: Sender<SearchMessage>,
    filter_tx: Sender<FilterResultMsg>,
    filter_rx: Receiver<FilterResultMsg>,
    filter_gen: u64,
    focus_search_input: bool,
    scroll_to_row: Option<usize>,
}

impl SearchApp {
    pub fn new(initial_path: PathBuf) -> Self {
        let (tx, rx) = channel();
        let (ftx, frx) = channel();

        let first_id = 0;
        let first_tab = SearchTab::new(first_id, initial_path.clone());
        spawn_snapshot_worker(
            first_id,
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
            filter_gen: 0,
            focus_search_input: true,
            scroll_to_row: None,
        }
    }

    fn add_tab(&mut self) {
        if let Some(path) = FileDialog::new().pick_folder() {
            let tab_id = self.next_tab_id;
            self.next_tab_id += 1;
            let new_tab = SearchTab::new(tab_id, path.clone());
            let cancel = new_tab.cancel.clone();
            self.tabs.push(new_tab);
            self.active_tab_idx = self.tabs.len() - 1;
            self.focus_search_input = true;
            spawn_snapshot_worker(tab_id, path, self.tx.clone(), cancel, None);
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
        tab.is_scanning = true;
        tab.scanned_count = 0;
        tab.last_error = None;
        spawn_snapshot_worker(
            tab.id,
            tab.root_path.clone(),
            self.tx.clone(),
            tab.cancel.clone(),
            Some(ctx.clone()),
        );
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            let mut filter_req = None;

            match msg {
                SearchMessage::SnapshotProgress { tab_id, count } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.scanned_count = count;
                    }
                }
                SearchMessage::SnapshotFinished { tab_id, entries } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.snapshot = Arc::new(entries.into_iter().map(Arc::new).collect());
                        tab.is_scanning = false;
                        filter_req = Some((tab_id, tab.query.clone(), tab.snapshot.clone()));
                    }
                }
                SearchMessage::SearchError { tab_id, error } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.last_error = Some(error);
                        tab.is_scanning = false;
                    }
                }
            }

            if let Some((tab_id, q, s)) = filter_req {
                self.request_filter(tab_id, q, s, ctx.clone());
            }
        }

        while let Ok((tab_id, gen, query, results)) = self.filter_rx.try_recv() {
            if gen < self.filter_gen {
                continue;
            }
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                if tab.query == query {
                    tab.filtered_results = results;
                    tab.selected_indices.clear();
                    tab.last_selected = None;
                }
            }
        }
    }

    fn request_filter(
        &mut self,
        tab_id: usize,
        query: String,
        snapshot: Arc<Vec<Arc<SearchEntry>>>,
        ctx: egui::Context,
    ) {
        self.filter_gen = self.filter_gen.wrapping_add(1);
        let gen = self.filter_gen;
        let tx = self.filter_tx.clone();
        std::thread::spawn(move || {
            let filtered = filter_snapshot(&snapshot, &query);
            let _ = tx.send((tab_id, gen, query, filtered));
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

    fn open_selected(&self) {
        for path in self.selected_paths() {
            let _ = crate::file_ops::open_path(&path);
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
}

impl eframe::App for SearchApp {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        self.handle_messages(ctx);

        // --- Shortcuts ---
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

        // 検索ボックス入力中はコピーや Enter 実行を奪わない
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
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
                self.open_selected();
            }
        }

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

        egui::CentralPanel::default().show(root, |ui| {
            let mut filter_req = None;
            let mut drag_req = None;
            let mut rescan_req = false;

            if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
                let tab_id = tab.id;

                // Search Input
                ui.horizontal(|ui| {
                    ui.label("🔍");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut tab.query)
                            .desired_width(ui.available_width()),
                    );
                    if self.focus_search_input {
                        resp.request_focus();
                        self.focus_search_input = false;
                    }
                    if resp.changed() {
                        filter_req = Some((tab_id, tab.query.clone(), tab.snapshot.clone()));
                    }
                });

                // Status & Progress
                ui.horizontal(|ui| {
                    if tab.is_scanning {
                        ui.spinner();
                        ui.weak(format!("Scanning {} files...", tab.scanned_count));
                    } else {
                        ui.weak(format!("{} items cached", tab.snapshot.len()));
                        if ui
                            .small_button("🔄")
                            .on_hover_text("フォルダを再スキャン (F5)")
                            .clicked()
                        {
                            rescan_req = true;
                        }
                    }
                    ui.separator();
                    ui.label(format!("Found: {}", tab.filtered_results.len()));
                    if let Some(err) = &tab.last_error {
                        ui.separator();
                        ui.label(egui::RichText::new(err).color(egui::Color32::LIGHT_RED));
                    }
                });

                ui.separator();

                // Results List（仮想スクロール＋キーボード追従対応）
                let row_height = 20.0;
                let total_rows = tab.filtered_results.len();
                let scroll_id_src = ("search_results", tab_id);
                let mut scroll_area = egui::ScrollArea::vertical()
                    .id_salt(scroll_id_src)
                    .auto_shrink([false; 2]);
                if let Some(target_row) = self.scroll_to_row.take() {
                    let scroll_id = ui.make_persistent_id(scroll_id_src);
                    let cur_y = egui::scroll_area::State::load(ctx, scroll_id)
                        .map_or(0.0, |s| s.clamped_offset().y);
                    let row_pitch = row_height + ui.spacing().item_spacing.y;
                    let viewport_h = ui.available_height();
                    if let Some(new_y) =
                        compute_row_scroll_offset(cur_y, viewport_h, target_row, row_pitch)
                    {
                        scroll_area = scroll_area.vertical_scroll_offset(new_y);
                    }
                }

                scroll_area.show_rows(ui, row_height, total_rows, |ui, row_range| {
                    ui.set_width(ui.available_width());

                    for idx in row_range {
                        let Some(entry) = tab.filtered_results.get(idx).cloned() else {
                            continue;
                        };
                        ui.push_id(idx, |ui| {
                            let is_selected = tab.selected_indices.contains(&idx);

                            let (rect, response) = ui.allocate_at_least(
                                egui::vec2(ui.available_width(), row_height),
                                egui::Sense::click_and_drag(),
                            );

                            if is_selected {
                                ui.painter().rect_filled(
                                    rect,
                                    2.0_f32,
                                    ui.visuals().selection.bg_fill,
                                );
                            } else if response.hovered() {
                                ui.painter().rect_filled(
                                    rect,
                                    2.0_f32,
                                    ui.visuals().widgets.hovered.bg_fill,
                                );
                            }

                            ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                                ui.horizontal(|ui| {
                                    ui.add_space(4.0);
                                    let text_color = if is_selected {
                                        egui::Color32::WHITE
                                    } else {
                                        ui.visuals().text_color()
                                    };
                                    ui.label(egui::RichText::new(&entry.name).color(text_color));
                                    ui.weak(entry.path.to_string_lossy());
                                });
                            });

                            if response.clicked() {
                                let modifiers = ui.input(|i| i.modifiers);
                                if modifiers.command {
                                    if !tab.selected_indices.remove(&idx) {
                                        tab.selected_indices.insert(idx);
                                    }
                                    tab.last_selected = Some(idx);
                                } else if modifiers.shift {
                                    if let Some(last) = tab.last_selected {
                                        let start = last.min(idx);
                                        let end = last.max(idx);
                                        for i in start..=end {
                                            tab.selected_indices.insert(i);
                                        }
                                    } else {
                                        tab.selected_indices.insert(idx);
                                    }
                                } else {
                                    tab.selected_indices.clear();
                                    tab.selected_indices.insert(idx);
                                    tab.last_selected = Some(idx);
                                }
                            }

                            if response.double_clicked() {
                                let _ = crate::file_ops::open_path(&entry.path);
                            }

                            if response.drag_started() {
                                if !is_selected {
                                    tab.selected_indices.clear();
                                    tab.selected_indices.insert(idx);
                                }
                                let paths: Vec<PathBuf> = tab
                                    .selected_indices
                                    .iter()
                                    .filter_map(|&i| tab.filtered_results.get(i))
                                    .map(|e| e.path.clone())
                                    .collect();
                                drag_req = Some(paths);
                            }

                            response.context_menu(|ui| {
                                if ui.button("🚀 開く (Enter)").clicked() {
                                    let _ = crate::file_ops::open_path(&entry.path);
                                    ui.close();
                                }
                                if ui.button("🔍 エクスプローラーで表示").clicked() {
                                    crate::file_ops::reveal_path(&entry.path);
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("📋 ファイルをコピー (Ctrl+C)").clicked() {
                                    tab.selected_indices.insert(idx);
                                    let paths: Vec<PathBuf> = tab
                                        .selected_indices
                                        .iter()
                                        .filter_map(|&i| tab.filtered_results.get(i))
                                        .map(|e| e.path.clone())
                                        .collect();
                                    drag_handler::copy_to_clipboard(paths);
                                    ui.close();
                                }
                                if ui.button("📝 フルパスをコピー (Ctrl+Shift+C)").clicked()
                                {
                                    tab.selected_indices.insert(idx);
                                    let mut indices: Vec<usize> =
                                        tab.selected_indices.iter().copied().collect();
                                    indices.sort_unstable();
                                    let paths: Vec<PathBuf> = indices
                                        .into_iter()
                                        .filter_map(|i| tab.filtered_results.get(i))
                                        .map(|e| e.path.clone())
                                        .collect();
                                    ctx.copy_text(format_paths_for_copy(
                                        &paths,
                                        PathCopyKind::Full,
                                    ));
                                    ui.close();
                                }
                            });
                        });
                    }
                });
            }

            if let Some((tab_id, q, s)) = filter_req {
                self.request_filter(tab_id, q, s, ctx.clone());
            }
            if let Some(paths) = drag_req {
                drag_handler::start_drag_out(paths, false);
            }
            if rescan_req {
                self.rescan_tab(self.active_tab_idx, ctx);
            }
        });

        // スキャン中は進捗表示のため定期的に再描画する（毎フレームの空回しで CPU を食わないよう間隔を空ける）
        if self.tabs.iter().any(|t| t.is_scanning) {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}
