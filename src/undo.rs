use crate::runtime::Runtime;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use crate::file_ops;
use crate::recycle_bin;
use crate::types::AppMessage;

const MAX_UNDO_HISTORY: usize = 50;

/// 上書きのためゴミ箱へ退避した既存項目（取り消し時に元へ戻す）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Overwritten {
    pub paths: Vec<PathBuf>,
    /// 退避が終わった時刻（FILETIME）。これより後にゴミ箱へ入った同名項目は対象外
    pub trashed_before: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoRecord {
    /// `(original_src, moved_dst)` のペア群
    Move {
        pairs: Vec<(PathBuf, PathBuf)>,
        overwritten: Overwritten,
        /// 戻し先に今ある項目のうち、先にゴミ箱へ退避してよい物（上書き移動のやり直し用）
        displace: Vec<PathBuf>,
    },
    /// `from` -> `to` へのリネーム
    Rename { from: PathBuf, to: PathBuf },
    /// `(from, to)` への一括リネーム
    BatchRename { pairs: Vec<(PathBuf, PathBuf)> },
    /// コピーや新規作成によって新たに作成されたパス群（元は触らず複製をゴミ箱へ）
    Copy {
        created: Vec<PathBuf>,
        overwritten: Overwritten,
    },
    /// ゴミ箱へ送ったパス群（元の場所へ復元する）
    Trash {
        paths: Vec<PathBuf>,
        /// `Move` の `displace` と同じ（上書きコピーのやり直し用）
        displace: Vec<PathBuf>,
        /// この時刻（FILETIME）以前にゴミ箱へ入った物だけを戻す
        trashed_before: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoDirection {
    Undo,
    Redo,
}

#[derive(Clone, Debug)]
struct Entry {
    record: UndoRecord,
    /// 一度失敗して履歴へ戻された記録か
    failed_once: bool,
}

/// 取り出した記録（完了時に [`UndoStack::complete`] へ返す）
#[derive(Debug)]
pub struct Running {
    pub direction: UndoDirection,
    failed_once: bool,
    generation: u64,
}

#[derive(Default, Debug)]
pub struct UndoStack {
    undo: VecDeque<Entry>,
    redo: VecDeque<Entry>,
    /// 新しい操作が記録されるたびに増える（古い「やり直し」を残さないため）
    generation: u64,
}

fn push_capped(stack: &mut VecDeque<Entry>, record: UndoRecord, failed_once: bool) {
    if stack.len() >= MAX_UNDO_HISTORY {
        stack.pop_front();
    }
    stack.push_back(Entry {
        record,
        failed_once,
    });
}

impl UndoStack {
    /// 新しい操作を記録する。やり直しの履歴は意味を失うので消す
    pub fn push(&mut self, record: UndoRecord) {
        self.generation += 1;
        self.redo.clear();
        push_capped(&mut self.undo, record, false);
    }

    pub fn take(&mut self, direction: UndoDirection) -> Option<(UndoRecord, Running)> {
        let entry = match direction {
            UndoDirection::Undo => self.undo.pop_back(),
            UndoDirection::Redo => self.redo.pop_back(),
        }?;
        let running = Running {
            direction,
            failed_once: entry.failed_once,
            generation: self.generation,
        };
        Some((entry.record, running))
    }

    /// 実行結果を履歴へ反映する。失敗した分は一度だけ履歴へ戻し、もう一度試せるようにする。
    /// 2 回続けて失敗した記録は、それより前の操作を取り消せなくなるため捨てて `false` を返す。
    pub fn complete(
        &mut self,
        running: &Running,
        retry: Option<UndoRecord>,
        inverse: Option<UndoRecord>,
    ) -> bool {
        let up_to_date = running.generation == self.generation;
        let (own, other) = match running.direction {
            UndoDirection::Undo => (&mut self.undo, &mut self.redo),
            UndoDirection::Redo => (&mut self.redo, &mut self.undo),
        };
        if let Some(rec) = inverse {
            if up_to_date || running.direction == UndoDirection::Redo {
                push_capped(other, rec, false);
            }
        }
        match retry {
            Some(_) if running.failed_once => false,
            Some(rec) => {
                if up_to_date || running.direction == UndoDirection::Undo {
                    push_capped(own, rec, true);
                }
                true
            }
            None => true,
        }
    }

    pub fn len(&self) -> usize {
        self.undo.len()
    }

    pub fn is_empty(&self) -> bool {
        self.undo.is_empty()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }
}

/// Undo の実行結果。成功した項目だけを `removed` / `restored` に含める
#[derive(Debug, Default)]
pub struct UndoOutcome {
    pub affected: Vec<PathBuf>,
    pub errors: Vec<String>,
    /// 取り消しによって無くなったパス（一覧から即座に伏せる）
    pub removed: Vec<PathBuf>,
    /// 取り消しによって現れたパス（伏せ札を解除する）
    pub restored: Vec<PathBuf>,
    /// 失敗した分だけの記録
    pub retry: Option<UndoRecord>,
    /// 成功した分を逆向きに行う記録（取り消しに対する「やり直し」、またはその逆）
    pub inverse: Option<UndoRecord>,
}

fn restore_overwritten(path: &Path, overwritten: &Overwritten, out: &mut UndoOutcome) -> bool {
    if !overwritten.paths.iter().any(|p| p == path) {
        return false;
    }
    match recycle_bin::restore_deleted_before(path, overwritten.trashed_before) {
        Ok(()) => {
            out.restored.push(path.to_path_buf());
            true
        }
        Err(e) => {
            out.errors
                .push(format!("上書き前の項目を戻せませんでした: {}", e));
            false
        }
    }
}

/// `path` に今ある項目をどかす。`Ok(true)` = ゴミ箱へ退避した、`Ok(false)` = 元から空いている
fn make_room(path: &Path, displace: &[PathBuf]) -> Result<bool, String> {
    if std::fs::symlink_metadata(path).is_err() {
        return Ok(false);
    }
    if !displace.iter().any(|p| p == path) {
        return Err(format!(
            "戻し先に別項目が既に存在するため中止しました: {}",
            path.display()
        ));
    }
    match file_ops::trash_tracked(&[path.to_path_buf()]) {
        (moved, _) if !moved.is_empty() => Ok(true),
        (_, err) => Err(err.unwrap_or_else(|| "退避できませんでした".to_string())),
    }
}

/// 実行中の中断指示と進捗通知（`(完了件数, 総件数, 項目名)`）
pub struct UndoControl<'a> {
    pub cancel: &'a AtomicBool,
    pub on_progress: &'a mut dyn FnMut(usize, usize, &Path),
}

/// Undo 操作を同期実行する。
/// 戻し先に別項目が既に存在する場合は無言上書きせず中止する。
pub fn execute_undo_record(record: &UndoRecord) -> UndoOutcome {
    let mut ctl = UndoControl {
        cancel: &AtomicBool::new(false),
        on_progress: &mut |_, _, _| {},
    };
    execute_undo_record_with(record, &mut ctl)
}

pub fn execute_undo_record_with(record: &UndoRecord, ctl: &mut UndoControl) -> UndoOutcome {
    let mut out = UndoOutcome::default();
    let touched: Vec<&PathBuf> = match record {
        UndoRecord::Move { pairs, .. } | UndoRecord::BatchRename { pairs } => {
            pairs.iter().flat_map(|(a, b)| [a, b]).collect()
        }
        UndoRecord::Rename { from, to } => vec![from, to],
        UndoRecord::Trash { paths, .. } => paths.iter().collect(),
        UndoRecord::Copy { created, .. } => created.iter().collect(),
    };
    let affected: HashSet<PathBuf> = touched
        .into_iter()
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .collect();
    out.affected = affected.into_iter().collect();

    match record {
        UndoRecord::Move {
            pairs,
            overwritten,
            displace,
        } => undo_move(pairs, overwritten, displace, ctl, &mut out),
        UndoRecord::Rename { from, to } => undo_rename(from, to, &mut out),
        UndoRecord::BatchRename { pairs } => undo_batch_rename(pairs, &mut out),
        UndoRecord::Trash {
            paths,
            displace,
            trashed_before,
        } => undo_trash(paths, displace, *trashed_before, ctl, &mut out),
        UndoRecord::Copy {
            created,
            overwritten,
        } => undo_copy(created, overwritten, &mut out),
    }
    out
}

fn undo_move(
    pairs: &[(PathBuf, PathBuf)],
    overwritten: &Overwritten,
    displace: &[PathBuf],
    ctl: &mut UndoControl,
    out: &mut UndoOutcome,
) {
    let mut retry = Vec::new();
    let mut undone = Vec::new();
    let mut trashed_again = Vec::new();
    let mut displaced_back = Vec::new();
    for (i, pair) in pairs.iter().rev().enumerate() {
        let (orig_src, moved_dst) = pair;
        if ctl.cancel.load(Ordering::Relaxed) {
            if out.errors.last().map(String::as_str) != Some(file_ops::CANCELLED_MSG) {
                out.errors.push(file_ops::CANCELLED_MSG.to_string());
            }
            retry.push(pair.clone());
            continue;
        }
        (ctl.on_progress)(i, pairs.len(), moved_dst);
        if std::fs::symlink_metadata(moved_dst).is_err() {
            out.errors.push(format!(
                "元に戻す対象が見つかりません: {}",
                moved_dst.display()
            ));
            continue;
        }
        let displaced = match make_room(orig_src, displace) {
            Ok(v) => v,
            Err(e) => {
                out.errors.push(e);
                retry.push(pair.clone());
                continue;
            }
        };
        // フォルダのマージ移動では、空になった元フォルダが片付けられている
        if let Some(parent) = orig_src.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let moved = file_ops::move_to_exact_path_with_progress(
            moved_dst,
            orig_src,
            ctl.cancel,
            &mut |_| {},
        );
        if let Err(e) = moved {
            if displaced {
                let _ = recycle_bin::restore(orig_src);
            }
            out.errors.push(format!("移動の取り消し失敗: {}", e));
            retry.push(pair.clone());
            continue;
        }
        if displaced {
            trashed_again.push(orig_src.clone());
        }
        undone.push((moved_dst.clone(), orig_src.clone()));
        out.restored.push(orig_src.clone());
        // 上書きしていた場合は、退避した元の項目を移動先へ戻す
        if restore_overwritten(moved_dst, overwritten, out) {
            displaced_back.push(moved_dst.clone());
        } else {
            out.removed.push(moved_dst.clone());
        }
    }
    if !retry.is_empty() {
        retry.reverse();
        out.retry = Some(UndoRecord::Move {
            pairs: retry,
            overwritten: overwritten.clone(),
            displace: displace.to_vec(),
        });
    }
    if !undone.is_empty() {
        out.inverse = Some(UndoRecord::Move {
            pairs: undone,
            overwritten: Overwritten {
                paths: trashed_again,
                trashed_before: recycle_bin::filetime_now(),
            },
            displace: displaced_back,
        });
    }
}

fn undo_rename(from: &Path, to: &Path, out: &mut UndoOutcome) {
    if std::fs::symlink_metadata(to).is_err() {
        out.errors
            .push(format!("元に戻す対象が見つかりません: {}", to.display()));
        return;
    }
    // 大文字小文字だけのリネームは from と to が同じ実体なので衝突扱いしない
    let err = if from.exists() && !file_ops::same_path(from, to) {
        Some(format!(
            "元の名前が既に使用されているため中止しました: {}",
            from.display()
        ))
    } else {
        std::fs::rename(to, from)
            .err()
            .map(|e| format!("リネームの取り消し失敗: {}", e))
    };
    if let Some(e) = err {
        out.errors.push(e);
        out.retry = Some(UndoRecord::Rename {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
        });
        return;
    }
    out.removed.push(to.to_path_buf());
    out.restored.push(from.to_path_buf());
    out.inverse = Some(UndoRecord::Rename {
        from: to.to_path_buf(),
        to: from.to_path_buf(),
    });
}

fn undo_batch_rename(pairs: &[(PathBuf, PathBuf)], out: &mut UndoOutcome) {
    let back: Vec<(PathBuf, PathBuf)> = pairs
        .iter()
        .map(|(from, to)| (to.clone(), from.clone()))
        .collect();
    if let Err(e) = crate::batch_rename::apply(&back) {
        out.errors
            .push(format!("一括リネームの取り消し失敗: {}", e));
        out.retry = Some(UndoRecord::BatchRename {
            pairs: pairs.to_vec(),
        });
        return;
    }
    out.restored = back.iter().map(|(_, to)| to.clone()).collect();
    out.removed = back
        .iter()
        .map(|(from, _)| from.clone())
        .filter(|p| !out.restored.contains(p))
        .collect();
    out.inverse = Some(UndoRecord::BatchRename { pairs: back });
}

fn undo_trash(
    paths: &[PathBuf],
    displace: &[PathBuf],
    trashed_before: Option<u64>,
    ctl: &mut UndoControl,
    out: &mut UndoOutcome,
) {
    let mut retry = Vec::new();
    let mut trashed_again = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        if ctl.cancel.load(Ordering::Relaxed) {
            out.errors.push(file_ops::CANCELLED_MSG.to_string());
            retry.extend_from_slice(&paths[i..]);
            break;
        }
        (ctl.on_progress)(i, paths.len(), p);
        let result = make_room(p, displace).and_then(|displaced| {
            let restored = match trashed_before {
                Some(limit) => recycle_bin::restore_deleted_before(p, limit),
                None => recycle_bin::restore(p),
            };
            if restored.is_err() && displaced {
                let _ = recycle_bin::restore(p);
            }
            restored.map(|()| displaced)
        });
        match result {
            Ok(displaced) => {
                if displaced {
                    trashed_again.push(p.clone());
                }
                out.restored.push(p.clone());
            }
            Err(e) => {
                out.errors.push(e);
                retry.push(p.clone());
            }
        }
    }
    if !retry.is_empty() {
        out.retry = Some(UndoRecord::Trash {
            paths: retry,
            displace: displace.to_vec(),
            trashed_before,
        });
    }
    if !out.restored.is_empty() {
        out.inverse = Some(UndoRecord::Copy {
            created: out.restored.clone(),
            overwritten: Overwritten {
                paths: trashed_again,
                trashed_before: recycle_bin::filetime_now(),
            },
        });
    }
}

