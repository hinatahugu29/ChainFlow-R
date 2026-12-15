use eframe::egui;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

use crate::drag_handler;
use crate::file_ops;
use crate::lane::{Column, Lane, Section, Tab};
use crate::preview::PreviewCache;
use crate::session;
use crate::shortcuts::{apply_column_resize, handle_global_shortcuts, FrameActions};
use crate::tools::{self, ExternalTool};
use crate::types::{
    ActiveFileOp, AppMessage, Clipboard, ClipboardAction, ConflictPrompt, ConflictResolution,
    FileOpAction, FileTheme, PaletteMode, PendingTransfer, QuickAccessConfig, QuickAccessItem,
};
use crate::ui;
use crate::undo::{self, UndoStack};

const SESSION_SAVE_DEBOUNCE: Duration = Duration::from_secs(1);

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
    pub external_tools: Vec<ExternalTool>,
    pub recent_paths: Vec<PathBuf>,
    pub hidden_deleted_paths: HashSet<PathBuf>,

    // ドラッグ＆ドロップ関連
    pub dragging_paths: Option<Vec<PathBuf>>,
    pub fav_drag_idx: Option<usize>,
    pub fav_drop_target_idx: Option<usize>,
    pub sidebar_drop_hover: bool,

    // ファイル操作
    pub clipboard: Option<Clipboard>,
    pub renaming_path: Option<(PathBuf, String)>,
    pub last_errors: Vec<String>,
    pub pending_transfer: Option<PendingTransfer>,
    pub confirm_permanent_delete: Option<Vec<PathBuf>>,
    pub undo_stack: UndoStack,
    pub active_file_op: Option<ActiveFileOp>,
    pub next_op_id: u64,
    pub confirm_close_during_op: bool,
    pub allow_close_during_op: bool,

    // コマンドパレット
    pub palette_open: bool,
    pub palette_input: String,
    pub palette_mode: PaletteMode,
    pub palette_selected_idx: usize,

    // プレビュー表示
    pub show_preview: bool,
    pub preview_path: Option<PathBuf>,
    pub preview_cache: PreviewCache,
    pub show_quick_look: bool,

    // 遅延処理用アクション（UIクロージャ内からの変更用）
    pub next_path_change: Option<(usize, PathBuf)>,
    pub next_selection: Option<(usize, usize, usize, Vec<PathBuf>, bool, bool)>,

    // セッション自動保存のダーティ管理（毎フレーム書き込み防止）
    session_dirty: bool,
    last_session_dirty_at: Option<Instant>,
}

impl FilerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: Runtime) -> Self {
        ui::theme::setup_fonts(&cc.egui_ctx);
        egui_extras::install_image_loaders(&cc.egui_ctx);

        let (tx, rx) = channel();
        let default_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\"));
        let theme = session::load_or_create_theme(Path::new(session::THEME_FILE));
        let quick_access =
            session::load_or_create_quick_access(Path::new(session::QUICK_ACCESS_FILE));
        let standard_folders = session::collect_standard_folders();
        let drives = session::collect_drives();
        let external_tools = tools::load_external_tools(Path::new(tools::TOOLS_FILE));
        let (tabs, active_tab_idx, next_lane_id, recent_paths) =
            session::load_tabs_or_default(Path::new(session::SESSION_FILE), default_root);

        let mut app = Self {
            tabs,
            active_tab_idx,
            next_lane_id,
            rt,
            tx,
            rx,
            hovered_lane_idx: None,
            hovered_col_idx: None,
            active_lane_idx: None,
            active_col_idx: None,
            theme,
            quick_access,
            drives,
            standard_folders,
            external_tools,
            recent_paths,
            hidden_deleted_paths: HashSet::new(),
            dragging_paths: None,
            fav_drag_idx: None,
            fav_drop_target_idx: None,
            sidebar_drop_hover: false,
            clipboard: None,
            renaming_path: None,
            last_errors: Vec::new(),
            pending_transfer: None,
            confirm_permanent_delete: None,
            undo_stack: UndoStack::default(),
            active_file_op: None,
            next_op_id: 1,
            confirm_close_during_op: false,
            allow_close_during_op: false,
            palette_open: false,
            palette_input: String::new(),
            palette_mode: PaletteMode::Command,
            palette_selected_idx: 0,
            show_preview: true,
            preview_path: None,
            preview_cache: PreviewCache::default(),
            show_quick_look: false,
            next_path_change: None,
            next_selection: None,
            session_dirty: false,
            last_session_dirty_at: None,
        };

