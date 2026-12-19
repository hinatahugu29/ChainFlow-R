use crate::runtime::Runtime;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use crate::file_ops;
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
    },
    /// `from` -> `to` へのリネーム
    Rename { from: PathBuf, to: PathBuf },
    /// コピーによって新たに作成されたパス群（元は触らず複製をゴミ箱へ）
    Copy {
        created: Vec<PathBuf>,
        overwritten: Overwritten,
    },
    /// ゴミ箱へ送ったパス群（元の場所へ復元する）
    Trash { paths: Vec<PathBuf> },
}

#[derive(Default, Debug)]
pub struct UndoStack {
    records: VecDeque<UndoRecord>,
}

impl UndoStack {
    pub fn push(&mut self, record: UndoRecord) {
        if self.records.len() >= MAX_UNDO_HISTORY {
            self.records.pop_front();
        }
        self.records.push_back(record);
    }

    pub fn pop(&mut self) -> Option<UndoRecord> {
        self.records.pop_back()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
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
}

fn restore_overwritten(path: &Path, overwritten: &Overwritten, out: &mut UndoOutcome) -> bool {
    if !overwritten.paths.iter().any(|p| p == path) {
        return false;
    }
    match crate::recycle_bin::restore_deleted_before(path, overwritten.trashed_before) {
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

/// Undo 操作を同期実行する。
/// 戻し先に別項目が既に存在する場合は無言上書きせず中止する。
pub fn execute_undo_record(record: &UndoRecord) -> UndoOutcome {
    let mut affected = HashSet::new();
    let mut out = UndoOutcome::default();

    match record {
        UndoRecord::Move { pairs, overwritten } => {
            for (orig_src, moved_dst) in pairs.iter().rev() {
                if let Some(p) = orig_src.parent() {
                    affected.insert(p.to_path_buf());
                }
                if let Some(p) = moved_dst.parent() {
                    affected.insert(p.to_path_buf());
                }
                if !moved_dst.exists() {
                    out.errors.push(format!(
                        "元に戻す対象が見つかりません: {}",
                        moved_dst.display()
                    ));
                    continue;
                }
                if orig_src.exists() {
                    out.errors.push(format!(
                        "戻し先に別項目が既に存在するため中止しました: {}",
                        orig_src.display()
                    ));
                    continue;
                }
                if let Err(e) = file_ops::move_to_exact_path(moved_dst, orig_src) {
                    out.errors.push(format!("移動の取り消し失敗: {}", e));
                    continue;
                }
                out.restored.push(orig_src.clone());
                // 上書きしていた場合は、退避した元の項目を移動先へ戻す
                if !restore_overwritten(moved_dst, overwritten, &mut out) {
                    out.removed.push(moved_dst.clone());
                }
            }
        }
        UndoRecord::Rename { from, to } => {
            if let Some(p) = from.parent() {
                affected.insert(p.to_path_buf());
            }
            if !to.exists() {
                out.errors
                    .push(format!("元に戻す対象が見つかりません: {}", to.display()));
            } else if from.exists() && !file_ops::same_path(from, to) {
                // 大文字小文字だけのリネームは from と to が同じ実体なので衝突扱いしない
                out.errors.push(format!(
                    "元の名前が既に使用されているため中止しました: {}",
                    from.display()
                ));
            } else if let Err(e) = std::fs::rename(to, from) {
                out.errors.push(format!("リネームの取り消し失敗: {}", e));
            } else {
                out.removed.push(to.clone());
                out.restored.push(from.clone());
            }
        }
        UndoRecord::Trash { paths } => {
            for p in paths {
                if let Some(parent) = p.parent() {
                    affected.insert(parent.to_path_buf());
                }
                match crate::recycle_bin::restore(p) {
                    Ok(()) => out.restored.push(p.clone()),
                    Err(e) => out.errors.push(e),
                }
            }
        }
        UndoRecord::Copy {
            created,
            overwritten,
        } => {
            let mut to_trash = Vec::new();
            for p in created {
                if let Some(parent) = p.parent() {
                    affected.insert(parent.to_path_buf());
                }
                if p.exists() {
                    to_trash.push(p.clone());
                }
            }
            if !to_trash.is_empty() {
                match file_ops::move_to_trash(&to_trash) {
                    Ok(()) => {
                        for p in to_trash {
                            // 上書きコピーだった場合は、退避した元の項目を戻す
                            if !restore_overwritten(&p, overwritten, &mut out) {
                                out.removed.push(p);
                            }
                        }
                    }
                    Err(e) => out
                        .errors
                        .push(format!("コピーの取り消し（ゴミ箱移動）失敗: {}", e)),
                }
            }
        }
    }

    out.affected = affected.into_iter().collect();
    out
}

pub fn spawn_undo(rt: &Runtime, tx: Sender<AppMessage>, record: UndoRecord) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "undo",
        move || {
            let _pause = crate::dir_watcher::pause_watching();
            let out = execute_undo_record(&record);
            let ok = out.errors.is_empty();
            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: None,
                affected_dirs: out.affected,
                removed_paths: out.removed,
                restored_paths: out.restored,
                errors: out.errors,
                undo_record: None,
            });
            let _ = tx.send(AppMessage::UndoCompleted { ok });
        },
        crate::file_ops::finish_on_panic(tx_panic, None),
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
        use std::sync::atomic::AtomicBool;
        let root = make_temp_dir("ow_move");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let src = src_dir.join("a.txt");
        let dst = dst_dir.join("a.txt");
        std::fs::write(&src, "new").unwrap();
        std::fs::write(&dst, "old").unwrap();

        let mut trashed = Vec::new();
        file_ops::move_to_exact_path_tracked(
            &src,
            &dst,
            &AtomicBool::new(false),
            &mut |_| {},
            &mut trashed,
        )
        .unwrap();
        assert_eq!(trashed, vec![dst.clone()]);
        let rec = UndoRecord::Move {
            pairs: vec![(src.clone(), dst.clone())],
            overwritten: Overwritten {
                paths: trashed,
                trashed_before: crate::recycle_bin::filetime_now(),
            },
        };
        let out = execute_undo_record(&rec);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "old");
        assert!(
            out.removed.is_empty(),
            "dst still exists, must not be hidden"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 上書きコピーを（転送処理を通して）取り消すと、複製がゴミ箱へ行き、上書き前の物が戻る
    #[cfg(windows)]
    #[test]
    fn undo_overwrite_copy_restores_the_overwritten_file() {
        use crate::types::ClipboardAction;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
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
            vec![(src.clone(), dst.clone())],
            ClipboardAction::Copy,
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
}
