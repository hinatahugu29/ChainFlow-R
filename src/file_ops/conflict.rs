//! 転送前の同名衝突チェックと、解決方針に応じた出力先の決定
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use super::*;
use crate::runtime::Runtime;
use crate::types::{ClipboardAction, ConflictResolution, FileMetaSummary, PreparedTransferItem};

/// 同名衝突時に重複しない別名パス（`name (1).ext` 形式）を生成する
pub fn generate_unique_path(target: &Path) -> PathBuf {
    if !target.exists() {
        return target.to_path_buf();
    }
    let parent = target.parent().unwrap_or_else(|| Path::new(""));
    let is_dir = target.is_dir();
    let (stem, ext) = if is_dir {
        (
            target
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("item")
                .to_string(),
            None,
        )
    } else {
        (
            target
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string(),
            target
                .extension()
                .and_then(|s| s.to_str())
                .map(str::to_string),
        )
    };

    for idx in 1..=9999 {
        let candidate_name = match &ext {
            Some(e) => format!("{} ({}).{}", stem, idx, e),
            None => format!("{} ({})", stem, idx),
        };
        let candidate = parent.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{}_copy", stem))
}

/// 事前取得済みのメタデータを使って、UI スレッド I/O なしで衝突解決先パスを返す
pub fn resolve_prepared_conflict(
    src: &FileMetaSummary,
    dst: &FileMetaSummary,
    rename_target: &Path,
    resolution: ConflictResolution,
) -> Option<PathBuf> {
    match resolution {
        ConflictResolution::Overwrite => Some(dst.path.clone()),
        ConflictResolution::OverwriteIfNewer => {
            if src.modified_ts > dst.modified_ts {
                Some(dst.path.clone())
            } else {
                None
            }
        }
        ConflictResolution::Skip | ConflictResolution::CancelAll => None,
        ConflictResolution::Rename => Some(rename_target.to_path_buf()),
    }
}

/// バックグラウンドスレッドで全転送候補の衝突有無・メタデータ・別名パスを事前計算する
pub fn prepare_transfer_items(
    paths: Vec<PathBuf>,
    dest_dir: &Path,
    action: ClipboardAction,
    duplicate_in_place: bool,
) -> Vec<PreparedTransferItem> {
    let mut items = Vec::with_capacity(paths.len());
    for src in paths {
        let Some(name) = src.file_name() else {
            continue;
        };
        let default_target = dest_dir.join(name);
        if same_path(&src, &default_target) {
            if duplicate_in_place && action == ClipboardAction::Copy {
                items.push(PreparedTransferItem::Ready {
                    src,
                    target: generate_unique_path(&default_target),
                });
            }
            continue;
        }
        if default_target.exists() {
            items.push(PreparedTransferItem::Conflict {
                src: summarize_path_meta(&src),
                dst: summarize_path_meta(&default_target),
                rename_target: generate_unique_path(&default_target),
            });
        } else {
            items.push(PreparedTransferItem::Ready {
                src,
                target: default_target,
            });
        }
    }
    items
}

pub fn spawn_prepare_transfer(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    request_id: u64,
    paths: Vec<PathBuf>,
    dest_dir: PathBuf,
    action: ClipboardAction,
    duplicate_in_place: bool,
) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "prepare",
        move || {
            let items = prepare_transfer_items(paths, &dest_dir, action, duplicate_in_place);
            let _ = tx.send(AppMessage::TransferPrepared {
                request_id,
                items,
                dest_dir,
                action,
            });
        },
        finish_on_panic(tx_panic, Some(request_id)),
    );
}

/// 衝突解決方針に従って最終的な出力先パスを返す（スキップ時は `None`）
pub fn resolve_conflict_target(
    src: &Path,
    default_target: &Path,
    resolution: ConflictResolution,
) -> Option<PathBuf> {
    match resolution {
        ConflictResolution::Overwrite => Some(default_target.to_path_buf()),
        ConflictResolution::OverwriteIfNewer => {
            let src_ts = summarize_path_meta(src).modified_ts;
            let dst_ts = summarize_path_meta(default_target).modified_ts;
            if src_ts > dst_ts {
                Some(default_target.to_path_buf())
            } else {
                None
            }
        }
        ConflictResolution::Skip | ConflictResolution::CancelAll => None,
        ConflictResolution::Rename => Some(generate_unique_path(default_target)),
    }
}
