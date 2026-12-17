use std::path::{Path, PathBuf};

/// 指定パスが `.lnk` ショートカットであればターゲットパスを解決する。
/// ターゲットが存在しない、または `.lnk` でない場合は `None` を返す。
#[cfg(windows)]
pub fn resolve_lnk_target(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, STGM,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    let ext = path.extension().and_then(|s| s.to_str())?;
    if !ext.eq_ignore_ascii_case("lnk") {
        return None;
    }

    unsafe {
        // 既に別モードで初期化済みのスレッドでも S_FALSE / RPC_E_CHANGED_MODE は許容して続行
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let shell_link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist_file: IPersistFile = shell_link.cast().ok()?;

        let wide_path: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        persist_file
            .Load(PCWSTR(wide_path.as_ptr()), STGM(0))
            .ok()?;

        // 長いパス（MAX_PATH 超）でも切れないよう十分な長さを確保する
        let mut target_buf = vec![0u16; 32_768];
        shell_link
            .GetPath(
                &mut target_buf,
                std::ptr::null_mut(),
                0,
            )
            .ok()?;

        let len = target_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(target_buf.len());
        if len == 0 {
            return None;
        }
        let resolved = String::from_utf16_lossy(&target_buf[..len]);
        let target_path = PathBuf::from(resolved);
        if target_path.exists() {
            Some(target_path)
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
pub fn resolve_lnk_target(_path: &Path) -> Option<PathBuf> {
    None
}

/// `.lnk` がディレクトリを指している場合のみそのターゲットパスを返す
pub fn resolve_lnk_dir_target(path: &Path) -> Option<PathBuf> {
    resolve_lnk_target(path).filter(|p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_lnk_returns_none() {
        assert!(resolve_lnk_target(Path::new("C:\\dummy\\test.txt")).is_none());
        assert!(resolve_lnk_dir_target(Path::new("C:\\dummy\\folder")).is_none());
    }
}
