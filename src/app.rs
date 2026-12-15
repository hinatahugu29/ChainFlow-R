use eframe::egui;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use tokio::runtime::Runtime;
use chrono::{DateTime, Local};

use crate::types::{AppMessage, DirEntry, FileTheme, QuickAccessConfig, QuickAccessItem, SortMode, FilterMode, ViewMode, AppSession, TabSession, LaneSession, ColumnSession, Clipboard, ClipboardAction};
use crate::lane::{Lane, Column, Section};
use crate::drag_handler;

enum FileOpAction {
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
    Paste(PathBuf),
    Rename(PathBuf, String),
    DeleteFromDisk,
    MoveTo(Vec<PathBuf>, PathBuf),
    CopyTo(Vec<PathBuf>, PathBuf),
    Open(PathBuf),
    Reveal(PathBuf),
}

/// 1つの作業スペース（タブ）を表す構造体
pub struct Tab {
    pub name: String,
    pub lanes: Vec<Lane>,
    pub scroll_offset: f32,
    pub last_active_lane_idx: usize,
}

impl Tab {
    pub fn new(name: String, root_path: PathBuf, next_id: &mut usize) -> Self {
        let lane_id = *next_id;
        *next_id += 1;
        let mut lane = Lane::new(lane_id, root_path.clone());
        lane.columns.push(Column::new(vec![Section { path: root_path.clone(), entries: Vec::new(), is_loading: true }]));
        lane.selected_paths.push(HashSet::new());
        
        Self {
            name,
            lanes: vec![lane],
            scroll_offset: 0.0,
            last_active_lane_idx: 0,
        }
    }

    pub fn update_name(&mut self) {
        if let Some(lane) = self.lanes.get(self.last_active_lane_idx) {
            let root_name = PathBuf::from(&lane.path_input)
                .file_name().and_then(|n| n.to_str()).unwrap_or("/").to_string();
            let tip_name = lane.columns.last()
                .and_then(|col| col.sections.first())
                .and_then(|sec| sec.path.file_name()).and_then(|n| n.to_str())
                .unwrap_or(&root_name).to_string();
            self.name = if root_name == tip_name { root_name } else { format!("{} > {}", root_name, tip_name) };
        }
    }
}

#[derive(PartialEq, Clone)]
pub enum PaletteMode {
    Command,
    InputFileName { is_dir: bool, parent_path: PathBuf },
    Search,
}

pub struct FilerApp {
    pub tabs: Vec<Tab>,
    pub active_tab_idx: usize,
    pub next_lane_id: usize,
    pub rt: Runtime,
    pub tx: Sender<AppMessage>,
    pub rx: Receiver<AppMessage>,
    pub hovered_lane_idx: Option<usize>,
    pub hovered_col_idx: Option<usize>,
    pub active_lane_idx: Option<usize>,
    pub active_col_idx: Option<usize>,
    pub theme: FileTheme,
    pub quick_access: QuickAccessConfig,
    pub drives: Vec<PathBuf>,
    pub standard_folders: Vec<QuickAccessItem>,
    // ドラッグ＆ドロップ関連
    pub dragging_paths: Option<Vec<PathBuf>>,         // ファイルリストからドラッグ中のパス一覧
    pub fav_drag_idx: Option<usize>,                 // お気に入り内並び替え中のインデックス
    pub fav_drop_target_idx: Option<usize>,          // ドロップ先のインデックス
    pub sidebar_drop_hover: bool,                    // サイドバーのお気に入りセクション上にホバー中か
    
    // ファイル操作
    pub clipboard: Option<Clipboard>,
    pub renaming_path: Option<(PathBuf, String)>,    // (元のパス, 入力中の名前)

    // コマンドパレット
    pub palette_open: bool,
    pub palette_input: String,
    pub palette_mode: PaletteMode,
    pub palette_selected_idx: usize,
    
    // プレビュー表示
    pub show_preview: bool,
    pub preview_path: Option<PathBuf>,
    pub show_quick_look: bool,

    // 遅延処理用アクション（クロージャ内からの変更用）
    pub next_path_change: Option<(usize, PathBuf)>,
    pub next_selection: Option<(usize, usize, usize, Vec<PathBuf>, bool, bool)>,
}

impl FilerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: Runtime) -> Self {
        setup_fonts(&cc.egui_ctx);
        egui_extras::install_image_loaders(&cc.egui_ctx);
        
        let (tx, rx) = channel();
        let _root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\"));
        let theme = match std::fs::read_to_string("file_theme.json") {
            Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
            Err(_) => { let t = FileTheme::default(); if let Ok(j) = serde_json::to_string_pretty(&t) { let _ = std::fs::write("file_theme.json", j); } t }
        };
        let quick_access = match std::fs::read_to_string("quick_access.json") {
            Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
            Err(_) => { let q = QuickAccessConfig::default(); if let Ok(j) = serde_json::to_string_pretty(&q) { let _ = std::fs::write("quick_access.json", j); } q }
        };
        let mut standard_folders = Vec::new();
        if let Ok(home) = std::env::var("USERPROFILE") {
            let home_path = PathBuf::from(home);
            for (name, sub) in [("Desktop", "Desktop"), ("Downloads", "Downloads"), ("Documents", "Documents"), ("Music", "Music"), ("Videos", "Videos")] {
                let p = home_path.join(sub); if p.exists() { standard_folders.push(QuickAccessItem { name: name.to_string(), path: p }); }
            }
        }
        let mut drives = Vec::new();
        for letter in b'A'..=b'Z' { let p = PathBuf::from(format!("{}:\\", letter as char)); if p.exists() { drives.push(p); } }
        
        let mut next_lane_id = 0;
        let _session_loaded = false;
        let mut app = if let Ok(content) = std::fs::read_to_string("session.json") {
            if let Ok(session) = serde_json::from_str::<AppSession>(&content) {
                let tab_count = session.tabs.len();
                let mut tabs = Vec::new();
                for ts in session.tabs {
                    let mut lanes = Vec::new();
                    for ls in ts.lanes {
                        let mut lane = Lane::new(next_lane_id, PathBuf::from(&ls.path_input));
                        next_lane_id += 1;
                        lane.height = ls.height;
                        for cs in ls.columns {
                            let mut col = Column::new(cs.section_paths.into_iter().map(|p| Section { path: p, entries: Vec::new(), is_loading: true }).collect());
                            col.width = cs.width; col.is_manual_width = cs.is_manual_width;
                            col.sort_mode = cs.sort_mode; col.sort_desc = cs.sort_desc;
                            col.filter_mode = cs.filter_mode; col.view_mode = cs.view_mode;
                            lane.columns.push(col);
                            lane.selected_paths.push(HashSet::new());
                        }
                        lanes.push(lane);
                    }
                    tabs.push(Tab { name: ts.name, lanes, scroll_offset: ts.scroll_offset, last_active_lane_idx: ts.last_active_lane_idx });
                }
                if !tabs.is_empty() {
                    Self {
                        tabs, active_tab_idx: session.active_tab_idx.min(tab_count.saturating_sub(1)),
                        next_lane_id, rt, tx, rx, hovered_lane_idx: None, hovered_col_idx: None, active_lane_idx: None, active_col_idx: None, theme, quick_access, drives, standard_folders,
                        dragging_paths: None, fav_drag_idx: None, fav_drop_target_idx: None, sidebar_drop_hover: false,
                        clipboard: None, renaming_path: None,
                        palette_open: false, palette_input: String::new(), palette_mode: PaletteMode::Command, palette_selected_idx: 0,
                        show_preview: true, preview_path: None, show_quick_look: false, next_path_change: None, next_selection: None,
                    }
                } else {
                    let mut next_lane_id = 0;
                    let mut lane = Lane::new(next_lane_id, _root.clone());
                    next_lane_id += 1;
                    lane.columns.push(Column::new(vec![Section { path: _root.clone(), entries: Vec::new(), is_loading: true }]));
                    lane.selected_paths.push(HashSet::new());
                    Self {
                        tabs: vec![Tab::new("Home".to_string(), _root.clone(), &mut next_lane_id)],
                        active_tab_idx: 0, next_lane_id, rt, tx, rx, hovered_lane_idx: None, hovered_col_idx: None, active_lane_idx: None, active_col_idx: None, theme, quick_access, drives, standard_folders,
                        dragging_paths: None, fav_drag_idx: None, fav_drop_target_idx: None, sidebar_drop_hover: false,
                        clipboard: None, renaming_path: None,
                        palette_open: false, palette_input: String::new(), palette_mode: PaletteMode::Command, palette_selected_idx: 0,
                        show_preview: true, preview_path: None, show_quick_look: false, next_path_change: None, next_selection: None,
                    }
                }
            } else {
                let mut next_lane_id = 0;
                Self {
                    tabs: vec![Tab::new("Home".to_string(), _root.clone(), &mut next_lane_id)],
                    active_tab_idx: 0, next_lane_id, rt, tx, rx, hovered_lane_idx: None, hovered_col_idx: None, active_lane_idx: None, active_col_idx: None, theme, quick_access, drives, standard_folders,
                    dragging_paths: None, fav_drag_idx: None, fav_drop_target_idx: None, sidebar_drop_hover: false,
                    clipboard: None, renaming_path: None,
                    palette_open: false, palette_input: String::new(), palette_mode: PaletteMode::Command, palette_selected_idx: 0,
                    show_preview: true, preview_path: None, show_quick_look: false,
                    next_path_change: None, next_selection: None,
                }
            }
        } else {
            let mut next_lane_id = 0;
            Self {
                tabs: vec![Tab::new("Home".to_string(), _root.clone(), &mut next_lane_id)],
                active_tab_idx: 0, next_lane_id, rt, tx, rx, hovered_lane_idx: None, hovered_col_idx: None, active_lane_idx: None, active_col_idx: None, theme, quick_access, drives, standard_folders,
                dragging_paths: None, fav_drag_idx: None, fav_drop_target_idx: None, sidebar_drop_hover: false,
                clipboard: None, renaming_path: None,
                palette_open: false, palette_input: String::new(), palette_mode: PaletteMode::Command, palette_selected_idx: 0,
                show_preview: true, preview_path: None, show_quick_look: false,
                next_path_change: None, next_selection: None,
            }
        };

