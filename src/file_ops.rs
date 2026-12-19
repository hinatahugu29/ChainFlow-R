use crate::runtime::Runtime;
use chrono::{DateTime, Local};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use crate::shortcut_lnk;
use crate::types::{
    AppMessage, ClipboardAction, ConflictResolution, DirEntry, FileMetaSummary,
    PreparedTransferItem,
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
pub fn read_directory_entries(path: &Path) -> Result<Vec<DirEntry>, String> {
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
        finish_on_panic(tx_panic, None),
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

/// `dest_dir` が `src` 自身またはその子孫ディレクトリかどうかを判定する
pub fn is_same_or_descendant(src: &Path, dest_dir: &Path) -> bool {
    let norm_src = std::fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    let norm_dest = std::fs::canonicalize(dest_dir).unwrap_or_else(|_| dest_dir.to_path_buf());
    norm_dest == norm_src || norm_dest.starts_with(&norm_src)
}

/// 2 つのパスが同じ実体を指すかを判定する。
/// Windows のファイルシステムは大文字小文字を区別しないため、実在すれば正規化して比較し、
/// 実在しなければ（Windows では）大文字小文字を無視した文字列比較にフォールバックする。
pub fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    normalize_for_compare(a) == normalize_for_compare(b)
}

fn normalize_for_compare(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.trim_end_matches('\\');
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// シンボリックリンク／ジャンクションを辿らずに「実体のディレクトリ」かどうかを判定する
fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p)
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

fn path_entry_exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// `src` を `target` へ書き込んだ時に上書きされてしまう既存項目を集める。
/// 双方が実体フォルダの場合は中身をマージする前提で、衝突する子要素だけを再帰的に拾う。
fn collect_overwrite_victims(src: &Path, target: &Path, out: &mut Vec<PathBuf>) {
    if !path_entry_exists(target) {
        return;
    }
    if is_real_dir(src) && is_real_dir(target) {
        if let Ok(rd) = std::fs::read_dir(src) {
            for entry in rd.flatten() {
                collect_overwrite_victims(&entry.path(), &target.join(entry.file_name()), out);
            }
        }
    } else {
        out.push(target.to_path_buf());
    }
}

/// 上書きされる既存項目を先にゴミ箱へ退避する（完全削除しないので後から復元できる）。
/// 退避した項目のパスを返す。
fn trash_overwrite_victims(src: &Path, target: &Path) -> Result<Vec<PathBuf>, String> {
    let mut victims = Vec::new();
    collect_overwrite_victims(src, target, &mut victims);
    if victims.is_empty() {
        return Ok(victims);
    }
    // 退避対象の配下を監視していると退避（＝移動）が拒否されるため、監視を外してから行う
    let _pause = crate::dir_watcher::pause_watching();
    move_to_trash(&victims)
        .map_err(|e| format!("上書き対象をゴミ箱へ退避できませんでした: {}", e))?;
    Ok(victims)
}

/// 任意のターゲットパス（リネーム済み含む）へファイルまたはディレクトリをコピーする
pub fn copy_to_exact_path(src: &Path, target: &Path) -> Result<(), String> {
    let cancel = AtomicBool::new(false);
    copy_to_exact_path_with_progress(src, target, &cancel, &mut |_| {})
}

/// 任意のターゲットパスへ移動する。
/// - 同名の既存項目はゴミ箱へ退避してから置き換える（無言の完全削除はしない）
/// - フォルダ同士はエクスプローラーと同様に中身をマージする
/// - 別ドライブ時はコピー後に元を削除する
pub fn move_to_exact_path(src: &Path, target: &Path) -> Result<(), String> {
    let cancel = AtomicBool::new(false);
    move_to_exact_path_with_progress(src, target, &cancel, &mut |_| {})
}

/// [`move_to_exact_path`] の進捗・キャンセル対応版。
/// 同じドライブ内はリネーム 1 回（`FileDone` を 1 回通知）、別ドライブはファイル単位のコピー進捗を通知する。
pub fn move_to_exact_path_with_progress<F>(
    src: &Path,
    target: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut F,
) -> Result<(), String>
where
    F: FnMut(CopyEvent),
{
    move_to_exact_path_tracked(src, target, cancel_flag, on_item, &mut Vec::new())
}

/// 移動し、上書きのためゴミ箱へ退避した既存項目を `trashed` に記録する（Undo での復元用）
pub(crate) fn move_to_exact_path_tracked<F>(
    src: &Path,
    target: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut F,
    trashed: &mut Vec<PathBuf>,
) -> Result<(), String>
where
    F: FnMut(CopyEvent),
{
    if cancel_flag.load(AtomicOrdering::Relaxed) {
        return Err(CANCELLED_MSG.to_string());
    }
    if same_path(src, target) {
        // 大文字小文字だけが違う場合は表記を合わせるリネームとして扱う
        if src.file_name() != target.file_name() {
            std::fs::rename(src, target)
                .map_err(|e| format!("リネーム失敗 ({}): {}", src.display(), e))?;
        }
        return Ok(());
    }
    let dest_parent = target
        .parent()
        .ok_or_else(|| format!("移動先の親ディレクトリが不明です: {}", target.display()))?;
    if is_real_dir(src) && is_same_or_descendant(src, dest_parent) {
        return Err(format!(
            "自分自身または子フォルダへ移動できません: {}",
            src.display()
        ));
    }

    *trashed = trash_overwrite_victims(src, target)?;
    move_merge(src, target, cancel_flag, on_item)
}

/// `ERROR_NOT_SAME_DEVICE`（別ドライブへのリネーム）
const ERROR_NOT_SAME_DEVICE: i32 = 17;

/// フォルダ配下にジャンクション／ディレクトリシンボリックリンクがあるか（実体フォルダだけを辿る）
fn contains_dir_links(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            if entry.path().is_dir() {
                return true;
            }
        } else if ft.is_dir() && contains_dir_links(&entry.path()) {
            return true;
        }
    }
    false
}

