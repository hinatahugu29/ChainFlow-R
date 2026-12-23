use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::*;

// implement マクロが内部で windows_core を参照するため、エイリアスを設定
extern crate windows_core;

const CF_HDROP_ID: u16 = 15;

/// エクスプローラーがコピー／切り取りを区別するために使うクリップボード形式（DWORD の DROPEFFECT）
fn preferred_drop_effect_format() -> u16 {
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) as u16 }
}

/// HGLOBAL を確保してバイト列を書き込む（未使用領域は 0 で初期化する）
unsafe fn alloc_hglobal(bytes: &[u8], total_size: usize) -> Result<HGLOBAL> {
    let h_mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_size)?;
    let ptr = GlobalLock(h_mem) as *mut u8;
    if ptr.is_null() {
        let _ = GlobalFree(Some(h_mem));
        return Err(Error::from(E_OUTOFMEMORY));
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len().min(total_size));
    let _ = GlobalUnlock(h_mem);
    Ok(h_mem)
}

#[implement(IDataObject)]
struct DataObject {
    paths: Vec<PathBuf>,
    /// `Preferred DropEffect` として渡す値（コピー = DROPEFFECT_COPY、切り取り = DROPEFFECT_MOVE）
    drop_effect: u32,
}

impl DataObject {
    fn supports(format_etc: &FORMATETC) -> bool {
        (format_etc.tymed & TYMED_HGLOBAL.0 as u32) != 0
            && (format_etc.cfFormat == CF_HDROP_ID
                || format_etc.cfFormat == preferred_drop_effect_format())
    }
}

impl IDataObject_Impl for DataObject_Impl {
    fn GetData(&self, pformatetc: *const FORMATETC) -> Result<STGMEDIUM> {
        unsafe {
            let format_etc = &*pformatetc;
            if !DataObject::supports(format_etc) {
                return Err(Error::from(DV_E_FORMATETC));
            }

            let h_mem = if format_etc.cfFormat == CF_HDROP_ID {
                // DROPFILES 構造体（pt / fNC は 0）＋ ダブルヌル終端のワイド文字パス列
                let header = DROPFILES {
                    pFiles: std::mem::size_of::<DROPFILES>() as u32,
                    pt: POINT::default(),
                    fNC: BOOL::from(false),
                    fWide: BOOL::from(true),
                };
                let mut bytes: Vec<u8> = std::slice::from_raw_parts(
                    (&header as *const DROPFILES).cast::<u8>(),
                    std::mem::size_of::<DROPFILES>(),
                )
                .to_vec();
                for path in &self.paths {
                    for u in path.as_os_str().encode_wide().chain(std::iter::once(0)) {
                        bytes.extend_from_slice(&u.to_le_bytes());
                    }
                }
                bytes.extend_from_slice(&0u16.to_le_bytes());
                alloc_hglobal(&bytes, bytes.len())?
            } else {
                alloc_hglobal(&self.drop_effect.to_le_bytes(), 4)?
            };

            let medium = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: h_mem },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            };

            Ok(medium)
        }
    }

    fn GetDataHere(&self, _pformatetc: *const FORMATETC, _pmedium: *mut STGMEDIUM) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        unsafe {
            let format_etc = &*pformatetc;
            if DataObject::supports(format_etc) {
                S_OK
            } else {
                DV_E_FORMATETC
            }
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        _pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *const STGMEDIUM,
        _frelease: BOOL,
    ) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> Result<IEnumFORMATETC> {
        if dwdirection == 1 {
            // DATADIR_GET
            let enum_format: IEnumFORMATETC = FormatEnumerator {
                index: AtomicU32::new(0),
            }
            .into();
            Ok(enum_format)
        } else {
            Err(Error::from(E_NOTIMPL))
        }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<IAdviseSink>,
    ) -> Result<u32> {
        Err(Error::from(E_NOTIMPL))
    }

    fn DUnadvise(&self, _dwconnection: u32) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(Error::from(E_NOTIMPL))
    }
}

