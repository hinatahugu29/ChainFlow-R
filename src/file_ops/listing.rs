//! フォルダの一覧取得と、項目のメタデータ取得
use chrono::{DateTime, Local};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::UNIX_EPOCH;

use crate::runtime::Runtime;
use crate::shortcut_lnk;
use crate::types::{AppMessage, DirEntry, FileMetaSummary};

#[cfg(windows)]
pub(super) fn filetime_to_formatted(ft: windows::Win32::Foundation::FILETIME) -> (String, i64) {
    const WINDOWS_TO_UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ticks < WINDOWS_TO_UNIX_EPOCH_TICKS {
        return ("----/--/-- --:--".to_string(), 0);
    }
    let unix_secs = ((ticks - WINDOWS_TO_UNIX_EPOCH_TICKS) / 10_000_000) as i64;
    chrono::DateTime::<chrono::Utc>::from_timestamp(unix_secs, 0)
        .map(|utc| {
            let local: DateTime<Local> = utc.into();
            (local.format("%Y/%m/%d %H:%M").to_string(), unix_secs)
        })
        .unwrap_or_else(|| ("----/--/-- --:--".to_string(), unix_secs))
}

/// 指定ディレクトリ内のエントリを Win32 `FindFirstFileExW` (`FIND_FIRST_EX_LARGE_FETCH`) で
/// 1 往復一括列挙する（SMB ネットワークドライブ高速化・`.lnk` 解決は後追い非同期に分離）。
#[cfg(windows)]
pub fn read_directory_entries(path: &Path) -> Result<Vec<DirEntry>, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FILE_ATTRIBUTE_DIRECTORY, FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
    };

    let pattern = super::wide_path(&path.join("*"));

    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            (&mut data as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };

    let handle = match handle {
        Ok(h) => h,
        // 何も無いドライブ直下などでは "." すら返らず ERROR_FILE_NOT_FOUND になる → 空フォルダ扱い
        Err(e) if (e.code().0 as u32) == 0x8007_0002 => return Ok(Vec::new()),
        // アクセス拒否・ネットワーク切断・フォルダ消失などは空フォルダと区別して呼び出し元へ伝える
        Err(e) => return Err(e.message().to_string().trim().to_string()),
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err("フォルダを開けませんでした".to_string());
    }

    let mut entries = Vec::new();
    loop {
        let name_len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let os_name = OsString::from_wide(&data.cFileName[..name_len]);
        let name = os_name.to_string_lossy().into_owned();

        if name != "." && name != ".." {
            let is_dir = (data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let size = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
            let (modified, modified_ts) = filetime_to_formatted(data.ftLastWriteTime);
            entries.push(DirEntry {
                path: path.join(&os_name),
                name,
                is_dir,
                size,
                modified,
                modified_ts,
                resolved_dir_target: None,
            });
        }

        let has_next = unsafe { FindNextFileW(handle, &mut data).is_ok() };
        if !has_next {
            break;
        }
    }

    unsafe {
        let _ = FindClose(handle);
    }

    Ok(entries)
}

/// 指定ディレクトリ内のエントリを同期列挙する（非 Windows 用フォールバック）
#[cfg(not(windows))]
pub fn read_directory_entries(path: &Path) -> Result<Vec<DirEntry>, String> {
    match std::fs::read_dir(path) {
        Ok(read_dir) => Ok(read_dir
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
                    resolved_dir_target: None,
                }
            })
            .collect::<Vec<_>>()),
        Err(e) => Err(e.to_string()),
    }
}

pub fn summarize_path_meta(path: &Path) -> FileMetaSummary {
    let metadata = std::fs::metadata(path).ok();
    let is_dir = metadata
        .as_ref()
        .map(|m| m.is_dir())
        .unwrap_or_else(|| path.is_dir());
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

    FileMetaSummary {
        path: path.to_path_buf(),
        is_dir,
        size,
        modified,
        modified_ts,
    }
}

pub fn spawn_load_directory(rt: &Runtime, tx: Sender<AppMessage>, lane_id: usize, path: PathBuf) {
    spawn_load_directory_inner(rt, tx, lane_id, path, true);
}

/// `.lnk` の解決を省略して再列挙する（非アクティブ中の定期ポーリング用。COM 呼び出しや
/// 切断中のリンク先確認でワーカーを占有しないため）。既知の解決結果は受信側で引き継ぐ。
pub fn spawn_poll_directory(rt: &Runtime, tx: Sender<AppMessage>, lane_id: usize, path: PathBuf) {
    spawn_load_directory_inner(rt, tx, lane_id, path, false);
}

/// 列挙の依頼に振る通し番号（大きいほど新しい）
pub fn next_listing_seq() -> u64 {
    static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
    NEXT_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn spawn_load_directory_inner(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    lane_id: usize,
    path: PathBuf,
    resolve_lnks: bool,
) {
    // 依頼した時点（UI スレッド）で番号を振る。完了順ではなく依頼順で新旧を判定するため
    let seq = next_listing_seq();
    rt.spawn_for_path(&path.clone(), move || {
        let (entries, error) = match read_directory_entries(&path) {
            Ok(v) => (v, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let lnk_paths: Vec<PathBuf> = entries
            .iter()
            .filter(|_| resolve_lnks)
            .filter(|e| {
                !e.is_dir
                    && e.path
                        .extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
            })
            .map(|e| e.path.clone())
            .collect();

        let _ = tx.send(AppMessage::DirectoryLoaded {
            lane_id,
            path: path.clone(),
            entries,
            error,
            seq,
        });

        // `.lnk` ショートカットのフォルダ解決は一覧表示をブロックせず後追いで解決する
        if !lnk_paths.is_empty() {
            let mut resolved = Vec::new();
            let mut unresolved = Vec::new();
            for lnk in lnk_paths {
                match shortcut_lnk::resolve_lnk_dir_target(&lnk) {
                    Some(target_dir) => resolved.push((lnk, target_dir)),
                    None => unresolved.push(lnk),
                }
            }
            let _ = tx.send(AppMessage::LnkTargetsResolved {
                dir_path: path,
                resolved,
                unresolved,
                seq: Some(seq),
            });
        }
    });
}
