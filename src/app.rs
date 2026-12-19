use crate::runtime::Runtime;
use eframe::egui;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::archive;
use crate::dir_cache::DirCache;
use crate::dir_watcher::DirWatcher;
use crate::drag_handler;
use crate::file_ops;
use crate::lane::{Column, Lane, Section, Tab};
use crate::pdf_convert;
use crate::preview::PreviewCache;
use crate::session;
use crate::shortcuts::{apply_column_resize, handle_global_shortcuts, FrameActions};
use crate::tools::{self, ExternalTool};
use crate::types::{
    ActiveFileOp, AppMessage, Clipboard, ClipboardAction, ConflictPrompt, ConflictResolution,
    FileOpAction, FileTheme, PaletteMode, PendingTransfer, PermanentDeletePrompt,
    PreparedTransferItem, QuickAccessConfig, QuickAccessItem, TabSession,
};
use crate::ui;
use crate::undo::{self, UndoStack};

const SESSION_SAVE_DEBOUNCE: Duration = Duration::from_secs(1);
/// 「中断して終了」後、各操作の後片付けを待つ最長時間
pub const CLOSE_AFTER_CANCEL_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// USB メモリの抜き差しなどを検知するため、直近に確認したドライブのビットマスクと確認時刻
    drive_mask: u32,
    last_drive_check: std::time::Instant,
    pub standard_folders: Vec<QuickAccessItem>,
    pub external_tools: Vec<ExternalTool>,
    pub recent_paths: Vec<PathBuf>,
    pub hidden_deleted_paths: HashSet<PathBuf>,
    pub dir_cache: DirCache,
    pub dir_watcher: DirWatcher,
    pub path_is_dir_cache: HashMap<PathBuf, bool>,
    pending_path_kind_checks: HashSet<PathBuf>,
    pub window_hwnd: isize,
    was_window_focused: bool,
    /// 非アクティブ中の定期再読み込みの直近実行時刻（アクティブ中は None）
    last_unfocused_poll: Option<Instant>,
    unfocused_poll_count: u32,

    // ドラッグ＆ドロップ関連
    pub dragging_paths: Option<Vec<PathBuf>>,
    pub fav_drag_idx: Option<usize>,
    pub fav_drop_target_idx: Option<usize>,
    pub sidebar_drop_hover: bool,

    // ファイル操作
    pub clipboard: Option<Clipboard>,
    /// 切り取り→貼り付けの移動が成功したら OS のクリップボードを空にするための追跡
    /// （失敗・キャンセル時は切り取り状態を残し、貼り付けし直せるようにする）
    pending_cut_clear: Option<PendingCutClear>,
    /// 内部クリップボードを記録した時点の OS クリップボード番号（変わったら他アプリでコピーされた）
    clipboard_seq: u32,
    /// 裏で解決中のネットワーク上のショートカット（解決後にフォルダとして開き直す）
    pending_lnk_open: Option<(usize, usize, usize, PathBuf)>,
    /// Ctrl+V の前フレームの押下状態（押された瞬間だけ貼り付けるため）
    pub ctrl_v_was_down: bool,
    /// `(対象パス, 編集文字列, 初回フォーカス要求フラグ)`
    pub renaming_path: Option<(PathBuf, String, bool)>,
    pub last_errors: Vec<String>,
    pub pending_transfer: Option<PendingTransfer>,
    pub confirm_permanent_delete: Option<PermanentDeletePrompt>,
    pub undo_stack: UndoStack,
    pub active_file_ops: Vec<ActiveFileOp>,
    pub next_op_id: u64,
    pub confirm_close_during_op: bool,
    pub allow_close_during_op: bool,
    /// 「中断して終了」を選んだ時刻（操作の後片付けが終わったら閉じる）
    pub closing_after_cancel: Option<Instant>,
    /// 閉じたタブの復元用履歴（Ctrl+Shift+T、最大 10 件）
    pub closed_tabs: Vec<TabSession>,
    /// ステータスバーの一時トースト通知（メッセージ, 表示開始時刻）
    pub status_toast: Option<(String, Instant)>,

    // コマンドパレット
    pub palette_open: bool,
    pub palette_input: String,
    pub palette_mode: PaletteMode,
    pub palette_selected_idx: usize,
    /// パレットを開いた瞬間の対象ペイン（マウスがパレット窓に乗っても直前のホバーペインを保持）
    pub palette_target_col: Option<(usize, usize)>,

    // プレビュー表示
    pub show_preview: bool,
    pub preview_path: Option<PathBuf>,
    pub preview_cache: PreviewCache,
    pub show_quick_look: bool,

    // 遅延処理用アクション（UIクロージャ内からの変更用）
    pub next_path_change: Option<(usize, PathBuf)>,
    pub next_selection: Option<crate::types::PendingSelection>,
    pub focus_address_bar_lane_idx: Option<usize>,
    pub focus_col_filter: Option<(usize, usize)>,
    /// キーボード選択移動時のスクロール追従先: `(lane_idx, col_idx, row_idx)`
    pub scroll_to_row: Option<(usize, usize, usize)>,

    // セッション自動保存のダーティ管理（毎フレーム書き込み防止）
    session_dirty: bool,
    last_session_dirty_at: Option<Instant>,
}