fn move_merge<F>(
    src: &Path,
    target: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut F,
) -> Result<(), String>
where
    F: FnMut(CopyEvent),
{
    if cancel_flag.load(AtomicOrdering::Relaxed) {
        return Err(CANCELLED_MSG.to_string());
    }
    if !path_entry_exists(target) {
        match std::fs::rename(src, target) {
            Ok(()) => {
                on_item(CopyEvent::FileDone(src));
                return Ok(());
            }
            // 別ドライブ以外の失敗（使用中・アクセス拒否など）は、コピー＋削除で無理に進めずそのまま伝える
            Err(e) if e.raw_os_error() != Some(ERROR_NOT_SAME_DEVICE) => {
                return Err(format!("移動失敗 ({}): {}", src.display(), e));
            }
            Err(_) => {}
        }
        // 別ドライブ：コピーしてから元を削除する。コピーはジャンクションを辿らない（＝複製されない）ので、
        // 含まれている場合は元を消すとリンクが失われる。何も変更せずに中止する。
        if is_real_dir(src) && contains_dir_links(src) {
            return Err(format!(
                "ジャンクション／シンボリックリンクを含むフォルダは別ドライブへ移動できません（リンクが失われるため）。コピー後に手動で削除してください: {}",
                src.display()
            ));
        }
        if let Err(e) = copy_to_exact_path_with_progress(src, target, cancel_flag, on_item) {
            // 途中まで作った出力先を片付ける（移動先には元々何も無かったので、ここにある物は今回作った物だけ）
            if path_entry_exists(target) && path_entry_exists(src) {
                let _ = delete_entry_permanently(target);
            }
            return Err(e);
        }
        return delete_entry_permanently(src)
            .map_err(|e| format!("移動元の削除に失敗 ({}): {}", src.display(), e));
    }
    if is_real_dir(src) && is_real_dir(target) {
        let read_dir = std::fs::read_dir(src)
            .map_err(|e| format!("フォルダ読み込み失敗 ({}): {}", src.display(), e))?;
        for entry in read_dir {
            let entry = entry.map_err(|e| format!("エントリ取得失敗: {}", e))?;
            move_merge(
                &entry.path(),
                &target.join(entry.file_name()),
                cancel_flag,
                on_item,
            )?;
        }
        // 中身を移し終えた移動元フォルダを片付ける
        return std::fs::remove_dir(src)
            .map_err(|e| format!("移動元フォルダの削除に失敗 ({}): {}", src.display(), e));
    }
    Err(format!(
        "移動先に同名の項目が残っているため移動できません: {}",
        target.display()
    ))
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
    // 大文字小文字だけの変更（a.txt → A.txt）は同一実体なので許可する
    if target.exists() && !same_path(from, &target) {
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

// Windows の読み取り専用属性を外す用途なので、Unix での「全員書き込み可」になる警告は対象外
#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly_recursive(path: &Path) {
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
                std::fs::remove_file(path).map_err(|e2| format_delete_error("ファイル", path, &e2))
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

pub fn spawn_load_directory(rt: &Runtime, tx: Sender<AppMessage>, lane_id: usize, path: PathBuf) {
    spawn_load_directory_inner(rt, tx, lane_id, path, true);
}

/// `.lnk` の解決を省略して再列挙する（非アクティブ中の定期ポーリング用。COM 呼び出しや
/// 切断中のリンク先確認でワーカーを占有しないため）。既知の解決結果は受信側で引き継ぐ。
pub fn spawn_poll_directory(rt: &Runtime, tx: Sender<AppMessage>, lane_id: usize, path: PathBuf) {
    spawn_load_directory_inner(rt, tx, lane_id, path, false);
}

fn spawn_load_directory_inner(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    lane_id: usize,
    path: PathBuf,
    resolve_lnks: bool,
) {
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
            keep_lnk_targets: !resolve_lnks,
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
    for (src, target) in pairs {
        // 別ドライブへの移動は中身をコピーするので、コピーと同じくファイル数で数える
        let copies_contents = action == ClipboardAction::Copy || !same_volume(src, target);
        if src.is_dir() && copies_contents {
            total += count_files_in_dir(src).max(1);
        } else {
            total += 1;
        }
    }
    total.max(1)
}

/// 2 つのパスが同じドライブ（または同じ UNC 共有）上にあるかを、パスの先頭部分だけで判定する
fn same_volume(a: &Path, b: &Path) -> bool {
    volume_key(a) == volume_key(b)
}

fn volume_key(p: &Path) -> Option<String> {
    use std::path::{Component, Prefix};
    match p.components().next()? {
        Component::Prefix(prefix) => Some(match prefix.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                format!("{}:", (d as char).to_ascii_lowercase())
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => format!(
                r"\\{}\{}",
                server.to_string_lossy().to_lowercase(),
                share.to_string_lossy().to_lowercase()
            ),
            other => format!("{:?}", other).to_lowercase(),
        }),
        _ => None,
    }
}

fn count_files_in_dir(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            count += count_files_in_dir(&entry.path());
        } else if ft.is_symlink() && entry.path().is_dir() {
            // ジャンクション／ディレクトリリンクは辿らない（コピー側と同じ扱い）
        } else {
            count += 1;
        }
    }
    count
}

