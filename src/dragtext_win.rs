//! Dragging out of Termurion: an OLE drag source offering text, files (CF_HDROP) or a program's
//! typed data (OSC 72).
//! `ole32.dll` is a load-time import of the `windows` crate (a KnownDLL), not a runtime load.

use windows::core::{implement, Result, BOOL, HRESULT};
use std::path::PathBuf;

use crate::platform::drag::Payload;

use windows::Win32::Foundation::{GlobalFree, DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC, E_NOTIMPL, E_OUTOFMEMORY, OLE_E_ADVISENOTSUPPORTED, S_OK};
use windows::Win32::System::Com::{IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc;

fn format_of(cf: u16) -> FORMATETC {
    FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

/// The formats offered, each as the bytes a target copies out of global memory.
#[implement(IDataObject)]
struct Data {
    formats: Vec<(u16, Vec<u8>)>,
}

impl Data {
    /// The bytes a request names.
    fn find(&self, f: &FORMATETC) -> Option<&[u8]> {
        if f.dwAspect != DVASPECT_CONTENT.0 || f.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
            return None;
        }
        self.formats.iter().find(|(cf, _)| *cf == f.cfFormat).map(|(_, b)| b.as_slice())
    }
}

impl IDataObject_Impl for Data_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
        let f = unsafe { format.as_ref() }.ok_or(DV_E_FORMATETC)?;
        let bytes = self.find(f).ok_or(DV_E_FORMATETC)?;
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            let p = GlobalLock(h) as *mut u8;
            if p.is_null() {
                let _ = GlobalFree(Some(h));
                return Err(E_OUTOFMEMORY.into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = GlobalUnlock(h);
            Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: h }, pUnkForRelease: std::mem::ManuallyDrop::new(None) })
        }
    }

    fn GetDataHere(&self, _format: *const FORMATETC, _medium: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        match unsafe { format.as_ref() } {
            Some(f) if self.find(f).is_some() => S_OK,
            _ => DV_E_FORMATETC,
        }
    }

    fn GetCanonicalFormatEtc(&self, _format: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if let Some(o) = unsafe { out.as_mut() } {
            o.ptd = std::ptr::null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    fn SetData(&self, _format: *const FORMATETC, _medium: *const STGMEDIUM, _release: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        // DATADIR_GET is 1; a target cannot set data here.
        if direction != 1 {
            return Err(E_NOTIMPL.into());
        }
        let formats: Vec<FORMATETC> = self.formats.iter().map(|(cf, _)| format_of(*cf)).collect();
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(&self, _format: *const FORMATETC, _flags: u32, _sink: windows::core::Ref<'_, windows::Win32::System::Com::IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _connection: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

fn utf16_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_ne_bytes).collect()
}

/// A data object that serves `text` as CF_UNICODETEXT and nothing else.
pub fn text_data_object(text: &str) -> IDataObject {
    Data { formats: vec![(CF_UNICODETEXT.0, utf16_bytes(text))] }.into()
}

/// The `DROPFILES` block of CF_HDROP: a 20-byte header (the names' offset, a point, a flag, wide
/// characters) and each path with its NUL, then one more.
pub fn hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in [20u32, 0, 0, 0, 1] {
        out.extend(field.to_le_bytes());
    }
    for p in paths {
        // Targets take no verbatim prefix and no forward slashes.
        let text = p.to_string_lossy().replace('/', "\\");
        out.extend(utf16_bytes(text.strip_prefix("\\\\?\\").unwrap_or(&text)));
    }
    out.extend([0, 0]);
    out
}

/// A data object for a program's offer: the files, or each type under its own registered format
/// (`text/plain` also as Unicode text, `image/png` also as "PNG").
pub fn payload_data_object(payload: &Payload) -> IDataObject {
    let register = |name: &str| {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: a NUL-terminated name.
        unsafe { RegisterClipboardFormatW(windows::core::PCWSTR(wide.as_ptr())) as u16 }
    };
    let mut formats = Vec::new();
    if !payload.files.is_empty() {
        formats.push((CF_HDROP.0, hdrop_bytes(&payload.files)));
    }
    for (mime, data) in &payload.data {
        if mime == "text/plain" || mime.starts_with("text/plain;") {
            formats.push((CF_UNICODETEXT.0, utf16_bytes(&String::from_utf8_lossy(data))));
        } else if !data.is_empty() {
            if mime == "image/png" {
                formats.push((register("PNG"), data.clone()));
            }
            formats.push((register(mime), data.clone()));
        }
    }
    Data { formats }.into()
}

/// What the drag source tells OLE on each pointer step: Escape cancels, the left button
/// coming up drops, else the drag goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Continue,
    Drop,
    Cancel,
}

