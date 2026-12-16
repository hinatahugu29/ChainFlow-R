use chrono::{DateTime, Local};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tokio::runtime::Runtime;

use crate::shortcut_lnk;
use crate::types::{
    AppMessage, ClipboardAction, ConflictResolution, DirEntry, FileMetaSummary,
};
use crate::undo::UndoRecord;

#[cfg(windows)]
fn filetime_to_formatted(ft: windows::Win32::Foundation::FILETIME) -> (String, i64) {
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
pub fn read_directory_entries(path: &Path) -> Vec<DirEntry> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FILE_ATTRIBUTE_DIRECTORY, FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
    };

    let mut pattern: Vec<u16> = path.join("*").as_os_str().encode_wide().collect();
    pattern.push(0);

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

    let Ok(handle) = handle else {
        return Vec::new();
    };
    if handle == INVALID_HANDLE_VALUE {
        return Vec::new();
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

    entries
}

/// 指定ディレクトリ内のエントリを同期列挙する（非 Windows 用フォールバック）
#[cfg(not(windows))]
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
                    resolved_dir_target: None,
                }
            })
            .collect(),
        Err(_) => Vec::new(),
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

/// `dest_dir` が `src` 自身またはその子孫ディレクトリかどうかを判定する
pub fn is_same_or_descendant(src: &Path, dest_dir: &Path) -> bool {
    let norm_src = std::fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    let norm_dest = std::fs::canonicalize(dest_dir).unwrap_or_else(|_| dest_dir.to_path_buf());
    norm_dest == norm_src || norm_dest.starts_with(&norm_src)
}

/// 任意のターゲットパス（リネーム済み含む）へファイルまたはディレクトリをコピーする
pub fn copy_to_exact_path(src: &Path, target: &Path) -> Result<(), String> {
    if src == target {
        return Ok(());
    }
    let dest_parent = target
        .parent()
        .ok_or_else(|| format!("出力先の親ディレクトリが不明です: {}", target.display()))?;
    if src.is_dir() && is_same_or_descendant(src, dest_parent) {
        return Err(format!(
            "自分自身または子フォルダへコピーできません: {}",
            src.display()
        ));
    }

    if src.is_dir() {
        copy_dir_recursive(src, target)
    } else {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("出力先フォルダ作成失敗 ({}): {}", parent.display(), e))?;
        }
        std::fs::copy(src, target)
            .map(|_| ())
            .map_err(|e| format!("コピー失敗 ({}): {}", src.display(), e))
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("フォルダ作成失敗 ({}): {}", dst.display(), e))?;
    let read_dir = std::fs::read_dir(src)
        .map_err(|e| format!("フォルダ読み込み失敗 ({}): {}", src.display(), e))?;

    for entry in read_dir {
        let entry = entry.map_err(|e| format!("エントリ取得失敗: {}", e))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path)
                .map_err(|e| format!("コピー失敗 ({}): {}", src_path.display(), e))?;
        }
    }
    Ok(())
}

/// 任意のターゲットパスへ移動する（別ドライブ時はコピー後に元を削除）
pub fn move_to_exact_path(src: &Path, target: &Path) -> Result<(), String> {
    if src == target {
        return Ok(());
    }
    let dest_parent = target
        .parent()
        .ok_or_else(|| format!("移動先の親ディレクトリが不明です: {}", target.display()))?;
    if src.is_dir() && is_same_or_descendant(src, dest_parent) {
        return Err(format!(
            "自分自身または子フォルダへ移動できません: {}",
            src.display()
        ));
    }

    // 既存ターゲットがある場合は上書き前提のため先に整理する
    if target.exists() && target != src {
        if target.is_dir() {
            let _ = std::fs::remove_dir_all(target);
        } else {
            let _ = std::fs::remove_file(target);
        }
    }

    if std::fs::rename(src, target).is_ok() {
        return Ok(());
    }

    copy_to_exact_path(src, target)?;
    delete_entry_permanently(src)
        .map_err(|e| format!("移動元の削除に失敗 ({}): {}", src.display(), e))
}

pub fn copy_entry(src: &Path, dest_dir: &Path) -> Result<(), String> {
    let name = src
        .file_name()
        .ok_or_else(|| format!("ファイル名を取得できません: {}", src.display()))?;
    copy_to_exact_path(src, &dest_dir.join(name))
}

pub fn move_entry(src: &Path, dest_dir: &Path) -> Result<(), String> {
    let name = src
        .file_name()
        .ok_or_else(|| format!("ファイル名を取得できません: {}", src.display()))?;
    move_to_exact_path(src, &dest_dir.join(name))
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
    if target.exists() {
        return Err(format!("同名の項目が既に存在します: {}", trimmed));
    }
    std::fs::rename(from, &target)
        .map(|_| target)
        .map_err(|e| format!("リネーム失敗 ({}): {}", from.display(), e))
}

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
        return Err(format!("ゴミ箱への移動に失敗しました (error code: {})", ret));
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