        app.reload_all_sections();
        app
    }

    pub fn mark_session_dirty(&mut self) {
        self.session_dirty = true;
        self.last_session_dirty_at = Some(Instant::now());
    }

    pub fn save_session_now(&mut self) {
        session::save_session_file(
            &self.tabs,
            self.active_tab_idx,
            &self.recent_paths,
            Path::new(session::SESSION_FILE),
        );
        self.session_dirty = false;
        self.last_session_dirty_at = None;
    }

    pub fn record_recent_path(&mut self, path: &Path) {
        if !path.is_dir() {
            return;
        }
        self.recent_paths.retain(|p| p.as_path() != path);
        self.recent_paths.insert(0, path.to_path_buf());
        if self.recent_paths.len() > 30 {
            self.recent_paths.truncate(30);
        }
    }

    fn flush_debounced_session_save(&mut self) {
        if self.session_dirty {
            if let Some(dirty_at) = self.last_session_dirty_at {
                if dirty_at.elapsed() >= SESSION_SAVE_DEBOUNCE {
                    self.save_session_now();
                }
            }
        }
    }

    pub fn load_directory_for_section(&mut self, lane_id: usize, path: PathBuf) {
        file_ops::spawn_load_directory(&self.rt, self.tx.clone(), lane_id, path);
    }

    pub fn reload_all_sections(&mut self) {
        let mut loads = Vec::new();
        for tab in &self.tabs {
            for lane in &tab.lanes {
                for col in &lane.columns {
                    for sec in &col.sections {
                        loads.push((lane.id, sec.path.clone()));
                    }
                }
            }
        }
        for (lid, p) in loads {
            self.load_directory_for_section(lid, p);
        }
    }

    pub fn force_refresh_all(&mut self) {
        // F5 時は伏せていたパスも実体の有無を確かめ直して再表示を許可する
        self.hidden_deleted_paths.retain(|p| !p.exists());
        self.preview_cache.invalidate();
        self.reload_all_sections();
    }

    pub fn trigger_undo(&mut self) {
        if let Some(record) = self.undo_stack.pop() {
            undo::spawn_undo(&self.rt, self.tx.clone(), record);
        }
    }

    fn reload_affected_sections(&mut self, affected_dirs: &[PathBuf]) {
        if affected_dirs.is_empty() {
            self.reload_all_sections();
            return;
        }
        let affected_set: HashSet<&Path> = affected_dirs.iter().map(PathBuf::as_path).collect();
        let mut loads = Vec::new();
        for tab in &self.tabs {
            for lane in &tab.lanes {
                for col in &lane.columns {
                    for sec in &col.sections {
                        if affected_set.contains(sec.path.as_path()) {
                            loads.push((lane.id, sec.path.clone()));
                        }
                    }
                }
            }
        }
        for (lid, p) in loads {
            self.load_directory_for_section(lid, p);
        }
    }

    pub fn add_tab(&mut self, path: PathBuf) {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("New Tab")
            .to_string();
        let new_tab = Tab::new(name, path.clone(), &mut self.next_lane_id);
        let lid = new_tab.lanes[0].id;
        self.tabs.push(new_tab);
        self.load_directory_for_section(lid, path);
        self.active_tab_idx = self.tabs.len() - 1;
        self.tabs[self.active_tab_idx].update_name();
        self.mark_session_dirty();
    }

    pub fn close_active_tab(&mut self) {
        if self.tabs.len() > 1 {
            self.tabs.remove(self.active_tab_idx);
            self.active_tab_idx = self.active_tab_idx.min(self.tabs.len() - 1);
            self.mark_session_dirty();
        }
    }

    pub fn next_tab(&mut self) {
        if !self.tabs.is_empty() {
            self.active_tab_idx = (self.active_tab_idx + 1) % self.tabs.len();
            self.mark_session_dirty();
        }
    }

    pub fn prev_tab(&mut self) {
        if !self.tabs.is_empty() {
            if self.active_tab_idx == 0 {
                self.active_tab_idx = self.tabs.len() - 1;
            } else {
                self.active_tab_idx -= 1;
            }
            self.mark_session_dirty();
        }
    }

    pub fn add_lane_to_active_tab(&mut self, path: PathBuf) {
        let lane_id = self.next_lane_id;
        self.next_lane_id += 1;
        let lane = Lane::new_with_root(lane_id, path.clone());
        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            tab.lanes.push(lane);
            tab.update_name();
        }
        self.load_directory_for_section(lane_id, path);
        self.mark_session_dirty();
    }

    pub fn change_lane_path(&mut self, lane_idx: usize, new_path: PathBuf) {
        let mut load_lid = None;
        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            if let Some(lane) = tab.lanes.get_mut(lane_idx) {
                load_lid = Some(lane.id);
                lane.navigate_to(new_path.clone());
            }
            tab.update_name();
        }
        if let Some(lid) = load_lid {
            self.record_recent_path(&new_path);
            self.load_directory_for_section(lid, new_path);
            self.mark_session_dirty();
        }
    }

    pub fn lane_go_back(&mut self, lane_idx: usize) {
        let mut target = None;
        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            if let Some(lane) = tab.lanes.get_mut(lane_idx) {
                if let Some(prev) = lane.go_back() {
                    target = Some((lane.id, prev));
                }
            }
            tab.update_name();
        }
        if let Some((lid, p)) = target {
            self.load_directory_for_section(lid, p);
            self.mark_session_dirty();
        }
    }

    pub fn lane_go_forward(&mut self, lane_idx: usize) {
        let mut target = None;
        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            if let Some(lane) = tab.lanes.get_mut(lane_idx) {
                if let Some(next) = lane.go_forward() {
                    target = Some((lane.id, next));
                }
            }
            tab.update_name();
        }
        if let Some((lid, p)) = target {
            self.load_directory_for_section(lid, p);
            self.mark_session_dirty();
        }
    }

    pub fn select_entries(
        &mut self,
        tab_idx: usize,
        lane_idx: usize,
        col_idx: usize,
        paths: Vec<PathBuf>,
        multi_select: bool,
        toggle: bool,
    ) {
        let mut load_targets = Vec::new();
        let mut lane_id = 0;

        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.last_active_lane_idx = lane_idx;
            if let Some(lane) = tab.lanes.get_mut(lane_idx) {
                lane_id = lane.id;
                if !multi_select {
                    lane.columns.truncate(col_idx + 1);
                    lane.selected_paths.truncate(col_idx + 1);
                    while lane.selected_paths.len() <= col_idx {
                        lane.selected_paths.push(HashSet::new());
                    }
                    lane.selected_paths[col_idx].clear();
                }
                while lane.selected_paths.len() <= col_idx {
                    lane.selected_paths.push(HashSet::new());
                }

                if paths.len() == 1 {
                    self.preview_path = Some(paths[0].clone());
                } else if paths.is_empty() {
                    self.preview_path = None;
                }

                for path in paths {
                    if toggle && lane.selected_paths[col_idx].contains(&path) {
                        lane.selected_paths[col_idx].remove(&path);
                    } else {
                        lane.selected_paths[col_idx].insert(path);
                    }
                }

                if let Some(selected_set) = lane.selected_paths.get(col_idx) {
                    let mut new_sections = Vec::new();
                    let mut sorted: Vec<_> = selected_set.iter().cloned().collect();
                    sorted.sort();
                    for path in sorted {
                        // 実体ディレクトリ、または .lnk が指すディレクトリを透過的に展開
                        let target_dir = if path.is_dir() {
                            Some(path.clone())
                        } else {
                            lane.columns
                                .get(col_idx)
                                .and_then(|c| {
                                    c.sections.iter().find_map(|s| {
                                        s.entries
                                            .iter()
                                            .find(|e| e.path == path)
                                            .and_then(|e| e.resolved_dir_target.clone())
                                    })
                                })
                                .or_else(|| crate::shortcut_lnk::resolve_lnk_dir_target(&path))
                        };
                        if let Some(dir) = target_dir {
                            new_sections.push(Section::new(dir.clone()));
                            load_targets.push(dir);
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

        for path in load_targets {
            self.load_directory_for_section(lane_id, path);
        }
        self.mark_session_dirty();
    }

    pub fn current_active_dir(&self) -> Option<PathBuf> {
        let tab = self.tabs.get(self.active_tab_idx)?;
        let (l_idx, c_idx) = self
            .active_lane_idx
            .zip(self.active_col_idx)
            .unwrap_or_else(|| {
                let l = tab.last_active_lane_idx.min(tab.lanes.len().saturating_sub(1));
                (l, 0)
            });
        tab.lanes
            .get(l_idx)
            .and_then(|l| l.columns.get(c_idx).or_else(|| l.columns.first()))
            .and_then(|c| c.sections.first())
            .map(|s| s.path.clone())
    }

    pub fn navigate_active_tab_last_active_lane(&mut self, path: PathBuf) {
        if self.tabs.is_empty() {
            return;
        }
        if path.is_file() {
            let _ = open::that(&path);
            return;
        }
        let t_idx = self.active_tab_idx;
        let l_idx = {
            let tab = &self.tabs[t_idx];
            if tab.lanes.is_empty() {
                return;
            }
            tab.last_active_lane_idx.min(tab.lanes.len() - 1)
        };
        self.change_lane_path(l_idx, path);
    }

    pub fn delete_target(&mut self) {
        if let (Some(l_idx), Some(c_idx)) = (self.hovered_lane_idx, self.hovered_col_idx) {
            let tab_idx = self.active_tab_idx;
            if let Some(tab) = self.tabs.get_mut(tab_idx) {
                if let Some(lane) = tab.lanes.get_mut(l_idx) {
                    if lane.columns.len() > 1 {
                        if c_idx < lane.columns.len() {
                            lane.columns.remove(c_idx);
                        }
                        if c_idx < lane.selected_paths.len() {
                            lane.selected_paths.remove(c_idx);
                        }
                        if c_idx == 0 {
                            if let Some(first_sec) =
                                lane.columns.first().and_then(|c| c.sections.first())
                            {
                                lane.path_input = first_sec.path.to_string_lossy().to_string();
                            }
                        }
                    } else if tab.lanes.len() > 1 {
                        tab.lanes.remove(l_idx);
                    }
                }
                tab.update_name();
            }
            self.mark_session_dirty();
        }
    }

    fn process_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                AppMessage::DirectoryLoaded {
                    lane_id,
                    path,
                    mut entries,
                } => {
                    // 実体が再作成されていた場合は伏せ札を自動解除する
                    if !self.hidden_deleted_paths.is_empty() {
                        for e in &entries {
                            if self.hidden_deleted_paths.contains(&e.path) && e.path.exists() {
                                self.hidden_deleted_paths.remove(&e.path);
                            }
                        }
                        entries.retain(|e| !self.hidden_deleted_paths.contains(&e.path));
                    }
                    for tab in &mut self.tabs {
                        if let Some(lane) = tab.lanes.iter_mut().find(|l| l.id == lane_id) {
                            for col in &mut lane.columns {
                                if let Some(sec) = col.sections.iter_mut().find(|s| s.path == path)
                                {
                                    sec.set_entries(entries);
                                    break;
                                }
                            }
                            break;
                        }
                    }
                }
                AppMessage::FileOperationProgress {
                    op_id,
                    completed,
                    total,
                    current_item,
                } => {
                    if let Some(op) = &mut self.active_file_op {
                        if op.id == op_id {
                            op.completed = completed;
                            op.total = total;
                            op.current_item = current_item;
                        }
                    }
                }
                AppMessage::FileOperationFinished {
                    op_id,
                    affected_dirs,
                    removed_paths,
                    restored_paths,
                    errors,
                    undo_record,
                } => {
                    if let Some(finished_id) = op_id {
                        if self.active_file_op.as_ref().is_some_and(|o| o.id == finished_id) {
                            self.active_file_op = None;
                        }
                    }
                    // 作り直し・Undo復元されたパスの伏せ札を解除
                    for p in &restored_paths {
                        self.hidden_deleted_paths.remove(p);
                    }
                    // 移動元・削除対象を全タブ・全レーンから即座に伏せる（SMB ゴースト対策）
                    if !removed_paths.is_empty() {
                        let removed_set: HashSet<PathBuf> = removed_paths.into_iter().collect();
                        for p in &removed_set {
                            self.hidden_deleted_paths.insert(p.clone());
                        }
                        for tab in &mut self.tabs {
                            for lane in &mut tab.lanes {
                                for col in &mut lane.columns {
                                    for sec in &mut col.sections {
                                        sec.remove_paths(&removed_set);
                                    }
                                }
                                for sel in &mut lane.selected_paths {
                                    sel.retain(|p| !removed_set.contains(p));
                                }
                            }
                        }
                    }
                    if !errors.is_empty() {
                        self.last_errors = errors;
                    }
                    if let Some(rec) = undo_record {
                        self.undo_stack.push(rec);
                    }
                    self.preview_cache.invalidate();
                    self.reload_affected_sections(&affected_dirs);
                }
            }
            ctx.request_repaint();
        }
    }

    pub fn has_modal_dialog(&self) -> bool {
        self.pending_transfer
            .as_ref()
            .is_some_and(|p| p.active_conflict.is_some())
            || self.confirm_permanent_delete.is_some()
            || self.confirm_close_during_op
    }

    pub fn execute_permanent_delete(&mut self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            file_ops::spawn_permanent_delete(&self.rt, self.tx.clone(), paths);
        }
    }

    pub fn start_transfer(&mut self, paths: Vec<PathBuf>, dest_dir: PathBuf, action: ClipboardAction) {
        if paths.is_empty() {
            return;
        }
        self.pending_transfer = Some(PendingTransfer {
            remaining: VecDeque::from(paths),
            dest_dir,
            action,
            apply_all: None,
            planned_pairs: Vec::new(),
            active_conflict: None,
        });
        self.advance_pending_transfer();
    }

    pub fn resolve_active_conflict(&mut self, resolution: ConflictResolution, apply_all: bool) {
        let Some(pending) = self.pending_transfer.as_mut() else {
            return;
        };
        if resolution == ConflictResolution::CancelAll {
            self.pending_transfer = None;
            return;
        }
        if apply_all {
            pending.apply_all = Some(resolution);
        }
        if let Some(conflict) = pending.active_conflict.take() {
            if let Some(target) = file_ops::resolve_conflict_target(
                &conflict.src.path,
                &conflict.dst.path,
                resolution,
            ) {
                pending.planned_pairs.push((conflict.src.path, target));
            }
        }
        self.advance_pending_transfer();
    }

    fn advance_pending_transfer(&mut self) {
        let mut finished: Option<(Vec<(PathBuf, PathBuf)>, ClipboardAction)> = None;

        if let Some(pending) = self.pending_transfer.as_mut() {
            while let Some(src) = pending.remaining.pop_front() {
                let Some(name) = src.file_name() else {
                    continue;
                };
                let default_target = pending.dest_dir.join(name);
                if src == default_target {
                    continue;
                }
                if default_target.exists() {
                    if let Some(res) = pending.apply_all {
                        if let Some(target) =
                            file_ops::resolve_conflict_target(&src, &default_target, res)
                        {
                            pending.planned_pairs.push((src, target));
                        }
                    } else {
                        pending.active_conflict = Some(ConflictPrompt {
                            src: file_ops::summarize_path_meta(&src),
                            dst: file_ops::summarize_path_meta(&default_target),
                            apply_to_all: false,
                        });
                        return;
                    }
                } else {
                    pending.planned_pairs.push((src, default_target));
                }
            }
            finished = Some((std::mem::take(&mut pending.planned_pairs), pending.action));
        }

        if let Some((pairs, action)) = finished {
            self.pending_transfer = None;
            if !pairs.is_empty() {
                let op_id = self.next_op_id;
                self.next_op_id += 1;
                let cancel_flag = Arc::new(AtomicBool::new(false));
                let label = match action {
                    ClipboardAction::Copy => "コピー中...",
                    ClipboardAction::Move => "移動中...",
                }
                .to_string();
                let total = pairs.len();
                self.active_file_op = Some(ActiveFileOp {
                    id: op_id,
                    label,
                    completed: 0,
                    total,
                    current_item: "準備中...".to_string(),
                    cancel_flag: cancel_flag.clone(),
                });
                file_ops::spawn_planned_transfer(
                    &self.rt,
                    self.tx.clone(),
                    op_id,
                    cancel_flag,
                    pairs,
                    action,
                );
            }
        }
    }

    fn execute_file_op(&mut self, op: FileOpAction) {
        match op {
            FileOpAction::Copy(paths) => {
                drag_handler::copy_to_clipboard(paths.clone());
                self.clipboard = Some(Clipboard {
                    paths,
                    action: ClipboardAction::Copy,
                });
            }
            FileOpAction::Cut(paths) => {
                self.clipboard = Some(Clipboard {
                    paths,
                    action: ClipboardAction::Move,
                });
            }
            FileOpAction::Paste(dest) => {
                if let Some(cb) = &self.clipboard {
                    let is_move = cb.action == ClipboardAction::Move;
                    let paths = cb.paths.clone();
                    let action = cb.action;
                    self.start_transfer(paths, dest, action);
                    if is_move {
                        self.clipboard = None;
                    }
                }
            }
            FileOpAction::Rename(path, name) => {
                file_ops::spawn_rename(&self.rt, self.tx.clone(), path, name);
            }
            FileOpAction::DeleteToTrash(paths) => {
                if !paths.is_empty() {
                    file_ops::spawn_trash_delete(&self.rt, self.tx.clone(), paths);
                }
            }
            FileOpAction::DeletePermanently(paths) => {
                if !paths.is_empty() {
                    self.confirm_permanent_delete = Some(paths);
                }
            }
            FileOpAction::MoveTo(paths, dest) => {
                self.start_transfer(paths, dest, ClipboardAction::Move);
            }
            FileOpAction::CopyTo(paths, dest) => {
                self.start_transfer(paths, dest, ClipboardAction::Copy);
            }
            FileOpAction::CreateEntry { is_dir, target } => {
                file_ops::spawn_create(&self.rt, self.tx.clone(), is_dir, target);
            }
            FileOpAction::Open(path) => {
                let _ = open::that(path);
            }
            FileOpAction::Reveal(path) => {
                file_ops::reveal_path(&path);
            }
        }
    }
}