        // 全ディレクトリのロード開始
        let mut loads = Vec::new();
        for tab in &app.tabs {
            for lane in &tab.lanes {
                for col in &lane.columns {
                    for sec in &col.sections {
                        loads.push((lane.id, sec.path.clone()));
                    }
                }
            }
        }
        for (lid, p) in loads { app.load_directory_for_section(lid, p); }
        
        app
    }

    pub fn save_session(&self) {
        let session = AppSession {
            active_tab_idx: self.active_tab_idx,
            tabs: self.tabs.iter().map(|t| TabSession {
                name: t.name.clone(),
                scroll_offset: t.scroll_offset,
                last_active_lane_idx: t.last_active_lane_idx,
                lanes: t.lanes.iter().map(|l| LaneSession {
                    path_input: l.path_input.clone(),
                    height: l.height,
                    columns: l.columns.iter().map(|c| ColumnSession {
                        section_paths: c.sections.iter().map(|s| s.path.clone()).collect(),
                        width: c.width,
                        is_manual_width: c.is_manual_width,
                        sort_mode: c.sort_mode,
                        sort_desc: c.sort_desc,
                        filter_mode: c.filter_mode,
                        view_mode: c.view_mode,
                    }).collect(),
                }).collect(),
            }).collect(),
        };
        if let Ok(j) = serde_json::to_string_pretty(&session) {
            let _ = std::fs::write("session.json", j);
        }
    }

    pub fn add_tab(&mut self, path: PathBuf) {
        let new_tab = Tab::new(path.file_name().and_then(|n| n.to_str()).unwrap_or("New Tab").to_string(), path.clone(), &mut self.next_lane_id);
        let tid = new_tab.lanes[0].id;
        self.tabs.push(new_tab);
        self.load_directory_for_section(tid, path);
        self.active_tab_idx = self.tabs.len() - 1;
        self.tabs[self.active_tab_idx].update_name();
    }

    pub fn close_active_tab(&mut self) {
        if self.tabs.len() > 1 { self.tabs.remove(self.active_tab_idx); self.active_tab_idx = self.active_tab_idx.min(self.tabs.len() - 1); }
    }

    pub fn next_tab(&mut self) { self.active_tab_idx = (self.active_tab_idx + 1) % self.tabs.len(); }
    pub fn prev_tab(&mut self) { if self.active_tab_idx == 0 { self.active_tab_idx = self.tabs.len() - 1; } else { self.active_tab_idx -= 1; } }

    pub fn add_lane_to_active_tab(&mut self, path: PathBuf) {
        let lane_id = self.next_lane_id; self.next_lane_id += 1;
        let mut lane = Lane::new(lane_id, path.clone());
        lane.columns.push(Column::new(vec![Section { path: path.clone(), entries: Vec::new(), is_loading: true }]));
        lane.selected_paths.push(HashSet::new());
        self.tabs[self.active_tab_idx].lanes.push(lane);
        self.load_directory_for_section(lane_id, path);
        self.tabs[self.active_tab_idx].update_name();
    }

    pub fn load_directory_for_section(&mut self, lane_id: usize, path: PathBuf) {
        let tx = self.tx.clone(); let path_clone = path.clone();
        self.rt.spawn(async move {
            let entries = match std::fs::read_dir(&path_clone) {
                Ok(read_dir) => {
                    read_dir.filter_map(|e| e.ok()).map(|e| {
                        let metadata = e.metadata().ok();
                        let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
                        let modified = metadata.as_ref().and_then(|m| m.modified().ok()).map(|t| { let dt: DateTime<Local> = t.into(); dt.format("%Y/%m/%d %H:%M").to_string() }).unwrap_or_else(|| "----/--/-- --:--".to_string());
                        DirEntry { name: e.file_name().to_string_lossy().to_string(), path: e.path(), is_dir: e.path().is_dir(), size, modified }
                    }).collect()
                }
                Err(_) => Vec::new(),
            };
            let _ = tx.send(AppMessage::DirectoryLoaded { lane_id, path: path_clone, entries });
        });
    }

    pub fn select_entries(&mut self, tab_idx: usize, lane_idx: usize, col_idx: usize, paths: Vec<PathBuf>, multi_select: bool, toggle: bool) {
        let mut load_targets = Vec::new();
        let mut lane_id = 0;
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.last_active_lane_idx = lane_idx;
            if let Some(lane) = tab.lanes.get_mut(lane_idx) {
                lane_id = lane.id;
                if !multi_select {
                    lane.columns.truncate(col_idx + 1);
                    lane.selected_paths.truncate(col_idx + 1);
                    while lane.selected_paths.len() <= col_idx { lane.selected_paths.push(HashSet::new()); }
                    lane.selected_paths[col_idx].clear();
                }
                while lane.selected_paths.len() <= col_idx { lane.selected_paths.push(HashSet::new()); }
                if paths.len() == 1 { self.preview_path = Some(paths[0].clone()); }
                else if paths.is_empty() { self.preview_path = None; }
                for path in paths {
                    if toggle && lane.selected_paths[col_idx].contains(&path) { lane.selected_paths[col_idx].remove(&path); }
                    else { lane.selected_paths[col_idx].insert(path); }
                }
                
                if let Some(selected_set) = lane.selected_paths.get(col_idx) {
                    let mut new_sections = Vec::new();
                    let mut sorted: Vec<_> = selected_set.iter().cloned().collect(); sorted.sort();
                    for path in sorted {
                        if path.is_dir() {
                            new_sections.push(Section { path: path.clone(), entries: Vec::new(), is_loading: true });
                            load_targets.push(path.clone());
                        }
                    }
                    if !new_sections.is_empty() {
                        if lane.columns.len() <= col_idx + 1 {
                            lane.columns.push(Column::new(new_sections));
                            lane.selected_paths.push(HashSet::new());
                        } else {
                            lane.columns[col_idx + 1].sections = new_sections;
                        }
                    } else if lane.columns.len() > col_idx + 1 {
                        lane.columns.truncate(col_idx + 1);
                        lane.selected_paths.truncate(col_idx + 1);
                    }
                }
            }
            tab.update_name();
        }
        for path in load_targets { self.load_directory_for_section(lane_id, path); }
    }

    pub fn navigate_active_tab_last_active_lane(&mut self, path: PathBuf) {
        if self.tabs.is_empty() { return; }
        let t_idx = self.active_tab_idx; if path.is_file() { let _ = open::that(&path); return; }
        let lane_id = { let tab = &self.tabs[t_idx]; if tab.lanes.is_empty() { return; } tab.lanes[tab.last_active_lane_idx.min(tab.lanes.len() - 1)].id };
        self.load_directory_for_section(lane_id, path.clone());
        if let Some(tab) = self.tabs.get_mut(t_idx) {
            let l_idx = tab.last_active_lane_idx.min(tab.lanes.len() - 1);
            if let Some(lane) = tab.lanes.get_mut(l_idx) {
                lane.path_input = path.to_string_lossy().to_string();
                lane.selected_paths.clear(); lane.columns.clear();
                lane.columns.push(Column::new(vec![Section { path, entries: Vec::new(), is_loading: true }]));
            }
            tab.update_name();
        }
    }

    pub fn delete_target(&mut self) {
        if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
            let tab_idx = self.active_tab_idx; 
            if let Some(tab) = self.tabs.get_mut(tab_idx) {
                if let Some(lane) = tab.lanes.get_mut(l_idx) {
                    if lane.columns.len() > 1 {
                        if c_idx < lane.columns.len() { lane.columns.remove(c_idx); }
                        if c_idx < lane.selected_paths.len() { lane.selected_paths.remove(c_idx); }
                        if c_idx == 0 { if let Some(first_sec) = lane.columns.first().and_then(|c| c.sections.first()) { lane.path_input = first_sec.path.to_string_lossy().to_string(); } }
                    } else if tab.lanes.len() > 1 {
                        tab.lanes.remove(l_idx);
                    }
                }
                tab.update_name();
            }
        }
    }
}

// フォント設定
fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // WindowsのMeiryoフォントを読み込む（存在しない場合は代わりの日本語フォントを探す）
    let font_paths = [
        "C:\\Windows\\Fonts\\meiryo.ttc",
        "C:\\Windows\\Fonts\\msgothic.ttc",
        "C:\\Windows\\Fonts\\msjh.ttc",
    ];

    let mut font_loaded = false;
    for path in font_paths {
        if let Ok(font_data) = std::fs::read(path) {
            fonts.font_data.insert("japanese_font".to_owned(), egui::FontData::from_owned(font_data));
            fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, "japanese_font".to_owned());
            fonts.families.get_mut(&egui::FontFamily::Monospace).unwrap().push("japanese_font".to_owned());
            font_loaded = true;
            break;
        }
    }

    if font_loaded { ctx.set_fonts(fonts); }
}