/// コピー進捗イベント
pub enum CopyEvent<'a> {
    /// 1 ファイルのコピーが完了した
    FileDone(&'a Path),
    /// 大きなファイルのコピー途中経過（バイト単位）
    Bytes {
        path: &'a Path,
        done: u64,
        total: u64,
    },
}

pub(crate) const CANCELLED_MSG: &str = "操作をキャンセルしました。";

/// 1 ファイルをコピーする。Windows では `CopyFileExW` を使い、
/// バイト単位の進捗通知と「ファイルの途中でのキャンセル」に対応する（途中で止めた場合の出力は OS が削除する）。
#[cfg(windows)]
fn copy_single_file<F>(
    src: &Path,
    dst: &Path,
    cancel_flag: &AtomicBool,
    on_event: &mut F,
) -> Result<(), String>
where
    F: FnMut(CopyEvent),
{
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        CopyFileExW, COPYFILE_FLAGS, COPYPROGRESSROUTINE_PROGRESS,
        LPPROGRESS_ROUTINE_CALLBACK_REASON,
    };

    const PROGRESS_CONTINUE: COPYPROGRESSROUTINE_PROGRESS = COPYPROGRESSROUTINE_PROGRESS(0);
    const PROGRESS_CANCEL: COPYPROGRESSROUTINE_PROGRESS = COPYPROGRESSROUTINE_PROGRESS(1);
    const ERROR_REQUEST_ABORTED: i32 = 1235;

    struct Ctx<'a> {
        cancel: &'a AtomicBool,
        path: &'a Path,
        on_bytes: &'a mut dyn FnMut(&Path, u64, u64),
    }

    unsafe extern "system" fn progress(
        total: i64,
        done: i64,
        _stream_size: i64,
        _stream_done: i64,
        _stream_no: u32,
        _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
        _h_src: HANDLE,
        _h_dst: HANDLE,
        data: *const core::ffi::c_void,
    ) -> COPYPROGRESSROUTINE_PROGRESS {
        // SAFETY: data は copy_single_file のスタック上の Ctx を指し、CopyFileExW の呼び出し中のみ有効
        let ctx = &mut *(data as *mut Ctx);
        if ctx.cancel.load(AtomicOrdering::Relaxed) {
            return PROGRESS_CANCEL;
        }
        (ctx.on_bytes)(ctx.path, done.max(0) as u64, total.max(0) as u64);
        PROGRESS_CONTINUE
    }

    let to_wide = |p: &Path| -> Vec<u16> {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let src_w = to_wide(src);
    let dst_w = to_wide(dst);

    let mut on_bytes = |p: &Path, done: u64, total: u64| {
        on_event(CopyEvent::Bytes {
            path: p,
            done,
            total,
        })
    };
    let mut ctx = Ctx {
        cancel: cancel_flag,
        path: src,
        on_bytes: &mut on_bytes,
    };
    let result = unsafe {
        CopyFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            Some(progress),
            Some(&mut ctx as *mut Ctx as *const core::ffi::c_void),
            None,
            COPYFILE_FLAGS(0),
        )
    };
    match result {
        Ok(()) => {
            on_event(CopyEvent::FileDone(src));
            Ok(())
        }
        Err(e) if (e.code().0 & 0xFFFF) == ERROR_REQUEST_ABORTED => Err(CANCELLED_MSG.to_string()),
        Err(e) => Err(format!(
            "コピー失敗 ({}): {}",
            src.display(),
            e.message().to_string().trim()
        )),
    }
}

