//! Small icons of the Windows shell.

use super::{Kind, Picture, extension};
use crate::volumes::VolumeKind;
use std::{ffi::OsStr, mem::size_of, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};
use uc_core::FileEntry;
use windows_sys::Win32::{
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_SYSTEM,
    },
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
    UI::{
        Shell::{
            SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES, SHGSI_ICON,
            SHGSI_SMALLICON, SHGetFileInfoW, SHGetStockIconInfo, SHSTOCKICONID, SHSTOCKICONINFO,
            SIID_DRIVENET,
        },
        WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO},
    },
};

pub struct Source;

impl Source {
    pub fn load(_dark: bool) -> Self {
        Self
    }

    /// Not on servers, where every one of them would have to be opened.
    pub fn has_own(&self, path: &Path, name: &str, e: &FileEntry) -> bool {
        const OWN: [&str; 9] =
            ["exe", "lnk", "ico", "url", "scr", "cur", "ani", "cpl", "appref-ms"];
        if path.as_os_str().as_encoded_bytes().starts_with(br"\\") {
            return false;
        }
        if e.meta.kind.is_dir_like() {
            // With one of these the shell looks for a `desktop.ini` inside.
            let marks = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM;
            return e.meta.attributes.is_some_and(|a| a & marks != 0);
        }
        extension(name).is_some_and(|x| OWN.contains(&&*x))
    }

    pub fn type_of(&self, name: &str) -> Option<Box<str>> {
        extension(name)
    }

    pub fn picture(&self, kind: &Kind) -> Option<Picture> {
        let (name, attributes) = match kind {
            Kind::Directory => ("folder".into(), FILE_ATTRIBUTE_DIRECTORY),
            Kind::Executable => ("a.exe".into(), FILE_ATTRIBUTE_NORMAL),
            Kind::Type(t) => (format!("a.{t}").into(), FILE_ATTRIBUTE_NORMAL),
            // A server that does not answer would hold up all other icons.
            Kind::Volume(VolumeKind::Network, _) => return stock_icon(SIID_DRIVENET),
            Kind::Own(p) | Kind::Volume(_, p) => (p.as_os_str().to_owned(), 0),
        };
        shell_icon(&name, attributes)
    }
}

fn stock_icon(id: SHSTOCKICONID) -> Option<Picture> {
    // SAFETY: the structure knows its size; the icon is ours and released once.
    unsafe {
        let mut info: SHSTOCKICONINFO = std::mem::zeroed();
        info.cbSize = size_of::<SHSTOCKICONINFO>() as u32;
        if SHGetStockIconInfo(id, SHGSI_ICON | SHGSI_SMALLICON, &mut info) < 0 {
            return None;
        }
        let p = pixels(info.hIcon);
        DestroyIcon(info.hIcon);
        p
    }
}

/// Without attributes the file itself is asked.
fn shell_icon(name: &OsStr, attributes: u32) -> Option<Picture> {
    let name: Vec<u16> = name.encode_wide().chain([0]).collect();
    let by_name = if attributes == 0 { 0 } else { SHGFI_USEFILEATTRIBUTES };
    // SAFETY: the buffers outlive the calls and the icon is released once.
    unsafe {
        let com = CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED as u32) >= 0;
        let mut info: SHFILEINFOW = std::mem::zeroed();
        let ok = SHGetFileInfoW(
            name.as_ptr(),
            attributes,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON | by_name,
        );
        let picture = if ok != 0 && !info.hIcon.is_null() {
            let p = pixels(info.hIcon);
            DestroyIcon(info.hIcon);
            p
        } else {
            None
        };
        if com {
            CoUninitialize();
        }
        picture
    }
}

/// # Safety
/// `icon` must be a valid icon.
unsafe fn pixels(icon: HICON) -> Option<Picture> {
    // SAFETY: both bitmaps belong to us after `GetIconInfo` and are deleted.
    unsafe {
        let mut info: ICONINFO = std::mem::zeroed();
        if GetIconInfo(icon, &mut info) == 0 {
            return None;
        }
        let picture = (|| {
            let (width, height, mut data) = bits(info.hbmColor)?;
            // Old icons have no transparency of their own but a mask.
            if data.iter().skip(3).step_by(4).all(|a| *a == 0) {
                let (_, _, mask) = bits(info.hbmMask)?;
                for (p, m) in data.as_chunks_mut::<4>().0.iter_mut().zip(mask.as_chunks::<4>().0) {
                    p[3] = if m[0] == 0 { 255 } else { 0 };
                }
            }
            Some(Picture::Pixels { width, height, data })
        })();
        DeleteObject(info.hbmColor);
        DeleteObject(info.hbmMask);
        picture
    }
}

/// # Safety
/// `bitmap` must be a valid bitmap or null.
unsafe fn bits(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: the buffer has room for all rows of 32-bit pixels.
    unsafe {
        let mut b: BITMAP = std::mem::zeroed();
        let size = size_of::<BITMAP>() as i32;
        if GetObjectW(bitmap, size, (&raw mut b).cast()) == 0 || b.bmWidth <= 0 || b.bmHeight <= 0 {
            return None;
        }
        let mut data = vec![0u8; b.bmWidth as usize * b.bmHeight as usize * 4];
        let mut head: BITMAPINFO = std::mem::zeroed();
        head.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: b.bmWidth,
            // Negative: the first row is at the top.
            biHeight: -b.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let dc = GetDC(null_mut());
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            b.bmHeight as u32,
            data.as_mut_ptr().cast(),
            &mut head,
            DIB_RGB_COLORS,
        );
        ReleaseDC(null_mut(), dc);
        (rows == b.bmHeight).then_some((b.bmWidth as u32, b.bmHeight as u32, data))
    }
}