// 幾何学アイコン等
fn paint_dir_icon(ui: &mut egui::Ui, rect: egui::Rect, color: egui::Color32) {
    let painter = ui.painter(); let r = rect.shrink(2.0);
    painter.rect_filled(r, 1.0, color.gamma_multiply(0.3)); painter.rect_stroke(r, 1.0, egui::Stroke::new(1.0, color));
    let tab_rect = egui::Rect::from_min_max(r.min, egui::pos2(r.min.x + r.width() * 0.4, r.min.y - 2.0)); painter.rect_filled(tab_rect, 1.0, color);
}

fn paint_file_icon(ui: &mut egui::Ui, rect: egui::Rect, color: egui::Color32) {
    let painter = ui.painter(); let r = rect.shrink(3.0);
    painter.rect_stroke(r, 1.0, egui::Stroke::new(1.0, color));
    painter.line_segment([egui::pos2(r.max.x - 4.0, r.min.y), egui::pos2(r.max.x, r.min.y + 4.0)], egui::Stroke::new(1.0, color));
}

fn get_extension_color(theme: &FileTheme, name: &str) -> egui::Color32 {
    let ext = PathBuf::from(name).extension().and_then(|s| s.to_str()).map(|s| s.to_lowercase()).unwrap_or_default();
    if ext.is_empty() { return egui::Color32::from_gray(150); }
    if let Some(hex) = theme.extension_colors.get(&ext) { if let Ok(color) = hex_to_color(hex) { return color; } }
    let mut hash: u32 = 0; for b in ext.bytes() { hash = hash.wrapping_mul(31).wrapping_add(b as u32); }
    egui::ecolor::Hsva::new((hash % 360) as f32 / 360.0, 0.6, 0.8, 1.0).into()
}

fn hex_to_color(hex: &str) -> Result<egui::Color32, ()> {
    let hex = hex.trim_start_matches('#'); if hex.len() != 6 { return Err(()); }
    let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| ())?; let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| ())?; let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| ())?;
    Ok(egui::Color32::from_rgb(r, g, b))
}

fn format_size(bytes: u64) -> String {
    if bytes == 0 { return "0 B".to_string(); }
    let units = ["B", "KB", "MB", "GB", "TB"]; let i = (bytes as f64).log(1024.0).floor() as usize;
    let p = 1024_u64.pow(i.min(4) as u32); format!("{:.1} {}", bytes as f64 / p as f64, units[i.min(4)])
}

impl eframe::App for FilerApp {
    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.save_session();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let active_tab_idx = self.active_tab_idx;

        // アクティブカラム操作用の遅延実行アクション
        let mut deferred_load = None;
        let mut deferred_column_resize = None; // (lane_idx, col_idx, delta)
        let mut deferred_file_op = None;