/// パスがネットワークドライブ（UNC パスまたは `DRIVE_REMOTE`）上にあるか判定する
pub fn is_network_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if s.starts_with(r"\\?\UNC\") || s.starts_with(r"\\?\unc\") {
        return true;
    }
    if s.starts_with(r"\\") && !s.starts_with(r"\\?\") {
        return true;
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDriveTypeW;

        const DRIVE_REMOTE: u32 = 4;
        let bytes = s.as_bytes();
        let drive_prefix = if s.starts_with(r"\\?\") && bytes.len() >= 6 && bytes[5] == b':' {
            Some(format!("{}:\\", bytes[4] as char))
        } else if bytes.len() >= 2 && bytes[1] == b':' {
            Some(format!("{}:\\", bytes[0] as char))
        } else {
            None
        };

        if let Some(root) = drive_prefix {
            let wide: Vec<u16> = std::ffi::OsStr::new(&root)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
            return drive_type == DRIVE_REMOTE;
        }
    }

    false
}

pub fn contains_network_path(paths: &[PathBuf]) -> bool {
    paths.iter().any(|p| is_network_path(p))
}

fn clear_readonly_recursive(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    if path.is_dir() {
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                clear_readonly_recursive(&entry.path());
            }
        }
    }
}

fn format_delete_error(kind: &str, path: &Path, err: &std::io::Error) -> String {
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
                std::fs::remove_file(path)
                    .map_err(|e2| format_delete_error("ファイル", path, &e2))
            }
            Err(e) => Err(format_delete_error("ファイル", path, &e)),
        }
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
    rt.spawn_blocking(move || {
        let entries = read_directory_entries(&path);
        let lnk_paths: Vec<PathBuf> = entries
            .iter()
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
        });

        // `.lnk` ショートカットのフォルダ解決は一覧表示をブロックせず後追いで解決する
        if !lnk_paths.is_empty() {
            let mut resolved = Vec::new();
            for lnk in lnk_paths {
                if let Some(target_dir) = shortcut_lnk::resolve_lnk_dir_target(&lnk) {
                    resolved.push((lnk, target_dir));
                }
            }
            if !resolved.is_empty() {
                let _ = tx.send(AppMessage::LnkTargetsResolved {
                    lane_id,
                    dir_path: path,
                    resolved,
                });
            }
        }
    });
}

/// 進捗分母のためにコピー/移動対象の総ファイル数を数える
pub fn count_work_items(pairs: &[(PathBuf, PathBuf)], action: ClipboardAction) -> usize {
    let mut total = 0usize;
    for (src, _) in pairs {
        if src.is_dir() && action == ClipboardAction::Copy {
            total += count_files_in_dir(src).max(1);
        } else {
            total += 1;
        }
    }
    total.max(1)
}

fn count_files_in_dir(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            count += count_files_in_dir(&p);
        } else {
            count += 1;
        }
    }
    count
}

fn copy_dir_recursive_with_progress<F>(
    src: &Path,
    dst: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut F,
) -> Result<(), String>
where
    F: FnMut(&Path),
{
    if cancel_flag.load(AtomicOrdering::Relaxed) {
        return Err("操作をキャンセルしました。".to_string());
    }
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("フォルダ作成失敗 ({}): {}", dst.display(), e))?;
    let read_dir = std::fs::read_dir(src)
        .map_err(|e| format!("フォルダ読み込み失敗 ({}): {}", src.display(), e))?;

    for entry in read_dir {
        if cancel_flag.load(AtomicOrdering::Relaxed) {
            return Err("操作をキャンセルしました。".to_string());
        }
        let entry = entry.map_err(|e| format!("エントリ取得失敗: {}", e))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive_with_progress(&src_path, &dst_path, cancel_flag, on_item)?;
        } else {
            std::fs::copy(&src_path, &dst_path)
                .map_err(|e| format!("コピー失敗 ({}): {}", src_path.display(), e))?;
            on_item(&src_path);
        }
    }
    Ok(())
}

pub fn copy_to_exact_path_with_progress<F>(
    src: &Path,
    target: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut F,
) -> Result<(), String>
where
    F: FnMut(&Path),
{
    if cancel_flag.load(AtomicOrdering::Relaxed) {
        return Err("操作をキャンセルしました。".to_string());
    }
    if src == target {
        return Ok(());
    }
    let dest_parent = target
        .parent()
        .ok_or_else(|| format!("出力先の親ディレクトリが不明です: {}", target.display()))?;
    if src.is_dir() && is_same_or_descendant(src, dest_parent) {
        return Err(format!(
            "自分自身または子フォルダへコピーできません: {}",
            src.display()
        ));
    }

    if src.is_dir() {
        copy_dir_recursive_with_progress(src, target, cancel_flag, on_item)
    } else {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("出力先フォルダ作成失敗 ({}): {}", parent.display(), e))?;
        }
        std::fs::copy(src, target)
            .map_err(|e| format!("コピー失敗 ({}): {}", src.display(), e))?;
        on_item(src);
        Ok(())
    }
}