#[implement(IEnumFORMATETC)]
struct FormatEnumerator {
    /// COM オブジェクトは Sync が必要なため Atomic で持つ（実際は単一スレッドから呼ばれる）
    index: AtomicU32,
}

impl IEnumFORMATETC_Impl for FormatEnumerator_Impl {
    fn Next(&self, celt: u32, rgelt: *mut FORMATETC, pceltfetched: *mut u32) -> HRESULT {
        unsafe {
            if celt == 0 || rgelt.is_null() {
                return E_INVALIDARG;
            }

            let formats = [CF_HDROP_ID, preferred_drop_effect_format()];
            let mut fetched = 0u32;
            while fetched < celt {
                let current = self.index.load(Ordering::Relaxed) as usize;
                let Some(&cf) = formats.get(current) else {
                    break;
                };
                *rgelt.add(fetched as usize) = FORMATETC {
                    cfFormat: cf,
                    ptd: std::ptr::null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: -1,
                    tymed: TYMED_HGLOBAL.0 as u32,
                };
                fetched += 1;
                self.index.store(current as u32 + 1, Ordering::Relaxed);
            }

            if !pceltfetched.is_null() {
                *pceltfetched = fetched;
            }

            if fetched == celt {
                S_OK
            } else {
                S_FALSE
            }
        }
    }

    fn Skip(&self, celt: u32) -> Result<()> {
        let new_index = self.index.load(Ordering::Relaxed).saturating_add(celt);
        self.index.store(new_index, Ordering::Relaxed);
        if new_index <= 2 {
            Ok(())
        } else {
            Err(Error::from(S_FALSE))
        }
    }