#[cfg(not(windows))]
fn copy_single_file<F>(
    src: &Path,
    dst: &Path,
    _cancel_flag: &AtomicBool,
    on_event: &mut F,
) -> Result<(), String>
where
    F: FnMut(CopyEvent),
{
    std::fs::copy(src, dst).map_err(|e| format!("コピー失敗 ({}): {}", src.display(), e))?;
    on_event(CopyEvent::FileDone(src));
    Ok(())
}

fn copy_dir_recursive_with_progress<F>(
    src: &Path,
    dst: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut F,
) -> Result<(), String>
where
    F: FnMut(CopyEvent),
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
        let ft = entry
            .file_type()
            .map_err(|e| format!("種別取得失敗 ({}): {}", src_path.display(), e))?;
        if ft.is_dir() {
            copy_dir_recursive_with_progress(&src_path, &dst_path, cancel_flag, on_item)?;
        } else if ft.is_symlink() && src_path.is_dir() {
            // ジャンクション／ディレクトリシンボリックリンクは辿らない。
            // 「Application Data」のような自己参照リンクでの無限再帰を防ぐ（robocopy /XJ 相当）。
            continue;
        } else {
            copy_single_file(&src_path, &dst_path, cancel_flag, on_item)?;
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
    F: FnMut(CopyEvent),
{
    copy_to_exact_path_tracked(src, target, cancel_flag, on_item, &mut Vec::new())
}

/// コピーし、上書きのためゴミ箱へ退避した既存項目を `trashed` に記録する（Undo での復元用）
pub(crate) fn copy_to_exact_path_tracked<F>(
    src: &Path,
    target: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut F,
    trashed: &mut Vec<PathBuf>,
) -> Result<(), String>
where
    F: FnMut(CopyEvent),
{
    if cancel_flag.load(AtomicOrdering::Relaxed) {
        return Err("操作をキャンセルしました。".to_string());
    }
    if same_path(src, target) {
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

    *trashed = trash_overwrite_victims(src, target)?;

    if src.is_dir() {
        copy_dir_recursive_with_progress(src, target, cancel_flag, on_item)
    } else {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("出力先フォルダ作成失敗 ({}): {}", parent.display(), e))?;
        }
        copy_single_file(src, target, cancel_flag, on_item)
    }
}

