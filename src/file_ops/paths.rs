//! パスの比較・種別判定
use std::path::{Path, PathBuf};

/// Win32 API へ渡す NUL 終端の UTF-16 パス。`MAX_PATH`（260 文字）に近い長さなら `\\?\` を付けて
/// 制限を外す（標準ライブラリの `std::fs` は内部で同じことをしている）
#[cfg(windows)]
pub fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    // フォルダ作成などは 248 文字から制限にかかるため、余裕を持たせる
    const LONG: usize = 240;

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.len() >= LONG && !path.to_string_lossy().starts_with(r"\\?\") {
        if let Ok(abs) = std::path::absolute(path) {
            let abs: Vec<u16> = abs.as_os_str().encode_wide().collect();
            let (prefix, rest) = if abs.starts_with(&[b'\\' as u16, b'\\' as u16]) {
                (r"\\?\UNC\", &abs[2..])
            } else {
                (r"\\?\", &abs[..])
            };
            wide = prefix.encode_utf16().chain(rest.iter().copied()).collect();
        }
    }
    wide.push(0);
    wide
}

/// ドライブの空き容量と総容量
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskSpace {
    pub free: u64,
    pub total: u64,
}

/// 転送先の空き容量が足りない場合の内訳
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceShortage {
    pub dir: PathBuf,
    pub needed: u64,
    pub free: u64,
}

/// `dir` があるドライブ（共有）の空き容量。調べられない場合は `None`
#[cfg(windows)]
pub fn disk_space(dir: &Path) -> Option<DiskSpace> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide = wide_path(dir);
    let (mut free, mut total) = (0u64, 0u64);
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free),
            Some(&mut total),
            None,
        )
    }
    .ok()?;
    Some(DiskSpace { free, total })
}

#[cfg(not(windows))]
pub fn disk_space(_dir: &Path) -> Option<DiskSpace> {
    None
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

pub(super) fn normalize_for_compare(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.trim_end_matches('\\');
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// シンボリックリンク／ジャンクションを辿らずに「実体のディレクトリ」かどうかを判定する
pub(super) fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p)
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

pub(super) fn path_entry_exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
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