impl FilerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: Runtime) -> Self {
        Self::new_with_initial_path(cc, rt, None)
    }

    pub fn new_with_initial_path(
        cc: &eframe::CreationContext<'_>,
        rt: Runtime,
        initial_path: Option<PathBuf>,
    ) -> Self {
        ui::theme::setup_fonts(&cc.egui_ctx);

        let (tx, rx) = channel();
        let default_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\"));
        let theme = session::load_or_create_theme(&session::config_path(session::THEME_FILE));
        let quick_access =
            session::load_or_create_quick_access(&session::config_path(session::QUICK_ACCESS_FILE));
        let standard_folders = session::collect_standard_folders();
        let drives = session::collect_drives();
        let external_tools = tools::load_external_tools(&session::config_path(tools::TOOLS_FILE));
        let (tabs, active_tab_idx, next_lane_id, recent_paths, show_preview) =
            session::load_tabs_or_default(
                &session::config_path(session::SESSION_FILE),
                default_root,
            );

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
            drive_mask: session::logical_drive_mask(),
            last_drive_check: std::time::Instant::now(),
            drives,
            standard_folders,
            external_tools,
            recent_paths,
            hidden_deleted_paths: HashSet::new(),
            dir_cache: DirCache::default(),
            dir_watcher: DirWatcher::new(cc.egui_ctx.clone()),
            path_is_dir_cache: HashMap::new(),
            pending_path_kind_checks: HashSet::new(),
            window_hwnd: crate::win_chrome::extract_hwnd(cc),
            was_window_focused: true,
            last_unfocused_poll: None,
            unfocused_poll_count: 0,
            dragging_paths: None,
            fav_drag_idx: None,
            fav_drop_target_idx: None,
            sidebar_drop_hover: false,
            clipboard: None,
            pending_cut_clear: None,
            clipboard_seq: 0,
            pending_lnk_open: None,
            ctrl_v_was_down: false,
            renaming_path: None,
            last_errors: Vec::new(),
            pending_transfer: None,
            confirm_permanent_delete: None,
            undo_stack: UndoStack::default(),
            active_file_ops: Vec::new(),
            next_op_id: 1,
            confirm_close_during_op: false,
            allow_close_during_op: false,
            closing_after_cancel: None,
            closed_tabs: Vec::new(),
            status_toast: None,
            palette_open: false,
            palette_input: String::new(),
            palette_mode: PaletteMode::Command,
            palette_selected_idx: 0,
            palette_target_col: None,
            show_preview,
            preview_path: None,
            preview_cache: PreviewCache::default(),
            show_quick_look: false,
            next_path_change: None,
            next_selection: None,
            focus_address_bar_lane_idx: None,
            focus_col_filter: None,
            scroll_to_row: None,
            session_dirty: false,
            last_session_dirty_at: None,
        };

        app.reload_all_sections();
        if let Some(arg_path) = initial_path {
            let target_dir = if arg_path.is_file() {
                arg_path.parent().map(Path::to_path_buf)
            } else if arg_path.is_dir() {
                Some(arg_path)
            } else {
                None
            };
            if let Some(dir) = target_dir {
                app.add_tab(dir);
            }
        }
        app
    }

    pub fn show_toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), Instant::now()));
    }

    pub fn mark_session_dirty(&mut self) {
        self.session_dirty = true;
        self.last_session_dirty_at = Some(Instant::now());
    }

    pub fn toggle_preview(&mut self) {
        self.show_preview = !self.show_preview;
        self.mark_session_dirty();
    }

    pub fn save_session_now(&mut self) {
        session::save_session_file(
            &self.tabs,
            self.active_tab_idx,
            &self.recent_paths,
            self.show_preview,
            &session::config_path(session::SESSION_FILE),
        );
        self.session_dirty = false;
        self.last_session_dirty_at = None;
    }

    pub fn record_recent_path(&mut self, path: &Path) {
        if path.as_os_str().is_empty() || self.path_is_dir_cache.get(path) == Some(&false) {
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
        // キャッシュがあれば即座に反映し、裏で最新一覧を再検証する (Stale-While-Revalidate)
        if let Some(mut cached) = self.dir_cache.get(&path) {
            if cached
                .iter()
                .any(|e| self.hidden_deleted_paths.contains(&e.path))
            {
                std::sync::Arc::make_mut(&mut cached)
                    .retain(|e| !self.hidden_deleted_paths.contains(&e.path));
            }
            for tab in &mut self.tabs {
                if let Some(lane) = tab.lanes.iter_mut().find(|l| l.id == lane_id) {
                    for col in &mut lane.columns {
                        if let Some(sec) = col.sections.iter_mut().find(|s| s.path == path) {
                            sec.set_entries(cached);
                            break;
                        }
                    }
                    break;
                }
            }
        }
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

    /// UI 描画中に同期 `is_dir()`（特にオフライン SMB での長時間フリーズ）が走らないよう、
    /// 未キャッシュのパスはバックグラウンドで判定し、完了までは拡張子有無から暫定値を返す。
    pub fn cached_is_dir(&mut self, path: &Path) -> bool {
        if let Some(&is_dir) = self.path_is_dir_cache.get(path) {
            return is_dir;
        }
        if !self.pending_path_kind_checks.contains(path) {
            let owned = path.to_path_buf();
            self.pending_path_kind_checks.insert(owned.clone());
            let tx = self.tx.clone();
            self.rt.spawn_for_path(&owned.clone(), move || {
                let is_dir = owned.is_dir();
                let _ = tx.send(AppMessage::PathKindResolved {
                    path: owned,
                    is_dir,
                });
            });
        }
        // ドライブ直下または拡張子なしならフォルダとみなす暫定値
        path.extension().is_none()
    }

    pub fn force_refresh_all(&mut self) {
        // F5 時は伏せ札をすべて解除し、最新の一覧をバックグラウンドから取り直す
        self.hidden_deleted_paths.clear();
        self.dir_cache.invalidate_all();
        self.dir_watcher.clear_failed();
        self.path_is_dir_cache.clear();
        self.pending_path_kind_checks.clear();
        self.preview_cache.invalidate();
        self.reload_all_sections();
    }

    /// 指定レーン内のセクションをキャッシュ破棄して再読み込みする
    pub fn refresh_lane(&mut self, lane_idx: usize) {
        let mut loads = Vec::new();
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            if let Some(lane) = tab.lanes.get(lane_idx) {
                for col in &lane.columns {
                    for sec in &col.sections {
                        loads.push((lane.id, sec.path.clone()));
                    }
                }
            }
        }
        for (_, p) in &loads {
            self.dir_cache.invalidate(p);
            self.hidden_deleted_paths
                .retain(|hp| hp.parent() != Some(p.as_path()));
        }
        for (lid, p) in loads {
            file_ops::spawn_load_directory(&self.rt, self.tx.clone(), lid, p);
        }
    }

    /// アクティブタブで開いている全セクションを裏で静かに再取得する（フォーカス復帰時用）
    fn refresh_active_tab_silently(&mut self) {
        let mut loads = Vec::new();
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            for lane in &tab.lanes {
                for col in &lane.columns {
                    for sec in &col.sections {
                        loads.push((lane.id, sec.path.clone()));
                    }
                }
            }
        }
        for (lid, p) in loads {
            file_ops::spawn_load_directory(&self.rt, self.tx.clone(), lid, p);
        }
    }

    fn poll_filesystem_watcher(&mut self, ctx: &egui::Context, is_focused: bool) {
        let mut open_dirs = HashSet::new();
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            for lane in &tab.lanes {
                for col in &lane.columns {
                    for sec in &col.sections {
                        open_dirs.insert(sec.path.clone());
                    }
                }
            }
        }

        if is_focused {
            self.dir_watcher.sync_watched_dirs(&open_dirs);
            self.last_unfocused_poll = None;
        } else {
            // 非アクティブ中は監視ハンドルを手放す。子フォルダを監視していると、
            // エクスプローラー等から親フォルダをリネーム・移動できなくなるため。
            // 代わりにハンドルを保持しない定期再読み込みで表示を追従させる。
            self.dir_watcher.sync_watched_dirs(&HashSet::new());
            self.poll_while_unfocused(ctx, &open_dirs);
        }

        let (changed_dirs, has_pending) = self.dir_watcher.poll_changed_dirs();
        if !changed_dirs.is_empty() {
            for dir in &changed_dirs {
                self.dir_cache.invalidate(dir);
            }
            self.reload_affected_sections(&changed_dirs);
        }
        if has_pending {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    /// 非アクティブ中の代替更新：ローカルは 2 秒、ネットワークは 10 秒ごとに裏で再列挙する
    /// （内容が変わった時だけ表示が更新される）
    fn poll_while_unfocused(&mut self, ctx: &egui::Context, open_dirs: &HashSet<PathBuf>) {
        const LOCAL_INTERVAL: Duration = Duration::from_secs(2);
        const NETWORK_EVERY: u32 = 5;

        ctx.request_repaint_after(LOCAL_INTERVAL);
        let due = self
            .last_unfocused_poll
            .is_none_or(|t| t.elapsed() >= LOCAL_INTERVAL);
        if self.last_unfocused_poll.is_none() {
            // 非アクティブになった直後は監視で反映済みなので、次の周期から再読み込みする
            self.last_unfocused_poll = Some(Instant::now());
            self.unfocused_poll_count = 0;
            return;
        }
        if !due {
            return;
        }
        self.last_unfocused_poll = Some(Instant::now());
        self.unfocused_poll_count = self.unfocused_poll_count.wrapping_add(1);
        let include_network = self.unfocused_poll_count.is_multiple_of(NETWORK_EVERY);

        let mut loads = Vec::new();
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            for lane in &tab.lanes {
                for col in &lane.columns {
                    for sec in &col.sections {
                        if open_dirs.contains(&sec.path)
                            && (include_network || !file_ops::is_network_path(&sec.path))
                        {
                            loads.push((lane.id, sec.path.clone()));
                        }
                    }
                }
            }
        }
        for (lid, p) in loads {
            file_ops::spawn_poll_directory(&self.rt, self.tx.clone(), lid, p);
        }
    }

    pub fn trigger_undo(&mut self) {
        if let Some(record) = self.undo_stack.pop() {
            undo::spawn_undo(&self.rt, self.tx.clone(), record);
            // 結果は完了通知（UndoCompleted）を受けてから表示する
            self.show_toast("↩ 取り消し中...");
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

    pub fn switch_tab(&mut self, idx: usize) {
        if idx < self.tabs.len() && idx != self.active_tab_idx {
            self.active_tab_idx = idx;
            self.active_lane_idx = None;
            self.active_col_idx = None;
            self.mark_session_dirty();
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
        self.active_lane_idx = None;
        self.active_col_idx = None;
        self.tabs[self.active_tab_idx].update_name();
        self.mark_session_dirty();
    }

    pub fn close_active_tab(&mut self) {
        self.close_tab(self.active_tab_idx);
    }

    pub fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() > 1 && idx < self.tabs.len() {
            let removed = self.tabs.remove(idx);
            self.closed_tabs.push(session::tab_to_session(&removed));
            if self.closed_tabs.len() > 10 {
                self.closed_tabs.remove(0);
            }
            if self.active_tab_idx >= self.tabs.len() {
                self.active_tab_idx = self.tabs.len() - 1;
            } else if idx < self.active_tab_idx {
                self.active_tab_idx = self.active_tab_idx.saturating_sub(1);
            }
            self.active_lane_idx = None;
            self.active_col_idx = None;
            self.mark_session_dirty();
        }
    }

    pub fn reopen_closed_tab(&mut self) {
        let Some(ts) = self.closed_tabs.pop() else {
            return;
        };
        if let Some(tab) = session::restore_single_tab(ts, &mut self.next_lane_id) {
            let mut loads = Vec::new();
            for lane in &tab.lanes {
                for col in &lane.columns {
                    for sec in &col.sections {
                        loads.push((lane.id, sec.path.clone()));
                    }
                }
            }
            let name = tab.name.clone();
            self.tabs.push(tab);
            self.active_tab_idx = self.tabs.len() - 1;
            self.active_lane_idx = None;
            self.active_col_idx = None;
            for (lid, p) in loads {
                self.load_directory_for_section(lid, p);
            }
            self.mark_session_dirty();
            self.show_toast(format!("タブ「{}」を復元しました", name));
        }
    }

    pub fn next_tab(&mut self) {
        if !self.tabs.is_empty() {
            self.active_tab_idx = (self.active_tab_idx + 1) % self.tabs.len();
            self.active_lane_idx = None;
            self.active_col_idx = None;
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
            self.active_lane_idx = None;
            self.active_col_idx = None;
            self.mark_session_dirty();
        }
    }

    pub fn add_lane_to_active_tab(&mut self, path: PathBuf) {
        let lane_id = self.next_lane_id;
        self.next_lane_id += 1;
        let lane = Lane::new_with_root(lane_id, path.clone());
        let mut new_lane_idx = None;
        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            tab.lanes.push(lane);
            let idx = tab.lanes.len() - 1;
            tab.last_active_lane_idx = idx;
            new_lane_idx = Some(idx);
            tab.update_name();
        }
        if let Some(idx) = new_lane_idx {
            self.active_lane_idx = Some(idx);
            self.active_col_idx = Some(0);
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
                tab.last_active_lane_idx = lane_idx;
            }
            tab.update_name();
        }
        if let Some(lid) = load_lid {
            self.active_lane_idx = Some(lane_idx);
            self.active_col_idx = Some(0);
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
                    tab.last_active_lane_idx = lane_idx;
                }
            }
            tab.update_name();
        }
        if let Some((lid, p)) = target {
            self.active_lane_idx = Some(lane_idx);
            self.active_col_idx = Some(0);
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
                    tab.last_active_lane_idx = lane_idx;
                }
            }
            tab.update_name();
        }
        if let Some((lid, p)) = target {
            self.active_lane_idx = Some(lane_idx);
            self.active_col_idx = Some(0);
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
        let mut pending_lnks: Vec<PathBuf> = Vec::new();

        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.last_active_lane_idx = lane_idx;
            if let Some(lane) = tab.lanes.get_mut(lane_idx) {
                lane_id = lane.id;
                if !multi_select {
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
                    let mut new_dirs = Vec::new();
                    let mut sorted: Vec<_> = selected_set.iter().cloned().collect();
                    sorted.sort();
                    for path in sorted {
                        // 実体ディレクトリ、または .lnk が指すディレクトリを透過的に展開する。
                        // 一覧取得時の情報を使い、UI スレッドで is_dir() 等の I/O（SMB だと固まる）をしない。
                        let entry = lane.columns.get(col_idx).and_then(|c| {
                            c.sections
                                .iter()
                                .find_map(|s| s.entries.iter().find(|e| e.path == path))
                        });
                        let target_dir = match entry {
                            Some(e) if e.is_dir => Some(path.clone()),
                            Some(e) if e.resolved_dir_target.is_some() => {
                                e.resolved_dir_target.clone()
                            }
                            Some(_) if is_lnk_path(&path) => {
                                // 後追い解決で見つからなかった（リンク先が切断中の NAS 等）ショートカット。
                                // ここで同期解決すると UI が固まるため、裏で解決し、フォルダなら開き直す
                                pending_lnks.push(path.clone());
                                None
                            }
                            Some(_) => None,
                            // 一覧に無いパス（パレット経由など）：判定済みならそれを使い、
                            // ネットワーク上なら UI スレッドで stat しない
                            None => match self.path_is_dir_cache.get(&path) {
                                Some(&is_dir) => is_dir.then(|| path.clone()),
                                None if file_ops::is_network_path(&path) => None,
                                None => path.is_dir().then(|| path.clone()),
                            },
                        };
                        if let Some(dir) = target_dir {
                            new_dirs.push(dir);
                        }
                    }
                    // フォルダが選ばれた時だけ右ペインを更新する。
                    // ファイル選択や選択解除時は、既に開いている右ペインを消さずに維持する。
                    if !new_dirs.is_empty() {
                        let same_as_existing =
                            lane.columns.get(col_idx + 1).is_some_and(|next_col| {
                                next_col.sections.len() == new_dirs.len()
                                    && next_col
                                        .sections
                                        .iter()
                                        .zip(new_dirs.iter())
                                        .all(|(s, d)| &s.path == d)
                            });

                        if !same_as_existing {
                            let new_sections: Vec<Section> =
                                new_dirs.iter().cloned().map(Section::new).collect();
                            load_targets.extend(new_dirs);
                            if lane.columns.len() <= col_idx + 1 {
                                lane.columns.push(Column::new(new_sections));
                                lane.selected_paths.push(HashSet::new());
                            } else {
                                lane.columns.truncate(col_idx + 2);
                                lane.selected_paths.truncate(col_idx + 2);
                                lane.columns[col_idx + 1].sections = new_sections;
                                lane.columns[col_idx + 1].filter_query.clear();
                                lane.columns[col_idx + 1].filter_open = false;
                                if let Some(next_sel) = lane.selected_paths.get_mut(col_idx + 1) {
                                    next_sel.clear();
                                }
                            }
                        }
                    }
                }
            }
            tab.update_name();
        }

        for path in load_targets {
            self.load_directory_for_section(lane_id, path);
        }
        if let Some(lnk) = pending_lnks.into_iter().next() {
            self.pending_lnk_open = Some((tab_idx, lane_idx, col_idx, lnk.clone()));
            let tx = self.tx.clone();
            self.rt.spawn_for_path(&lnk.clone(), move || {
                if let Some(target) = crate::shortcut_lnk::resolve_lnk_dir_target(&lnk) {
                    let dir_path = lnk.parent().map(Path::to_path_buf).unwrap_or_default();
                    let _ = tx.send(AppMessage::LnkTargetsResolved {
                        lane_id,
                        dir_path,
                        resolved: vec![(lnk, target)],
                    });
                }
            });
        }
        self.mark_session_dirty();
    }

    pub fn current_active_dir(&self) -> Option<PathBuf> {
        let tab = self.tabs.get(self.active_tab_idx)?;
        let (l_idx, c_idx) = self
            .active_lane_idx
            .zip(self.active_col_idx)
            .unwrap_or_else(|| {
                let l = tab
                    .last_active_lane_idx
                    .min(tab.lanes.len().saturating_sub(1));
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
        // 既知のファイル（またはローカルファイル）は関連付け起動。ネットワークパスでは UI スレッドで同期 stat しない。
        let is_known_file = match self.path_is_dir_cache.get(&path) {
            Some(&is_dir) => !is_dir,
            None => !file_ops::is_network_path(&path) && path.is_file(),
        };
        if is_known_file {
            if let Err(e) = file_ops::open_path(&path) {
                self.last_errors = vec![e];
            }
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
                        tab.last_active_lane_idx = tab
                            .last_active_lane_idx
                            .min(tab.lanes.len().saturating_sub(1));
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
                    error,
                    keep_lnk_targets,
                } => {
                    if keep_lnk_targets {
                        if let Some(prev) = self.dir_cache.get(&path) {
                            let known: HashMap<&Path, &PathBuf> = prev
                                .iter()
                                .filter_map(|e| {
                                    e.resolved_dir_target
                                        .as_ref()
                                        .map(|t| (e.path.as_path(), t))
                                })
                                .collect();
                            if !known.is_empty() {
                                for e in &mut entries {
                                    if e.resolved_dir_target.is_none() {
                                        if let Some(t) = known.get(e.path.as_path()) {
                                            e.resolved_dir_target = Some((*t).clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(err) = error {
                        // 読めなかった時はキャッシュを汚さず、表示中の一覧（あれば）を残したままエラーを示す
                        self.dir_cache.invalidate(&path);
                        for tab in &mut self.tabs {
                            if let Some(lane) = tab.lanes.iter_mut().find(|l| l.id == lane_id) {
                                for col in &mut lane.columns {
                                    if let Some(sec) =
                                        col.sections.iter_mut().find(|s| s.path == path)
                                    {
                                        sec.set_load_error(err);
                                        break;
                                    }
                                }
                                break;
                            }
                        }
                        ctx.request_repaint();
                        continue;
                    }
                    // バックグラウンド列挙に現れた項目は、ローカルであれば実在確定として伏せ札を解除する
                    if !self.hidden_deleted_paths.is_empty() {
                        if !file_ops::is_network_path(&path) {
                            for e in &entries {
                                self.hidden_deleted_paths.remove(&e.path);
                            }
                        } else {
                            entries.retain(|e| !self.hidden_deleted_paths.contains(&e.path));
                        }
                    }
                    let entries: crate::types::EntryList = std::sync::Arc::new(entries);
                    self.dir_cache.insert(path.clone(), entries.clone());
                    for tab in &mut self.tabs {
                        if let Some(lane) = tab.lanes.iter_mut().find(|l| l.id == lane_id) {
                            for col in &mut lane.columns {
                                if let Some(sec) = col.sections.iter_mut().find(|s| s.path == path)
                                {
                                    if sec.is_loading
                                        || sec.load_error.is_some()
                                        || sec.entries != entries
                                    {
                                        sec.set_entries(entries);
                                    }
                                    break;
                                }
                            }
                            break;
                        }
                    }
                }
                AppMessage::LnkTargetsResolved {
                    lane_id,
                    dir_path,
                    resolved,
                } => {
                    self.dir_cache
                        .apply_resolved_lnk_targets(&dir_path, &resolved);
                    for tab in &mut self.tabs {
                        if let Some(lane) = tab.lanes.iter_mut().find(|l| l.id == lane_id) {
                            for col in &mut lane.columns {
                                if let Some(sec) =
                                    col.sections.iter_mut().find(|s| s.path == dir_path)
                                {
                                    sec.apply_resolved_lnk_targets(&resolved);
                                    break;
                                }
                            }
                            break;
                        }
                    }
                    // 解決待ちだったショートカットがまだ単独選択されていれば、フォルダとして開き直す
                    if let Some((t, l, c, lnk)) = self.pending_lnk_open.take() {
                        let still_selected = self
                            .tabs
                            .get(t)
                            .and_then(|tab| tab.lanes.get(l))
                            .and_then(|lane| lane.selected_paths.get(c))
                            .is_some_and(|sel| sel.len() == 1 && sel.contains(&lnk));
                        if resolved.iter().any(|(p, _)| p == &lnk) {
                            if still_selected {
                                self.select_entries(t, l, c, vec![lnk], false, false);
                            }
                        } else {
                            self.pending_lnk_open = Some((t, l, c, lnk));
                        }
                    }
                }
                AppMessage::UndoCompleted { ok } => {
                    if ok {
                        self.show_toast("↩ 直前の操作を取り消しました");
                    } else {
                        self.show_toast("⚠ 取り消しに失敗した項目があります（詳細はエラー表示）");
                    }
                }
                AppMessage::PathKindResolved { path, is_dir } => {
                    self.pending_path_kind_checks.remove(&path);
                    self.path_is_dir_cache.insert(path, is_dir);
                }
                AppMessage::TransferPrepared {
                    request_id,
                    items,
                    dest_dir,
                    action,
                } => {
                    if items.is_empty() {
                        self.forget_cut_clear_for_request(request_id);
                    } else {
                        self.pending_transfer = Some(PendingTransfer {
                            request_id,
                            remaining: VecDeque::from(items),
                            dest_dir,
                            action,
                            apply_all: None,
                            planned_pairs: Vec::new(),
                            active_conflict: None,
                        });
                        self.advance_pending_transfer();
                    }
                }
                AppMessage::FileOperationProgress {
                    op_id,
                    completed,
                    total,
                    current_item,
                } => {
                    if let Some(op) = self.active_file_ops.iter_mut().find(|o| o.id == op_id) {
                        op.completed = completed;
                        op.total = total;
                        op.current_item = current_item;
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
                        self.active_file_ops.retain(|o| o.id != finished_id);
                        self.finish_cut_clear(finished_id, errors.is_empty());
                    }
                    // 作り直し・Undo復元されたパスの伏せ札を解除
                    for p in &restored_paths {
                        self.hidden_deleted_paths.remove(p);
                    }
                    // 移動元・削除対象を全タブ・全レーンから即座に伏せる（SMB ゴースト対策）
                    if !removed_paths.is_empty() {
                        let removed_set: HashSet<PathBuf> = removed_paths.into_iter().collect();
                        self.dir_cache.remove_paths(&removed_set);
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
                        for e in &errors {
                            crate::applog::write("OPERROR", e);
                        }
                        self.last_errors = errors;
                    }
                    if let Some(rec) = undo_record {
                        self.undo_stack.push(rec);
                    }
                    for dir in &affected_dirs {
                        self.dir_cache.invalidate(dir);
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
            || self.closing_after_cancel.is_some()
    }

    pub fn execute_permanent_delete(&mut self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            file_ops::spawn_permanent_delete(&self.rt, self.tx.clone(), paths);
        }
    }

    pub fn start_transfer(
        &mut self,
        paths: Vec<PathBuf>,
        dest_dir: PathBuf,
        action: ClipboardAction,
    ) {
        self.start_transfer_inner(paths, dest_dir, action, false);
    }

    /// 切り取り貼り付けの準備が空振り（移動対象なし）・キャンセルされた時は、切り取り状態を残す
    fn forget_cut_clear_for_request(&mut self, request_id: u64) {
        if self
            .pending_cut_clear
            .as_ref()
            .is_some_and(|c| c.request_id == request_id)
        {
            self.pending_cut_clear = None;
        }
    }

    /// 切り取り貼り付けの移動が終わった：エラーなく完了した時だけ OS のクリップボードを空にする。
    /// 途中で他アプリが別の物をコピーしていたら、そちらは消さない。
    fn finish_cut_clear(&mut self, op_id: u64, succeeded: bool) {
        let Some(cut) = self.pending_cut_clear.as_ref() else {
            return;
        };
        if cut.op_id != Some(op_id) {
            return;
        }
        let seq = cut.clipboard_seq;
        self.pending_cut_clear = None;
        if succeeded && drag_handler::clipboard_sequence() == seq {
            self.clipboard = None;
            drag_handler::clear_clipboard();
        }
    }

    /// `duplicate_in_place`: 同じフォルダへのコピー時に別名で複製するか（貼り付け時のみ true。
    /// ドラッグで誤って同じフォルダへ落とした時に複製が増えないようにする）
    fn start_transfer_inner(
        &mut self,
        paths: Vec<PathBuf>,
        dest_dir: PathBuf,
        action: ClipboardAction,
        duplicate_in_place: bool,
    ) -> u64 {
        if paths.is_empty() {
            return 0;
        }
        let request_id = self.next_op_id;
        self.next_op_id += 1;
        // 大量ファイル・SMB 上でも UI スレッドを止めないよう、事前衝突チェックをバックグラウンドで実行する
        file_ops::spawn_prepare_transfer(
            &self.rt,
            self.tx.clone(),
            request_id,
            paths,
            dest_dir,
            action,
            duplicate_in_place,
        );
        request_id
    }

    pub fn resolve_active_conflict(&mut self, resolution: ConflictResolution, apply_all: bool) {
        let Some(pending) = self.pending_transfer.as_mut() else {
            return;
        };
        if resolution == ConflictResolution::CancelAll {
            let request_id = pending.request_id;
            self.pending_transfer = None;
            self.forget_cut_clear_for_request(request_id);
            return;
        }
        if apply_all {
            pending.apply_all = Some(resolution);
        }
        if let Some(conflict) = pending.active_conflict.take() {
            if let Some(target) = file_ops::resolve_prepared_conflict(
                &conflict.src,
                &conflict.dst,
                &conflict.rename_target,
                resolution,
            ) {
                pending.planned_pairs.push((conflict.src.path, target));
            }
        }
        self.advance_pending_transfer();
    }

    fn advance_pending_transfer(&mut self) {
        let mut finished: Option<(PlannedPairs, ClipboardAction, u64)> = None;

        if let Some(pending) = self.pending_transfer.as_mut() {
            while let Some(item) = pending.remaining.pop_front() {
                match item {
                    PreparedTransferItem::Ready { src, target } => {
                        pending.planned_pairs.push((src, target));
                    }
                    PreparedTransferItem::Conflict {
                        src,
                        dst,
                        rename_target,
                    } => {
                        if let Some(res) = pending.apply_all {
                            if let Some(target) =
                                file_ops::resolve_prepared_conflict(&src, &dst, &rename_target, res)
                            {
                                pending.planned_pairs.push((src.path, target));
                            }
                        } else {
                            pending.active_conflict = Some(ConflictPrompt {
                                src,
                                dst,
                                rename_target,
                                apply_to_all: false,
                            });
                            return;
                        }
                    }
                }
            }
            finished = Some((
                std::mem::take(&mut pending.planned_pairs),
                pending.action,
                pending.request_id,
            ));
        }

        if let Some((pairs, action, request_id)) = finished {
            self.pending_transfer = None;
            if pairs.is_empty() {
                self.forget_cut_clear_for_request(request_id);
            } else {
                let op_id = self.next_op_id;
                self.next_op_id += 1;
                if let Some(cut) = self
                    .pending_cut_clear
                    .as_mut()
                    .filter(|c| c.request_id == request_id)
                {
                    cut.op_id = Some(op_id);
                }
                let cancel_flag = Arc::new(AtomicBool::new(false));
                let label = match action {
                    ClipboardAction::Copy => "コピー中...",
                    ClipboardAction::Move => "移動中...",
                }
                .to_string();
                let total = pairs.len();
                self.active_file_ops.push(ActiveFileOp {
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
                let count = paths.len();
                drag_handler::copy_to_clipboard(paths.clone());
                self.clipboard_seq = drag_handler::clipboard_sequence();
                self.clipboard = Some(Clipboard {
                    paths,
                    action: ClipboardAction::Copy,
                });
                self.show_toast(format!("📋 {} 件をコピーしました", count));
            }
            FileOpAction::Cut(paths) => {
                let count = paths.len();
                // エクスプローラーへ貼り付けた時も「移動」になるよう OS のクリップボードにも載せる
                drag_handler::set_clipboard_files(paths.clone(), true);
                self.clipboard_seq = drag_handler::clipboard_sequence();
                self.clipboard = Some(Clipboard {
                    paths,
                    action: ClipboardAction::Move,
                });
                self.show_toast(format!("✂ {} 件を切り取りました", count));
            }
            FileOpAction::Paste(dest) => {
                // OS のクリップボードを正とする（エクスプローラー等でコピー／切り取りしたファイルも貼り付けられる）。
                // 開けなかった時だけ内部の記録にフォールバックする。
                let source = match drag_handler::read_clipboard_files() {
                    Ok(Some((paths, is_cut))) => {
                        let action = if is_cut {
                            ClipboardAction::Move
                        } else {
                            ClipboardAction::Copy
                        };
                        Some((paths, action))
                    }
                    Ok(None) => {
                        // テキスト等に置き換わっている：古い内部クリップボードを誤って貼り付けない
                        self.clipboard = None;
                        None
                    }
                    Err(()) => self
                        .clipboard
                        .as_ref()
                        .map(|cb| (cb.paths.clone(), cb.action)),
                };
                if let Some((paths, action)) = source {
                    let request_id = self.start_transfer_inner(paths, dest, action, true);
                    if action == ClipboardAction::Move && request_id != 0 {
                        // クリップボードは移動が成功してから空にする（衝突ダイアログでのキャンセルや
                        // 失敗時に切り取り状態が消えて、貼り付けし直せなくなるのを防ぐ）
                        self.pending_cut_clear = Some(PendingCutClear {
                            request_id,
                            op_id: None,
                            clipboard_seq: drag_handler::clipboard_sequence(),
                        });
                    }
                }
            }
            FileOpAction::Rename(path, name) => {
                file_ops::spawn_rename(&self.rt, self.tx.clone(), path, name);
            }
            FileOpAction::DeleteToTrash(paths) => {
                if !paths.is_empty() {
                    if file_ops::contains_network_path(&paths) {
                        // ネットワークドライブにはゴミ箱がないため、必ず自前確認ダイアログを表示する
                        self.confirm_permanent_delete = Some(PermanentDeletePrompt {
                            paths,
                            is_network: true,
                        });
                    } else {
                        let count = paths.len();
                        file_ops::spawn_trash_delete(&self.rt, self.tx.clone(), paths);
                        self.show_toast(format!(
                            "🗑 {} 件をゴミ箱へ移動します（Ctrl+Z で取り消し）",
                            count
                        ));
                    }
                }
            }
            FileOpAction::DeletePermanently(paths) => {
                if !paths.is_empty() {
                    let is_network = file_ops::contains_network_path(&paths);
                    self.confirm_permanent_delete =
                        Some(PermanentDeletePrompt { paths, is_network });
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
                if let Err(e) = file_ops::open_path(&path) {
                    self.last_errors = vec![e];
                }
            }
            FileOpAction::Reveal(path) => {
                file_ops::reveal_path(&path);
            }
            FileOpAction::ConvertToPdf(paths) => {
                let targets = pdf_convert::filter_convertible_files(&paths);
                if !targets.is_empty() {
                    let op_id = self.next_op_id;
                    self.next_op_id += 1;
                    let cancel_flag = Arc::new(AtomicBool::new(false));
                    let total = targets.len();
                    self.active_file_ops.push(ActiveFileOp {
                        id: op_id,
                        label: "PDF に変換中...".to_string(),
                        completed: 0,
                        total,
                        current_item: "変換エンジンを起動中...".to_string(),
                        cancel_flag: cancel_flag.clone(),
                    });
                    pdf_convert::spawn_convert_to_pdf(
                        &self.rt,
                        self.tx.clone(),
                        op_id,
                        cancel_flag,
                        targets,
                    );
                }
            }
            FileOpAction::CompressToZip(paths) => {
                if !paths.is_empty() {
                    let op_id = self.next_op_id;
                    self.next_op_id += 1;
                    let cancel_flag = Arc::new(AtomicBool::new(false));
                    let total = paths.len();
                    self.active_file_ops.push(ActiveFileOp {
                        id: op_id,
                        label: "ZIP に圧縮中...".to_string(),
                        completed: 0,
                        total,
                        current_item: "準備中...".to_string(),
                        cancel_flag: cancel_flag.clone(),
                    });
                    archive::spawn_compress_to_zip(
                        &self.rt,
                        self.tx.clone(),
                        op_id,
                        cancel_flag,
                        paths,
                    );
                }
            }
            FileOpAction::ExtractZip(paths) => {
                let targets = archive::filter_zip_files(&paths);
                if !targets.is_empty() {
                    let op_id = self.next_op_id;
                    self.next_op_id += 1;
                    let cancel_flag = Arc::new(AtomicBool::new(false));
                    let total = targets.len();
                    self.active_file_ops.push(ActiveFileOp {
                        id: op_id,
                        label: "ZIP を展開中...".to_string(),
                        completed: 0,
                        total,
                        current_item: "準備中...".to_string(),
                        cancel_flag: cancel_flag.clone(),
                    });
                    archive::spawn_extract_zips(
                        &self.rt,
                        self.tx.clone(),
                        op_id,
                        cancel_flag,
                        targets,
                    );
                }
            }
        }
    }
}

/// 衝突解決済みの `(コピー／移動元, 出力先)` の組
type PlannedPairs = Vec<(PathBuf, PathBuf)>;

/// 切り取り貼り付けの追跡状態
struct PendingCutClear {
    /// 衝突チェック中の転送要求
    request_id: u64,
    /// 実行中の転送操作（衝突解決後に決まる）
    op_id: Option<u64>,
    /// 貼り付け時点のクリップボード番号（変わっていたら他アプリが別の物をコピーした）
    clipboard_seq: u32,
}

fn is_lnk_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

impl eframe::App for FilerApp {
    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.save_session_now();
    }

    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        // ドライブの追加・取り外しを 1 秒ごとに確認する（GetLogicalDrives は I/O を伴わない軽い呼び出し）
        if self.last_drive_check.elapsed() >= Duration::from_secs(1) {
            self.last_drive_check = std::time::Instant::now();
            let mask = session::logical_drive_mask();
            if mask != self.drive_mask {
                self.drive_mask = mask;
                self.drives = session::drives_from_mask(mask);
            }
        }

        // 他アプリで別の物をコピーしたら、ステータスバーの「コピー n件」表示などに使う内部記録を捨てる
        if self.clipboard.is_some() && drag_handler::clipboard_sequence() != self.clipboard_seq {
            self.clipboard = None;
        }
        // ファイル操作実行中の終了ガード
        if ctx.input(|i| i.viewport().close_requested())
            && !self.active_file_ops.is_empty()
            && !self.allow_close_during_op
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_close_during_op = true;
        }

        // ウィンドウ復帰時の自動リフレッシュ（他アプリから戻ってきた瞬間に最新化）
        let is_focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if !self.was_window_focused && is_focused {
            self.refresh_active_tab_silently();
        }
        self.was_window_focused = is_focused;

        // 開いているフォルダのリアルタイム監視イベントを処理
        self.poll_filesystem_watcher(ctx, is_focused);

        let mut actions = FrameActions::default();

        handle_global_shortcuts(self, ctx, &mut actions);

        if let Some((lid, p)) = actions.deferred_load.take() {
            self.load_directory_for_section(lid, p);
        }

        self.process_messages(ctx);

        // 「中断して終了」：全操作が終わる（＝後片付け完了）か、待ち時間を過ぎたら閉じる
        if let Some(started) = self.closing_after_cancel {
            if self.active_file_ops.is_empty() || started.elapsed() >= CLOSE_AFTER_CANCEL_TIMEOUT {
                self.closing_after_cancel = None;
                self.allow_close_during_op = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }

        let prev_hovered_lane = self.hovered_lane_idx;
        let prev_hovered_col = self.hovered_col_idx;
        self.hovered_lane_idx = None;
        self.hovered_col_idx = None;

        ui::status_bar::show_status_bar(self, root);
        ui::sidebar::show_sidebar(self, ctx, root);
        ui::minimap::show_minimap(self, ctx, root, prev_hovered_lane);
        ui::preview_panel::show_preview_panel(self, ctx, root);
        ui::lane_view::show_central_lanes(
            self,
            ctx,
            root,
            prev_hovered_lane,
            prev_hovered_col,
            &mut actions,
        );
        ui::palette::show_palette(self, ctx, &mut actions);
        ui::preview_panel::show_quick_look(self, ctx);
        ui::dialogs::show_dialogs(self, ctx);
        ui::lane_view::show_drag_ghost(self, ctx);

        // 全パネルのドロップ判定が完了した後に、未処理のドラッグ状態をクリアする
        if self.dragging_paths.is_some() && !ctx.input(|i| i.pointer.any_down()) {
            self.dragging_paths = None;
            self.sidebar_drop_hover = false;
        }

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
