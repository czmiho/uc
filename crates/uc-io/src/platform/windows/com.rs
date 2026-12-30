//! What needs interfaces of COM: shortcuts, and lists of the shell.

use super::wide;
use std::{io, path::Path};
use windows::{
    Win32::{
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize, IBindCtx, IPersistFile,
        },
        UI::Shell::{Common::ITEMIDLIST, IShellLinkW, SHParseDisplayName, ShellLink},
    },
    core::{Interface, PCWSTR},
};

/// Keeps COM ready on this thread.
pub struct Com(bool);
impl Com {
    pub fn new() -> Self {
        // SAFETY: balanced when dropped.
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: as many times as it was initialised.
            unsafe { CoUninitialize() };
        }
    }
}

/// How the shell names a file. Released with its allocator.
pub struct Ids(*mut ITEMIDLIST);
impl Ids {
    pub fn raw(&self) -> *const ITEMIDLIST {
        self.0
    }
}
impl Drop for Ids {
    fn drop(&mut self) {
        // SAFETY: allocated by `SHParseDisplayName`, released once.
        unsafe { CoTaskMemFree(Some(self.0 as *const _)) };
    }
}

pub fn ids(p: &Path) -> Option<Ids> {
    let (name, mut list) = (wide(p), std::ptr::null_mut());
    // SAFETY: valid string and output pointer.
    unsafe {
        SHParseDisplayName(PCWSTR(name.as_ptr()), None::<&IBindCtx>, &mut list, 0, None).ok()?;
    }
    (!list.is_null()).then_some(Ids(list))
}

/// A `.lnk` file. One that is there already stays.
pub fn shortcut(target: &Path, link: &Path) -> io::Result<()> {
    if link.symlink_metadata().is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let _com = Com::new();
    // SAFETY: all strings end with zero and live until the calls return.
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.SetPath(PCWSTR(wide(target).as_ptr()))?;
        if let Some(d) = target.parent() {
            l.SetWorkingDirectory(PCWSTR(wide(d).as_ptr()))?;
        }
        l.cast::<IPersistFile>()?.Save(PCWSTR(wide(link).as_ptr()), true)?;
    }
    Ok(())
}
