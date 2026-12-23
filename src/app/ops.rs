//! ファイル操作の開始・確認・完了処理

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::*;
use crate::archive;
use crate::file_ops::PlannedTransfer;
use crate::folder_size;
use crate::pdf_convert;
use crate::types::{
    ClipboardAction, ConflictPrompt, ConflictResolution, DirEntry, FileOpAction,
    PreparedTransferItem,
};
use crate::undo::UndoRecord;

/// 切り取り貼り付けの追跡状態
pub(super) struct PendingCutClear {
    /// 転送要求の番号。衝突の解決後は、実行中の操作の番号に置き換わる
    id: u64,
    /// 貼り付け時点のクリップボード番号（変わっていたら他アプリが別の物をコピーした）
    clipboard_seq: u32,
}

impl FilerApp {
    fn next_id(&mut self) -> u64 {
        let id = self.next_op_id;
        self.next_op_id += 1;
        id
    }

    /// 操作を「実行中」として登録する（進捗表示・中断・終了時の警告の対象になる）
    fn begin_op(&mut self, label: &str, total: usize, cancellable: bool) -> (u64, Arc<AtomicBool>) {
        let id = self.next_id();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.active_file_ops.push(ActiveFileOp {
            id,
            label: label.to_string(),
            completed: 0,
            total,
            current_item: "準備中...".to_string(),
            cancel_flag: cancel_flag.clone(),
            cancellable,
            started: Instant::now(),
        });
        (id, cancel_flag)
    }

