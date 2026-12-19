//! ログファイルへの記録（`chainflow.log`）。
//!
//! リリース版はコンソールの無い GUI アプリなので、`eprintln!` の出力は失われる。
//! パニックの内容（場所・スレッド・バックトレース）と操作エラーを設定フォルダのログへ残し、
//! 不具合の調査に使えるようにする。サイズが上限を超えたら `.old` へ退避して作り直す。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const LOG_FILE: &str = "chainflow.log";
const MAX_LOG_BYTES: u64 = 1024 * 1024;

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// ログファイルの場所（設定ファイルと同じフォルダ）
pub fn log_path() -> PathBuf {
    // テストは意図的にパニックさせるものがあるため、利用者の実際のログを汚さないよう一時フォルダへ書く
    if cfg!(test) {
        return std::env::temp_dir()
            .join("chainflow_r_test_logs")
            .join(LOG_FILE);
    }
    crate::session::config_dir().join(LOG_FILE)
}

/// 1 行（複数行可）をタイムスタンプ付きで追記する。失敗しても何もしない
pub fn write(level: &str, msg: &str) {
    append_to(&log_path(), level, msg);
}

pub fn error(msg: &str) {
    write("ERROR", msg);
}

fn append_to(path: &Path, level: &str, msg: &str) {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        let mut old = path.as_os_str().to_owned();
        old.push(".old");
        let _ = std::fs::rename(path, PathBuf::from(old));
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let _ = writeln!(f, "[{}] {} {}", now, level, msg);
    }
}

/// パニック時にログへ記録するフックを設定する（既定のフックも続けて呼ぶ）
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let backtrace = std::backtrace::Backtrace::force_capture();
        write(
            "PANIC",
            &format!(
                "v{} thread '{}' {}\n{}",
                env!("CARGO_PKG_VERSION"),
                name,
                info,
                backtrace
            ),
        );
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_and_rotates() {
        let dir = std::env::temp_dir().join(format!("chainflow_r_log_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(LOG_FILE);

        append_to(&path, "ERROR", "first");
        append_to(&path, "ERROR", "second");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("ERROR first") && text.contains("ERROR second"));

        // 上限を超えたら .old へ退避して作り直す
        std::fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize + 1]).unwrap();
        append_to(&path, "ERROR", "after-rotate");
        assert!(dir.join(format!("{}.old", LOG_FILE)).exists());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("after-rotate") && text.len() < 200);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
