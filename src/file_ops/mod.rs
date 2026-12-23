//! ファイル操作。種類ごとに分けた下位モジュールを、ここからまとめて公開する
mod conflict;
mod delete;
mod edit;
mod listing;
mod open;
mod paths;
#[cfg(test)]
mod tests;
mod transfer;

use std::sync::mpsc::Sender;

use crate::types::AppMessage;

pub use conflict::*;
pub use delete::*;
pub use edit::*;
pub use listing::*;
pub use open::*;
pub use paths::*;
pub use transfer::*;

/// 長時間処理がパニックした時に、UI の進捗表示を閉じてエラーを伝える終了通知を送る
pub(crate) fn finish_on_panic(
    tx: Sender<AppMessage>,
    op_id: Option<u64>,
) -> impl FnOnce() + Send + 'static {
    move || {
        let _ = tx.send(AppMessage::FileOperationFinished {
            op_id,
            affected_dirs: Vec::new(),
            removed_paths: Vec::new(),
            restored_paths: Vec::new(),
            errors: vec!["内部エラーにより処理が中断されました。表示を最新化します。".to_string()],
            undo_record: None,
        });
    }
}

pub(crate) const CANCELLED_MSG: &str = "操作をキャンセルしました。";
