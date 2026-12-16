use std::path::PathBuf;
use std::cell::Cell;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::*;
use std::os::windows::ffi::OsStrExt;

// implement マクロが内部で windows_core を参照するため、エイリアスを設定
extern crate windows_core;

#[implement(IDataObject)]
struct DataObject {
    paths: Vec<PathBuf>,
}

impl IDataObject_Impl for DataObject {
    fn GetData(&self, pformatetc: *const FORMATETC) -> Result<STGMEDIUM> {
        unsafe {
            let format_etc = &*pformatetc;
            // CF_HDROP (15) を要求されているかチェック
            if format_etc.cfFormat != 15 || (format_etc.tymed & TYMED_HGLOBAL.0 as u32) == 0 {
                return Err(Error::from(DV_E_FORMATETC));
            }

            // DROPFILES 構造体とパスデータの構築
            let mut buffer: Vec<u16> = Vec::new();
            for path in &self.paths {
                buffer.extend(path.as_os_str().encode_wide());
                buffer.push(0);
            }
            buffer.push(0); // ダブルヌル終端

            let size = std::mem::size_of::<DROPFILES>() + buffer.len() * 2;
            let h_mem = GlobalAlloc(GMEM_MOVEABLE, size)?;
            let ptr = GlobalLock(h_mem) as *mut DROPFILES;
            
            if ptr.is_null() {
                let _ = GlobalFree(h_mem);
                return Err(Error::from(E_OUTOFMEMORY));
            }

            (*ptr).pFiles = std::mem::size_of::<DROPFILES>() as u32;
            (*ptr).fWide = BOOL::from(true);
            let data_ptr = (ptr as *mut u8).add(std::mem::size_of::<DROPFILES>()) as *mut u16;
            std::ptr::copy_nonoverlapping(buffer.as_ptr(), data_ptr, buffer.len());
            
            let _ = GlobalUnlock(h_mem);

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
            if format_etc.cfFormat == 15 && (format_etc.tymed & TYMED_HGLOBAL.0 as u32) != 0 {
                S_OK
            } else {
                DV_E_FORMATETC
            }
        }
    }

    fn GetCanonicalFormatEtc(&self, _pformatectin: *const FORMATETC, _pformatetcout: *mut FORMATETC) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(&self, _pformatetc: *const FORMATETC, _pmedium: *const STGMEDIUM, _frelease: BOOL) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> Result<IEnumFORMATETC> {
        if dwdirection == 1 { // DATADIR_GET
            let enum_format: IEnumFORMATETC = FormatEnumerator { index: Cell::new(0) }.into();
            Ok(enum_format)
        } else {
            Err(Error::from(E_NOTIMPL))
        }
    }

    fn DAdvise(&self, _pformatetc: *const FORMATETC, _advf: u32, _padvsink: Option<&IAdviseSink>) -> Result<u32> {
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
    index: Cell<u32>,
}

impl IEnumFORMATETC_Impl for FormatEnumerator {
    fn Next(&self, celt: u32, rgelt: *mut FORMATETC, pceltfetched: *mut u32) -> HRESULT {
        unsafe {
            if celt == 0 || rgelt.is_null() { return E_INVALIDARG; }
            
            let mut fetched = 0;
            let current = self.index.get();
            
            if current == 0 && celt > 0 {
                *rgelt = FORMATETC {
                    cfFormat: 15, // CF_HDROP
                    ptd: std::ptr::null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: -1,
                    tymed: TYMED_HGLOBAL.0 as u32,
                };
                fetched = 1;
                self.index.set(1);
            }

            if !pceltfetched.is_null() {
                *pceltfetched = fetched;
            }
            
            if fetched == celt { S_OK } else { S_FALSE }
        }
    }

    fn Skip(&self, celt: u32) -> Result<()> {
        let new_index = self.index.get() + celt;
        self.index.set(new_index);
        if new_index <= 1 { Ok(()) } else { Err(Error::from(S_FALSE)) }
    }

    fn Reset(&self) -> Result<()> {
        self.index.set(0);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumFORMATETC> {
        let clone: IEnumFORMATETC = FormatEnumerator { index: Cell::new(self.index.get()) }.into();
        Ok(clone)
    }
}

#[implement(IDropSource)]
struct DropSource;

impl IDropSource_Impl for DropSource {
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
    if paths.is_empty() { return; }

    // OLEを初期化（DnDに必須）
    let _ = unsafe { OleInitialize(None) };

    let data_object: IDataObject = DataObject { paths }.into();
    let drop_source: IDropSource = DropSource.into();
    let allowed = if allow_move {
        DROPEFFECT_COPY | DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };

    unsafe {
        let mut _effect = DROPEFFECT::default();
        let _ = DoDragDrop(
            &data_object,
            &drop_source,
            allowed,
            &mut _effect,
        );
    }
}

/// 指定したパス群をクリップボードにコピー（CF_HDROP）する
pub fn copy_to_clipboard(paths: Vec<PathBuf>) {
    if paths.is_empty() { return; }

    // OLEを初期化
    let _ = unsafe { OleInitialize(None) };

    let data_object: IDataObject = DataObject { paths }.into();

    unsafe {
        let _ = OleSetClipboard(&data_object);
        let _ = OleFlushClipboard();
    }
}
