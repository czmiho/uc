//! Programs that a file can be opened with.

use std::{io, path::Path};

#[cfg(all(unix, not(target_os = "macos")))]
#[path = "programs/freedesktop.rs"]
mod os;
#[cfg(target_os = "macos")]
#[path = "programs/macos.rs"]
mod os;
#[cfg(windows)]
#[path = "programs/windows.rs"]
mod os;

#[derive(Debug, Clone)]
pub struct Program {
    pub name: String,
    start: os::Start,
}

impl Program {
    /// `terminal` is the one from the settings.
    pub fn open(&self, file: &Path, terminal: &str) -> io::Result<()> {
        os::open(&self.start, file, terminal)
    }
}

/// The usual one first. Reads many small files. Windows shows a dialog of its
/// own instead, see [`choose`].
pub fn for_file(file: &Path) -> Vec<Program> {
    os::for_file(file)
}

/// Told what went wrong later, when the call itself returns at once.
pub type Report = Box<dyn FnOnce(io::Error) + Send>;

/// The dialog of the system, where there is one.
pub fn choose(file: &Path, failed: Report) -> Option<io::Result<()>> {
    os::choose(file, failed)
}