    fn Reset(&self) -> Result<()> {
        self.index.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumFORMATETC> {
        let clone: IEnumFORMATETC = FormatEnumerator {
            index: AtomicU32::new(self.index.load(Ordering::Relaxed)),
        }
        .into();
        Ok(clone)
    }
}

#[implement(IDropSource)]
struct DropSource;

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        // 左クリック (MK_LBUTTON = 1) が離されたらドロップ完了
        if (grfkeystate.0 & 1) == 0 {
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// 指定したパス群の外部へのドラッグ＆ドロップを開始する。
/// `allow_move` が `false` の場合は安全のため常にコピー（`DROPEFFECT_COPY`）のみを許可する。
pub fn start_drag_out(paths: Vec<PathBuf>, allow_move: bool) {
    if paths.is_empty() {
        return;
    }

    // OLEを初期化（DnDに必須）
    let _ = unsafe { OleInitialize(None) };

    let data_object: IDataObject = DataObject {
        paths,
        drop_effect: DROPEFFECT_COPY.0,
    }
    .into();
    let drop_source: IDropSource = DropSource.into();
    let allowed = if allow_move {
        DROPEFFECT_COPY | DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };

    unsafe {
        let mut _effect = DROPEFFECT::default();
        let _ = DoDragDrop(&data_object, &drop_source, allowed, &mut _effect);
    }

    // DoDragDrop のモーダルループがマウスボタンを離した通知（WM_LBUTTONUP）を消費するため、
    // egui はボタンが押されたまま・ドラッグ中のままだと思い込む。その状態では次のドラッグが始まらず、
    // 一度クリックして「離した」イベントを送るまで復帰しない。次のフレームで離した扱いを補う。
    PENDING_POINTER_RELEASE.store(true, Ordering::Relaxed);
}

/// `start_drag_out` の後、egui に「左ボタンを離した」イベントを補う必要があるか
static PENDING_POINTER_RELEASE: AtomicBool = AtomicBool::new(false);

/// OLE ドラッグ後に消えたボタン解放イベントを補う。`eframe::App::raw_input_hook` から呼ぶ。
pub fn inject_pending_pointer_release(ctx: &egui::Context, raw_input: &mut egui::RawInput) {
    if !PENDING_POINTER_RELEASE.swap(false, Ordering::Relaxed) {
        return;
    }
    if !ctx.input(|i| i.pointer.primary_down()) {
        return;
    }
    let pos = ctx
        .input(|i| i.pointer.latest_pos())
        .unwrap_or(egui::Pos2::ZERO);
    raw_input.events.push(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: ctx.input(|i| i.modifiers),
    });
}

/// 指定したパス群をクリップボードにコピー（CF_HDROP）する
pub fn copy_to_clipboard(paths: Vec<PathBuf>) {
    set_clipboard_files(paths, false);
}

/// パス群を OS のクリップボードへ載せる。`is_cut` のときはエクスプローラーにも「切り取り」として伝わる
pub fn set_clipboard_files(paths: Vec<PathBuf>, is_cut: bool) {
    if paths.is_empty() {
        return;
    }

    // OLEを初期化
    let _ = unsafe { OleInitialize(None) };

    let drop_effect = if is_cut {
        DROPEFFECT_MOVE.0
    } else {
        DROPEFFECT_COPY.0
    };
    let data_object: IDataObject = DataObject { paths, drop_effect }.into();

    unsafe {
        let _ = OleSetClipboard(&data_object);
        let _ = OleFlushClipboard();
    }
}

/// OS のクリップボードを開く（他アプリが一瞬掴んでいることがあるので数回リトライする）
fn open_clipboard_with_retry() -> bool {
    for _ in 0..5 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

/// OS のクリップボードにあるファイル一覧を読む（エクスプローラー等でコピー／切り取りしたもの）。
/// - `Err(())`: クリップボードを開けなかった
/// - `Ok(None)`: ファイル以外（テキスト等）が入っている、または空
/// - `Ok(Some((paths, is_cut)))`: ファイル一覧と、切り取りかどうか
#[allow(clippy::result_unit_err)]
pub fn read_clipboard_files() -> std::result::Result<Option<(Vec<PathBuf>, bool)>, ()> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    if !open_clipboard_with_retry() {
        return Err(());
    }
    let result = unsafe {
        let mut paths = Vec::new();
        if let Ok(h) = GetClipboardData(CF_HDROP_ID as u32) {
            let hdrop = HDROP(h.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                let written = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                if written > 0 {
                    paths.push(PathBuf::from(OsString::from_wide(&buf[..written])));
                }
            }
        }
        let is_cut = GetClipboardData(preferred_drop_effect_format() as u32)
            .ok()
            .and_then(|h| {
                let hg = HGLOBAL(h.0);
                let ptr = GlobalLock(hg) as *const u32;
                if ptr.is_null() {
                    return None;
                }
                let v = std::ptr::read_unaligned(ptr);
                let _ = GlobalUnlock(hg);
                Some(v)
            })
            .is_some_and(|v| v & DROPEFFECT_MOVE.0 != 0);
        if paths.is_empty() {
            None
        } else {
            Some((paths, is_cut))
        }
    };
    unsafe {
        let _ = CloseClipboard();
    }
    Ok(result)
}

/// OS のクリップボードにファイル一覧が入っているか（クリップボードを開かずに判定できる軽い呼び出し）
pub fn clipboard_has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP_ID as u32).is_ok() }
}

/// クリップボードの内容が変わるたびに増える番号（他アプリで別の物をコピーしたかの判定用）
pub fn clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Ctrl+V が「押された瞬間」かを判定する（前回の押下状態を `was_down` に保持する）。
/// egui-winit はクリップボードにテキスト（0.38 以降は画像も）が無いと Ctrl+V を何のイベントにもしないため、
/// ファイルだけが入っている時の貼り付けはキー状態を直接見て検知する。
pub fn poll_ctrl_v(was_down: &mut bool) -> bool {
    const VK_CONTROL: i32 = 0x11;
    const VK_V: i32 = 0x56;
    let is_down = |vk: i32| unsafe {
        (windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) as u16 & 0x8000) != 0
    };
    let down = is_down(VK_CONTROL) && is_down(VK_V);
    let pressed = down && !*was_down;
    *was_down = down;
    pressed
}