pub fn drag_step(escape: bool, left_down: bool) -> Step {
    if escape {
        Step::Cancel
    } else if !left_down {
        Step::Drop
    } else {
        Step::Continue
    }
}

#[implement(IDropSource)]
struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        match drag_step(escape.as_bool(), keys.0 & MK_LBUTTON.0 != 0) {
            Step::Continue => S_OK,
            Step::Drop => DRAGDROP_S_DROP,
            Step::Cancel => DRAGDROP_S_CANCEL,
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Runs one OLE drag of `data`; blocks in `DoDragDrop` until the drop ends on the UI thread (it
/// runs a modal loop and swallows the release). True when a target took it. `OleInitialize` runs
/// once per thread; a failure (the thread is already in another apartment) leaves the drag to the
/// loop's own initialization.
fn run(data: &IDataObject, allowed: DROPEFFECT) -> bool {
    thread_local! {
        static OLE: bool = unsafe { OleInitialize(None) }.is_ok();
    }
    OLE.with(|_| ());
    let source: IDropSource = Source.into();
    let mut effect = DROPEFFECT_NONE;
    let r = unsafe { DoDragDrop(data, &source, allowed, &mut effect) };
    r == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE
}

/// Drags `text` out of the window. True when a target took it.
pub fn drag_text(text: &str) -> bool {
    run(&text_data_object(text), DROPEFFECT_COPY)
}

/// Drags a program's offer out of the window. True when a target took it.
pub fn drag_payload(payload: &Payload) -> bool {
    let allowed = match payload.operations {
        2 => DROPEFFECT_MOVE,
        3 => DROPEFFECT_COPY | DROPEFFECT_MOVE,
        _ => DROPEFFECT_COPY,
    };
    run(&payload_data_object(payload), allowed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{DV_E_FORMATETC, S_OK};
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::{ReleaseStgMedium, CF_HDROP, CF_UNICODETEXT};

    fn format(cf: u16) -> FORMATETC {
        FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
    }

    #[test]
    fn data_object_serves_unicode_text() {
        let data = text_data_object("h\u{e9}");
        unsafe {
            assert_eq!(data.QueryGetData(&format(CF_UNICODETEXT.0)), S_OK);
            assert_eq!(data.QueryGetData(&format(CF_HDROP.0)), DV_E_FORMATETC);
            assert!(data.GetData(&format(CF_HDROP.0)).is_err());
            let mut medium = data.GetData(&format(CF_UNICODETEXT.0)).unwrap();
            let h = medium.u.hGlobal;
            let size = GlobalSize(h);
            let p = GlobalLock(h) as *const u16;
            let units = std::slice::from_raw_parts(p, size / 2).to_vec();
            let _ = GlobalUnlock(h);
            ReleaseStgMedium(&mut medium);
            assert_eq!(units, vec![0x68, 0xe9, 0]);
        }
        assert_eq!(drag_step(true, true), Step::Cancel);
        assert_eq!(drag_step(false, false), Step::Drop);
        assert_eq!(drag_step(false, true), Step::Continue);
    }

    /// A dragged file list is what Explorer reads back with `DragQueryFileW`.
    #[test]
    fn a_payload_of_files_is_a_drop_list() {
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
        let payload = Payload { files: vec!["C:/t/a b.txt".into(), r"C:\t\c".into()], data: Vec::new(), operations: 1, image: None };
        let data = payload_data_object(&payload);
        unsafe {
            assert_eq!(data.QueryGetData(&format(CF_UNICODETEXT.0)), DV_E_FORMATETC);
            let mut medium = data.GetData(&format(CF_HDROP.0)).unwrap();
            let drop = HDROP(medium.u.hGlobal.0);
            assert_eq!(DragQueryFileW(drop, u32::MAX, None), 2);
            let mut name = [0u16; 260];
            let n = DragQueryFileW(drop, 0, Some(&mut name)) as usize;
            assert_eq!(String::from_utf16_lossy(&name[..n]), r"C:\t\a b.txt");
            ReleaseStgMedium(&mut medium);
        }
    }
}