pub fn spawn_planned_transfer(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    cancel_flag: Arc<AtomicBool>,
    pairs: Vec<(PathBuf, PathBuf)>,
    action: ClipboardAction,
) {
    rt.spawn(async move {
        let total = count_work_items(&pairs, action);
        let mut completed = 0usize;
        let mut errors = Vec::new();
        let mut affected = HashSet::new();
        let mut succeeded_pairs = Vec::new();
        let mut created_copies = Vec::new();

        let _ = tx.send(AppMessage::FileOperationProgress {
            op_id,
            completed: 0,
            total,
            current_item: "準備中...".to_string(),
        });

        for (src, target) in pairs {
            if cancel_flag.load(AtomicOrdering::Relaxed) {
                errors.push("操作をキャンセルしました。".to_string());
                break;
            }
            if let Some(parent) = src.parent() {
                affected.insert(parent.to_path_buf());
            }
            if let Some(parent) = target.parent() {
                affected.insert(parent.to_path_buf());
            }
            let target_existed = target.exists();
            let res = match action {
                ClipboardAction::Copy => {
                    let tx_prog = tx.clone();
                    let mut on_item = |p: &Path| {
                        completed += 1;
                        let name = p
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_string();
                        let _ = tx_prog.send(AppMessage::FileOperationProgress {
                            op_id,
                            completed,
                            total,
                            current_item: name,
                        });
                    };
                    copy_to_exact_path_with_progress(&src, &target, &cancel_flag, &mut on_item)
                }
                ClipboardAction::Move => {
                    let r = move_to_exact_path(&src, &target);
                    completed += 1;
                    let name = src
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string();
                    let _ = tx.send(AppMessage::FileOperationProgress {
                        op_id,
                        completed,
                        total,
                        current_item: name,
                    });
                    r
                }
            };
            match res {
                Ok(()) => match action {
                    ClipboardAction::Move => succeeded_pairs.push((src, target)),
                    ClipboardAction::Copy => {
                        if !target_existed {
                            created_copies.push(target);
                        }
                    }
                },
                Err(err) => {
                    errors.push(err);
                    if cancel_flag.load(AtomicOrdering::Relaxed) {
                        break;
                    }
                }
            }
        }

        let removed_paths: Vec<PathBuf> = if action == ClipboardAction::Move {
            succeeded_pairs.iter().map(|(s, _)| s.clone()).collect()
        } else {
            Vec::new()
        };
        let restored_paths: Vec<PathBuf> = match action {
            ClipboardAction::Move => succeeded_pairs.iter().map(|(_, d)| d.clone()).collect(),
            ClipboardAction::Copy => created_copies.clone(),
        };

        let undo_record = match action {
            ClipboardAction::Move if !succeeded_pairs.is_empty() => Some(UndoRecord::Move {
                pairs: succeeded_pairs,
            }),
            ClipboardAction::Copy if !created_copies.is_empty() => Some(UndoRecord::Copy {
                created: created_copies,
            }),
            _ => None,
        };

        let _ = tx.send(AppMessage::FileOperationFinished {
            op_id: Some(op_id),
            affected_dirs: affected.into_iter().collect(),
            removed_paths,
            restored_paths,
            errors,
            undo_record,
        });
    });
}

pub fn spawn_rename(rt: &Runtime, tx: Sender<AppMessage>, from: PathBuf, to_name: String) {
    rt.spawn(async move {
        let mut affected = Vec::new();
        if let Some(parent) = from.parent() {
            affected.push(parent.to_path_buf());
        }
        let (errors, removed_paths, restored_paths, undo_record) = match rename_entry(&from, &to_name)
        {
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
            op_id: None,
            affected_dirs: affected,
            removed_paths,
            restored_paths,
            errors,
            undo_record,
        });
    });
}

pub fn spawn_trash_delete(rt: &Runtime, tx: Sender<AppMessage>, paths: Vec<PathBuf>) {
    rt.spawn(async move {
        let affected: HashSet<PathBuf> = paths
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();

        let (errors, removed_paths) = match move_to_trash(&paths) {
            Ok(()) => (Vec::new(), paths),
            Err(e) => (vec![e], Vec::new()),
        };

        let _ = tx.send(AppMessage::FileOperationFinished {
            op_id: None,
            affected_dirs: affected.into_iter().collect(),
            removed_paths,
            restored_paths: Vec::new(),
            errors,
            undo_record: None,
        });
    });
}

