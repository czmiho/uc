//! Small icons of the Windows shell.

use super::{Kind, Picture, extension};
use crate::volumes::VolumeKind;
use std::{
    cell::RefCell,
    ffi::OsStr,
    mem::size_of,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::Mutex,
};
use uc_core::FileEntry;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM},
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_SYSTEM,
    },
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
    UI::{
        Input::KeyboardAndMouse::GetCapture,
        Shell::{
            DefSubclassProc, RemoveWindowSubclass, SHDRAGIMAGE, SHFILEINFOW, SHGFI_FLAGS,
            SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES, SHGSI_ICON,
            SHGSI_SMALLICON, SHGetFileInfoW, SHGetStockIconInfo, SHSTOCKICONID, SHSTOCKICONINFO,
            SIID_DRIVENET, SetWindowSubclass,
        },
        WindowsAndMessaging::{
            DestroyIcon, GetIconInfo, HICON, ICONINFO, RegisterWindowMessageW, WM_NCDESTROY,
        },
    },
};

pub struct Source {
    size: SHGFI_FLAGS,
}

impl Source {
    pub fn load(_dark: bool, size: u32) -> Self {
        Self { size: if size > 16 { SHGFI_LARGEICON } else { SHGFI_SMALLICON } }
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
        picture(kind, self.size)
    }
}

/// `size` is one of the flags of the shell.
fn picture(kind: &Kind, size: SHGFI_FLAGS) -> Option<Picture> {
    let (name, attributes) = match kind {
        Kind::Directory => ("folder".into(), FILE_ATTRIBUTE_DIRECTORY),
        Kind::Executable => ("a.exe".into(), FILE_ATTRIBUTE_NORMAL),
        Kind::Type(t) => (format!("a.{t}").into(), FILE_ATTRIBUTE_NORMAL),
        // A server that does not answer would hold up all other icons.
        Kind::Volume(VolumeKind::Network, _) => return stock_icon(SIID_DRIVENET),
        Kind::Own(p) | Kind::Volume(_, p) => (p.as_os_str().to_owned(), 0),
        Kind::Program(p) => (find_program(p)?.into_os_string(), 0),
    };
    shell_icon(&name, attributes, size)
}

/// Where `cmd` would find it.
fn find_program(name: &str) -> Option<PathBuf> {
    let dirs = std::env::var_os("PATH").unwrap_or_default();
    // A path from the root replaces the directory.
    let all = std::env::split_paths(&dirs).map(|d| d.join(name));
    all.flat_map(|p| {
        let mut exe = p.clone().into_os_string();
        exe.push(".exe");
        [p, exe.into()]
    })
    .find(|p| p.is_file())
}

thread_local! {
    static DRAGGED: RefCell<Option<Picture>> = const { RefCell::new(None) };
}

/// The picture at the mouse while files are dragged to other programs. Windows
/// asks the window with the mouse for it, and shows an empty frame when it gets
/// no answer.
pub fn show_while_dragging(kind: &Kind) {
    DRAGGED.set(picture(kind, SHGFI_LARGEICON));
    // SAFETY: the window belongs to this thread; without one it is null, which
    // is refused. The function lives as long as the program.
    unsafe { SetWindowSubclass(GetCapture(), Some(answer), 1, 0) };
}

unsafe extern "system" fn answer(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    thread_local! {
        // SAFETY: the name ends with zero.
        static WANTED: u32 = unsafe {
            RegisterWindowMessageW(windows_sys::core::w!("ShellGetDragImage"))
        };
    }
    // SAFETY: the shell passes a structure to be filled in with this message.
    unsafe {
        if message == WANTED.with(|m| *m)
            && l != 0
            && let Some(image) = DRAGGED.take().and_then(|p| drag_image(&p))
        {
            *(l as *mut SHDRAGIMAGE) = image;
            return 1;
        }
        if message == WM_NCDESTROY {
            RemoveWindowSubclass(window, Some(answer), 1);
        }
        DefSubclassProc(window, message, w, l)
    }
}

/// The bitmap belongs to the caller.
fn drag_image(p: &Picture) -> Option<SHDRAGIMAGE> {
    let Picture::Pixels { width, height, data } = p else { return None };
    let (cx, cy) = (*width as i32, *height as i32);
    // SAFETY: the bitmap has room for all pixels, which `bits` has counted.
    let bitmap = unsafe {
        let mut to = null_mut();
        let b =
            CreateDIBSection(null_mut(), &layout(cx, cy), DIB_RGB_COLORS, &mut to, null_mut(), 0);
        if b.is_null() || to.is_null() {
            return None;
        }
        let to = std::slice::from_raw_parts_mut(to.cast::<u8>(), data.len());
        for (to, from) in to.as_chunks_mut::<4>().0.iter_mut().zip(data.as_chunks::<4>().0) {
            // Colours have to be multiplied by the alpha.
            let a = u16::from(from[3]);
            *to = from.map(|c| (u16::from(c) * a / 255) as u8);
            to[3] = from[3];
        }
        b
    };
    Some(SHDRAGIMAGE {
        sizeDragImage: SIZE { cx, cy },
        // The mouse is below the picture, as in Explorer.
        ptOffset: POINT { x: cx / 2, y: cy },
        hbmpDragImage: bitmap,
        crColorKey: u32::MAX,
    })
}

/// Rows of 32-bit pixels, the first one at the top.
fn layout(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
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
fn shell_icon(name: &OsStr, attributes: u32, size: SHGFI_FLAGS) -> Option<Picture> {
    // Asked by two threads at once, the shell now and then has no icon.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock();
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
            SHGFI_ICON | size | by_name,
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
        let mut head = layout(b.bmWidth, b.bmHeight);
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::SetCapture,
        WindowsAndMessaging::{CreateWindowExW, DestroyWindow, SendMessageW, WS_POPUP},
    };

    #[test]
    fn larger_icons_have_more_pixels() {
        let [small, large] = [16, 24].map(|size| {
            let k = Kind::Type("txt".into());
            let Some(Picture::Pixels { width, .. }) = Source::load(false, size).picture(&k) else {
                panic!("no icon of {size}");
            };
            width
        });
        assert!(small >= 16 && large >= 2 * small, "{small} {large}");
    }

    /// As the shell does it when files leave the window.
    #[test]
    fn answers_with_a_picture_for_dragging() {
        use windows_sys::core::w;
        // SAFETY: the window and the bitmap are ours and are released once.
        unsafe {
            let none = null_mut();
            let window = CreateWindowExW(
                0,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                9,
                9,
                none,
                none,
                none,
                null_mut(),
            );
            assert!(!window.is_null());
            SetCapture(window);
            let message = RegisterWindowMessageW(w!("ShellGetDragImage"));
            let mut image = SHDRAGIMAGE::default();
            let mut ask = || SendMessageW(window, message, 0, (&raw mut image) as LPARAM);
            assert_eq!(ask(), 0);
            show_while_dragging(&Kind::Type("txt".into()));
            assert_eq!(ask(), 1);
            // It is given away only once.
            assert_eq!(ask(), 0);
            let (w, h, data) = bits(image.hbmpDragImage).unwrap();
            assert_eq!((w as i32, h as i32), (image.sizeDragImage.cx, image.sizeDragImage.cy));
            assert!(w >= 32 && data.iter().skip(3).step_by(4).any(|a| *a == 255));
            DeleteObject(image.hbmpDragImage);
            DestroyWindow(window);
        }
    }
}
