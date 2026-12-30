//! `CF_HDROP` with "Preferred DropEffect", as Explorer understands them.

use super::Files;
use std::{
    ffi::OsString,
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    ptr::null_mut,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::GlobalFree,
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
            OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE},
    },
    UI::Shell::{DROPFILES, DragQueryFileW},
};

struct Open;

impl Open {
    fn new() -> io::Result<Self> {
        for _ in 0..20 {
            // SAFETY: closed again when dropped. No window has to own it, since
            // all data is given at once.
            if unsafe { OpenClipboard(null_mut()) } != 0 {
                return Ok(Self);
            }
            // Another program has it just now.
            std::thread::sleep(Duration::from_millis(25));
        }
        Err(io::Error::last_os_error())
    }

    fn put(&self, format: u32, data: &[u8]) -> io::Result<()> {
        // SAFETY: the block is as long as the data; it belongs to the system
        // once it was accepted, and is released here otherwise.
        unsafe {
            let block = GlobalAlloc(GMEM_MOVEABLE, data.len());
            if block.is_null() {
                return Err(io::Error::last_os_error());
            }
            let to = GlobalLock(block).cast::<u8>();
            if !to.is_null() {
                to.copy_from_nonoverlapping(data.as_ptr(), data.len());
                GlobalUnlock(block);
                if !SetClipboardData(format, block).is_null() {
                    return Ok(());
                }
            }
            let e = io::Error::last_os_error();
            GlobalFree(block);
            Err(e)
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: opened by `new`.
        unsafe { CloseClipboard() };
    }
}

fn effect_format() -> u32 {
    let name: Vec<u16> = "Preferred DropEffect\0".encode_utf16().collect();
    // SAFETY: the name ends with zero.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

pub fn set(files: Files) -> io::Result<()> {
    let head = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: Default::default(),
        fNC: 0,
        fWide: 1,
    };
    // SAFETY: a plain structure without padding, read as bytes.
    let head = unsafe {
        std::slice::from_raw_parts((&raw const head).cast::<u8>(), size_of::<DROPFILES>())
    };
    let names = files.paths.iter().flat_map(|p| p.as_os_str().encode_wide().chain([0]));
    let mut data = head.to_vec();
    data.extend(names.chain([0]).flat_map(u16::to_le_bytes));
    let effect = if files.cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };
    let c = Open::new()?;
    // SAFETY: the clipboard is open.
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error());
    }
    // First the effect: without it a cut file would only be copied.
    c.put(effect_format(), &effect.to_le_bytes())?;
    c.put(CF_HDROP as u32, &data)
}

pub fn get() -> io::Result<Option<Files>> {
    // SAFETY: only asks.
    if unsafe { IsClipboardFormatAvailable(CF_HDROP as u32) } == 0 {
        return Ok(None);
    }
    let _c = Open::new()?;
    // SAFETY: the clipboard is open, and the data stays its own until it is
    // closed. Buffers have the length that the system has told.
    unsafe {
        let drop = GetClipboardData(CF_HDROP as u32);
        if drop.is_null() {
            return Ok(None);
        }
        let n = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
        let paths = (0..n).map(|i| {
            let len = DragQueryFileW(drop, i, null_mut(), 0);
            let mut b = vec![0; len as usize + 1];
            let len = DragQueryFileW(drop, i, b.as_mut_ptr(), len + 1);
            OsString::from_wide(&b[..len as usize]).into()
        });
        let paths = paths.collect();
        let effect = GetClipboardData(effect_format());
        let mut cut = false;
        if !effect.is_null() && GlobalSize(effect) >= 4 {
            let p = GlobalLock(effect).cast::<u32>();
            if !p.is_null() {
                let e = p.read_unaligned();
                cut = e & DROPEFFECT_MOVE != 0 && e & DROPEFFECT_COPY == 0;
                GlobalUnlock(effect);
            }
        }
        Ok(Some(Files { paths, cut }))
    }
}

pub fn clear() -> io::Result<()> {
    let _c = Open::new()?;
    // SAFETY: the clipboard is open.
    match unsafe { EmptyClipboard() } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes the clipboard away from the user, so only on request.
    #[test]
    #[ignore]
    fn files_go_there_and_back() {
        let paths = vec!["C:\\a b\\příloha.txt".into(), "C:\\dir".into()];
        for cut in [true, false] {
            let f = Files { paths: paths.clone(), cut };
            set(f.clone()).unwrap();
            assert_eq!(get().unwrap(), Some(f));
        }
        clear().unwrap();
        assert_eq!(get().unwrap(), None);
    }
}
