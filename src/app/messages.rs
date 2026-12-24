//! バックグラウンド処理から届いた通知を画面の状態へ反映する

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
                    _ if !self.accept_listing_seq(&path, seq) => {}
                    Some(err) => {
                        // 読めなかった時はキャッシュを汚さず、表示中の一覧（あれば）を残したままエラーを示す
                        self.dir_cache.invalidate(&path);
                        if let Some(sec) = self.section_mut(lane_id, &path) {
                            sec.set_load_error(err);
                        }
                    }
                    None => self.on_directory_loaded(lane_id, path, entries),
                },
                AppMessage::LnkTargetsResolved {
                    lane_id,
                    dir_path,
                    resolved,
                    unresolved,
                } => self.on_lnk_targets_resolved(lane_id, dir_path, resolved, unresolved),
                AppMessage::UndoCompleted {
                    direction,
                    retry,
                    inverse,
                } => self.on_undo_completed(direction, retry, inverse),
                AppMessage::PathKindResolved { path, is_dir } => {
                    self.pending_path_kind_checks.remove(&path);
                    self.path_is_dir_cache.insert(path, is_dir);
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

    /// 列挙結果の通し番号が、そのフォルダで反映済みのものより新しければ記録して true を返す
    fn accept_listing_seq(&mut self, path: &Path, seq: u64) -> bool {
        if self
            .applied_listing_seq
            .get(path)
            .is_some_and(|&applied| applied > seq)
        {
            return false;
        }
        if self.applied_listing_seq.len() > 512 {
            let open: HashSet<PathBuf> = open_sections(&self.tabs)
                .into_iter()
                .map(|(_, p)| p)
                .collect();
            self.applied_listing_seq.retain(|p, _| open.contains(p));
        }
        self.applied_listing_seq.insert(path.to_path_buf(), seq);
        true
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
        for sec in self
            .tabs
            .iter_mut()
            .flat_map(|t| &mut t.lanes)
            .flat_map(|l| &mut l.columns)
            .flat_map(|c| &mut c.sections)
            .filter(|s| s.path == path)
        {
            if sec.is_loading || sec.load_error.is_some() || sec.entries != entries {
                sec.set_entries(entries.clone());
            }
        }
        self.apply_pending_reveal(lane_id, &path);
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
    fn apply_pending_reveal(&mut self, lane_id: usize, dir: &Path) {
        let Some((_, target)) = self
            .pending_reveal
            .take_if(|(id, p)| *id == lane_id && p.parent() == Some(dir))
        else {
            return;
        };
        let found = self.tabs.iter().enumerate().find_map(|(t, tab)| {
            let l = tab.lanes.iter().position(|l| l.id == lane_id)?;
            Some((t, l))
        });
        if let Some((t, l)) = found {
            self.select_entries(t, l, 0, vec![target.clone()], false, false);
            if t == self.active_tab_idx {
                self.active_lane_idx = Some(l);
                self.active_col_idx = Some(0);
                self.scroll_to_entry(l, 0, &target);
            }
        }
    }

    fn on_lnk_targets_resolved(
        &mut self,
        lane_id: usize,
        dir_path: PathBuf,
        resolved: Vec<(PathBuf, PathBuf)>,
        unresolved: Vec<PathBuf>,
    ) {
        self.dir_cache
            .apply_resolved_lnk_targets(&dir_path, &resolved, &unresolved);
        if let Some(sec) = self.section_mut(lane_id, &dir_path) {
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
        for dir in affected_dirs {
            self.dir_cache.invalidate(dir);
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
