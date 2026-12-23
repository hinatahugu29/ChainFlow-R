//! ゴミ箱への移動と完全削除
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use super::*;
use crate::runtime::Runtime;
use crate::undo::UndoRecord;

/// Windows ゴミ箱へ移動する（`SHFileOperationW` + `FOF_ALLOWUNDO`）。
/// ゴミ箱に入らない場合は OS の警告ダイアログを表示する（`FOF_WANTNUKEWARNING`）。
#[cfg(windows)]
pub fn move_to_trash(paths: &[PathBuf]) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, FOF_WANTNUKEWARNING,
        FO_DELETE, SHFILEOPSTRUCTW,
    };

    if paths.is_empty() {
        return Ok(());
    }

    let mut buffer: Vec<u16> = Vec::new();
    for path in paths {
        // SHFileOperationW は絶対パスを推奨
        let abs = if path.is_absolute() {
            path.clone()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.clone())
        };
        buffer.extend(abs.as_os_str().encode_wide());
        buffer.push(0);
    }
    buffer.push(0); // ダブルヌル終端

    let mut op = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(buffer.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_WANTNUKEWARNING).0 as u16,
        fAnyOperationsAborted: false.into(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };

    let ret = unsafe { SHFileOperationW(&mut op) };
    if ret != 0 {
        return Err(format!(
            "ゴミ箱への移動に失敗しました (error code: {})",
            ret
        ));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err("ゴミ箱への移動がキャンセルされました。".to_string());
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn move_to_trash(paths: &[PathBuf]) -> Result<(), String> {
    for p in paths {
        delete_entry_permanently(p)?;
    }
    Ok(())
}

// Windows の読み取り専用属性を外す用途なので、Unix での「全員書き込み可」になる警告は対象外
#[allow(clippy::permissions_set_readonly_false)]
pub(super) fn clear_readonly_recursive(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    // ジャンクション先まで属性を書き換えないよう、実体フォルダだけを辿る
    if is_real_dir(path) {
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                clear_readonly_recursive(&entry.path());
            }
        }
    }
}

pub(super) fn format_delete_error(kind: &str, path: &Path, err: &std::io::Error) -> String {
    if err.raw_os_error() == Some(32) || err.raw_os_error() == Some(33) {
        format!(
            "{}削除失敗（別アプリで使用中です） ({})",
            kind,
            path.display()
        )
    } else {
        format!("{}削除失敗 ({}): {}", kind, path.display(), err)
    }
}

/// ゴミ箱を経由しない完全削除（Shift+Delete やネットワーク上の削除確認後に呼び出す）
/// 読み取り専用属性による拒否時は属性を解除して 1 回リトライする。
pub fn delete_entry_permanently(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                clear_readonly_recursive(path);
                std::fs::remove_dir_all(path)
                    .map_err(|e2| format_delete_error("フォルダ", path, &e2))
            }
            Err(e) => Err(format_delete_error("フォルダ", path, &e)),
        }
    } else {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                clear_readonly_recursive(path);
                std::fs::remove_file(path).map_err(|e2| format_delete_error("ファイル", path, &e2))
            }
            Err(e) => Err(format_delete_error("ファイル", path, &e)),
        }
    }
}

/// 項目をゴミ箱へ送り、`(実際に送れた項目, エラー)` を返す。
/// 一部だけ失敗した時も、送れた分は取り消しの対象にできるよう個別に確かめる。
pub(crate) fn trash_tracked(paths: &[PathBuf]) -> (Vec<PathBuf>, Option<String>) {
    // `SHFileOperationW` は 260 文字以上のパスを扱えないので、他の項目を巻き込まないよう先に除く
    const MAX_PATH: usize = 260;
    let (short, long): (Vec<PathBuf>, Vec<PathBuf>) = paths
        .iter()
        .cloned()
        .partition(|p| p.to_string_lossy().encode_utf16().count() < MAX_PATH);
    let mut err = move_to_trash(&short).err();
    if let Some(p) = long.first() {
        let msg = format!(
            "パスが長すぎるためゴミ箱へ移動できません（{} 件。完全に削除は可能です）: {}",
            long.len(),
            p.display()
        );
        err = Some(match err {
            Some(e) => format!("{} / {}", e, msg),
            None => msg,
        });
    }
    let moved = short
        .into_iter()
        .filter(|p| !path_entry_exists(p))
        .collect();
    (moved, err)
}

pub fn spawn_trash_delete(rt: &Runtime, tx: Sender<AppMessage>, op_id: u64, paths: Vec<PathBuf>) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "trash",
        move || {
            let _pause = crate::dir_watcher::pause_watching();
            let affected: HashSet<PathBuf> = paths
                .iter()
                .filter_map(|p| p.parent().map(Path::to_path_buf))
                .collect();

            // ネットワーク上はゴミ箱が無く完全削除になるため Undo の対象外
            let undoable = !contains_network_path(&paths);
            let (moved, err) = trash_tracked(&paths);
            let undo_record = (undoable && !moved.is_empty()).then(|| UndoRecord::Trash {
                paths: moved.clone(),
                displace: Vec::new(),
                trashed_before: None,
            });

            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: Some(op_id),
                affected_dirs: affected.into_iter().collect(),
                removed_paths: moved,
                restored_paths: Vec::new(),
                errors: err.into_iter().collect(),
                undo_record,
            });
        },
        finish_on_panic(tx_panic, Some(op_id)),
    );
}

pub fn spawn_permanent_delete(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    cancel_flag: Arc<AtomicBool>,
    paths: Vec<PathBuf>,
) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "delete",
        move || {
            let _pause = crate::dir_watcher::pause_watching();
            let total = paths.len();
            let mut errors = Vec::new();
            let mut affected = HashSet::new();
            let mut removed_paths = Vec::new();

            for (completed, path) in paths.into_iter().enumerate() {
                if cancel_flag.load(Ordering::Relaxed) {
                    errors.push(CANCELLED_MSG.to_string());
                    break;
                }
                let _ = tx.send(AppMessage::FileOperationProgress {
                    op_id,
                    completed,
                    total,
                    current_item: path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                });
                affected.extend(path.parent().map(Path::to_path_buf));
                match delete_entry_permanently(&path) {
                    Ok(()) => removed_paths.push(path),
                    Err(e) => errors.push(e),
                }
            }

            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: Some(op_id),
                affected_dirs: affected.into_iter().collect(),
                removed_paths,
                restored_paths: Vec::new(),
                errors,
                undo_record: None,
            });
        },
        finish_on_panic(tx_panic, Some(op_id)),
    );
}
