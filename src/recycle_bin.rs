//! ゴミ箱（`<ドライブ>\$Recycle.Bin\<SID>\`）からの復元。
//!
//! Windows はゴミ箱へ送った項目ごとに次の 2 ファイルを作る:
//! - `$Ixxxxxx.ext` … 元のパス・サイズ・削除日時を記録したメタデータ
//! - `$Rxxxxxx.ext` … 実体（ファイルまたはフォルダ）
//!
//! `$I` を読んで元のパスが一致するものを探し、`$R` を元の場所へ戻して `$I` を消すことで
//! エクスプローラーの「元に戻す」と同じ結果になる。

use std::path::{Path, PathBuf};

/// `$I` ファイルの内容
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleInfo {
    pub original_path: PathBuf,
    /// 削除日時（FILETIME 値。新しいものほど大きい）
    pub deleted_at: u64,
}

/// `$I` ファイルのバイト列を解析する（バージョン 1: Vista〜8.1 / バージョン 2: Windows 10 以降）
pub fn parse_info_file(bytes: &[u8]) -> Option<RecycleInfo> {
    let read_u64 = |off: usize| -> Option<u64> {
        bytes
            .get(off..off + 8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap_or([0; 8])))
    };
    let version = read_u64(0)?;
    let deleted_at = read_u64(16)?;
    let (start, max_chars) = match version {
        1 => (24usize, 260usize),
        2 => {
            let len = bytes
                .get(24..28)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap_or([0; 4])))?
                as usize;
            (28usize, len)
        }
        _ => return None,
    };
    let units: Vec<u16> = bytes
        .get(start..)?
        .chunks(2)
        .filter(|c| c.len() == 2)
        .take(max_chars)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    if units.is_empty() {
        return None;
    }
    Some(RecycleInfo {
        original_path: PathBuf::from(String::from_utf16_lossy(&units)),
        deleted_at,
    })
}

/// パスのドライブルート（`C:\`）を返す。UNC などゴミ箱の無い場所は `None`
fn drive_root(path: &Path) -> Option<PathBuf> {
    let s = path.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(PathBuf::from(format!("{}:\\", bytes[0] as char)))
    } else {
        None
    }
}

fn normalize_for_compare(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
    s.trim_end_matches('\\').to_lowercase()
}

/// 親フォルダを正規化したパス（8.3 短縮名 `RUNNER~1` や大文字小文字の揺れを吸収する）。
/// 元の項目はゴミ箱へ移って存在しないので、実在する親フォルダだけを正規化する。
fn canonical_with_parent(p: &Path) -> String {
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) => match std::fs::canonicalize(parent) {
            Ok(cp) => normalize_for_compare(&cp.join(name)),
            Err(_) => normalize_for_compare(p),
        },
        _ => normalize_for_compare(p),
    }
}

/// 同じ場所を指すかを判定する。ゴミ箱内の件数が多くても重くならないよう、
/// まずファイル名だけを比べ、一致した時だけ親フォルダを正規化して比べる
fn same_original_path(recorded: &Path, original: &Path) -> bool {
    let name_eq = match (recorded.file_name(), original.file_name()) {
        (Some(a), Some(b)) => {
            a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
        }
        _ => false,
    };
    if !name_eq {
        return false;
    }
    normalize_for_compare(recorded) == normalize_for_compare(original)
        || canonical_with_parent(recorded) == canonical_with_parent(original)
}

/// 現在時刻を FILETIME 値（1601 年起点の 100ns 単位、UTC）で返す。`$I` の削除日時と比較できる
pub fn filetime_now() -> u64 {
    const WINDOWS_TO_UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    WINDOWS_TO_UNIX_EPOCH_TICKS + (since_unix.as_nanos() / 100) as u64
}

/// 元のパスに対応する最新の `($I, $R)` ペアをゴミ箱から探す。
/// `deleted_before` を指定すると、その時刻以前に削除されたものだけを対象にする。
fn find_recycled_item(original: &Path, deleted_before: Option<u64>) -> Option<(PathBuf, PathBuf)> {
    let bin = drive_root(original)?.join("$Recycle.Bin");
    let mut best: Option<(u64, PathBuf, PathBuf)> = None;
    // 他ユーザーの SID フォルダは読めないので、読めるものだけを探す
    for sid_dir in std::fs::read_dir(&bin).ok()?.flatten() {
        let Ok(items) = std::fs::read_dir(sid_dir.path()) else {
            continue;
        };
        for item in items.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            let Some(suffix) = name.strip_prefix("$I") else {
                continue;
            };
            let Ok(bytes) = std::fs::read(item.path()) else {
                continue;
            };
            let Some(info) = parse_info_file(&bytes) else {
                continue;
            };
            if deleted_before.is_some_and(|limit| info.deleted_at > limit) {
                continue;
            }
            if !same_original_path(&info.original_path, original) {
                continue;
            }
            let data_path = sid_dir.path().join(format!("$R{}", suffix));
            if std::fs::symlink_metadata(&data_path).is_err() {
                continue;
            }
            if best.as_ref().is_none_or(|(ts, _, _)| info.deleted_at > *ts) {
                best = Some((info.deleted_at, item.path(), data_path));
            }
        }
    }
    best.map(|(_, i, r)| (i, r))
}

