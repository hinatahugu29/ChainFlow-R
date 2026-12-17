use eframe::egui;
use rfd::FileDialog;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use crate::drag_handler;
use crate::search::engine::{filter_snapshot, spawn_snapshot_worker};
use crate::search::types::{SearchEntry, SearchMessage, SearchTab};

pub struct SearchApp {
    tabs: Vec<SearchTab>,
    active_tab_idx: usize,
    next_tab_id: usize,
    rx: Receiver<SearchMessage>,
    tx: Sender<SearchMessage>,
    filter_tx: Sender<(usize, String, Vec<Arc<SearchEntry>>)>,
    filter_rx: Receiver<(usize, String, Vec<Arc<SearchEntry>>)>,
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

        while let Ok((tab_id, query, results)) = self.filter_rx.try_recv() {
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
        &self,
        tab_id: usize,
        query: String,
        snapshot: Arc<Vec<Arc<SearchEntry>>>,
        ctx: egui::Context,
    ) {
        let tx = self.filter_tx.clone();
        std::thread::spawn(move || {
            let filtered = filter_snapshot(&snapshot, &query);
            let _ = tx.send((tab_id, query, filtered));
            ctx.request_repaint();
        });
    }

    fn copy_selected(&self) {
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            let paths: Vec<PathBuf> = tab
                .selected_indices
                .iter()
                .filter_map(|&idx| tab.filtered_results.get(idx))
                .map(|e| e.path.clone())
                .collect();

            if !paths.is_empty() {
                drag_handler::copy_to_clipboard(paths);
            }
        }
    }

    fn open_selected(&self) {
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            for &idx in &tab.selected_indices {
                if let Some(entry) = tab.filtered_results.get(idx) {
                    let _ = open::that(&entry.path);
                }
            }
        }
    }
}

impl eframe::App for SearchApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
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
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F5)) {
            self.rescan_tab(self.active_tab_idx, ctx);
        }

        // 検索ボックス入力中はコピーや Enter 実行を奪わない
        if !ctx.wants_keyboard_input() {
            if ctx.input_mut(|i| {
                i.consume_shortcut(&egui::KeyboardShortcut::new(
                    egui::Modifiers::COMMAND,
                    egui::Key::C,
                ))
            }) {
                self.copy_selected();
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
                self.open_selected();
            }
        }

        egui::TopBottomPanel::top("search_top").show(ctx, |ui| {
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

        egui::CentralPanel::default().show(ctx, |ui| {
            let mut filter_req = None;
            let mut drag_req = None;
            let mut rescan_req = false;

            if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
                let tab_id = tab.id;

                // Search Input
                ui.horizontal(|ui| {
                    ui.label("🔍");
                    let resp = ui.text_edit_singleline(&mut tab.query);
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

                // Results List（仮想スクロール対応）
                let row_height = 20.0;
                let total_rows = tab.filtered_results.len();
                egui::ScrollArea::vertical()
                    .auto_shrink([false; 2])
                    .show_rows(ui, row_height, total_rows, |ui, row_range| {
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

                                ui.allocate_ui_at_rect(rect, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.add_space(4.0);
                                        let text_color = if is_selected {
                                            egui::Color32::WHITE
                                        } else {
                                            ui.visuals().text_color()
                                        };
                                        ui.label(
                                            egui::RichText::new(&entry.name).color(text_color),
                                        );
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
                                    let _ = open::that(&entry.path);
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
                                    if ui.button("Open (Enter)").clicked() {
                                        let _ = open::that(&entry.path);
                                        ui.close_menu();
                                    }
                                    if ui.button("Reveal in Explorer").clicked() {
                                        let _ = open::that(
                                            entry.path.parent().unwrap_or(&entry.path),
                                        );
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                    if ui.button("Copy File (Ctrl+C)").clicked() {
                                        tab.selected_indices.insert(idx);
                                        let paths: Vec<PathBuf> = tab
                                            .selected_indices
                                            .iter()
                                            .filter_map(|&i| tab.filtered_results.get(i))
                                            .map(|e| e.path.clone())
                                            .collect();
                                        drag_handler::copy_to_clipboard(paths);
                                        ui.close_menu();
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
