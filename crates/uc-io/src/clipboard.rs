//! Files in the clipboard of the system, so that what is copied or cut here can
//! be pasted in Explorer, Finder, Dolphin or Nautilus, and the other way round.

use std::{io, path::PathBuf};

#[cfg(target_os = "linux")]
#[path = "clipboard/linux.rs"]
mod os;
#[cfg(target_os = "macos")]
#[path = "clipboard/macos.rs"]
mod os;
#[cfg(windows)]
#[path = "clipboard/windows.rs"]
mod os;
#[cfg(target_os = "linux")]
#[path = "clipboard/wayland.rs"]
mod wayland;
#[cfg(target_os = "linux")]
#[path = "clipboard/x11.rs"]
mod x11;

#[cfg(target_os = "linux")]
pub use os::{attach_wayland, attach_x11, detach};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Files {
    pub paths: Vec<PathBuf>,
    /// They go away from where they are once they are pasted.
    pub cut: bool,
}

/// Offer files to all programs. May take a moment, as `get` may.
pub fn set(files: Files) -> io::Result<()> {
    os::set(files)
}

/// `None` when there is something else in the clipboard, or nothing.
pub fn get() -> io::Result<Option<Files>> {
    Ok(os::get()?.filter(|f| !f.paths.is_empty()))
}

/// Files that were cut can be pasted only once.
pub fn clear() -> io::Result<()> {
    os::clear()
}
