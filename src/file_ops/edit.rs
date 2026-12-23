//! 名前の変更と新規作成
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use super::*;
use crate::runtime::Runtime;
use crate::undo::UndoRecord;

pub fn rename_entry(from: &Path, to_name: &str) -> Result<PathBuf, String> {
    let trimmed = to_name.trim();
    if let Some(reason) = invalid_name_reason(trimmed) {
        return Err(format!("無効なファイル名です（{}）: '{}'", reason, to_name));
    }
    let parent = from
        .parent()
        .ok_or_else(|| format!("親ディレクトリが不明です: {}", from.display()))?;
    let target = parent.join(trimmed);
    if from == target {
        return Ok(target);
    }
    // 大文字小文字だけの変更（a.txt → A.txt）は同一実体なので許可する
    if target.exists() && !same_path(from, &target) {
        return Err(format!("同名の項目が既に存在します: {}", trimmed));
    }
    std::fs::rename(from, &target)
        .map(|_| target)
        .map_err(|e| format!("リネーム失敗 ({}): {}", from.display(), e))
}

/// Windows で使えない名前なら、その理由を返す
pub fn invalid_name_reason(name: &str) -> Option<&'static str> {
    const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    if name.trim().is_empty() {
        return Some("名前が空です");
    }
    if name.contains(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c)) {
        return Some(r#"使えない文字が含まれています（< > : " / \ | ? *）"#);
    }
    if name.ends_with(['.', ' ']) {
        return Some("末尾にピリオドや空白は使えません");
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    let is_numbered_device = upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && upper.as_bytes()[3].is_ascii_digit()
        && upper.as_bytes()[3] != b'0';
    if RESERVED.contains(&upper.as_str()) || is_numbered_device {
        return Some("Windows の予約名です");
    }
    None
}

/// 新しいファイルまたはフォルダを作る。同名の項目がある場合は何も変えずに失敗する
pub fn create_entry(is_dir: bool, target: &Path) -> Result<(), String> {
    let kind = if is_dir {
        "フォルダ"
    } else {
        "ファイル"
    };
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(reason) = invalid_name_reason(&name) {
        return Err(format!("{}を作成できません（{}）: {}", kind, reason, name));
    }
    if path_entry_exists(target) {
        return Err(format!("同名の項目が既に存在します: {}", target.display()));
    }
    let result = if is_dir {
        std::fs::create_dir_all(target)
    } else {
        // `File::create` は既存ファイルを空にしてしまうため、必ず新規作成に限定する
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map(|_| ())
    };
    result.map_err(|e| format!("{}作成失敗 ({}): {}", kind, target.display(), e))
}

/// 複数の項目の名前をまとめて変更する（全部成功するか、全部元のままかのどちらか）
pub fn spawn_batch_rename(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    pairs: Vec<(PathBuf, PathBuf)>,
) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "batch-rename",
        move || {
            let _pause = crate::dir_watcher::pause_watching();
            let affected: HashSet<PathBuf> = pairs
                .iter()
                .filter_map(|(from, _)| from.parent().map(Path::to_path_buf))
                .collect();
            let (errors, removed_paths, restored_paths, undo_record) =
                match crate::batch_rename::apply(&pairs) {
                    Ok(()) => {
                        let to: Vec<PathBuf> = pairs.iter().map(|(_, t)| t.clone()).collect();
                        let gone = pairs
                            .iter()
                            .map(|(f, _)| f.clone())
                            .filter(|f| !to.contains(f))
                            .collect();
                        (
                            Vec::new(),
                            gone,
                            to,
                            Some(UndoRecord::BatchRename { pairs }),
                        )
                    }
                    Err(e) => (vec![e], Vec::new(), Vec::new(), None),
                };
            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: Some(op_id),
                affected_dirs: affected.into_iter().collect(),
                removed_paths,
                restored_paths,
                errors,
                undo_record,
            });
        },
        finish_on_panic(tx_panic, Some(op_id)),
    );
}

pub fn spawn_rename(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    from: PathBuf,
    to_name: String,
) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "rename",
        move || {
            let _pause = crate::dir_watcher::pause_watching();
            let mut affected = Vec::new();
            if let Some(parent) = from.parent() {
                affected.push(parent.to_path_buf());
            }
            let (errors, removed_paths, restored_paths, undo_record) =
                match rename_entry(&from, &to_name) {
                    Ok(target) if target != from => (
                        Vec::new(),
                        vec![from.clone()],
                        vec![target.clone()],
                        Some(UndoRecord::Rename { from, to: target }),
                    ),
                    Ok(_) => (Vec::new(), Vec::new(), Vec::new(), None),
                    Err(e) => (vec![e], Vec::new(), Vec::new(), None),
                };
            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: Some(op_id),
                affected_dirs: affected,
                removed_paths,
                restored_paths,
                errors,
                undo_record,
            });
        },
        finish_on_panic(tx_panic, Some(op_id)),
    );
}

pub fn spawn_create(rt: &Runtime, tx: Sender<AppMessage>, is_dir: bool, target: PathBuf) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "create",
        move || {
            let mut affected = Vec::new();
            if let Some(parent) = target.parent() {
                affected.push(parent.to_path_buf());
            }
            let (errors, restored_paths, undo_record) = match create_entry(is_dir, &target) {
                Ok(_) => {
                    // 取り消すとゴミ箱へ送る。ゴミ箱の無いネットワーク上では完全に消えるため対象外
                    let undo = (!is_network_path(&target)).then(|| UndoRecord::Copy {
                        created: vec![target.clone()],
                        overwritten: Default::default(),
                    });
                    (Vec::new(), vec![target], undo)
                }
                Err(e) => (vec![e], Vec::new(), None),
            };
            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: None,
                affected_dirs: affected,
                removed_paths: Vec::new(),
                restored_paths,
                errors,
                undo_record,
            });
        },
        finish_on_panic(tx_panic, None),
    );
}
