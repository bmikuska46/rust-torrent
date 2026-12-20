//! Replace winit's file-only OLE target with one accepting URLs and files.
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use windows::{
    Win32::{
        Foundation::{HGLOBAL, HWND, POINTL},
        System::{
            Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL},
            DataExchange::RegisterClipboardFormatW,
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{
                CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
                RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
            },
            SystemServices::MODIFIERKEYS_FLAGS,
        },
        UI::Shell::{DragQueryFileW, HDROP},
    },
    core::{Ref, Result, implement, w},
};

pub fn register_drops(cc: &eframe::CreationContext<'_>) {
    let Ok(handle) = cc.window_handle() else { return };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as _);
    // winit initializes OLE on this thread and revokes the target on WM_DESTROY.
    unsafe {
        let target: IDropTarget = Target {
            supported: Cell::new(false),
            formats: [
                RegisterClipboardFormatW(w!("UniformResourceLocatorW")) as u16,
                CF_HDROP.0,
                CF_UNICODETEXT.0,
            ],
        }
        .into();
        if let Err(e) = RevokeDragDrop(hwnd).and_then(|_| RegisterDragDrop(hwnd, &target)) {
            eprintln!("Cannot register drag and drop: {e}");
        }
    }
}

#[implement(IDropTarget)]
struct Target {
    supported: Cell<bool>,
    formats: [u16; 3],
}

fn format(id: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: id,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let data = data.ok()?;
        self.supported.set(
            self.formats
                .iter()
                .any(|&id| unsafe { data.QueryGetData(&format(id)).is_ok() }),
        );
        self.DragOver(keys, pt, effect)
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            *effect = if self.supported.get() {
                *effect & DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            }
        };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.supported.set(false);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.DragOver(keys, pt, effect)?;
        if unsafe { *effect } == DROPEFFECT_NONE {
            return Ok(());
        }
        let data = data.ok()?;
        for id in self.formats {
            let Ok(mut medium) = (unsafe { data.GetData(&format(id)) }) else {
                continue;
            };
            let sources = unsafe {
                let handle = medium.u.hGlobal;
                let values = if id == CF_HDROP.0 {
                    files(HDROP(handle.0))
                } else {
                    text(handle)
                        .and_then(|s| super::source(&s, false))
                        .into_iter()
                        .collect()
                };
                ReleaseStgMedium(&mut medium);
                values
            };
            if !sources.is_empty() {
                super::push(sources);
                return Ok(());
            }
        }
        unsafe { *effect = DROPEFFECT_NONE };
        Ok(())
    }
}

fn files(drop: HDROP) -> Vec<String> {
    let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
    (0..count)
        .filter_map(|index| {
            let len = unsafe { DragQueryFileW(drop, index, None) };
            let mut buf = vec![0; len as usize + 1];
            let n = unsafe { DragQueryFileW(drop, index, Some(&mut buf)) };
            let path = String::from_utf16(&buf[..n as usize]).ok()?;
            path.to_ascii_lowercase().ends_with(".torrent").then_some(path)
        })
        .collect()
}

fn text(handle: HGLOBAL) -> Option<String> {
    // Limit the scan to the actual allocation even for unterminated clipboard data.
    unsafe {
        let len = GlobalSize(handle) / 2;
        if len == 0 || len > 1024 * 1024 {
            return None;
        }
        let ptr = GlobalLock(handle).cast::<u16>();
        if ptr.is_null() {
            return None;
        }
        let buf = std::slice::from_raw_parts(ptr, len);
        let text = buf
            .iter()
            .position(|&c| c == 0)
            .and_then(|end| String::from_utf16(&buf[..end]).ok());
        let _ = GlobalUnlock(handle);
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Foundation::GlobalFree,
        System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc},
    };

    #[test]
    fn reads_unicode_url_up_to_the_first_terminator() {
        let url = "https://example.org/žltý.torrent?token=abc";
        let data: Vec<u16> = format!("{url}\0ignored\0").encode_utf16().collect();
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len() * 2).unwrap();
            let ptr = GlobalLock(handle).cast::<u16>();
            assert!(!ptr.is_null());
            ptr.copy_from_nonoverlapping(data.as_ptr(), data.len());
            let _ = GlobalUnlock(handle);
            let value = text(handle);
            let _ = GlobalFree(Some(handle));
            assert_eq!(value.as_deref(), Some(url));
        }
    }
}
