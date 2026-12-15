use chrono::{DateTime, Local};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::UNIX_EPOCH;
use tokio::runtime::Runtime;

use crate::types::{AppMessage, ClipboardAction, DirEntry};

/// 指定ディレクトリ内のエントリを同期列挙する（非同期ワーカーから呼び出す前提）
pub fn read_directory_entries(path: &Path) -> Vec<DirEntry> {
    match std::fs::read_dir(path) {
        Ok(read_dir) => read_dir
            .filter_map(|e| e.ok())
            .map(|e| {
                let entry_path = e.path();
                let metadata = e.metadata().ok();
                let is_dir = metadata
                    .as_ref()
                    .map(|m| m.is_dir())
                    .unwrap_or_else(|| entry_path.is_dir());
                let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
                let (modified, modified_ts) = metadata
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .map(|t| {
                        let ts = t
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        let dt: DateTime<Local> = t.into();
                        (dt.format("%Y/%m/%d %H:%M").to_string(), ts)
                    })
                    .unwrap_or_else(|| ("----/--/-- --:--".to_string(), 0));
                DirEntry {
                    name: e.file_name().to_string_lossy().to_string(),
                    path: entry_path,
                    is_dir,
                    size,
                    modified,
                    modified_ts,
                }
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// `dest_dir` が `src` 自身またはその子孫ディレクトリかどうかを判定する
pub fn is_same_or_descendant(src: &Path, dest_dir: &Path) -> bool {
    let norm_src = std::fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    let norm_dest = std::fs::canonicalize(dest_dir).unwrap_or_else(|_| dest_dir.to_path_buf());
    norm_dest == norm_src || norm_dest.starts_with(&norm_src)
}

pub fn copy_entry(src: &Path, dest_dir: &Path) -> Result<(), String> {
    let name = src
        .file_name()
        .ok_or_else(|| format!("ファイル名を取得できません: {}", src.display()))?;
    let target = dest_dir.join(name);
    if src == target {
        return Ok(());
    }
    if src.is_dir() && is_same_or_descendant(src, dest_dir) {
        return Err(format!(
            "自分自身または子フォルダへコピーできません: {}",
            src.display()
        ));
    }

    if src.is_dir() {
        let mut options = fs_extra::dir::CopyOptions::new();
        options.overwrite = true;
        options.copy_inside = true;
        fs_extra::dir::copy(src, dest_dir, &options)
            .map(|_| ())
            .map_err(|e| format!("フォルダコピー失敗 ({}): {}", src.display(), e))
    } else {
        std::fs::copy(src, &target)
            .map(|_| ())
            .map_err(|e| format!("コピー失敗 ({}): {}", src.display(), e))
    }
}

pub fn move_entry(src: &Path, dest_dir: &Path) -> Result<(), String> {
    let name = src
        .file_name()
        .ok_or_else(|| format!("ファイル名を取得できません: {}", src.display()))?;
    let target = dest_dir.join(name);
    if src == target {
        return Ok(());
    }
    if src.is_dir() && is_same_or_descendant(src, dest_dir) {
        return Err(format!(
            "自分自身または子フォルダへ移動できません: {}",
            src.display()
        ));
    }

    if std::fs::rename(src, &target).is_ok() {
        return Ok(());
    }

    // 異なるドライブ間など rename が失敗する場合はコピー後に元を削除する
    copy_entry(src, dest_dir)?;
    delete_entry(src).map_err(|e| format!("移動元の削除に失敗 ({}): {}", src.display(), e))
}

pub fn rename_entry(from: &Path, to_name: &str) -> Result<PathBuf, String> {
    let trimmed = to_name.trim();
    if trimmed.is_empty() || trimmed.contains(['\\', '/']) {
        return Err(format!("無効なファイル名です: '{}'", to_name));
    }
    let parent = from
        .parent()
        .ok_or_else(|| format!("親ディレクトリが不明です: {}", from.display()))?;
    let target = parent.join(trimmed);
    if from == target {
        return Ok(target);
    }
    std::fs::rename(from, &target)
        .map(|_| target)
        .map_err(|e| format!("リネーム失敗 ({}): {}", from.display(), e))
}

/// 削除処理の単一エントリポイント（将来フェーズでゴミ箱対応へ差し替える）
pub fn delete_entry(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)
            .map_err(|e| format!("フォルダ削除失敗 ({}): {}", path.display(), e))
    } else {
        std::fs::remove_file(path)
            .map_err(|e| format!("ファイル削除失敗 ({}): {}", path.display(), e))
    }
}

pub fn create_entry(is_dir: bool, target: &Path) -> Result<(), String> {
    if is_dir {
        std::fs::create_dir_all(target)
            .map_err(|e| format!("フォルダ作成失敗 ({}): {}", target.display(), e))
    } else {
        std::fs::File::create(target)
            .map(|_| ())
            .map_err(|e| format!("ファイル作成失敗 ({}): {}", target.display(), e))
    }
}

pub fn spawn_load_directory(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    lane_id: usize,
    path: PathBuf,
) {
    rt.spawn(async move {
        let entries = read_directory_entries(&path);
        let _ = tx.send(AppMessage::DirectoryLoaded {
            lane_id,
            path,
            entries,
        });
    });
}

pub fn spawn_transfer(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    paths: Vec<PathBuf>,
    dest: PathBuf,
    action: ClipboardAction,
) {
    rt.spawn(async move {
        let mut errors = Vec::new();
        let mut affected = HashSet::new();
        affected.insert(dest.clone());

        for path in paths {
            if let Some(parent) = path.parent() {
                affected.insert(parent.to_path_buf());
            }
            let res = match action {
                ClipboardAction::Copy => copy_entry(&path, &dest),
                ClipboardAction::Move => move_entry(&path, &dest),
            };
            if let Err(err) = res {
                errors.push(err);
            }
        }

        let _ = tx.send(AppMessage::FileOperationFinished {
            affected_dirs: affected.into_iter().collect(),
            errors,
        });
    });
}

pub fn spawn_rename(rt: &Runtime, tx: Sender<AppMessage>, from: PathBuf, to_name: String) {
    rt.spawn(async move {
        let mut affected = Vec::new();
        if let Some(parent) = from.parent() {
            affected.push(parent.to_path_buf());
        }
        let errors = match rename_entry(&from, &to_name) {
            Ok(_) => Vec::new(),
            Err(e) => vec![e],
        };
        let _ = tx.send(AppMessage::FileOperationFinished {
            affected_dirs: affected,
            errors,
        });
    });
}

pub fn spawn_delete(rt: &Runtime, tx: Sender<AppMessage>, paths: Vec<PathBuf>) {
    rt.spawn(async move {
        let mut errors = Vec::new();
        let mut affected = HashSet::new();

        for path in paths {
            if let Some(parent) = path.parent() {
                affected.insert(parent.to_path_buf());
            }
            if let Err(e) = delete_entry(&path) {
                errors.push(e);
            }
        }

        let _ = tx.send(AppMessage::FileOperationFinished {
            affected_dirs: affected.into_iter().collect(),
            errors,
        });
    });
}

pub fn spawn_create(rt: &Runtime, tx: Sender<AppMessage>, is_dir: bool, target: PathBuf) {
    rt.spawn(async move {
        let mut affected = Vec::new();
        if let Some(parent) = target.parent() {
            affected.push(parent.to_path_buf());
        }
        let errors = match create_entry(is_dir, &target) {
            Ok(_) => Vec::new(),
            Err(e) => vec![e],
        };
        let _ = tx.send(AppMessage::FileOperationFinished {
            affected_dirs: affected,
            errors,
        });
    });
}

pub fn reveal_path(path: &Path) {
    #[cfg(windows)]
    {
        use std::process::Command;
        let path_str = path.to_string_lossy().to_string();
        if path.is_file() {
            let _ = Command::new("explorer")
                .arg(format!("/select,\"{}\"", path_str))
                .spawn();
        } else {
            let _ = Command::new("explorer").arg(&path_str).spawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "chainflow_r_test_{}_{}",
            label,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn copy_move_rename_delete_flow() {
        let root = make_temp_dir("flow");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let file_a = src_dir.join("a.txt");
        create_entry(false, &file_a).unwrap();
        std::fs::write(&file_a, "hello").unwrap();

        // Copy
        copy_entry(&file_a, &dst_dir).unwrap();
        assert!(dst_dir.join("a.txt").exists());

        // Rename
        let renamed = rename_entry(&dst_dir.join("a.txt"), "b.txt").unwrap();
        assert!(renamed.exists());
        assert!(!dst_dir.join("a.txt").exists());

        // Move
        move_entry(&renamed, &src_dir).unwrap();
        assert!(src_dir.join("b.txt").exists());
        assert!(!renamed.exists());

        // Delete
        delete_entry(&src_dir.join("b.txt")).unwrap();
        assert!(!src_dir.join("b.txt").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn move_rejects_self_or_descendant() {
        let root = make_temp_dir("descendant");
        let parent = root.join("parent");
        let child = parent.join("child");
        std::fs::create_dir_all(&child).unwrap();

        assert!(is_same_or_descendant(&parent, &parent));
        assert!(is_same_or_descendant(&parent, &child));
        assert!(move_entry(&parent, &child).is_err());
        assert!(copy_entry(&parent, &child).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_rejects_invalid_names() {
        let p = PathBuf::from("C:\\dummy\\file.txt");
        assert!(rename_entry(&p, "").is_err());
        assert!(rename_entry(&p, "   ").is_err());
        assert!(rename_entry(&p, "sub\\name.txt").is_err());
        assert!(rename_entry(&p, "sub/name.txt").is_err());
    }
}