        // 外部ファイルドロップの処理
        if !ctx.input(|i| i.raw.dropped_files.is_empty()) {
            let dropped = ctx.input(|i| i.raw.dropped_files.clone());
            let mut target_path = None;
            // ホバー中のカラムがあるか確認
            if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
                if let Some(tab) = self.tabs.get(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get(l_idx) {
                        if let Some(col) = lane.columns.get(c_idx) {
                            if let Some(sec) = col.sections.first() { target_path = Some(sec.path.clone()); }
                        }
                    }
                }
            }
            // ホバー中の場所がない場合は、アクティブなタブの最後に操作したレーンの最初のパス
            if target_path.is_none() {
                if let Some(tab) = self.tabs.get(active_tab_idx) {
                    let l_idx = tab.last_active_lane_idx.min(tab.lanes.len().saturating_sub(1));
                    if let Some(lane) = tab.lanes.get(l_idx) {
                        if let Some(col) = lane.columns.first() {
                            if let Some(sec) = col.sections.first() { target_path = Some(sec.path.clone()); }
                        }
                    }
                }
            }
            if let Some(dest) = target_path {
                let paths: Vec<PathBuf> = dropped.iter().filter_map(|f| f.path.clone()).collect();
                if !paths.is_empty() { deferred_file_op = Some(FileOpAction::CopyTo(paths, dest)); }
            }
        }

        // コマンドパレット切り替え
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::P)) {
            self.palette_open = !self.palette_open;
            if self.palette_open { self.palette_input.clear(); self.palette_mode = PaletteMode::Command; self.palette_selected_idx = 0; }
        }

        // 検索パレット
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::F)) {
            self.palette_open = true;
            self.palette_input.clear();
            self.palette_mode = PaletteMode::Search;
            self.palette_selected_idx = 0;
        }

        // ファイル操作ショートカット
        if !self.palette_open && self.renaming_path.is_none() {
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::C)) {
                if let (Some(l_idx), Some(c_idx)) = (self.active_lane_idx, self.active_col_idx) {
                    let paths: Vec<_> = self.tabs[active_tab_idx].lanes[l_idx].selected_paths[c_idx].iter().cloned().collect();
                    if !paths.is_empty() { deferred_file_op = Some(FileOpAction::Copy(paths)); }
                }
            }
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::X)) {
                if let (Some(l_idx), Some(c_idx)) = (self.active_lane_idx, self.active_col_idx) {
                    let paths: Vec<_> = self.tabs[active_tab_idx].lanes[l_idx].selected_paths[c_idx].iter().cloned().collect();
                    if !paths.is_empty() { deferred_file_op = Some(FileOpAction::Cut(paths)); }
                }
            }
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::V)) {
                if let (Some(l_idx), Some(c_idx)) = (self.active_lane_idx, self.active_col_idx) {
                    if let Some(sec) = self.tabs[active_tab_idx].lanes[l_idx].columns[c_idx].sections.first() {
                        deferred_file_op = Some(FileOpAction::Paste(sec.path.clone()));
                    }
                }
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Delete)) {
                deferred_file_op = Some(FileOpAction::DeleteFromDisk);
            }
            if ctx.input(|i| i.key_pressed(egui::Key::F2)) {
                if let (Some(l_idx), Some(c_idx)) = (self.active_lane_idx, self.active_col_idx) {
                    if let Some(path) = self.tabs[active_tab_idx].lanes[l_idx].selected_paths[c_idx].iter().next() {
                         let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                         self.renaming_path = Some((path.clone(), name));
                    }
                }
            }
        }

        // セッション保存
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::S)) {
            self.save_session();
        }

        // クイックルック (Space)
        if ctx.input(|i| i.key_pressed(egui::Key::Space)) && !self.palette_open && self.renaming_path.is_none() {
            self.show_quick_look = !self.show_quick_look;
        }

        // キー入力処理（リネーム中はグローバルショートカットを抑制）
        if self.palette_open || self.renaming_path.is_some() {
            // パレットまたはリネームモード中は他の入力を抑制
        } else {
            if ctx.input(|i| i.key_pressed(egui::Key::V) && !i.modifiers.ctrl) {
                let path = self.tabs.get(active_tab_idx).and_then(|t| t.lanes.last()).map(|l| PathBuf::from(&l.path_input)).unwrap_or_else(|| PathBuf::from("C:\\"));
                self.add_lane_to_active_tab(path);
            }
            if ctx.input(|i| i.key_pressed(egui::Key::W) && !i.modifiers.ctrl) { self.delete_target(); }
            if ctx.input(|i| i.key_pressed(egui::Key::T) && i.modifiers.ctrl) { self.add_tab(std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\"))); }
            if ctx.input(|i| i.key_pressed(egui::Key::W) && i.modifiers.ctrl) { self.close_active_tab(); }
        }

        // ファイル操作ショートカット
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::C)) {
            if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
                if let Some(tab) = self.tabs.get(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get(l_idx) {
                        if let Some(selected) = lane.selected_paths.get(c_idx) {
                            let paths: Vec<_> = selected.iter().cloned().collect();
                            if !paths.is_empty() { deferred_file_op = Some(FileOpAction::Copy(paths)); }
                        }
                    }
                }
            }
        }
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::X)) {
            if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
                if let Some(tab) = self.tabs.get(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get(l_idx) {
                        if let Some(selected) = lane.selected_paths.get(c_idx) {
                            let paths: Vec<_> = selected.iter().cloned().collect();
                            if !paths.is_empty() { deferred_file_op = Some(FileOpAction::Cut(paths)); }
                        }
                    }
                }
            }
        }
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::V)) {
            if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
                if let Some(tab) = self.tabs.get(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get(l_idx) {
                        if let Some(col) = lane.columns.get(c_idx) {
                            if let Some(sec) = col.sections.first() { deferred_file_op = Some(FileOpAction::Paste(sec.path.clone())); }
                        }
                    }
                }
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F2)) && self.renaming_path.is_none() {
            if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
                if let Some(tab) = self.tabs.get(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get(l_idx) {
                        if let Some(selected) = lane.selected_paths.get(c_idx) {
                            if let Some(path) = selected.iter().next() {
                                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                                self.renaming_path = Some((path.clone(), name));
                            }
                        }
                    }
                }
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Delete)) && self.renaming_path.is_none() { deferred_file_op = Some(FileOpAction::DeleteFromDisk); }
        if ctx.input(|i| i.key_pressed(egui::Key::Enter)) && self.renaming_path.is_none() {
            if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
                if let Some(tab) = self.tabs.get(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get(l_idx) {
                        if let Some(selected) = lane.selected_paths.get(c_idx) {
                            if let Some(path) = selected.iter().next() {
                                if path.is_file() { deferred_file_op = Some(FileOpAction::Open(path.clone())); }
                            }
                        }
                    }
                }
            }
        }

        if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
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
                if delta != 0.0 { deferred_column_resize = Some((l_idx, c_idx, delta)); }
            } else if is_shift {
                if let Some(tab) = self.tabs.get_mut(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get_mut(l_idx) {
                        let delta = if scroll_delta.x != 0.0 { scroll_delta.x } else { scroll_delta.y };
                        if delta != 0.0 { lane.height = (lane.height + delta).max(100.0); }
                    }
                }
            } else {
                if let Some(tab) = self.tabs.get_mut(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get_mut(l_idx) {
                        let lane_id = lane.id;
                        if let Some(col) = lane.columns.get_mut(c_idx) {
                            if ctx.input(|i| i.key_pressed(egui::Key::Q)) {
                                if let Some(sec) = col.sections.get_mut(0) {
                                    if let Some(parent) = sec.path.parent() {
                                        let p = parent.to_path_buf(); sec.path = p.clone(); sec.entries.clear(); sec.is_loading = true;
                                        deferred_load = Some((lane_id, p));
                                    }
                                }
                            }
                            if ctx.input(|i| i.key_pressed(egui::Key::A)) { col.sort_mode = SortMode::Name; col.sort_desc = !col.sort_desc; }
                            if ctx.input(|i| i.key_pressed(egui::Key::S)) { col.sort_mode = SortMode::Extension; col.sort_desc = !col.sort_desc; }
                            if ctx.input(|i| i.key_pressed(egui::Key::Z)) { col.sort_mode = SortMode::Date; col.sort_desc = !col.sort_desc; }
                            if ctx.input(|i| i.key_pressed(egui::Key::D)) { col.filter_mode = match col.filter_mode { FilterMode::All => FilterMode::FoldersOnly, FilterMode::FoldersOnly => FilterMode::FilesOnly, FilterMode::FilesOnly => FilterMode::All }; }
                            if ctx.input(|i| i.key_pressed(egui::Key::E)) { col.view_mode = match col.view_mode { ViewMode::Compact => ViewMode::Detailed, ViewMode::Detailed => ViewMode::Compact }; }
                        }
                    }
                }
            }
        }
        if let Some((lid, p)) = deferred_load { self.load_directory_for_section(lid, p); }

        if let Some((l_idx, c_idx, delta)) = deferred_column_resize {
            if let Some(tab) = self.tabs.get_mut(active_tab_idx) {
                if let Some(lane) = tab.lanes.get_mut(l_idx) {
                    if lane.columns.len() >= 2 && c_idx < lane.columns.len() {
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
                }
            }
        }

        if ctx.input(|i| i.key_pressed(egui::Key::R) && i.modifiers.ctrl && i.modifiers.shift) {
            for tab in &mut self.tabs { for lane in &mut tab.lanes { for col in &mut lane.columns { col.is_manual_width = false; } } }
        }

        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                AppMessage::DirectoryLoaded { lane_id, path, entries } => {
                    for tab in &mut self.tabs {
                        if let Some(lane) = tab.lanes.iter_mut().find(|l| l.id == lane_id) {
                            for col in &mut lane.columns {
                                if let Some(sec) = col.sections.iter_mut().find(|s| s.path == path) { sec.entries = entries; sec.is_loading = false; break; }
                            }
                            break;
                        }
                    }
                }
                AppMessage::FileOperationFinished => {
                    let mut loads = Vec::new();
                    for tab in &self.tabs {
                        for lane in &tab.lanes {
                            for col in &lane.columns {
                                for sec in &col.sections { loads.push((lane.id, sec.path.clone())); }
                            }
                        }
                    }
                    for (lid, p) in loads { self.load_directory_for_section(lid, p); }
                }
            }
            ctx.request_repaint();
        }

        let prev_hovered_lane = self.hovered_lane_idx; let prev_hovered_col = self.hovered_col_idx;
        self.hovered_lane_idx = None; self.hovered_col_idx = None;

        let mut qa_action = None;
        let mut fav_changed = false;
        egui::SidePanel::left("quick_access").resizable(true).default_width(200.0).show(ctx, |ui| {
            let panel_rect = ui.max_rect();
            let pointer_pos = ctx.pointer_latest_pos();
            let pointer_in_panel = pointer_pos.map_or(false, |p| panel_rect.contains(p));

            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(4.0);
                ui.label(egui::RichText::new("STANDARD").small().strong().color(egui::Color32::from_rgb(100, 160, 220)));
                ui.add_space(2.0);
                for folder in &self.standard_folders {
                    let icon = match folder.name.as_str() {
                        "Desktop" => "🖥",
                        "Downloads" => "📥",
                        "Documents" => "📄",
                        "Music" => "🎵",
                        "Videos" => "🎬",
                        _ => "📁",
                    };
                    if ui.selectable_label(false, format!("{} {}", icon, folder.name)).clicked() {
                        qa_action = Some(folder.path.clone());
                    }
                }

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(4.0);

                ui.label(egui::RichText::new("FAVORITES").small().strong().color(egui::Color32::from_rgb(100, 160, 220)));
                ui.add_space(2.0);


                if self.quick_access.favorites.is_empty() && self.dragging_paths.is_some() && pointer_in_panel {
                    ui.label(egui::RichText::new("  ここにドロップして追加  ").italics().weak());
                } else if self.quick_access.favorites.is_empty() {
                    ui.label(egui::RichText::new("  (ドラッグで追加)").weak().italics());
                }

                let mut fav_remove_idx: Option<usize> = None;
                let fav_len = self.quick_access.favorites.len();
                for i in 0..fav_len {
                    let fav = &self.quick_access.favorites[i];
                    let is_dir = fav.path.is_dir();
                    let icon = if is_dir { "📁" } else { "📌" };
                    let label_text = format!("{} {}", icon, fav.name);

                    if self.fav_drop_target_idx == Some(i) && self.fav_drag_idx.is_some() {
                        let (indicator_rect, _) = ui.allocate_at_least(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
                        ui.painter().rect_filled(indicator_rect, 0.0, egui::Color32::from_rgb(80, 180, 255));
                    }

                    let is_being_dragged = self.fav_drag_idx == Some(i);
                    if is_being_dragged { ui.visuals_mut().override_text_color = Some(egui::Color32::from_rgba_premultiplied(120, 120, 120, 100)); }

                    let resp = ui.selectable_label(false, &label_text);

                    if is_being_dragged { ui.visuals_mut().override_text_color = None; }

                    resp.context_menu(|ui| {
                        if ui.button("🗑 お気に入りから削除").clicked() {
                            fav_remove_idx = Some(i);
                            ui.close_menu();
                        }
                    });

                    if resp.clicked() { qa_action = Some(fav.path.clone()); }

                    if resp.dragged() && self.fav_drag_idx.is_none() && self.dragging_paths.is_none() { self.fav_drag_idx = Some(i); }

                    if self.fav_drag_idx.is_some() {
                        if let Some(pos) = pointer_pos {
                            if resp.rect.contains(pos) { self.fav_drop_target_idx = Some(i); }
                        }
                    }
                }

                if self.fav_drop_target_idx == Some(fav_len) && self.fav_drag_idx.is_some() {
                    let (indicator_rect, _) = ui.allocate_at_least(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
                    ui.painter().rect_filled(indicator_rect, 0.0, egui::Color32::from_rgb(80, 180, 255));
                }


                if self.dragging_paths.is_some() && pointer_in_panel {
                    self.sidebar_drop_hover = true;
                }

                if self.dragging_paths.is_some() && pointer_in_panel {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("▶ ドロップして追加").color(egui::Color32::from_rgb(80, 200, 120)));
                }

                if let Some(idx) = fav_remove_idx {
                    if idx < self.quick_access.favorites.len() { self.quick_access.favorites.remove(idx); fav_changed = true; }
                }

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(4.0);

                ui.label(egui::RichText::new("DRIVES").small().strong().color(egui::Color32::from_rgb(100, 160, 220)));
                ui.add_space(2.0);
                for drive in &self.drives {
                    let label = drive.to_string_lossy();
                    if ui.selectable_label(false, format!("💾 {}", label)).clicked() { qa_action = Some(drive.clone()); }
                }
            });
        });

        if self.fav_drag_idx.is_some() && !ctx.input(|i| i.pointer.any_down()) {
            if let (Some(from), Some(to)) = (self.fav_drag_idx, self.fav_drop_target_idx) {
                if from != to && from < self.quick_access.favorites.len() {
                    let item = self.quick_access.favorites.remove(from);
                    let insert_at = if to > from { (to - 1).min(self.quick_access.favorites.len()) } else { to.min(self.quick_access.favorites.len()) };
                    self.quick_access.favorites.insert(insert_at, item);
                    fav_changed = true;
                }
            }
            self.fav_drag_idx = None; self.fav_drop_target_idx = None;
        }

        if self.dragging_paths.is_some() && !ctx.input(|i| i.pointer.any_down()) {
            if self.sidebar_drop_hover {
                if let Some(paths) = self.dragging_paths.take() {
                    for path in paths {
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("Unknown").to_string();
                        if !self.quick_access.favorites.iter().any(|f| f.path == path) { self.quick_access.favorites.push(QuickAccessItem { name, path }); fav_changed = true; }
                    }
                }
            }
            self.dragging_paths = None; self.sidebar_drop_hover = false;
        }

        if fav_changed { self.quick_access.save(); }
        if let Some(path) = qa_action { self.navigate_active_tab_last_active_lane(path); }

        egui::SidePanel::right("minimap").resizable(false).default_width(60.0).show(ctx, |ui| {
            if let Some(active_tab) = self.tabs.get(active_tab_idx) {
                let total_h: f32 = active_tab.lanes.iter().map(|l| l.height + 8.0).sum();
                let (map_rect, map_resp) = ui.allocate_at_least(egui::vec2(ui.available_width(), ui.available_height()), egui::Sense::click_and_drag());
                ui.painter().rect_filled(map_rect, 0.0, egui::Color32::from_gray(20));
                let scale = (map_rect.height() / total_h.max(1.0)).min(1.0);
                let mut current_y = map_rect.min.y;
                for (lane_idx, lane) in active_tab.lanes.iter().enumerate() {
                    let lane_h = (lane.height + 8.0) * scale;
                    let color = if prev_hovered_lane == Some(lane_idx) { egui::Color32::from_rgb(0, 100, 180) } else { egui::Color32::from_gray(60) };
                    ui.painter().rect_filled(egui::Rect::from_min_size(egui::pos2(map_rect.min.x + 4.0, current_y), egui::vec2(map_rect.width() - 8.0, lane_h - 1.0)), 0.0, color);
                    current_y += lane_h;
                }
                let view_y = map_rect.min.y + (active_tab.scroll_offset * scale);
                ui.painter().rect_stroke(egui::Rect::from_min_size(egui::pos2(map_rect.min.x, view_y), egui::vec2(map_rect.width(), (map_rect.height() * scale).min(map_rect.height()))), 0.0, egui::Stroke::new(1.0, egui::Color32::WHITE));
                if map_resp.clicked() || map_resp.dragged() { if let Some(pos) = ctx.pointer_latest_pos() { let rel_y = (pos.y - map_rect.min.y).clamp(0.0, map_rect.height()); if let Some(t) = self.tabs.get_mut(active_tab_idx) { t.scroll_offset = (rel_y / scale) - ((map_rect.height() * scale) / (2.0 * scale)); } } }
            }
        });

        egui::SidePanel::right("preview_panel").resizable(true).default_width(300.0).show_animated(ctx, self.show_preview, |ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.heading("📄 Preview");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| { if ui.button("❌").clicked() { self.show_preview = false; } });
                });
                ui.separator();
                if let Some(path) = &self.preview_path {
                    ui.label(egui::RichText::new(path.file_name().and_then(|n| n.to_str()).unwrap_or("")).strong());
                    ui.separator();
                    if path.is_file() {
                        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
                        match ext.as_str() {
                            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => {
                                let uri = format!("file:///{}", path.to_string_lossy().replace("\\", "/"));
                                egui::ScrollArea::both().show(ui, |ui| {
                                    ui.add(egui::Image::new(uri).max_width(ui.available_width()));
                                });
                            }
                            "txt" | "rs" | "toml" | "py" | "js" | "ts" | "json" | "md" | "c" | "cpp" | "h" | "hpp" | "sh" | "bat" => {
                                if let Ok(content) = std::fs::read_to_string(path) {
                                    egui::ScrollArea::vertical().show(ui, |ui| { ui.add(egui::Label::new(egui::RichText::new(content).monospace()).wrap(true)); });
                                } else { ui.label("Failed to read file content."); }
                            }
                            _ => { ui.label(format!("Preview not available for .{} files", ext)); if ui.button("🚀 システムで開く").clicked() { let _ = open::that(path); } }
                        }
                    } else { ui.label("📁 ディレクトリが選択されています"); }
                } else { ui.vertical_centered(|ui| { ui.label("No file selected for preview."); }); }
            });
        });

        let theme_snapshot = self.theme.clone();
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                let mut switch_tab = None;
                for (idx, tab) in self.tabs.iter().enumerate() {
                    let is_active = idx == active_tab_idx; let text = if is_active { egui::RichText::new(&tab.name).strong().color(egui::Color32::WHITE) } else { egui::RichText::new(&tab.name).weak() };
                    ui.horizontal(|ui| { ui.spacing_mut().item_spacing.x = 2.0; if ui.selectable_label(is_active, text).clicked() { switch_tab = Some(idx); } });
                }
                if let Some(idx) = switch_tab { self.active_tab_idx = idx; }
                if ui.button("+").on_hover_text("Ctrl + T").clicked() { self.add_tab(std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\"))); }
            });
            ui.separator();

            let group_padding = 16.0;
            let scrollbar_margin = 16.0;
            let net_available_w = (ui.available_width() - group_padding - scrollbar_margin).max(200.0);

            let scroll_offset = self.tabs.get(active_tab_idx).map(|t| t.scroll_offset).unwrap_or(0.0);
            let mut next_hovered_lane = None;
            let mut next_hovered_col = None;

            let scroll_output = egui::ScrollArea::vertical().vertical_scroll_offset(scroll_offset).show(ui, |ui| {
                if let Some(tab) = self.tabs.get_mut(active_tab_idx) {
                    for (lane_idx, lane) in tab.lanes.iter_mut().enumerate() {
                        let is_lane_hovered = prev_hovered_lane == Some(lane_idx);
                        ui.push_id(lane.id, |ui| {
                            ui.horizontal(|ui| {
                                let (bar_rect, _) = ui.allocate_at_least(egui::vec2(4.0, lane.height), egui::Sense::hover());
                                if is_lane_hovered { ui.painter().rect_filled(bar_rect, 0.0, egui::Color32::from_rgb(0, 100, 180)); }
                                ui.vertical(|ui| {
                                    let lane_resp = ui.group(|ui| {
                                        ui.set_min_height(lane.height); ui.set_max_height(lane.height);
                                        ui.horizontal(|ui| {
                                            ui.label(egui::RichText::new(format!("Lane #{}", lane.id + 1)).weak());
                                            let p_resp = ui.text_edit_singleline(&mut lane.path_input);
                                            if p_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) { let p = PathBuf::from(&lane.path_input); if p.exists() { self.next_path_change = Some((lane_idx, p)); } }
                                        });

                                        let col_count = lane.columns.len().max(1);
                                        let total_separator_w = (col_count as f32 - 1.0) * 9.0;
                                        let final_net_w = net_available_w - total_separator_w;
                                        
                                        let manual_sum: f32 = lane.columns.iter().filter(|c| c.is_manual_width).map(|c| c.width).sum();
                                        let auto_count = lane.columns.iter().filter(|c| !c.is_manual_width).count();
                                        let auto_w = if auto_count > 0 {
                                            ((final_net_w - manual_sum) / auto_count as f32).max(100.0)
                                        } else {
                                            100.0
                                        };

                                        egui::ScrollArea::horizontal().id_source((lane.id, "h_scroll")).show(ui, |ui| {
                                            ui.with_layout(egui::Layout::left_to_right(egui::Align::TOP), |ui| {
                                                for (col_idx, column) in lane.columns.iter_mut().enumerate() {
                                                    ui.push_id(col_idx, |ui| {
                                                    if !column.is_manual_width { column.width = auto_w; }
                                                    column.width = column.width.min(net_available_w);

                                                    let is_col_hovered_current = is_lane_hovered && prev_hovered_col == Some(col_idx);
                                                        let col_resp = ui.vertical(|ui| {
                                                            ui.set_width(column.width);
                                                            if is_col_hovered_current { ui.style_mut().visuals.widgets.noninteractive.bg_fill = egui::Color32::from_gray(35); }
                                                            for (sec_idx, section) in column.sections.iter().enumerate() {
                                                                ui.push_id(sec_idx, |ui| {
                                                                let mut display_entries: Vec<_> = section.entries.iter().filter(|e| { match column.filter_mode { FilterMode::All => true, FilterMode::FoldersOnly => e.is_dir, FilterMode::FilesOnly => !e.is_dir } }).collect();
                                                                display_entries.sort_by(|a, b| {
                                                                    if a.is_dir != b.is_dir { return if a.is_dir { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater }; }
                                                                    let res = match column.sort_mode {
                                                                        SortMode::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                                                                        SortMode::Extension => {
                                                                            let a_ext = a.path.extension().and_then(|e| e.to_str()).unwrap_or("");
                                                                            let b_ext = b.path.extension().and_then(|e| e.to_str()).unwrap_or("");
                                                                            a_ext.to_lowercase().cmp(&b_ext.to_lowercase())
                                                                        }
                                                                        SortMode::Date => a.modified.cmp(&b.modified),
                                                                    };
                                                                    if column.sort_desc { res.reverse() } else { res }
                                                                });
                                                                ui.horizontal(|ui| {
                                                                    ui.label(egui::RichText::new(section.path.file_name().and_then(|n| n.to_str()).unwrap_or("/")).strong().color(egui::Color32::LIGHT_BLUE));
                                                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                                        let sort_icon = if column.sort_desc { "🔽" } else { "🔼" };
                                                                        let mode_text = match column.sort_mode { SortMode::Name => "Name", SortMode::Extension => "Ext", SortMode::Date => "Date" };
                                                                        ui.label(egui::RichText::new(format!("{} {}", sort_icon, mode_text)).small().weak());
                                                                    });
                                                                });
                                                                ui.separator();
                                                                let scroll_h = ((lane.height - 70.0) / column.sections.len() as f32).max(50.0);
                                                                let row_h = 22.0;
                                                                                                                          egui::ScrollArea::vertical().id_source((lane.id, col_idx, sec_idx, &section.path)).max_height(scroll_h).min_scrolled_height(scroll_h).auto_shrink([false, false])
                                                                    .show_rows(ui, row_h, display_entries.len(), |ui, row_range| {
                                                                        for i in row_range {
                                                                            if let Some(entry) = display_entries.get(i) {
                                                                                let is_selected = lane.selected_paths.get(col_idx).map_or(false, |set| set.contains(&entry.path));
                                                                                ui.horizontal(|ui| {
                                                                                    let (icon_rect, _) = ui.allocate_at_least(egui::vec2(16.0, 16.0), egui::Sense::hover());
                                                                                    let icon_color = if entry.is_dir { egui::Color32::from_rgb(200, 200, 100) } else { get_extension_color(&theme_snapshot, &entry.name) };
                                                                                    if entry.is_dir { paint_dir_icon(ui, icon_rect, icon_color); } else { paint_file_icon(ui, icon_rect, icon_color); }
                                                                                    let mut is_renaming = false;
                                                                                    let mut rename_action: Option<(PathBuf, String)> = None;
                                                                                    let mut rename_cancel = false;
                                                                                    if let Some((p, input)) = &mut self.renaming_path {
                                                                                        if p == &entry.path {
                                                                                            is_renaming = true;
                                                                                            let edit_resp = ui.add(egui::TextEdit::singleline(input).desired_width(ui.available_width()));
                                                                                            edit_resp.request_focus();
                                                                                            // Escapeキーでキャンセル
                                                                                            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                                                                                rename_cancel = true;
                                                                                            }
                                                                                            // Enter/Tab（lost_focus）でリネーム確定
                                                                                            else if edit_resp.lost_focus() {
                                                                                                // lost_focus は Enter, Tab, クリック外し等で発火
                                                                                                if !input.is_empty() {
                                                                                                    rename_action = Some((p.clone(), input.clone()));
                                                                                                } else {
                                                                                                    rename_cancel = true;
                                                                                                }
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                    if let Some((path, new_name)) = rename_action {
                                                                                        deferred_file_op = Some(FileOpAction::Rename(path, new_name));
                                                                                        self.renaming_path = None;
                                                                                    }
                                                                                    if rename_cancel {
                                                                                        self.renaming_path = None;
                                                                                    }

                                                                                    if !is_renaming {
                                                                                        let mut resp = ui.selectable_label(is_selected, &entry.name);
                                                                                        resp = ui.interact(resp.rect, resp.id, egui::Sense::click_and_drag());
                                                                                        if resp.clicked() {
                                                                                            self.active_lane_idx = Some(lane_idx);
                                                                                            self.active_col_idx = Some(col_idx);
                                                                                            let multi = ui.input(|i| i.modifiers.command || i.modifiers.ctrl);
                                                                                            let shift = ui.input(|i| i.modifiers.shift);
                                                                                            if shift {
                                                                                                if let Some(start) = column.last_selected_idx {
                                                                                                    let range = if start < i { start..=i } else { i..=start };
                                                                                                    let paths: Vec<_> = range.filter_map(|idx| display_entries.get(idx).map(|e| e.path.clone())).collect();
                                                                                                    self.next_selection = Some((active_tab_idx, lane_idx, col_idx, paths, multi, false));
                                                                                                } else {
                                                                                                    self.next_selection = Some((active_tab_idx, lane_idx, col_idx, vec![entry.path.clone()], multi, true));
                                                                                                }
                                                                                            } else {
                                                                                                self.next_selection = Some((active_tab_idx, lane_idx, col_idx, vec![entry.path.clone()], multi, true));
                                                                                            }
                                                                                            column.last_selected_idx = Some(i);
                                                                                        }
                                                                                        if resp.double_clicked() && !entry.is_dir { deferred_file_op = Some(FileOpAction::Open(entry.path.clone())); }
                                                                                        
                                                                                        resp.context_menu(|ui| {
                                                                                            if !entry.is_dir {
                                                                                                if ui.button("🚀 開く (Enter)").clicked() { deferred_file_op = Some(FileOpAction::Open(entry.path.clone())); ui.close_menu(); }
                                                                                                if ui.button("🔍 エクスプローラーで表示").clicked() { deferred_file_op = Some(FileOpAction::Reveal(entry.path.clone())); ui.close_menu(); }
                                                                                                ui.separator();
                                                                                            } else {
                                                                                                if ui.button("🔍 エクスプローラーで表示").clicked() { deferred_file_op = Some(FileOpAction::Reveal(entry.path.clone())); ui.close_menu(); }
                                                                                                ui.separator();
                                                                                            }
                                                                                            if ui.button("✂ 切り取り (Ctrl+X)").clicked() { deferred_file_op = Some(FileOpAction::Cut(vec![entry.path.clone()])); ui.close_menu(); }
                                                                                            if ui.button("📋 コピー (Ctrl+C)").clicked() { deferred_file_op = Some(FileOpAction::Copy(vec![entry.path.clone()])); ui.close_menu(); }
                                                                                            ui.separator();
                                                                                            if ui.button("✏ 名前変更 (F2)").clicked() { self.next_selection = Some((active_tab_idx, lane_idx, col_idx, vec![entry.path.clone()], false, false)); ui.close_menu(); }
                                                                                            if ui.button("🗑 削除 (Del)").clicked() { deferred_file_op = Some(FileOpAction::DeleteFromDisk); ui.close_menu(); }
                                                                                        });

                                                                                        if let Some(src_paths) = self.dragging_paths.clone() {
                                                                                            let is_hovered = entry.is_dir && resp.hovered();
                                                                                            if is_hovered {
                                                                                                ui.painter().rect_stroke(resp.rect, 2.0, egui::Stroke::new(2.0, egui::Color32::from_rgb(80, 180, 255)));
                                                                                                if !ctx.input(|i| i.pointer.any_down()) {
                                                                                                    let dest = entry.path.clone();
                                                                                                    let action = if ctx.input(|i| i.modifiers.ctrl) { ClipboardAction::Copy } else { ClipboardAction::Move };
                                                                                                    deferred_file_op = match action {
                                                                                                        ClipboardAction::Copy => Some(FileOpAction::CopyTo(src_paths.clone(), dest)),
                                                                                                        ClipboardAction::Move => Some(FileOpAction::MoveTo(src_paths.clone(), dest)),
                                                                                                    };
                                                                                                    self.dragging_paths = None;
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
                                                                                            
                                                                                            if ctx.input(|i| i.modifiers.alt) {
                                                                                                // 外部へのドラッグアウト
                                                                                                drag_handler::start_drag_out(paths);
                                                                                            } else if self.dragging_paths.is_none() && self.fav_drag_idx.is_none() {
                                                                                                // アプリ内ドラッグ
                                                                                                self.dragging_paths = Some(paths);
                                                                                            }
                                                                                        }
                                                                                        if let Some(paths) = &self.dragging_paths {
                                                                                            if paths.contains(&entry.path) { ctx.set_cursor_icon(egui::CursorIcon::Grab); }
                                                                                        }
                                                                                        if column.view_mode == ViewMode::Detailed { ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| { ui.label(egui::RichText::new(&entry.modified).small().weak()); if !entry.is_dir { ui.label(egui::RichText::new(format_size(entry.size)).small().weak()); } }); }
                                                                                    }
                                                                                });
                                                                            }
                                                                        }
                                                                    });
                                                            });
                                                        }
                                                     }).response;

                                                     if col_resp.clicked() {
                                                         self.active_lane_idx = Some(lane_idx);
                                                         self.active_col_idx = Some(col_idx);
                                                         if !ui.input(|i| i.modifiers.any()) {
                                                             self.next_selection = Some((active_tab_idx, lane_idx, col_idx, Vec::new(), false, false));
                                                         }
                                                     }
                                                     
                                                     let pointer_pos = ctx.pointer_latest_pos().unwrap_or_default();
                                                     let is_hovering_this_col = col_resp.rect.contains(pointer_pos);

                                                     if is_hovering_this_col { 
                                                         next_hovered_lane = Some(lane_idx); 
                                                         next_hovered_col = Some(col_idx); 

                                                         // 外部からのドラッグ中であれば強調表示
                                                         if !ctx.input(|i| i.raw.hovered_files.is_empty()) {
                                                             ui.painter().rect_stroke(col_resp.rect, 2.0, egui::Stroke::new(3.0, egui::Color32::from_rgb(0, 200, 255)));
                                                             ui.painter().text(col_resp.rect.center(), egui::Align2::CENTER_CENTER, "📥 Drop to Copy", egui::FontId::proportional(16.0), egui::Color32::WHITE);
                                                         }
                                                     }
                                                     
                                                     col_resp.context_menu(|ui| {
                                                         let paste_enabled = self.clipboard.is_some();
                                                         if ui.add_enabled(paste_enabled, egui::Button::new("📋 貼り付け (Ctrl+V)")).clicked() {
                                                             if let Some(sec) = column.sections.first() {
                                                                 deferred_file_op = Some(FileOpAction::Paste(sec.path.clone()));
                                                             }
                                                             ui.close_menu();
                                                         }
                                                     });
                                                     
                                                     if col_resp.rect.contains(ctx.pointer_latest_pos().unwrap_or_default()) { 
                                                         next_hovered_lane = Some(lane_idx); 
                                                         next_hovered_col = Some(col_idx); 
                                                     }

                                                     if let Some(src_paths) = self.dragging_paths.clone() {
                                                         if col_resp.hovered() {
                                                             ui.painter().rect_stroke(col_resp.rect, 0.0, egui::Stroke::new(2.0, egui::Color32::from_rgb(80, 180, 255)));
                                                             if !ctx.input(|i| i.pointer.any_down()) {
                                                                 if let Some(sec) = column.sections.first() {
                                                                     let dest = sec.path.clone();
                                                                     let action = if ctx.input(|i| i.modifiers.ctrl) { ClipboardAction::Copy } else { ClipboardAction::Move };
                                                                     deferred_file_op = match action {
                                                                         ClipboardAction::Copy => Some(FileOpAction::CopyTo(src_paths, dest)),
                                                                         ClipboardAction::Move => Some(FileOpAction::MoveTo(src_paths, dest)),
                                                                     };
                                                                     self.dragging_paths = None;
                                                                 }
                                                             }
                                                         }
                                                     }
                                                    let res_rect = egui::Rect::from_min_max(egui::pos2(col_resp.rect.max.x - 4.0, col_resp.rect.min.y), egui::pos2(col_resp.rect.max.x + 4.0, col_resp.rect.max.y));
                                                    let res_resp = ui.interact(res_rect, ui.id().with(("res", col_idx)), egui::Sense::drag());
                                                    let mut drag_resize = None;
                                                    if res_resp.dragged() {
                                                        drag_resize = Some(res_resp.drag_delta().x);
                                                    }
                                                    if let Some(delta) = drag_resize {
                                                        deferred_column_resize = Some((lane_idx, col_idx, delta));
                                                    }
                                                    if res_resp.hovered() || res_resp.dragged() { ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal); ui.painter().vline(res_rect.center().x, res_rect.y_range(), egui::Stroke::new(1.0, egui::Color32::WHITE)); }
                                                    ui.add(egui::Separator::default().vertical());
                                                    });
                                                }
                                            });
                                        });
                                        let l_res_rect = egui::Rect::from_min_max(egui::pos2(ui.min_rect().min.x, ui.min_rect().max.y - 4.0), egui::pos2(ui.min_rect().max.x, ui.min_rect().max.y + 4.0));
                                        let l_res_resp = ui.interact(l_res_rect, ui.id().with("lh_res"), egui::Sense::drag());
                                        if l_res_resp.dragged() { lane.height = (lane.height + l_res_resp.drag_delta().y).max(100.0); }
                                        if l_res_resp.hovered() || l_res_resp.dragged() { ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical); ui.painter().hline(ui.min_rect().x_range(), l_res_rect.center().y, egui::Stroke::new(1.0, egui::Color32::WHITE)); }
                                    }).response;
                                    if lane_resp.hovered() && next_hovered_lane.is_none() { next_hovered_lane = Some(lane_idx); }
                                });
                            });
                        });
                        ui.add_space(8.0);
                    }
                }
            });
            
            // すべてのアクションを借用が解けた後に実行
            self.hovered_lane_idx = next_hovered_lane;
            self.hovered_col_idx = next_hovered_col;

            if let Some(t) = self.tabs.get_mut(active_tab_idx) { t.scroll_offset = scroll_output.state.offset.y; }
            if let Some((t_idx, l_idx, c_idx, paths, multi, toggle)) = self.next_selection.take() { self.select_entries(t_idx, l_idx, c_idx, paths, multi, toggle); }
            if let Some((l_idx, new_p)) = self.next_path_change.take() {
                let mut load_lid = None;
                if let Some(tab) = self.tabs.get_mut(active_tab_idx) {
                    if let Some(lane) = tab.lanes.get_mut(l_idx) {
                        load_lid = Some(lane.id);
                        lane.path_input = new_p.to_string_lossy().to_string(); lane.selected_paths.clear(); lane.columns.clear();
                        lane.columns.push(Column::new(vec![Section { path: new_p.clone(), entries: Vec::new(), is_loading: true }]));
                    }
                    tab.update_name();
                }
                if let Some(lid) = load_lid { self.load_directory_for_section(lid, new_p); }
            }

        });

        if self.palette_open {
            let mut close_palette = false;
            let mut execute_op = None;
            egui::Window::new("Palette")
                .collapsible(false).resizable(false).title_bar(false)
                .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 100.0))
                .default_width(500.0)
                .show(ctx, |ui| {
                    ui.vertical(|ui| {
                        let edit_resp = ui.add(egui::TextEdit::singleline(&mut self.palette_input).hint_text("コマンドを入力...").desired_width(ui.available_width()));
                        edit_resp.request_focus();
                        ui.separator();

                        match &self.palette_mode {
                            PaletteMode::Command => {
                                let all_commands = vec![
                                    ("📄 新規ファイル作成", "create_file"),
                                    ("📁 新規フォルダ作成", "create_folder"),
                                    ("✏ 名前変更 (F2)", "rename"),
                                    ("🗑 削除 (Del)", "delete"),
                                    ("📋 コピー (Ctrl+C)", "copy"),
                                    ("✂ 切り取り (Ctrl+X)", "cut"),
                                ];
                                let filtered: Vec<_> = all_commands.into_iter().filter(|(n, _)| n.to_lowercase().contains(&self.palette_input.to_lowercase())).collect();
                                
                                if ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::ArrowDown)) { self.palette_selected_idx = (self.palette_selected_idx + 1) % filtered.len().max(1); }
                                if ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::ArrowUp)) { self.palette_selected_idx = if self.palette_selected_idx == 0 { filtered.len().saturating_sub(1) } else { self.palette_selected_idx - 1 }; }
                                
                                for (i, (name, id)) in filtered.iter().enumerate() {
                                    let is_selected = i == self.palette_selected_idx;
                                    let resp = ui.selectable_label(is_selected, *name);
                                    if resp.clicked() || (is_selected && ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::Enter))) {
                                        let current_path = if let (Some(l_idx), _) = (self.hovered_lane_idx, self.hovered_col_idx) {
                                            self.tabs[active_tab_idx].lanes[l_idx].path_input.clone()
                                        } else {
                                            self.tabs[active_tab_idx].lanes.last().map(|l| l.path_input.clone()).unwrap_or_default()
                                        };
                                        let p = PathBuf::from(current_path);
                                        match *id {
                                            "create_file" => { self.palette_mode = PaletteMode::InputFileName { is_dir: false, parent_path: p }; self.palette_input.clear(); }
                                            "create_folder" => { self.palette_mode = PaletteMode::InputFileName { is_dir: true, parent_path: p }; self.palette_input.clear(); }
                                            "rename" => {
                                                if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
                                                    if let Some(path) = self.tabs[active_tab_idx].lanes[l_idx].selected_paths[c_idx].iter().next() {
                                                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                                                        self.renaming_path = Some((path.clone(), name));
                                                        close_palette = true;
                                                    }
                                                }
                                            }
                                            "delete" => { execute_op = Some(FileOpAction::DeleteFromDisk); close_palette = true; }
                                            "copy" => {
                                                if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
                                                    let paths: Vec<_> = self.tabs[active_tab_idx].lanes[l_idx].selected_paths[c_idx].iter().cloned().collect();
                                                    if !paths.is_empty() { execute_op = Some(FileOpAction::Copy(paths)); }
                                                }
                                                close_palette = true;
                                            }
                                            "cut" => {
                                                if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
                                                    let paths: Vec<_> = self.tabs[active_tab_idx].lanes[l_idx].selected_paths[c_idx].iter().cloned().collect();
                                                    if !paths.is_empty() { execute_op = Some(FileOpAction::Cut(paths)); }
                                                }
                                                close_palette = true;
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                if ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::Escape)) { close_palette = true; }
                            }
                            PaletteMode::Search => {
                                let mut all_entries = Vec::new();
                                if let Some(tab) = self.tabs.get(active_tab_idx) {
                                    for lane in &tab.lanes {
                                        for col in &lane.columns {
                                            for sec in &col.sections {
                                                for entry in &sec.entries { all_entries.push(entry.clone()); }
                                            }
                                        }
                                    }
                                }
                                let query = self.palette_input.to_lowercase();
                                let filtered: Vec<_> = all_entries.into_iter().filter(|e| e.name.to_lowercase().contains(&query)).collect();
                                
                                if ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::ArrowDown)) { self.palette_selected_idx = (self.palette_selected_idx + 1) % filtered.len().max(1); }
                                if ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::ArrowUp)) { self.palette_selected_idx = if self.palette_selected_idx == 0 { filtered.len().saturating_sub(1) } else { self.palette_selected_idx - 1 }; }
                                
                                egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                                    for (i, entry) in filtered.iter().enumerate() {
                                        let is_selected = i == self.palette_selected_idx;
                                        let resp = ui.selectable_label(is_selected, &entry.name);
                                        if resp.clicked() || (is_selected && ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::Enter))) {
                                            if entry.is_dir { 
                                                // ディレクトリならそこにジャンプ（アクティブレーンを更新）
                                                self.next_path_change = Some((self.tabs[active_tab_idx].last_active_lane_idx, entry.path.clone()));
                                            } else {
                                                // ファイルなら開く
                                                deferred_file_op = Some(FileOpAction::Open(entry.path.clone()));
                                            }
                                            close_palette = true;
                                        }
                                    }
                                });
                                if ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::Escape)) { close_palette = true; }
                            }
                            PaletteMode::InputFileName { is_dir, parent_path } => {
                                ui.label(if *is_dir { "新しいフォルダ名を入力:" } else { "新しいファイル名を入力:" });
                                if ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::Enter)) && !self.palette_input.is_empty() {
                                    let target = parent_path.join(&self.palette_input);
                                    let tx = self.tx.clone(); let is_d = *is_dir;
                                    self.rt.spawn(async move {
                                        if is_d { let _ = std::fs::create_dir_all(target); }
                                        else { let _ = std::fs::File::create(target); }
                                        let _ = tx.send(AppMessage::FileOperationFinished);
                                    });
                                    close_palette = true;
                                }
                                if ui.input(|i: &egui::InputState| i.key_pressed(egui::Key::Escape)) { self.palette_mode = PaletteMode::Command; self.palette_input.clear(); }
                            }
                        }
                    });
                });
            if close_palette { self.palette_open = false; }
            if let Some(op) = execute_op { deferred_file_op = Some(op); }
        }

        // クイックルックウィンドウ
        if self.show_quick_look {
            if let Some(path) = &self.preview_path {
                let title = format!("Quick Look - {}", path.file_name().and_then(|n| n.to_str()).unwrap_or(""));
                let mut open = self.show_quick_look;
                egui::Window::new(title)
                    .open(&mut open)
                    .resizable(true)
                    .default_width(800.0)
                    .default_height(600.0)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        if path.is_file() {
                            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
                            match ext.as_str() {
                                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => {
                                    let uri = format!("file:///{}", path.to_string_lossy().replace("\\", "/"));
                                    egui::ScrollArea::both().show(ui, |ui| {
                                        ui.add(egui::Image::new(uri).max_width(ui.available_width()));
                                    });
                                }
                                _ => {
                                    if let Ok(content) = std::fs::read_to_string(path) {
                                        egui::ScrollArea::vertical().show(ui, |ui| {
                                            ui.add(egui::Label::new(egui::RichText::new(content).monospace()).wrap(true));
                                        });
                                    } else {
                                        ui.vertical_centered(|ui| { ui.label("Preview not available for this file type."); });
                                    }
                                }
                            }
                        }
                    });
                self.show_quick_look = open;
                if ctx.input(|i| i.key_pressed(egui::Key::Escape)) { self.show_quick_look = false; }
            } else {
                self.show_quick_look = false;
            }
        }

        if let Some(op) = deferred_file_op {
            match op {
                FileOpAction::Copy(paths) => self.copy_selection(paths),
                FileOpAction::Cut(paths) => self.cut_selection(paths),
                FileOpAction::Paste(dest) => self.paste_to(dest),
                FileOpAction::Rename(path, name) => self.rename_file(path, name),
                FileOpAction::DeleteFromDisk => self.delete_selection_from_disk(),
                FileOpAction::MoveTo(paths, dest) => { self.clipboard = Some(Clipboard { paths, action: ClipboardAction::Move }); self.paste_to(dest); }
                FileOpAction::CopyTo(paths, dest) => { self.clipboard = Some(Clipboard { paths, action: ClipboardAction::Copy }); self.paste_to(dest); }
                FileOpAction::Open(path) => { let _ = open::that(path); }
                FileOpAction::Reveal(path) => { reveal_path(path); }
            }
        }

        // ドラッグ中のゴーストプレビュー表示
        if let Some(paths) = &self.dragging_paths {
            if let Some(pos) = ctx.pointer_latest_pos() {
                egui::Area::new(egui::Id::new("drag_ghost"))
                    .fixed_pos(pos + egui::vec2(16.0, 16.0))
                    .order(egui::Order::Tooltip)
                    .interactable(false)
                    .show(ctx, |ui| {
                        ui.group(|ui| {
                            ui.style_mut().visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgba_premultiplied(40, 40, 40, 200);
                            let count = paths.len();
                            let first_name = paths[0].file_name().and_then(|n| n.to_str()).unwrap_or("Unknown");
                            let icon = if paths[0].is_dir() { "📁" } else { "📄" };
                            let action_text = if ctx.input(|i| i.modifiers.ctrl) { "📋 Copy" } else { "📦 Move" };
                            
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(action_text).strong().color(egui::Color32::LIGHT_BLUE));
                                ui.label(format!("{} {}", icon, first_name));
                                if count > 1 {
                                    ui.label(egui::RichText::new(format!("+{} files", count - 1)).weak());
                                }
                            });
                        });
                    });
                ctx.request_repaint();
            }
        }

        // 状態を保存
        self.save_session();
    }
}

