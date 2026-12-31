//! File icons of the system: the icon theme of the desktop on Linux, the shell
//! on Windows, the workspace on macOS.
//!
//! Telling the [`Kind`] of a file is cheap and does not touch the disk, finding
//! its [`Picture`] is slow. Callers ask for a picture once per kind.

use crate::volumes::VolumeKind;
use std::path::{Path, PathBuf};
use uc_core::{FileEntry, FileKind};

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) mod freedesktop;
#[cfg(all(unix, not(target_os = "macos")))]
use freedesktop as system;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as system;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as system;
#[cfg(windows)]
pub use windows::show_while_dragging;

/// Files of one kind share a picture.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Kind {
    Directory,
    Executable,
    /// MIME type on Linux, lower case extension elsewhere.
    Type(Box<str>),
    /// A program or a special directory with a picture of its own.
    Own(PathBuf),
    Volume(VolumeKind, PathBuf),
    /// The program that a command starts: its path or only a name.
    Program(Box<str>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picture {
    /// SVG or PNG file.
    File(PathBuf),
    Png(Vec<u8>),
    /// Four bytes per pixel: blue, green, red, alpha.
    Pixels {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
}

pub struct Icons(system::Source);

impl Icons {
    /// Reads the settings of the desktop: slow. `dark` picks the variant that
    /// can be seen on a dark background, `size` is that in the panels.
    pub fn load(dark: bool, size: u32) -> Self {
        Self(system::Source::load(dark, size))
    }

    /// `local` is the path on this computer, if the file has one.
    pub fn kind(&self, e: &FileEntry, local: Option<&Path>) -> Kind {
        let name = e.name.to_string_lossy();
        let own = local.filter(|p| self.0.has_own(p, &name, e));
        match own {
            Some(p) => Kind::Own(p.to_path_buf()),
            None if e.meta.kind.is_dir_like() => Kind::Directory,
            None => match self.0.type_of(&name) {
                Some(t) => Kind::Type(t),
                None if e.meta.kind == FileKind::File && e.meta.is_executable() => Kind::Executable,
                None => Kind::Type("".into()),
            },
        }
    }

    pub fn picture(&self, kind: &Kind) -> Option<Picture> {
        self.0.picture(kind)
    }
}

/// Lower case extension, for systems that go by it.
#[cfg(any(windows, target_os = "macos"))]
fn extension(name: &str) -> Option<Box<str>> {
    let ext = uc_core::vfs::split_extension(name).1;
    (!ext.is_empty()).then(|| ext.to_lowercase().into())
}
