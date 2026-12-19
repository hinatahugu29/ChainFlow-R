use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use crate::runtime::Runtime;

use crate::file_ops;
use crate::types::AppMessage;

const MAX_UNDO_HISTORY: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoRecord {
    /// `(original_src, moved_dst)` のペア群
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    /// `from` -> `to` へのリネーム
    Rename { from: PathBuf, to: PathBuf },
    /// コピーによって新たに作成されたパス群（元は触らず複製をゴミ箱へ）
    Copy { created: Vec<PathBuf> },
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

/// Undo 操作を同期実行し、影響ディレクトリ一覧またはエラー一覧を返す。
/// 戻し先に別項目が既に存在する場合は無言上書きせず中止する。
pub fn execute_undo_record(record: &UndoRecord) -> (Vec<PathBuf>, Vec<String>) {
    let mut affected = HashSet::new();
    let mut errors = Vec::new();

    match record {
        UndoRecord::Move { pairs } => {
            for (orig_src, moved_dst) in pairs.iter().rev() {
                if let Some(p) = orig_src.parent() {
                    affected.insert(p.to_path_buf());
                }
                if let Some(p) = moved_dst.parent() {
                    affected.insert(p.to_path_buf());
                }
                if !moved_dst.exists() {
                    errors.push(format!(
                        "元に戻す対象が見つかりません: {}",
                        moved_dst.display()
                    ));
                    continue;
                }
                if orig_src.exists() {
                    errors.push(format!(
                        "戻し先に別項目が既に存在するため中止しました: {}",
                        orig_src.display()
                    ));
                    continue;
                }
                if let Err(e) = file_ops::move_to_exact_path(moved_dst, orig_src) {
                    errors.push(format!("移動の取り消し失敗: {}", e));
                }
            }
        }
        UndoRecord::Rename { from, to } => {
            if let Some(p) = from.parent() {
                affected.insert(p.to_path_buf());
            }
            if !to.exists() {
                errors.push(format!("元に戻す対象が見つかりません: {}", to.display()));
            } else if from.exists() && !file_ops::same_path(from, to) {
                // 大文字小文字だけのリネームは from と to が同じ実体なので衝突扱いしない
                errors.push(format!(
                    "元の名前が既に使用されているため中止しました: {}",
                    from.display()
                ));
            } else if let Err(e) = std::fs::rename(to, from) {
                errors.push(format!("リネームの取り消し失敗: {}", e));
            }
        }
        UndoRecord::Trash { paths } => {
            for p in paths {
                if let Some(parent) = p.parent() {
                    affected.insert(parent.to_path_buf());
                }
                if let Err(e) = crate::recycle_bin::restore(p) {
                    errors.push(e);
                }
            }
        }
        UndoRecord::Copy { created } => {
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
                if let Err(e) = file_ops::move_to_trash(&to_trash) {
                    errors.push(format!("コピーの取り消し（ゴミ箱移動）失敗: {}", e));
                }
            }
        }
    }

    (affected.into_iter().collect(), errors)
}

pub fn spawn_undo(rt: &Runtime, tx: Sender<AppMessage>, record: UndoRecord) {
    let tx_panic = tx.clone();
    rt.spawn_long("undo", move || {
        let _pause = crate::dir_watcher::pause_watching();
        let (removed_paths, restored_paths) = match &record {
            UndoRecord::Move { pairs } => (
                pairs.iter().map(|(_, d)| d.clone()).collect(),
                pairs.iter().map(|(s, _)| s.clone()).collect(),
            ),
            UndoRecord::Rename { from, to } => (vec![to.clone()], vec![from.clone()]),
            UndoRecord::Copy { created } => (created.clone(), Vec::new()),
            UndoRecord::Trash { paths } => (Vec::new(), paths.clone()),
        };
        let (affected_dirs, errors) = execute_undo_record(&record);
        let _ = tx.send(AppMessage::FileOperationFinished {
            op_id: None,
            affected_dirs,
            removed_paths: if errors.is_empty() {
                removed_paths
            } else {
                Vec::new()
            },
            restored_paths: if errors.is_empty() {
                restored_paths
            } else {
                Vec::new()
            },
            errors,
            undo_record: None,
        });
    }, crate::file_ops::finish_on_panic(tx_panic, None));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "chainflow_r_undo_{}_{}",
            label,
            std::process::id()
        ));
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
        };

        // 戻し先に別ファイルがあれば上書きせずエラーで中止する
        std::fs::write(&a, "blocker").unwrap();
        let (_, errs) = execute_undo_record(&rec);
        assert!(!errs.is_empty());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "blocker");
        assert!(b.exists());

        // ブロッカーを除けば正常に戻る
        std::fs::remove_file(&a).unwrap();
        let (_, errs2) = execute_undo_record(&rec);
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
        let (_, errs) = execute_undo_record(&rec);
        assert!(errs.is_empty());
        assert!(orig.exists());
        assert!(!renamed.exists());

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
