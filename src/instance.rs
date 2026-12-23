//! 起動中の filer.exe に「この場所を開いて」と頼む仕組み。
//!
//! 頼む側は依頼を設定フォルダ内の小さなファイルに書き、名前付きイベントで知らせる。
//! イベントは filer.exe が動いている間だけ存在するので、無ければ新しく起動する。

use std::path::{Path, PathBuf};

fn requests_dir() -> PathBuf {
    crate::session::config_dir().join("open_requests")
}

/// 依頼を 1 件書き込む。途中まで書いたファイルを読まれないよう、書き終えてから正式名にする
fn write_request(dir: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let name = format!(
        "{}-{}",
        crate::recycle_bin::filetime_now(),
        std::process::id()
    );
    let temp = dir.join(format!("{}.part", name));
    std::fs::write(&temp, path.to_string_lossy().as_bytes())?;
    std::fs::rename(&temp, dir.join(format!("{}.txt", name)))
}

/// 溜まっている依頼を古い順に取り出す
fn take_requests(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|f| {
            let text = std::fs::read_to_string(&f).ok();
            // 消せた時だけ採用する（複数の filer.exe が同じ依頼を二重に開かないように）
            std::fs::remove_file(&f).ok()?;
            text.map(PathBuf::from)
        })
        .collect()
}

fn launch_filer(path: &Path) -> Result<(), String> {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.parent()
                .map(|d| d.join(if cfg!(windows) { "filer.exe" } else { "filer" }))
        })
        .filter(|p| p.exists())
        .ok_or("filer.exe が見つかりません（search.exe と同じフォルダに置いてください）。")?;
    std::process::Command::new(exe)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("ChainFlow-R の起動に失敗しました: {}", e))
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, IsIconic, SetForegroundWindow, ShowWindow, ASFW_ANY, SW_RESTORE,
    };

    const EVENT_NAME: PCWSTR = w!("Local\\ChainFlowR.OpenRequest");

    /// 起動中の filer.exe があれば知らせる。無ければ `false`
    pub fn notify_running(path: &Path) -> bool {
        unsafe {
            let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, EVENT_NAME) else {
                return false;
            };
            // 前面にいるのは頼む側なので、filer.exe が自分を前面に出すことを許可しておく
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let ok = write_request(&requests_dir(), path).is_ok() && SetEvent(event).is_ok();
            let _ = CloseHandle(event);
            ok
        }
    }

    pub fn listen(hwnd: isize, on_request: impl Fn(PathBuf) + Send + 'static) {
        // 前回、受け取り手がいないまま残った依頼は開かない
        let _ = take_requests(&requests_dir());
        let spawned = std::thread::Builder::new()
            .name("chainflow-open-requests".to_string())
            .spawn(move || unsafe {
                let Ok(event) = CreateEventW(None, false, false, EVENT_NAME) else {
                    crate::applog::error("他プロセスからの依頼を受け付けられませんでした");
                    return;
                };
                loop {
                    if WaitForSingleObject(event, INFINITE) != WAIT_OBJECT_0 {
                        return;
                    }
                    let requests = take_requests(&requests_dir());
                    if requests.is_empty() {
                        continue;
                    }
                    requests.into_iter().for_each(&on_request);
                    if hwnd != 0 {
                        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
                        if IsIconic(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                        }
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
            });
        if let Err(e) = spawned {
            crate::applog::error(&format!("依頼の受付を開始できませんでした: {}", e));
        }
    }
}

/// 起動中の ChainFlow-R で `path` を開く（動いていなければ起動する）
pub fn open_in_filer(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    if win::notify_running(path) {
        return Ok(());
    }
    launch_filer(path)
}

/// 依頼の受付を始める。`hwnd` は依頼が来た時に前面へ出すウィンドウ
pub fn listen(hwnd: isize, on_request: impl Fn(PathBuf) + Send + 'static) {
    #[cfg(windows)]
    win::listen(hwnd, on_request);
    #[cfg(not(windows))]
    let _ = (hwnd, on_request);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_delivered_once() {
        let dir = std::env::temp_dir().join(format!("chainflow_req_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(take_requests(&dir).is_empty());
        let path = Path::new(r"C:\資料\報告.txt");
        write_request(&dir, path).unwrap();
        assert_eq!(take_requests(&dir), vec![path.to_path_buf()]);
        assert!(take_requests(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