pub fn spawn_permanent_delete(rt: &Runtime, tx: Sender<AppMessage>, paths: Vec<PathBuf>) {
    rt.spawn(async move {
        let mut errors = Vec::new();
        let mut affected = HashSet::new();
        let mut removed_paths = Vec::new();

        for path in paths {
            if let Some(parent) = path.parent() {
                affected.insert(parent.to_path_buf());
            }
            match delete_entry_permanently(&path) {
                Ok(()) => removed_paths.push(path),
                Err(e) => errors.push(e),
            }
        }

        let _ = tx.send(AppMessage::FileOperationFinished {
            op_id: None,
            affected_dirs: affected.into_iter().collect(),
            removed_paths,
            restored_paths: Vec::new(),
            errors,
            undo_record: None,
        });
    });
}

pub fn spawn_create(rt: &Runtime, tx: Sender<AppMessage>, is_dir: bool, target: PathBuf) {
    rt.spawn(async move {
        let mut affected = Vec::new();
        if let Some(parent) = target.parent() {
            affected.push(parent.to_path_buf());
        }
        let (errors, restored_paths) = match create_entry(is_dir, &target) {
            Ok(_) => (Vec::new(), vec![target]),
            Err(e) => (vec![e], Vec::new()),
        };
        let _ = tx.send(AppMessage::FileOperationFinished {
            op_id: None,
            affected_dirs: affected,
            removed_paths: Vec::new(),
            restored_paths,
            errors,
            undo_record: None,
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

        copy_entry(&file_a, &dst_dir).unwrap();
        assert!(dst_dir.join("a.txt").exists());

        let renamed = rename_entry(&dst_dir.join("a.txt"), "b.txt").unwrap();
        assert!(renamed.exists());
        assert!(!dst_dir.join("a.txt").exists());

        move_entry(&renamed, &src_dir).unwrap();
        assert!(src_dir.join("b.txt").exists());
        assert!(!renamed.exists());

        delete_entry_permanently(&src_dir.join("b.txt")).unwrap();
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

    #[test]
    fn generate_unique_path_creates_numbered_suffix() {
        let root = make_temp_dir("unique");
        let f = root.join("report.txt");
        std::fs::write(&f, "v0").unwrap();

        let c1 = generate_unique_path(&f);
        assert_eq!(c1.file_name().unwrap().to_str().unwrap(), "report (1).txt");

        std::fs::write(&c1, "v1").unwrap();
        let c2 = generate_unique_path(&f);
        assert_eq!(c2.file_name().unwrap().to_str().unwrap(), "report (2).txt");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_conflict_target_handles_strategies() {
        let root = make_temp_dir("conflict");
        let src = root.join("src.txt");
        let dst = root.join("dst.txt");
        std::fs::write(&src, "new").unwrap();
        std::fs::write(&dst, "old").unwrap();

        assert_eq!(
            resolve_conflict_target(&src, &dst, ConflictResolution::Overwrite),
            Some(dst.clone())
        );
        assert_eq!(
            resolve_conflict_target(&src, &dst, ConflictResolution::Skip),
            None
        );
        assert_eq!(
            resolve_conflict_target(&src, &dst, ConflictResolution::CancelAll),
            None
        );
        let renamed = resolve_conflict_target(&src, &dst, ConflictResolution::Rename).unwrap();
        assert_eq!(renamed.file_name().unwrap().to_str().unwrap(), "dst (1).txt");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_with_progress_respects_cancel_flag() {
        let root = make_temp_dir("progress_cancel");
        let src = root.join("src");
        let dst = root.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("1.txt"), "a").unwrap();
        std::fs::write(src.join("2.txt"), "b").unwrap();

        assert_eq!(
            count_work_items(&[(src.clone(), dst.clone())], ClipboardAction::Copy),
            2
        );

        let cancel = AtomicBool::new(true);
        let mut seen = 0usize;
        let res = copy_to_exact_path_with_progress(&src, &dst, &cancel, &mut |_| seen += 1);
        assert!(res.is_err());
        assert_eq!(seen, 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_unc_network_paths() {
        assert!(is_network_path(Path::new(r"\\fileserver\share\doc.xlsx")));
        assert!(is_network_path(Path::new(r"\\?\UNC\fileserver\share\doc.xlsx")));
        assert!(!is_network_path(Path::new(r"C:\Users\Test\doc.xlsx")));
    }

    #[test]
    fn delete_entry_permanently_handles_readonly_file() {
        let root = make_temp_dir("readonly_del");
        let f = root.join("locked.txt");
        std::fs::write(&f, b"hello").unwrap();
        let mut perms = std::fs::metadata(&f).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&f, perms).unwrap();

        delete_entry_permanently(&f).expect("readonly file should be deleted");
        assert!(!f.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