/// これ以上のサイズのファイルはコピー中にパーセント表示する
const LARGE_FILE_PROGRESS_BYTES: u64 = 8 * 1024 * 1024;

pub fn spawn_planned_transfer(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    cancel_flag: Arc<AtomicBool>,
    pairs: Vec<(PathBuf, PathBuf)>,
    action: ClipboardAction,
) {
    // ファイル I/O は長時間ブロックするため UI スレッドではなくワーカースレッドで実行する
    let tx_panic = tx.clone();
    rt.spawn_long(
        "transfer",
        move || {
            // 移動は「リネーム」なので、配下のフォルダを監視していると拒否される。実行中は監視を外す
            let _pause = (action == ClipboardAction::Move).then(crate::dir_watcher::pause_watching);
            let total = count_work_items(&pairs, action);
            let mut completed = 0usize;
            let mut errors = Vec::new();
            let mut affected = HashSet::new();
            let mut succeeded_pairs = Vec::new();
            let mut undo_pairs = Vec::new();
            let mut created_copies = Vec::new();
            // 上書きでゴミ箱へ退避し、Undo で元に戻せる既存項目
            let mut overwritten = Vec::new();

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
                // フォルダ同士のマージ移動は、取り消すと移動先に元からあった中身まで戻してしまうため Undo 対象外
                let is_merge = target_existed && is_real_dir(&src) && is_real_dir(&target);
                let mut trashed = Vec::new();
                let res = {
                    let tx_prog = tx.clone();
                    let mut last_bytes_sent = std::time::Instant::now();
                    let mut on_item = |ev: CopyEvent| {
                        let (p, item) = match ev {
                            CopyEvent::FileDone(p) => {
                                // フォルダのマージ移動では見込みより多く通知されることがあるので上限で抑える
                                completed = (completed + 1).min(total);
                                (p, None)
                            }
                            CopyEvent::Bytes { path, done, total } => {
                                // 大きなファイルだけ、間引いてパーセント表示する
                                if total < LARGE_FILE_PROGRESS_BYTES
                                    || last_bytes_sent.elapsed() < Duration::from_millis(150)
                                {
                                    return;
                                }
                                last_bytes_sent = std::time::Instant::now();
                                (path, Some(done.saturating_mul(100) / total.max(1)))
                            }
                        };
                        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                        let current_item = match item {
                            Some(pct) => format!("{} ({}%)", name, pct),
                            None => name.to_string(),
                        };
                        let _ = tx_prog.send(AppMessage::FileOperationProgress {
                            op_id,
                            completed,
                            total,
                            current_item,
                        });
                    };
                    match action {
                        ClipboardAction::Copy => copy_to_exact_path_tracked(
                            &src,
                            &target,
                            &cancel_flag,
                            &mut on_item,
                            &mut trashed,
                        ),
                        ClipboardAction::Move => move_to_exact_path_tracked(
                            &src,
                            &target,
                            &cancel_flag,
                            &mut on_item,
                            &mut trashed,
                        ),
                    }
                };
                // ネットワーク上はゴミ箱が無く完全削除になるため、戻せない
                let restorable_overwrite =
                    !is_merge && !trashed.is_empty() && !is_network_path(&target);
                match res {
                    Ok(()) => match action {
                        ClipboardAction::Move => {
                            if !is_merge {
                                undo_pairs.push((src.clone(), target.clone()));
                                if restorable_overwrite {
                                    overwritten.append(&mut trashed);
                                }
                            }
                            succeeded_pairs.push((src, target));
                        }
                        ClipboardAction::Copy => {
                            if !target_existed {
                                created_copies.push(target);
                            } else if restorable_overwrite {
                                // 上書きコピー：取り消し時は複製をゴミ箱へ送り、退避した元を戻す
                                created_copies.push(target);
                                overwritten.append(&mut trashed);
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

            // この時刻より後にゴミ箱へ入った物（Undo 自身が送る複製など）は、退避した元として扱わない
            let overwritten = crate::undo::Overwritten {
                paths: overwritten,
                trashed_before: crate::recycle_bin::filetime_now(),
            };
            let undo_record = match action {
                ClipboardAction::Move if !undo_pairs.is_empty() => Some(UndoRecord::Move {
                    pairs: undo_pairs,
                    overwritten,
                }),
                ClipboardAction::Copy if !created_copies.is_empty() => Some(UndoRecord::Copy {
                    created: created_copies,
                    overwritten,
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
        },
        finish_on_panic(tx_panic, Some(op_id)),
    );
}

pub fn spawn_rename(rt: &Runtime, tx: Sender<AppMessage>, from: PathBuf, to_name: String) {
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
                op_id: None,
                affected_dirs: affected,
                removed_paths,
                restored_paths,
                errors,
                undo_record,
            });
        },
        finish_on_panic(tx_panic, None),
    );
}

pub fn spawn_trash_delete(rt: &Runtime, tx: Sender<AppMessage>, paths: Vec<PathBuf>) {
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
            let (errors, removed_paths, undo_record) = match move_to_trash(&paths) {
                Ok(()) => {
                    let undo = undoable.then(|| UndoRecord::Trash {
                        paths: paths.clone(),
                    });
                    (Vec::new(), paths, undo)
                }
                Err(e) => (vec![e], Vec::new(), None),
            };

            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: None,
                affected_dirs: affected.into_iter().collect(),
                removed_paths,
                restored_paths: Vec::new(),
                errors,
                undo_record,
            });
        },
        finish_on_panic(tx_panic, None),
    );
}

