//! Local file system: [`LocalVfs`], the copy engine, checksums and volumes.
//!
//! The logic is shared by all systems. `platform` offers one set of functions
//! with an implementation per OS; an accelerator that a system lacks reports
//! "not available" and the caller falls back to plain reads and writes.

pub mod aligned;
pub mod copy;
pub mod hash;
pub mod icons;
pub mod launch;
pub mod local;
mod platform;
#[cfg(unix)]
pub mod root;
pub mod security;
pub mod volumes;

/// Dialogs that Windows brings along.
#[cfg(windows)]
pub mod shell {
    pub use crate::platform::{log_in, map_drive, share_of, show_properties};
}

pub use copy::{CopyOptions, CopyReport, Strategy, copy_file};
pub use local::LocalVfs;
pub use platform::{allow_more_files, is_package, keep_less_memory};
pub use volumes::{Volume, VolumeKind};