impl FilerApp {

    pub fn copy_selection(&mut self, paths: Vec<PathBuf>) {
        set_clipboard_files(&paths);
        self.clipboard = Some(Clipboard { paths, action: ClipboardAction::Copy });
    }
    pub fn cut_selection(&mut self, paths: Vec<PathBuf>) {
        self.clipboard = Some(Clipboard { paths, action: ClipboardAction::Move });
    }
    pub fn paste_to(&mut self, dest: PathBuf) {
        if let Some(cb) = &self.clipboard {
            let is_move = cb.action == ClipboardAction::Move;
            let paths = cb.paths.clone();
            let action = cb.action;
            let tx = self.tx.clone();
            self.rt.spawn(async move {
                for path in paths {
                    if let Some(name) = path.file_name() {
                        let target = dest.join(name);
                        if path == target { continue; }
                        match action {
                            ClipboardAction::Copy => {
                                if path.is_dir() {
                                    let mut options = fs_extra::dir::CopyOptions::new();
                                    options.overwrite = true;
                                    options.copy_inside = true;
                                    let _ = fs_extra::dir::copy(&path, &dest, &options);
                                } else {
                                    let _ = std::fs::copy(&path, &target);
                                }
                            }
                            ClipboardAction::Move => {
                                let _ = std::fs::rename(&path, &target);
                            }
                        }
                    }
                }
                let _ = tx.send(AppMessage::FileOperationFinished);
            });
            if is_move { self.clipboard = None; }
        }
    }
    pub fn rename_file(&mut self, from: PathBuf, to_name: String) {
        if let Some(parent) = from.parent() {
            let target = parent.join(to_name);
            let tx = self.tx.clone();
            self.rt.spawn(async move {
                let _ = std::fs::rename(from, target);
                let _ = tx.send(AppMessage::FileOperationFinished);
            });
        }
    }
    pub fn delete_selection_from_disk(&mut self) {
        if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
            let active_idx = self.active_tab_idx;
            if let Some(tab) = self.tabs.get_mut(active_idx) {
                if let Some(lane) = tab.lanes.get_mut(l_idx) {
                    if let Some(selected) = lane.selected_paths.get(c_idx) {
                        let paths: Vec<_> = selected.iter().cloned().collect();
                        let tx = self.tx.clone();
                        self.rt.spawn(async move {
                            for path in paths {
                                if path.is_dir() { let _ = std::fs::remove_dir_all(path); }
                                else { let _ = std::fs::remove_file(path); }
                            }
                            let _ = tx.send(AppMessage::FileOperationFinished);
                        });
                    }
                }
            }
        }
    }
}

