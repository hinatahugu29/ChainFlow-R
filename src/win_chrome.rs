/// 埋め込み PNG アセットからウィンドウ／タスクバー用の `egui::IconData` を生成する
pub fn load_app_icon() -> Option<eframe::egui::IconData> {
    const ICON_PNG: &[u8] = include_bytes!("../assets/app_icon_128.png");
    let img = image::load_from_memory(ICON_PNG).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    Some(eframe::egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

/// `eframe::CreationContext` から Win32 の `HWND` 生値を取り出す（非 Windows は 0）
#[cfg(windows)]
pub fn extract_hwnd(cc: &eframe::CreationContext<'_>) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = cc.window_handle() {
        if let RawWindowHandle::Win32(win32) = handle.as_raw() {
            return win32.hwnd.get();
        }
    }
    0
}

#[cfg(not(windows))]
pub fn extract_hwnd(_cc: &eframe::CreationContext<'_>) -> isize {
    0
}

/// 外部 OLE ドラッグ中でも正確なクライアント領域内ポインタ位置（egui 論理座標）を取得する
#[cfg(windows)]
pub fn cursor_pos_in_window(
    hwnd_raw: isize,
    ctx: &eframe::egui::Context,
) -> Option<eframe::egui::Pos2> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    if hwnd_raw == 0 {
        return ctx.pointer_latest_pos();
    }
    let mut pt = POINT::default();
    let ok = unsafe {
        GetCursorPos(&mut pt).is_ok()
            && ScreenToClient(HWND(hwnd_raw as *mut core::ffi::c_void), &mut pt).as_bool()
    };
    if !ok {
        return ctx.pointer_latest_pos();
    }
    let ppp = ctx.pixels_per_point().max(0.5);
    Some(eframe::egui::pos2(pt.x as f32 / ppp, pt.y as f32 / ppp))
}

#[cfg(not(windows))]
pub fn cursor_pos_in_window(
    _hwnd_raw: isize,
    ctx: &eframe::egui::Context,
) -> Option<eframe::egui::Pos2> {
    ctx.pointer_latest_pos()
}

/// Windows 10/11 のウィンドウタイトルバーをダークモードへ同期する
#[cfg(windows)]
pub fn apply_dark_title_bar(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::core::BOOL;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};

    if let Ok(handle) = cc.window_handle() {
        if let RawWindowHandle::Win32(win32) = handle.as_raw() {
            let hwnd = HWND(win32.hwnd.get() as *mut core::ffi::c_void);
            let dark = BOOL::from(true);
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&dark as *const BOOL).cast(),
                    std::mem::size_of::<BOOL>() as u32,
                );
            }
        }
    }
}

#[cfg(not(windows))]
pub fn apply_dark_title_bar(_cc: &eframe::CreationContext<'_>) {}

/// Windows では Intel 内蔵 GPU + Vulkan スワップチェーン切替時の画面ちらつきを避けるため、
/// 環境変数 `WGPU_BACKEND` が未指定なら DirectX 12 を既定バックエンドにする。
pub fn default_wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    #[cfg(windows)]
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(ref mut setup) = wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends =
            eframe::wgpu::Backends::from_env().unwrap_or(eframe::wgpu::Backends::DX12);
    }
    wgpu_options
}
