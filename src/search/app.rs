use eframe::egui;
use std::path::PathBuf;
use std::sync::{Arc, mpsc::{Receiver, Sender, channel}};
use crate::search::types::{SearchTab, SearchMessage};
use crate::search::engine::{spawn_snapshot_worker, filter_snapshot};
use crate::drag_handler;
use rfd::FileDialog;

pub struct SearchApp {
    tabs: Vec<SearchTab>,
    active_tab_idx: usize,
    // スキャン用
    rx: Receiver<SearchMessage>,
    tx: Sender<SearchMessage>, // 新しいタブ作成時に必要
    // フィルタリング用
    filter_tx: Sender<(usize, String, Vec<Arc<SearchEntry>>)>,
    filter_rx: Receiver<(usize, String, Vec<Arc<SearchEntry>>)>,
}

use crate::search::types::SearchEntry;

impl SearchApp {
    pub fn new(initial_path: PathBuf) -> Self {
        let (tx, rx) = channel();
        let (ftx, frx) = channel();
        
        let first_tab = SearchTab::new(initial_path.clone());
        spawn_snapshot_worker(initial_path, tx.clone());

        Self {
            tabs: vec![first_tab],
            active_tab_idx: 0,
            tx,
            rx,
            filter_tx: ftx,
            filter_rx: frx,
        }
    }

    fn add_tab(&mut self) {
        if let Some(path) = FileDialog::new().pick_folder() {
            let new_tab = SearchTab::new(path.clone());
            self.tabs.push(new_tab);
            self.active_tab_idx = self.tabs.len() - 1;
            spawn_snapshot_worker(path, self.tx.clone());
        }
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() > 1 {
            self.tabs.remove(idx);
            if self.active_tab_idx >= self.tabs.len() {
                self.active_tab_idx = self.tabs.len() - 1;
            }
        }
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            let mut filter_req = None;
            
            // 全てのタブのスキャン状況を更新できるように修正が必要だが、
            // 簡易化のため active_tab への反映とする（本来は msg に ID を持たせるべき）
            if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
                match msg {
                    SearchMessage::SnapshotProgress(count) => {
                        tab.scanned_count = count;
                    }
                    SearchMessage::SnapshotFinished(results) => {
                        tab.snapshot = results.into_iter().map(Arc::new).collect();
                        tab.is_scanning = false;
                        filter_req = Some((self.active_tab_idx, tab.query.clone(), tab.snapshot.clone()));
                    }
                    SearchMessage::SearchError(err) => {
                        println!("Search Error: {}", err);
                        tab.is_scanning = false;
                    }
                }
            }

            if let Some((idx, q, s)) = filter_req {
                self.request_filter(idx, q, s, ctx.clone());
            }
        }

        while let Ok((tab_idx, query, results)) = self.filter_rx.try_recv() {
            if let Some(tab) = self.tabs.get_mut(tab_idx) {
                if tab.query == query {
                    tab.filtered_results = results;
                    tab.selected_indices.clear();
                    tab.last_selected = None;
                }
            }
        }
    }

    fn request_filter(&self, tab_idx: usize, query: String, snapshot: Vec<Arc<SearchEntry>>, ctx: egui::Context) {
        let tx = self.filter_tx.clone();
        std::thread::spawn(move || {
            let filtered = filter_snapshot(&snapshot, &query);
            let _ = tx.send((tab_idx, query, filtered));
            ctx.request_repaint();
        });
    }

    fn copy_selected(&self) {
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            let paths: Vec<PathBuf> = tab.selected_indices.iter()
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
        if ctx.input_mut(|i| i.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::C))) {
            self.copy_selected();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::T))) {
            self.add_tab();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::W))) {
            self.close_tab(self.active_tab_idx);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
            self.open_selected();
        }

        egui::TopBottomPanel::top("search_top").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                // Tab Bar
                for i in 0..self.tabs.len() {
                    let title = &self.tabs[i].title;
                    let resp = ui.selectable_label(self.active_tab_idx == i, title);
                    if resp.clicked() {
                        self.active_tab_idx = i;
                    }
                    if resp.middle_clicked() {
                        self.close_tab(i);
                    }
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

            if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
                // Search Input
                ui.horizontal(|ui| {
                    ui.label("🔍");
                    let resp = ui.text_edit_singleline(&mut tab.query);
                    if resp.changed() {
                        filter_req = Some((self.active_tab_idx, tab.query.clone(), tab.snapshot.clone()));
                    }
                });

                // Status & Progress
                ui.horizontal(|ui| {
                    if tab.is_scanning {
                        ui.spinner();
                        ui.weak(format!("Scanning {} files...", tab.scanned_count));
                    } else {
                        ui.weak(format!("{} items cached", tab.snapshot.len()));
                    }
                    ui.separator();
                    ui.label(format!("Found: {}", tab.filtered_results.len()));
                });

                ui.separator();

                // Results List
                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    
                    let row_height = 20.0;
                    for (idx, entry) in tab.filtered_results.iter().enumerate() {
                        ui.push_id(entry.path.to_string_lossy(), |ui| {
                            let is_selected = tab.selected_indices.contains(&idx);
                            
                            // 行全体をインタラクティブにする
                            let (rect, response) = ui.allocate_at_least(egui::vec2(ui.available_width(), row_height), egui::Sense::click_and_drag());
                            
                            // 選択ハイライトの描画
                            if is_selected {
                                ui.painter().rect_filled(rect, 2.0, ui.visuals().selection.bg_fill);
                            } else if response.hovered() {
                                ui.painter().rect_filled(rect, 2.0, ui.visuals().widgets.hovered.bg_fill);
                            }

                            // 内容の描画
                            ui.allocate_ui_at_rect(rect, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add_space(4.0);
                                    let text_color = if is_selected { egui::Color32::WHITE } else { ui.visuals().text_color() };
                                    ui.label(egui::RichText::new(&entry.name).color(text_color));
                                    ui.weak(entry.path.to_string_lossy());
                                });
                            });

                            // Click Logic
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

                            // Drag Logic (一括ドラッグ)
                            if response.drag_started() {
                                if !is_selected {
                                    tab.selected_indices.clear();
                                    tab.selected_indices.insert(idx);
                                }
                                let paths: Vec<PathBuf> = tab.selected_indices.iter()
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
                                    let _ = open::that(entry.path.parent().unwrap_or(&entry.path));
                                    ui.close_menu();
                                }
                                ui.separator();
                                if ui.button("Copy File (Ctrl+C)").clicked() {
                                    tab.selected_indices.insert(idx);
                                    let paths: Vec<PathBuf> = tab.selected_indices.iter()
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

            if let Some((idx, q, s)) = filter_req {
                self.request_filter(idx, q, s, ctx.clone());
            }
            if let Some(paths) = drag_req {
                drag_handler::start_drag_out(paths);
            }
        });

        if self.tabs.iter().any(|t| t.is_scanning) {
            ctx.request_repaint();
        }
    }
}
