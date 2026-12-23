//! 既定アプリでの起動とエクスプローラー表示
use std::path::Path;

/// ファイルまたはフォルダを既定アプリで開く。
/// Windows ではエクスプローラーと同様に親フォルダを作業ディレクトリ（`lpDirectory`）へ設定して
/// `ShellExecuteW` を呼び出す（相対パス参照する `.ahk` / `.bat` / `.exe` 等の誤動作を防止）。
pub fn open_path(path: &Path) -> Result<(), String> {
    open_path_native(path)
}

#[cfg(not(windows))]
pub(super) fn open_path_native(path: &Path) -> Result<(), String> {
    open::that(path).map_err(|e| format!("ファイルを開けませんでした ({}): {}", path.display(), e))
}

#[cfg(windows)]
pub(super) fn open_path_native(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let file_wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let work_dir = if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    };
    let dir_wide: Option<Vec<u16>> = work_dir.map(|d| {
        d.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    });
    let dir_ptr = dir_wide
        .as_ref()
        .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));

    let shell_execute = |verb: PCWSTR| unsafe {
        ShellExecuteW(
            None,
            verb,
            PCWSTR(file_wide.as_ptr()),
            PCWSTR::null(),
            dir_ptr,
            SW_SHOWNORMAL,
        )
        .0 as isize
    };
    let mut ret = shell_execute(PCWSTR::null());
    if ret == SE_ERR_NOASSOC {
        // 関連付けが無い時はエクスプローラーと同様に「プログラムから開く」を表示する
        ret = shell_execute(windows::core::w!("openas"));
    }
    // 失敗時に open クレートで再試行しない（内部で同じ ShellExecute を呼ぶため、
    // UAC の確認やエラーが二重に出る）
    if ret > 32 {
        Ok(())
    } else {
        Err(format!(
            "ファイルを開けませんでした ({}): {}",
            path.display(),
            shell_execute_error_message(ret)
        ))
    }
}

/// `ShellExecuteW` の戻り値（32 以下はエラー）
#[cfg(windows)]
const SE_ERR_NOASSOC: isize = 31;

#[cfg(windows)]
pub(super) fn shell_execute_error_message(code: isize) -> String {
    match code {
        0 | 8 => "メモリまたはリソースが不足しています".to_string(),
        2 => "ファイルが見つかりません".to_string(),
        3 => "パスが見つかりません".to_string(),
        5 => "アクセスが拒否されたか、操作がキャンセルされました".to_string(),
        11 => "実行形式が正しくありません".to_string(),
        26 => "共有違反が発生しました（別のアプリで使用中の可能性があります）".to_string(),
        27 => "ファイル名の関連付けが不完全です".to_string(),
        31 => "この種類のファイルを開くアプリが関連付けられていません".to_string(),
        32 => "DLL が見つかりません".to_string(),
        other => format!("エラーコード {}", other),
    }
}

pub fn reveal_path(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        let path_str = path.to_string_lossy().to_string();
        if path.is_file() {
            // `.arg()` だと `"` が `\"` にエスケープされ explorer が解釈できないため、生の引数で渡す
            let _ = Command::new("explorer")
                .raw_arg(format!("/select,\"{}\"", path_str))
                .spawn();
        } else {
            let _ = Command::new("explorer").arg(&path_str).spawn();
        }
    }
}