/// 切り取り→貼り付けが完了した後にクリップボードを空にする（エクスプローラーと同じ挙動）
pub fn clear_clipboard() {
    if open_clipboard_with_retry() {
        unsafe {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OS のクリップボードを使わずに、COM 実装（IDataObject / IEnumFORMATETC）を直接呼んで確かめる
    #[test]
    fn data_object_serves_hdrop_and_drop_effect() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let paths = vec![PathBuf::from(r"C:\テスト\a.txt"), PathBuf::from(r"D:\b")];
        let obj: IDataObject = DataObject {
            paths: paths.clone(),
            drop_effect: DROPEFFECT_MOVE.0,
        }
        .into();
        let fmt = |cf: u16| FORMATETC {
            cfFormat: cf,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        unsafe {
            // 対応形式の列挙
            let en = obj.EnumFormatEtc(1).unwrap();
            let mut got = [
                FORMATETC::default(),
                FORMATETC::default(),
                FORMATETC::default(),
            ];
            let mut fetched = 0u32;
            assert_eq!(en.Next(&mut got, Some(&mut fetched)), S_FALSE);
            assert_eq!(fetched, 2);
            assert_eq!(got[0].cfFormat, CF_HDROP_ID);
            assert_eq!(got[1].cfFormat, preferred_drop_effect_format());
            en.Reset().unwrap();
            let cloned = en.Clone().unwrap();
            let mut one = [FORMATETC::default()];
            assert_eq!(cloned.Next(&mut one, None), S_OK);

            // CF_HDROP の中身
            assert_eq!(obj.QueryGetData(&fmt(CF_HDROP_ID)), S_OK);
            let mut medium = obj.GetData(&fmt(CF_HDROP_ID)).unwrap();
            let hdrop = HDROP(medium.u.hGlobal.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            let mut read = Vec::new();
            for i in 0..count {
                let mut buf = vec![0u16; 300];
                let n = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                read.push(PathBuf::from(OsString::from_wide(&buf[..n])));
            }
            ReleaseStgMedium(&mut medium);
            assert_eq!(read, paths);

            // Preferred DropEffect（切り取り）
            let mut medium = obj.GetData(&fmt(preferred_drop_effect_format())).unwrap();
            let ptr = GlobalLock(medium.u.hGlobal) as *const u32;
            let v = std::ptr::read_unaligned(ptr);
            let _ = GlobalUnlock(medium.u.hGlobal);
            ReleaseStgMedium(&mut medium);
            assert_eq!(v, DROPEFFECT_MOVE.0);

            // 未対応形式は拒否
            assert_eq!(obj.QueryGetData(&fmt(1)), DV_E_FORMATETC);
            assert!(obj.GetData(&fmt(1)).is_err());
        }
    }

    /// 実際の OS クリップボードを書き換えるため既定では実行しない。
    /// 確認するときは `cargo test -- --ignored clipboard_roundtrip` で実行する。
    #[test]
    #[ignore]
    fn clipboard_roundtrip_preserves_paths_and_cut_flag() {
        let paths = vec![
            PathBuf::from(r"C:\Windows\notepad.exe"),
            PathBuf::from(r"C:\Windows\win.ini"),
        ];

        set_clipboard_files(paths.clone(), true);
        assert!(clipboard_has_files());
        let (read, is_cut) = read_clipboard_files().unwrap().unwrap();
        assert_eq!(read, paths);
        assert!(is_cut);

        set_clipboard_files(paths.clone(), false);
        let (_, is_cut) = read_clipboard_files().unwrap().unwrap();
        assert!(!is_cut);

        clear_clipboard();
        assert!(!clipboard_has_files());
    }
}