pub fn spawn_permanent_delete(rt: &Runtime, tx: Sender<AppMessage>, paths: Vec<PathBuf>) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "delete",
        move || {
            let _pause = crate::dir_watcher::pause_watching();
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
        },
        finish_on_panic(tx_panic, None),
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
        },
        finish_on_panic(tx_panic, None),
    );
}

/// ファイルまたはフォルダを既定アプリで開く。
/// Windows ではエクスプローラーと同様に親フォルダを作業ディレクトリ（`lpDirectory`）へ設定して
/// `ShellExecuteW` を呼び出す（相対パス参照する `.ahk` / `.bat` / `.exe` 等の誤動作を防止）。
pub fn open_path(path: &Path) -> Result<(), String> {
    open_path_native(path)
}

#[cfg(not(windows))]
fn open_path_native(path: &Path) -> Result<(), String> {
    open::that(path).map_err(|e| format!("ファイルを開けませんでした ({}): {}", path.display(), e))
}

#[cfg(windows)]
fn open_path_native(path: &Path) -> Result<(), String> {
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
fn shell_execute_error_message(code: isize) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("chainflow_r_test_{}_{}", label, std::process::id()));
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
        assert_eq!(
            renamed.file_name().unwrap().to_str().unwrap(),
            "dst (1).txt"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_transfer_items_classifies_ready_duplicate_and_conflict() {
        let root = make_temp_dir("prepare_transfer");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let fresh = src_dir.join("fresh.txt");
        let clash = src_dir.join("clash.txt");
        std::fs::write(&fresh, "a").unwrap();
        std::fs::write(&clash, "b").unwrap();
        std::fs::write(dst_dir.join("clash.txt"), "old").unwrap();

        let items = prepare_transfer_items(
            vec![fresh.clone(), clash.clone()],
            &dst_dir,
            ClipboardAction::Copy,
            false,
        );
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0], PreparedTransferItem::Ready { src, .. } if src == &fresh));
        assert!(matches!(
            &items[1],
            PreparedTransferItem::Conflict { src, rename_target, .. }
            if src.path == clash && rename_target.file_name().unwrap().to_str().unwrap() == "clash (1).txt"
        ));

        // 同一フォルダへのコピー貼り付けは別名 Ready になる
        let dup =
            prepare_transfer_items(vec![fresh.clone()], &src_dir, ClipboardAction::Copy, true);
        assert_eq!(dup.len(), 1);
        assert!(matches!(
            &dup[0],
            PreparedTransferItem::Ready { target, .. }
            if target.file_name().unwrap().to_str().unwrap() == "fresh (1).txt"
        ));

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
        assert!(is_network_path(Path::new(
            r"\\?\UNC\fileserver\share\doc.xlsx"
        )));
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

    #[test]
    fn move_merges_into_existing_folder_without_losing_files() {
        let root = make_temp_dir("merge");
        let src = root.join("a").join("docs");
        let dst = root.join("b").join("docs");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("new.txt"), "new").unwrap();
        std::fs::write(dst.join("keep.txt"), "keep").unwrap();

        move_to_exact_path(&src, &dst).unwrap();

        // 移動先にだけあったファイルが消えずに残り、移動元の中身が合流する
        assert_eq!(
            std::fs::read_to_string(dst.join("keep.txt")).unwrap(),
            "keep"
        );
        assert_eq!(std::fs::read_to_string(dst.join("new.txt")).unwrap(), "new");
        assert!(!src.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn same_path_ignores_case_on_windows() {
        let root = make_temp_dir("samepath");
        let f = root.join("Report.txt");
        std::fs::write(&f, "x").unwrap();
        let variant = PathBuf::from(f.to_string_lossy().to_lowercase());
        assert!(same_path(&f, &variant));
        assert!(!same_path(&f, &root.join("other.txt")));
        // 存在しないパス同士も大文字小文字を無視して比較する
        assert!(same_path(
            Path::new(r"C:\NoSuch\A.txt"),
            Path::new(r"c:\nosuch\a.txt")
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn move_to_case_variant_of_itself_keeps_file() {
        let root = make_temp_dir("casevariant");
        let f = root.join("data.txt");
        std::fs::write(&f, "important").unwrap();
        let variant = PathBuf::from(f.to_string_lossy().to_uppercase());

        move_to_exact_path(&f, &variant).unwrap();
        copy_to_exact_path(&f, &variant).unwrap();

        assert_eq!(std::fs::read_to_string(&f).unwrap(), "important");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn rename_allows_case_only_change() {
        let root = make_temp_dir("casename");
        let f = root.join("readme.txt");
        std::fs::write(&f, "x").unwrap();
        let renamed = rename_entry(&f, "README.txt").unwrap();
        let names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["README.txt".to_string()]);
        assert_eq!(renamed.file_name().unwrap(), "README.txt");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn copy_does_not_follow_junction_loops() {
        let root = make_temp_dir("junction");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), "a").unwrap();
        // 自分自身を指すジャンクション（管理者権限なしで作成できる）
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(src.join("loop"))
            .arg(&src)
            .output()
            .expect("run mklink");
        if !status.status.success() {
            let _ = std::fs::remove_dir_all(&root);
            return; // 環境的に作れない場合はスキップ
        }

        let dst = root.join("dst");
        assert_eq!(
            count_work_items(&[(src.clone(), dst.clone())], ClipboardAction::Copy),
            1
        );
        copy_to_exact_path(&src, &dst).unwrap();
        assert!(dst.join("a.txt").exists());
        assert!(!dst.join("loop").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn volume_key_distinguishes_drives_and_shares() {
        assert!(same_volume(Path::new(r"C:\a\b"), Path::new(r"c:\x")));
        assert!(same_volume(Path::new(r"\\?\C:\a"), Path::new(r"C:\x")));
        assert!(!same_volume(Path::new(r"C:\a"), Path::new(r"D:\a")));
        assert!(same_volume(
            Path::new(r"\\srv\share\a"),
            Path::new(r"\\SRV\Share\b")
        ));
        assert!(!same_volume(
            Path::new(r"\\srv\share\a"),
            Path::new(r"\\srv\other\b")
        ));
    }

    /// 一時フォルダと別ドライブにある作業用フォルダ（無ければ None でテストをスキップ）
    fn other_volume_dir(label: &str) -> Option<(PathBuf, PathBuf)> {
        let a = make_temp_dir(label);
        let base = std::env::current_dir().ok()?.join("target");
        let b = base.join(format!("chainflow_r_xvol_{}_{}", label, std::process::id()));
        if same_volume(
            &std::fs::canonicalize(&a).ok()?,
            &std::fs::canonicalize(&base).ok()?,
        ) {
            let _ = std::fs::remove_dir_all(&a);
            return None;
        }
        let _ = std::fs::remove_dir_all(&b);
        std::fs::create_dir_all(&b).ok()?;
        Some((a, b))
    }

    #[test]
    fn cross_volume_move_reports_per_file_progress() {
        let Some((a, b)) = other_volume_dir("xvol_move") else {
            return;
        };
        let src = a.join("docs");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("1.txt"), "1").unwrap();
        std::fs::write(src.join("sub").join("2.txt"), "2").unwrap();
        let dst = b.join("docs");

        assert_eq!(
            count_work_items(&[(src.clone(), dst.clone())], ClipboardAction::Move),
            2
        );
        let mut done = 0;
        let cancel = AtomicBool::new(false);
        move_to_exact_path_with_progress(&src, &dst, &cancel, &mut |ev| {
            if let CopyEvent::FileDone(_) = ev {
                done += 1;
            }
        })
        .unwrap();
        assert_eq!(done, 2);
        assert!(!src.exists());
        assert_eq!(
            std::fs::read_to_string(dst.join("sub").join("2.txt")).unwrap(),
            "2"
        );

        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn cancelled_cross_volume_move_keeps_source_and_cleans_target() {
        let Some((a, b)) = other_volume_dir("xvol_cancel") else {
            return;
        };
        let src = a.join("docs");
        std::fs::create_dir_all(&src).unwrap();
        for i in 0..5 {
            std::fs::write(src.join(format!("{}.txt", i)), "x").unwrap();
        }
        let dst = b.join("docs");
        let cancel = AtomicBool::new(false);
        let res = move_to_exact_path_with_progress(&src, &dst, &cancel, &mut |ev| {
            if let CopyEvent::FileDone(_) = ev {
                cancel.store(true, AtomicOrdering::Relaxed);
            }
        });
        assert_eq!(res, Err(CANCELLED_MSG.to_string()));
        assert_eq!(
            std::fs::read_dir(&src).unwrap().count(),
            5,
            "source must be intact"
        );
        assert!(!dst.exists(), "partial target should be removed");

        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn cross_volume_move_refuses_folders_with_junctions() {
        let Some((a, b)) = other_volume_dir("xvol_junction") else {
            return;
        };
        let src = a.join("proj");
        std::fs::create_dir_all(src.join("real")).unwrap();
        std::fs::write(src.join("real").join("f.txt"), "f").unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(src.join("link"))
            .arg(src.join("real"))
            .output();
        if !status.is_ok_and(|s| s.status.success()) {
            let _ = std::fs::remove_dir_all(&a);
            let _ = std::fs::remove_dir_all(&b);
            return;
        }
        let dst = b.join("proj");
        let err = move_to_exact_path(&src, &dst).unwrap_err();
        assert!(err.contains("ジャンクション"), "{}", err);
        assert!(src.join("link").exists());
        assert!(!dst.exists());

        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[cfg(windows)]
    #[test]
    fn open_path_reports_missing_file_without_fallback() {
        let missing = std::env::temp_dir().join("chainflow_r_no_such_file_7f3a.txt");
        let err = open_path(&missing).unwrap_err();
        assert!(err.contains("見つかりません"), "{}", err);
    }

    #[test]
    fn read_directory_entries_reports_missing_folder_as_error() {
        let root = make_temp_dir("readerr");
        assert!(read_directory_entries(&root).unwrap().is_empty());
        assert!(read_directory_entries(&root.join("missing")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn large_copy_reports_bytes_and_can_cancel_mid_file() {
        let root = make_temp_dir("bigcopy");
        let src = root.join("big.bin");
        std::fs::write(&src, vec![7u8; 32 * 1024 * 1024]).unwrap();

        // 途中経過が通知され、完了イベントも来る
        let cancel = AtomicBool::new(false);
        let mut saw_bytes = false;
        let mut saw_done = false;
        copy_to_exact_path_with_progress(&src, &root.join("ok.bin"), &cancel, &mut |ev| match ev {
            CopyEvent::Bytes { .. } => saw_bytes = true,
            CopyEvent::FileDone(_) => saw_done = true,
        })
        .unwrap();
        assert!(saw_bytes && saw_done);

        // 最初の進捗通知でキャンセルすると、ファイルの途中で止まり出力も残らない
        let cancel = AtomicBool::new(false);
        let dst = root.join("cancelled.bin");
        let res = copy_to_exact_path_with_progress(&src, &dst, &cancel, &mut |ev| {
            if let CopyEvent::Bytes { .. } = ev {
                cancel.store(true, AtomicOrdering::Relaxed);
            }
        });
        assert_eq!(res, Err(CANCELLED_MSG.to_string()));
        assert!(!dst.exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