    pub fn execute_permanent_delete(&mut self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            let (id, cancel) = self.begin_op("完全に削除中...", paths.len(), true);
            file_ops::spawn_permanent_delete(&self.rt, self.tx.clone(), id, cancel, paths);
        }
    }

    pub fn start_batch_rename(&mut self, pairs: Vec<(PathBuf, PathBuf)>) {
        if !pairs.is_empty() {
            let (id, _) = self.begin_op("名前を変更中...", 0, false);
            file_ops::spawn_batch_rename(&self.rt, self.tx.clone(), id, pairs);
        }
    }

    // --- 取り消し・やり直し ---

    pub fn trigger_undo(&mut self, direction: UndoDirection) {
        if self.running_undo.is_some() {
            self.queued_undos.push_back(direction);
            return;
        }
        let Some((record, running)) = self.undo_stack.take(direction) else {
            return;
        };
        self.running_undo = Some(running);
        // 結果は完了通知（UndoCompleted）を受けてから表示する
        let (label, toast) = match direction {
            UndoDirection::Undo => ("取り消し中...", "↩ 取り消し中..."),
            UndoDirection::Redo => ("やり直し中...", "↪ やり直し中..."),
        };
        self.show_toast(toast);
        let (id, cancel) = self.begin_op(label, 0, true);
        undo::spawn_undo(&self.rt, self.tx.clone(), id, cancel, record, direction);
    }

    pub(super) fn on_undo_completed(
        &mut self,
        direction: UndoDirection,
        retry: Option<UndoRecord>,
        inverse: Option<UndoRecord>,
    ) {
        let Some(running) = self.running_undo.take() else {
            return;
        };
        let failed = retry.is_some() || inverse.is_none();
        let kept = self.undo_stack.complete(&running, retry, inverse);
        let verb = match direction {
            UndoDirection::Undo => "取り消し",
            UndoDirection::Redo => "やり直し",
        };
        self.show_toast(if !kept {
            format!(
                "⚠ 続けて失敗したため、この操作は{}の履歴から外しました",
                verb
            )
        } else if failed {
            format!("⚠ {}できなかった項目があります（詳細はエラー表示）", verb)
        } else {
            format!("↩ 直前の操作を{}ました", verb)
        });
        if failed {
            // 失敗に気づかないまま、さらに前の操作まで戻さない
            self.queued_undos.clear();
        } else if let Some(next) = self.queued_undos.pop_front() {
            self.trigger_undo(next);
        }
    }

    // --- コピー・移動 ---

    pub fn start_transfer(
        &mut self,
        paths: Vec<PathBuf>,
        dest_dir: PathBuf,
        action: ClipboardAction,
    ) {
        self.start_transfer_inner(paths, dest_dir, action, false);
    }

    /// 切り取り貼り付けが取りやめになった時は、切り取り状態を残す
    fn forget_cut_clear(&mut self, id: u64) {
        self.pending_cut_clears.retain(|c| c.id != id);
    }

    fn move_cut_clear(&mut self, from: u64, to: u64) {
        for c in self.pending_cut_clears.iter_mut().filter(|c| c.id == from) {
            c.id = to;
        }
    }

    /// 切り取り貼り付けの移動が終わった：エラーなく完了した時だけ OS のクリップボードを空にする。
    /// 途中で他アプリが別の物をコピーしていたら、そちらは消さない。
    pub(super) fn finish_cut_clear(&mut self, op_id: u64, succeeded: bool) {
        let Some(i) = self.pending_cut_clears.iter().position(|c| c.id == op_id) else {
            return;
        };
        let seq = self.pending_cut_clears.remove(i).clipboard_seq;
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
        let label = match action {
            ClipboardAction::Copy => "コピーの準備中...",
            ClipboardAction::Move => "移動の準備中...",
        };
        let (request_id, _) = self.begin_op(label, 0, true);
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

    pub(super) fn on_transfer_prepared(
        &mut self,
        request_id: u64,
        items: Vec<PreparedTransferItem>,
        dest_dir: PathBuf,
        action: ClipboardAction,
    ) {
        let cancelled = self
            .active_file_ops
            .iter()
            .any(|o| o.id == request_id && o.cancel_flag.load(Ordering::Relaxed));
        self.active_file_ops.retain(|o| o.id != request_id);
        if cancelled || items.is_empty() {
            self.forget_cut_clear(request_id);
            return;
        }
        // 前の転送の衝突を確認している間に届いた分は、順番を待たせる
        self.queued_transfers.push_back(PendingTransfer {
            request_id,
            remaining: VecDeque::from(items),
            dest_dir,
            action,
            apply_all: None,
            planned_pairs: Vec::new(),
            active_conflict: None,
        });
        self.start_next_pending_transfer();
    }

    fn start_next_pending_transfer(&mut self) {
        while self.pending_transfer.is_none() {
            let Some(next) = self.queued_transfers.pop_front() else {
                return;
            };
            self.pending_transfer = Some(next);
            self.advance_pending_transfer();
        }
    }

    pub fn resolve_active_conflict(&mut self, resolution: ConflictResolution, apply_all: bool) {
        let Some(pending) = self.pending_transfer.as_mut() else {
            return;
        };
        if resolution == ConflictResolution::CancelAll {
            let request_id = pending.request_id;
            self.pending_transfer = None;
            self.forget_cut_clear(request_id);
            self.start_next_pending_transfer();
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
        self.start_next_pending_transfer();
    }

    fn advance_pending_transfer(&mut self) {
        let Some(pending) = self.pending_transfer.as_mut() else {
            return;
        };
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
        let pairs = std::mem::take(&mut pending.planned_pairs);
        let (action, request_id) = (pending.action, pending.request_id);
        self.pending_transfer = None;
        if pairs.is_empty() {
            self.forget_cut_clear(request_id);
        } else {
            self.run_transfer(
                request_id,
                PlannedTransfer {
                    pairs,
                    action,
                    ignore_space: false,
                },
            );
        }
    }

    fn run_transfer(&mut self, request_id: u64, plan: PlannedTransfer) {
        let label = match plan.action {
            ClipboardAction::Copy => "コピー中...",
            ClipboardAction::Move => "移動中...",
        };
        let (op_id, cancel) = self.begin_op(label, plan.pairs.len(), true);
        self.move_cut_clear(request_id, op_id);
        file_ops::spawn_planned_transfer(&self.rt, self.tx.clone(), op_id, cancel, plan);
    }

    /// 空き容量不足の確認への回答
    pub fn answer_low_space(&mut self, proceed: bool) {
        let Some(prompt) = self.low_space_prompts.pop_front() else {
            return;
        };
        if proceed {
            let mut plan = prompt.plan;
            plan.ignore_space = true;
            self.run_transfer(prompt.op_id, plan);
        } else {
            self.forget_cut_clear(prompt.op_id);
        }
    }

    // --- サイズ計算・空き容量 ---

    fn start_folder_size(&mut self, paths: Vec<PathBuf>) {
        if let Some(old) = self.folder_size.take() {
            old.cancel.store(true, Ordering::Relaxed);
        }
        let id = self.next_id();
        let cancel = Arc::new(AtomicBool::new(false));
        self.folder_size = Some(FolderSizeJob {
            id,
            paths: paths.iter().cloned().collect(),
            cancel: cancel.clone(),
            size: Default::default(),
            done: false,
        });
        folder_size::spawn_measure(&self.rt, self.tx.clone(), id, cancel, paths);
    }

    /// 選択が変わったら、前の選択のサイズ計算をやめて表示も消す
    pub(super) fn cancel_stale_folder_size(&mut self) {
        let Some(job) = &self.folder_size else {
            return;
        };
        let still_selected = self.tabs.get(self.active_tab_idx).is_some_and(|tab| {
            tab.lanes
                .iter()
                .flat_map(|l| &l.selected_paths)
                .any(|sel| *sel == job.paths)
        });
        if !still_selected {
            job.cancel.store(true, Ordering::Relaxed);
            self.folder_size = None;
        }
    }

    /// 各ドライブの空き容量を裏で調べ直す（切断中のドライブで画面を止めない）
    pub(super) fn refresh_drive_space(&mut self, is_focused: bool) {
        const INTERVAL: Duration = Duration::from_secs(30);
        // 起動直後とファイル操作の後（未確認の状態）は、背面にあっても一度は調べる
        if self
            .last_drive_space_check
            .is_some_and(|t| !is_focused || t.elapsed() < INTERVAL)
        {
            return;
        }
        self.last_drive_space_check = Some(Instant::now());
        for drive in self.drives.clone() {
            if !self.pending_drive_space.insert(drive.clone()) {
                continue;
            }
            let tx = self.tx.clone();
            self.rt.spawn_for_path(&drive.clone(), move || {
                let space = file_ops::disk_space(&drive);
                let _ = tx.send(AppMessage::DriveSpace { drive, space });
            });
        }
    }

    // --- 名前の変更 ---

    /// 選択中の項目の名前を変える。1 件ならその場で編集し、複数なら一括変更の画面を開く
    pub fn begin_rename(&mut self, l_idx: usize, c_idx: usize) {
        let mut entries = self.selected_entries_in_order(l_idx, c_idx);
        if entries.len() > 1 {
            let siblings = self
                .column(l_idx, c_idx)
                .into_iter()
                .flat_map(|c| &c.sections)
                .flat_map(|s| s.entries.iter().map(|e| e.path.clone()))
                .collect();
            self.batch_rename = Some(BatchRenameDialog::new(entries, siblings));
        } else if let Some(entry) = entries.pop() {
            self.scroll_to_entry(l_idx, c_idx, &entry.path);
            self.rename_unseen_frames = 0;
            self.renaming_path = Some((entry.path, entry.name, true));
        }
    }

    /// リネーム中の行が画面外へ出たり消えたりしたら、入力待ちをやめる
    /// （そのままだと見えない入力欄が残り、ショートカットが効かなくなる）
    pub(super) fn cancel_rename_if_out_of_view(&mut self, ctx: &egui::Context) {
        const GRACE_FRAMES: u8 = 3;
        if self.renaming_path.is_none() {
            self.rename_unseen_frames = 0;
            return;
        }
        // 描画された行は 0 に戻している
        self.rename_unseen_frames += 1;
        if self.rename_unseen_frames > GRACE_FRAMES {
            self.renaming_path = None;
            self.rename_unseen_frames = 0;
            self.show_toast("名前の変更を取りやめました（対象の行が表示されていません）");
        }
        if self.rename_unseen_frames > 1 {
            ctx.request_repaint();
        }
    }

    // --- 実行 ---

    pub(super) fn execute_file_op(&mut self, op: FileOpAction) {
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
                        self.pending_cut_clears.push(PendingCutClear {
                            id: request_id,
                            clipboard_seq: drag_handler::clipboard_sequence(),
                        });
                    }
                }
            }
            FileOpAction::Rename(path, name) => {
                let (id, _) = self.begin_op("名前を変更中...", 0, false);
                file_ops::spawn_rename(&self.rt, self.tx.clone(), id, path, name);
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
                        let (id, _) = self.begin_op("ゴミ箱へ移動中...", 0, false);
                        file_ops::spawn_trash_delete(&self.rt, self.tx.clone(), id, paths);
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
            FileOpAction::OpenMany(paths) => {
                let errors: Vec<String> = paths
                    .iter()
                    .filter_map(|p| file_ops::open_path(p).err())
                    .collect();
                self.report_errors(errors);
            }
            FileOpAction::BatchRename(pairs) => self.start_batch_rename(pairs),
            FileOpAction::MeasureSize(paths) => self.start_folder_size(paths),
            FileOpAction::Reveal(path) => {
                file_ops::reveal_path(&path);
            }
            FileOpAction::ConvertToPdf(paths) => {
                let targets = pdf_convert::filter_convertible_files(&paths);
                if !targets.is_empty() {
                    let (id, cancel) = self.begin_op("PDF に変換中...", targets.len(), true);
                    pdf_convert::spawn_convert_to_pdf(
                        &self.rt,
                        self.tx.clone(),
                        id,
                        cancel,
                        targets,
                    );
                }
            }
            FileOpAction::CompressToZip(paths) => {
                if !paths.is_empty() {
                    let (id, cancel) = self.begin_op("ZIP に圧縮中...", paths.len(), true);
                    archive::spawn_compress_to_zip(&self.rt, self.tx.clone(), id, cancel, paths);
                }
            }
            FileOpAction::ExtractZip(paths) => {
                let targets = archive::filter_zip_files(&paths);
                if !targets.is_empty() {
                    let (id, cancel) = self.begin_op("ZIP を展開中...", targets.len(), true);
                    archive::spawn_extract_zips(&self.rt, self.tx.clone(), id, cancel, targets);
                }
            }
        }
    }

    // --- 選択中の項目 ---

    fn column(&self, l_idx: usize, c_idx: usize) -> Option<&Column> {
        self.tabs
            .get(self.active_tab_idx)?
            .lanes
            .get(l_idx)?
            .columns
            .get(c_idx)
    }

    /// 選択中の項目を、画面に並んでいる順で返す（I/O なし）
    pub fn selected_entries_in_order(&mut self, l_idx: usize, c_idx: usize) -> Vec<DirEntry> {
        let Some(lane) = self
            .tabs
            .get_mut(self.active_tab_idx)
            .and_then(|t| t.lanes.get_mut(l_idx))
        else {
            return Vec::new();
        };
        let (Some(col), Some(selected)) =
            (lane.columns.get_mut(c_idx), lane.selected_paths.get(c_idx))
        else {
            return Vec::new();
        };
        col.entries_in_display_order()
            .filter(|e| selected.contains(&e.path))
            .cloned()
            .collect()
    }

    /// 項目が見える位置までスクロールする
    pub fn scroll_to_entry(&mut self, l_idx: usize, c_idx: usize, path: &Path) {
        let row = self
            .tabs
            .get_mut(self.active_tab_idx)
            .and_then(|t| t.lanes.get_mut(l_idx))
            .and_then(|l| l.columns.get_mut(c_idx))
            .and_then(|c| c.entries_in_display_order().position(|e| e.path == path));
        if let Some(row) = row {
            self.scroll_to_row = Some((l_idx, c_idx, row));
        }
    }
}