/// ゴミ箱へ送った項目を元の場所へ戻す。元の場所に別の項目がある場合は上書きせず中止する。
pub fn restore(original: &Path) -> Result<(), String> {
    restore_impl(original, None)
}

/// `deleted_before`（FILETIME）以前にゴミ箱へ送られた項目だけを対象に復元する。
/// 上書きで退避した元ファイルを戻す時に、その後同じパスからゴミ箱へ送られた物と取り違えないため。
pub fn restore_deleted_before(original: &Path, deleted_before: u64) -> Result<(), String> {
    restore_impl(original, Some(deleted_before))
}

fn restore_impl(original: &Path, deleted_before: Option<u64>) -> Result<(), String> {
    if std::fs::symlink_metadata(original).is_ok() {
        return Err(format!(
            "元の場所に同名の項目があるため復元を中止しました: {}",
            original.display()
        ));
    }
    let (info_path, data_path) = find_recycled_item(original, deleted_before)
        .ok_or_else(|| format!("ゴミ箱に見つかりません: {}", original.display()))?;
    if let Some(parent) = original.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("復元先フォルダの作成に失敗 ({}): {}", parent.display(), e))?;
    }
    std::fs::rename(&data_path, original)
        .map_err(|e| format!("ゴミ箱からの復元に失敗 ({}): {}", original.display(), e))?;
    let _ = std::fs::remove_file(&info_path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_v2(path: &str, ts: u64) -> Vec<u8> {
        let units: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut b = Vec::new();
        b.extend_from_slice(&2u64.to_le_bytes());
        b.extend_from_slice(&123u64.to_le_bytes());
        b.extend_from_slice(&ts.to_le_bytes());
        b.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for u in units {
            b.extend_from_slice(&u.to_le_bytes());
        }
        b
    }

    #[test]
    fn parses_version2_info_file() {
        let info = parse_info_file(&build_v2(r"C:\Work\資料.xlsx", 42)).unwrap();
        assert_eq!(info.original_path, PathBuf::from(r"C:\Work\資料.xlsx"));
        assert_eq!(info.deleted_at, 42);
    }

    #[test]
    fn parses_version1_info_file() {
        let mut b = Vec::new();
        b.extend_from_slice(&1u64.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&7u64.to_le_bytes());
        let mut name = [0u16; 260];
        for (i, u) in r"D:\a.txt".encode_utf16().enumerate() {
            name[i] = u;
        }
        for u in name {
            b.extend_from_slice(&u.to_le_bytes());
        }
        let info = parse_info_file(&b).unwrap();
        assert_eq!(info.original_path, PathBuf::from(r"D:\a.txt"));
        assert_eq!(info.deleted_at, 7);
    }

    #[test]
    fn rejects_unknown_or_truncated_data() {
        assert!(parse_info_file(&[0u8; 4]).is_none());
        assert!(parse_info_file(&build_v2("", 1)).is_none());
        let mut bad = build_v2(r"C:\x", 1);
        bad[0] = 9;
        assert!(parse_info_file(&bad).is_none());
    }

    #[test]
    fn drive_root_handles_prefixes() {
        assert_eq!(
            drive_root(Path::new(r"c:\a\b")),
            Some(PathBuf::from(r"c:\"))
        );
        assert_eq!(
            drive_root(Path::new(r"\\?\D:\x")),
            Some(PathBuf::from(r"D:\"))
        );
        assert_eq!(drive_root(Path::new(r"\\server\share\x")), None);
    }

    /// 実際にゴミ箱へ送ってから復元できることを確認する
    #[cfg(windows)]
    #[test]
    fn trash_then_restore_roundtrip() {
        let root = std::env::temp_dir().join(format!("chainflow_r_recycle_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let f = root.join("restore_me.txt");
        std::fs::write(&f, "precious").unwrap();

        crate::file_ops::move_to_trash(std::slice::from_ref(&f)).unwrap();
        assert!(!f.exists());

        restore(&f).expect("restore from recycle bin");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "precious");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 8.3 短縮名（`LONGFO~1` 形式）のパスで削除しても、ゴミ箱側の長い名前と照合できること
    #[cfg(windows)]
    #[test]
    fn restore_matches_short_name_paths() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;

        let root = std::env::temp_dir().join(format!(
            "chainflow_r_recycle_long_directory_name_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let wide: Vec<u16> = root
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut buf = vec![0u16; 1024];
        let len = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
        let short_root = if len > 0 && len < buf.len() {
            PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]))
        } else {
            root.clone()
        };

        let f_short = short_root.join("short_name_restore.txt");
        std::fs::write(&f_short, "short").unwrap();
        crate::file_ops::move_to_trash(std::slice::from_ref(&f_short)).unwrap();

        restore(&f_short).expect("restore via short-name path");
        assert_eq!(
            std::fs::read_to_string(root.join("short_name_restore.txt")).unwrap(),
            "short"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