fn undo_copy(created: &[PathBuf], overwritten: &Overwritten, out: &mut UndoOutcome) {
    let to_trash: Vec<PathBuf> = created
        .iter()
        .filter(|p| std::fs::symlink_metadata(p).is_ok())
        .cloned()
        .collect();
    if to_trash.is_empty() {
        let first = created.first().map(|p| p.display().to_string());
        out.errors.push(format!(
            "元に戻す対象が見つかりません: {}",
            first.unwrap_or_default()
        ));
        return;
    }
    let (moved, err) = file_ops::trash_tracked(&to_trash);
    if let Some(e) = err {
        out.errors
            .push(format!("コピーの取り消し（ゴミ箱移動）失敗: {}", e));
    }
    // この後にゴミ箱へ入る物と取り違えないよう、元の項目を戻す前の時刻を控える
    let trashed_before = Some(recycle_bin::filetime_now());
    let failed: Vec<PathBuf> = to_trash
        .into_iter()
        .filter(|p| !moved.contains(p))
        .collect();
    if !failed.is_empty() {
        out.retry = Some(UndoRecord::Copy {
            created: failed,
            overwritten: overwritten.clone(),
        });
    }
    let mut displace = Vec::new();
    for p in &moved {
        // 上書きコピーだった場合は、退避した元の項目を戻す
        if restore_overwritten(p, overwritten, out) {
            displace.push(p.clone());
        } else {
            out.removed.push(p.clone());
        }
    }
    // ネットワーク上はゴミ箱が無く、もう一度置き直せない
    if !moved.is_empty() && !file_ops::contains_network_path(&moved) {
        out.inverse = Some(UndoRecord::Trash {
            paths: moved,
            displace,
            trashed_before,
        });
    }
}