fn reveal_path(path: PathBuf) {
    #[cfg(windows)]
    {
        use std::process::Command;
        let path_str = path.to_string_lossy().to_string();
        if path.is_file() {
            let _ = Command::new("explorer").arg(format!("/select,\"{}\"", path_str)).spawn();
        } else {
            let _ = Command::new("explorer").arg(format!("\"{}\"", path_str)).spawn();
        }
    }
}

fn set_clipboard_files(paths: &[PathBuf]) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::*;
        use windows_sys::Win32::System::Memory::*;
        use windows_sys::Win32::System::DataExchange::*;
        use windows_sys::Win32::UI::Shell::DROPFILES;

        let mut buffer: Vec<u16> = Vec::new();
        for path in paths {
            buffer.extend(path.as_os_str().encode_wide());
            buffer.push(0);
        }
        buffer.push(0); // ダブルヌル終端

        let size = std::mem::size_of::<DROPFILES>() + buffer.len() * 2;

        unsafe {
            if OpenClipboard(0) != 0 {
                EmptyClipboard();
                let h_mem = GlobalAlloc(GMEM_MOVEABLE, size);
                if !h_mem.is_null() {
                    let ptr = GlobalLock(h_mem) as *mut DROPFILES;
                    if !ptr.is_null() {
                        (*ptr).pFiles = std::mem::size_of::<DROPFILES>() as u32;
                        (*ptr).fWide = 1; // TRUE
                        let data_ptr = (ptr as *mut u8).add(std::mem::size_of::<DROPFILES>()) as *mut u16;
                        std::ptr::copy_nonoverlapping(buffer.as_ptr(), data_ptr, buffer.len());
                        GlobalUnlock(h_mem);
                        // CF_HDROP = 15
                        if SetClipboardData(15, h_mem as isize) == 0 {
                            GlobalFree(h_mem);
                        }
                    } else {
                        GlobalFree(h_mem);
                    }
                }
                CloseClipboard();
            }
        }
    }
}
