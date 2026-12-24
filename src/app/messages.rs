//! バックグラウンド処理から届いた通知を画面の状態へ反映する

use super::listing_order::{sections_showing, take_reveal};
use super::*;
use crate::types::DirEntry;
use crate::types::EntryList;

impl FilerApp {
    pub(super) fn process_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                AppMessage::DirectoryLoaded {
                    lane_id,
                    path,
                    entries,
                    error,
                    seq,
                } => match error {
                    // 後から依頼した列挙の結果がすでに反映済みなら、遅れて届いた古い結果は捨てる。
                    // ネットワーク上のフォルダは複数のワーカーで並行して列挙されるため、
                    // 完了順が依頼順と入れ替わり、一覧が新旧を行き来してしまう
                    _ if !self.listing_order.accept_listing(&path, seq) => {}
                    Some(err) => {
                        // 読めなかった時はキャッシュを汚さず、表示中の一覧（あれば）を残したままエラーを示す
                        self.dir_cache.invalidate(&path);
                        // 同じフォルダを待つ他のレーンにも示す（そのレーンの結果はこれより古ければ
                        // 捨てられるため、示さないと読み込み中のまま残る）
                        for sec in sections_showing(&mut self.tabs, &path) {
                            sec.set_load_error(err.clone());
                        }
                    }
                    None => self.on_directory_loaded(lane_id, path, entries),
                },
                AppMessage::LnkTargetsResolved {
                    dir_path,
                    resolved,
                    unresolved,
                    seq,
                } => self.on_lnk_targets_resolved(dir_path, resolved, unresolved, seq),
                AppMessage::UndoCompleted {
                    direction,
                    retry,
                    inverse,
                } => self.on_undo_completed(direction, retry, inverse),
                AppMessage::PathKindResolved {
                    path,
                    is_dir,
                    generation,
                } => {
                    // F5 より前に始めた判定（切断中だった NAS など）で、取り直した結果を上書きしない
                    if generation == self.path_kind_generation {
                        self.pending_path_kind_checks.remove(&path);
                        self.path_is_dir_cache.insert(path, is_dir);
                    }
                }
                AppMessage::TransferPrepared {
                    request_id,
                    items,
                    dest_dir,
                    action,
                } => self.on_transfer_prepared(request_id, items, dest_dir, action),
                AppMessage::TransferNeedsSpace {
                    op_id,
                    plan,
                    shortage,
                } => {
                    self.active_file_ops.retain(|o| o.id != op_id);
                    self.low_space_prompts.push_back(LowSpacePrompt {
                        op_id,
                        plan,
                        shortage,
                    });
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
                    if let Some(rec) = undo_record {
                        self.undo_stack.push(rec);
                    }
                    self.report_errors(errors);
                    self.apply_path_changes(&affected_dirs, removed_paths, &restored_paths);
                }
                AppMessage::SizeMeasured { job_id, size, done } => {
                    if let Some(job) = self.folder_size.as_mut().filter(|j| j.id == job_id) {
                        job.size = size;
                        job.done = done;
                    }
                }
                AppMessage::DriveSpace { drive, space } => {
                    self.pending_drive_space.remove(&drive);
                    match space {
                        Some(space) => self.drive_space.insert(drive, space),
                        None => self.drive_space.remove(&drive),
                    };
                }
                AppMessage::OpenRequested { path } => self.open_location(path),
            }
            ctx.request_repaint();
        }
    }

    fn on_directory_loaded(&mut self, lane_id: usize, path: PathBuf, mut entries: Vec<DirEntry>) {
        // 列挙直後は `.lnk` が未解決。引き継がないとフォルダを指すショートカットが
        // 一瞬ファイル側へ並び替わり、後追い解決で元に戻る
        self.inherit_lnk_targets(&path, &mut entries);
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
        let entries: EntryList = std::sync::Arc::new(entries);
        self.dir_cache.insert(path.clone(), entries.clone());
        // 同じフォルダを開いている他のレーンにも反映する（反映済みより古い結果は捨てるので、
        // 他レーンが依頼した列挙の結果を待たずに最新へ揃える）
        for sec in sections_showing(&mut self.tabs, &path) {
            if sec.is_loading || sec.load_error.is_some() || sec.entries != entries {
                sec.set_entries(entries.clone());
            }
        }
        self.apply_pending_reveal(lane_id, &path, &entries);
        self.listing_order.prune(&self.tabs);
    }

    /// 分かっている `.lnk` の解決結果を引き継ぐ（変更検知でキャッシュが破棄されていても、
    /// 表示中の一覧から引き継ぐ。誤りは後追い解決の `unresolved` で取り消される）
    fn inherit_lnk_targets(&mut self, path: &Path, entries: &mut [DirEntry]) {
        if !entries
            .iter()
            .any(|e| e.resolved_dir_target.is_none() && is_lnk_path(&e.path))
        {
            return;
        }
        let cached = self.dir_cache.get(path);
        let shown = self
            .tabs
            .iter()
            .flat_map(|t| &t.lanes)
            .flat_map(|l| &l.columns)
            .flat_map(|c| &c.sections)
            .filter(|s| s.path == path);
        let known: HashMap<&Path, &PathBuf> = cached
            .iter()
            .flat_map(|list| list.iter())
            .chain(shown.flat_map(|s| s.entries.iter()))
            .filter_map(|e| Some((e.path.as_path(), e.resolved_dir_target.as_ref()?)))
            .collect();
        for e in entries
            .iter_mut()
            .filter(|e| e.resolved_dir_target.is_none())
        {
            e.resolved_dir_target = known.get(e.path.as_path()).map(|t| (*t).clone());
        }
    }

    /// 「この項目を表示して」と頼まれていた一覧が届いたら、その項目を選んで見える位置へ送る
    fn apply_pending_reveal(&mut self, requester: usize, dir: &Path, entries: &[DirEntry]) {
        let Some((t, l, target)) = take_reveal(
            &mut self.pending_reveal,
            &self.tabs,
            requester,
            dir,
            entries,
        ) else {
            return;
        };
        self.select_entries(t, l, 0, vec![target.clone()], false, false);
        if t == self.active_tab_idx {
            self.active_lane_idx = Some(l);
            self.active_col_idx = Some(0);
            self.scroll_to_entry(l, 0, &target);
        }
    }

    fn on_lnk_targets_resolved(
        &mut self,
        dir_path: PathBuf,
        resolved: Vec<(PathBuf, PathBuf)>,
        unresolved: Vec<PathBuf>,
        seq: Option<u64>,
    ) {
        if seq.is_some_and(|seq| !self.listing_order.accept_lnk_targets(&dir_path, seq)) {
            return;
        }
        self.dir_cache
            .apply_resolved_lnk_targets(&dir_path, &resolved, &unresolved);
        for sec in sections_showing(&mut self.tabs, &dir_path) {
            sec.apply_resolved_lnk_targets(&resolved, &unresolved);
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

    /// 項目の増減を、開いている一覧・選択・キャッシュへ反映して再読み込みする
    fn apply_path_changes(
        &mut self,
        affected_dirs: &[PathBuf],
        removed_paths: Vec<PathBuf>,
        restored_paths: &[PathBuf],
    ) {
        // 移動元・削除対象を全タブ・全レーンから即座に伏せる（SMB ゴースト対策）
        if !removed_paths.is_empty() {
            let removed: HashSet<PathBuf> = removed_paths.into_iter().collect();
            self.dir_cache.remove_paths(&removed);
            for lane in self.tabs.iter_mut().flat_map(|t| &mut t.lanes) {
                for sec in lane.columns.iter_mut().flat_map(|c| &mut c.sections) {
                    sec.remove_paths(&removed);
                }
                for sel in &mut lane.selected_paths {
                    sel.retain(|p| !removed.contains(p));
                }
            }
            self.hidden_deleted_paths.extend(removed);
        }
        // 作り直し・Undo復元されたパスの伏せ札を解除
        for p in restored_paths {
            self.hidden_deleted_paths.remove(p);
        }
        // 操作が終わる前に始めた列挙は、消した項目を含むなど古い内容なので反映しない
        // （開いているフォルダは、この後 `reload_affected_sections` で取り直す）
        let seq = file_ops::next_listing_seq();
        for dir in affected_dirs {
            self.dir_cache.invalidate(dir);
            self.listing_order.supersede(dir, seq);
        }
        self.preview_cache.invalidate();
        self.last_drive_space_check = None;
        self.reload_affected_sections(affected_dirs);
    }

    /// 新しいエラーを先頭に加えて表示する（まだ閉じていないエラーは消さない）
    pub fn report_errors(&mut self, errors: Vec<String>) {
        const MAX_SHOWN: usize = 200;
        if errors.is_empty() {
            return;
        }
        for e in &errors {
            crate::applog::write("OPERROR", e);
        }
        self.last_errors.splice(0..0, errors);
        self.last_errors.truncate(MAX_SHOWN);
    }
}