impl eframe::App for FilerApp {
    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.save_session_now();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // ファイル操作実行中の終了ガード
        if ctx.input(|i| i.viewport().close_requested())
            && self.active_file_op.is_some()
            && !self.allow_close_during_op
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_close_during_op = true;
        }

        let mut actions = FrameActions::default();

        handle_global_shortcuts(self, ctx, &mut actions);

        if let Some((lid, p)) = actions.deferred_load.take() {
            self.load_directory_for_section(lid, p);
        }

        self.process_messages(ctx);

        let prev_hovered_lane = self.hovered_lane_idx;
        let prev_hovered_col = self.hovered_col_idx;
        self.hovered_lane_idx = None;
        self.hovered_col_idx = None;

        ui::status_bar::show_status_bar(self, ctx);
        ui::sidebar::show_sidebar(self, ctx);
        ui::minimap::show_minimap(self, ctx, prev_hovered_lane);
        ui::preview_panel::show_preview_panel(self, ctx);
        ui::lane_view::show_central_lanes(
            self,
            ctx,
            prev_hovered_lane,
            prev_hovered_col,
            &mut actions,
        );
        ui::palette::show_palette(self, ctx, &mut actions);
        ui::preview_panel::show_quick_look(self, ctx);
        ui::dialogs::show_dialogs(self, ctx);
        ui::lane_view::show_drag_ghost(self, ctx);

        if let Some((l_idx, c_idx, delta)) = actions.deferred_column_resize.take() {
            if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
                if let Some(lane) = tab.lanes.get_mut(l_idx) {
                    apply_column_resize(lane, c_idx, delta);
                }
            }
            self.mark_session_dirty();
        }

        if let Some(op) = actions.deferred_file_op.take() {
            self.execute_file_op(op);
        }

        self.flush_debounced_session_save();
    }
}