pub fn spawn_undo(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    cancel_flag: Arc<AtomicBool>,
    record: UndoRecord,
    direction: UndoDirection,
) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "undo",
        move || {
            let _pause = crate::dir_watcher::pause_watching();
            let out = execute_undo_record_with(
                &record,
                &mut UndoControl {
                    cancel: &cancel_flag,
                    on_progress: &mut |completed, total, path| {
                        let _ = tx.send(AppMessage::FileOperationProgress {
                            op_id,
                            completed,
                            total,
                            current_item: path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        });
                    },
                },
            );
            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: Some(op_id),
                affected_dirs: out.affected,
                removed_paths: out.removed,
                restored_paths: out.restored,
                errors: out.errors,
                undo_record: None,
            });
            let _ = tx.send(AppMessage::UndoCompleted {
                direction,
                retry: out.retry,
                inverse: out.inverse,
            });
        },
        move || {
            file_ops::finish_on_panic(tx_panic.clone(), Some(op_id))();
            let _ = tx_panic.send(AppMessage::UndoCompleted {
                direction,
                retry: None,
                inverse: None,
            });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("chainflow_r_undo_{}_{}", label, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// 取り消した直後の状態（old）から、やり直し（new）→ もう一度取り消し（old）と往復できる
    #[cfg(windows)]
    fn redo_then_undo(undone: &UndoOutcome, content: impl Fn() -> String) {
        // ゴミ箱の削除日時は 16ms 程度の粗さなので、人の操作と同じように間を空ける
        let pause = || std::thread::sleep(std::time::Duration::from_millis(60));
        pause();
        let redone = execute_undo_record(undone.inverse.as_ref().expect("redo record"));
        assert!(redone.errors.is_empty(), "{:?}", redone.errors);
        assert_eq!(content(), "new");
        pause();
        let again = execute_undo_record(redone.inverse.as_ref().expect("undo record"));
        assert!(again.errors.is_empty(), "{:?}", again.errors);
        assert_eq!(content(), "old");
    }

    #[test]
    fn undo_move_restores_file_and_aborts_on_collision() {
        let root = make_temp_dir("move");
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        std::fs::write(&a, "data").unwrap();
        std::fs::rename(&a, &b).unwrap();

        let rec = UndoRecord::Move {
            pairs: vec![(a.clone(), b.clone())],
            overwritten: Overwritten::default(),
            displace: Vec::new(),
        };

        // 戻し先に別ファイルがあれば上書きせずエラーで中止する
        std::fs::write(&a, "blocker").unwrap();
        let errs = execute_undo_record(&rec).errors;
        assert!(!errs.is_empty());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "blocker");
        assert!(b.exists());

        // ブロッカーを除けば正常に戻る
        std::fs::remove_file(&a).unwrap();
        let errs2 = execute_undo_record(&rec).errors;
        assert!(errs2.is_empty());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "data");
        assert!(!b.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_rename_restores_original_name() {
        let root = make_temp_dir("rename");
        let orig = root.join("old.txt");
        let renamed = root.join("new.txt");
        std::fs::write(&orig, "hello").unwrap();
        std::fs::rename(&orig, &renamed).unwrap();

        let rec = UndoRecord::Rename {
            from: orig.clone(),
            to: renamed.clone(),
        };
        let errs = execute_undo_record(&rec).errors;
        assert!(errs.is_empty());
        assert!(orig.exists());
        assert!(!renamed.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 上書き移動を取り消すと、移動した物が元に戻り、上書きされていた物も戻る
    #[cfg(windows)]
    #[test]
    fn undo_overwrite_move_restores_the_overwritten_file() {
        let root = make_temp_dir("ow_move");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let src = src_dir.join("a.txt");
        let dst = dst_dir.join("a.txt");
        std::fs::write(&src, "new").unwrap();
        std::fs::write(&dst, "old").unwrap();

        let mut log = file_ops::TransferLog::default();
        file_ops::transfer_item(
            crate::types::ClipboardAction::Move,
            &src,
            &dst,
            &AtomicBool::new(false),
            &mut |_| {},
            &mut log,
        )
        .unwrap();
        assert_eq!(log.overwritten, vec![dst.clone()]);
        let rec = UndoRecord::Move {
            pairs: vec![(src.clone(), dst.clone())],
            overwritten: Overwritten {
                paths: log.overwritten,
                trashed_before: crate::recycle_bin::filetime_now(),
            },
            displace: Vec::new(),
        };
        let out = execute_undo_record(&rec);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "old");
        assert!(
            out.removed.is_empty(),
            "dst still exists, must not be hidden"
        );
        redo_then_undo(&out, || std::fs::read_to_string(&dst).unwrap());
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "new");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 上書きコピーを（転送処理を通して）取り消すと、複製がゴミ箱へ行き、上書き前の物が戻る
    #[cfg(windows)]
    #[test]
    fn undo_overwrite_copy_restores_the_overwritten_file() {
        use crate::types::ClipboardAction;
        let root = make_temp_dir("ow_copy");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let src = src_dir.join("a.txt");
        let dst = dst_dir.join("a.txt");
        std::fs::write(&src, "new").unwrap();
        std::fs::write(&dst, "old").unwrap();

        let rt = Runtime::with_workers(1).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        file_ops::spawn_planned_transfer(
            &rt,
            tx,
            1,
            Arc::new(AtomicBool::new(false)),
            file_ops::PlannedTransfer {
                pairs: vec![(src.clone(), dst.clone())],
                action: ClipboardAction::Copy,
                ignore_space: false,
            },
        );
        let record = loop {
            match rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap() {
                AppMessage::FileOperationFinished {
                    undo_record,
                    errors,
                    ..
                } => {
                    assert!(errors.is_empty(), "{:?}", errors);
                    break undo_record.expect("overwrite copy should be undoable");
                }
                _ => continue,
            }
        };
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "new");

        let out = execute_undo_record(&record);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "new");
        redo_then_undo(&out, || std::fs::read_to_string(&dst).unwrap());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn partial_undo_failure_reports_only_succeeded_paths() {
        let root = make_temp_dir("partial");
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        let c = root.join("c.txt");
        let d = root.join("d.txt");
        std::fs::write(&b, "moved-ok").unwrap();
        std::fs::write(&d, "moved-blocked").unwrap();
        std::fs::write(&c, "blocker").unwrap();
        // (a <- b) は戻せる、(c <- d) は戻し先 c が塞がっていて戻せない
        let rec = UndoRecord::Move {
            pairs: vec![(a.clone(), b.clone()), (c.clone(), d.clone())],
            overwritten: Overwritten::default(),
            displace: Vec::new(),
        };
        let out = execute_undo_record(&rec);
        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.restored, vec![a.clone()]);
        assert_eq!(out.removed, vec![b.clone()]);
        assert!(a.exists() && d.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_stack_respects_capacity() {
        let mut stack = UndoStack::default();
        for i in 0..(MAX_UNDO_HISTORY + 5) {
            stack.push(UndoRecord::Rename {
                from: PathBuf::from(format!("a{}", i)),
                to: PathBuf::from(format!("b{}", i)),
            });
        }
        assert_eq!(stack.len(), MAX_UNDO_HISTORY);
    }

    #[test]
    fn failed_undo_can_be_retried_once_then_is_dropped() {
        let rec = |n: &str| UndoRecord::Rename {
            from: PathBuf::from(n),
            to: PathBuf::from("x"),
        };
        let mut stack = UndoStack::default();
        stack.push(rec("older"));
        stack.push(rec("stuck"));

        let (r, running) = stack.take(UndoDirection::Undo).unwrap();
        assert!(stack.complete(&running, Some(r), None));
        assert_eq!(stack.len(), 2);
        let (r, running) = stack.take(UndoDirection::Undo).unwrap();
        assert_eq!(r, rec("stuck"));
        assert!(!stack.complete(&running, Some(r), None), "2 回目は捨てる");
        assert_eq!(stack.take(UndoDirection::Undo).unwrap().0, rec("older"));
    }

    #[test]
    fn redo_is_cleared_by_a_new_operation() {
        let rec = |n: &str| UndoRecord::Rename {
            from: PathBuf::from(n),
            to: PathBuf::from("x"),
        };
        let mut stack = UndoStack::default();
        stack.push(rec("a"));
        let (_, running) = stack.take(UndoDirection::Undo).unwrap();
        stack.complete(&running, None, Some(rec("redo-a")));
        assert_eq!(stack.redo_len(), 1);
        stack.push(rec("b"));
        assert_eq!(stack.redo_len(), 0);

        // 取り消しの実行中に新しい操作が終わった場合も、古いやり直しは残さない
        let (_, running) = stack.take(UndoDirection::Undo).unwrap();
        stack.push(rec("c"));
        stack.complete(&running, None, Some(rec("redo-b")));
        assert_eq!(stack.redo_len(), 0);
    }
}
