//! Platform-independent domain model of Ultimate Commander.
//!
//! Nothing in this crate touches the GUI, and nothing in it is specific to one
//! operating system. Code that must differ per OS lives in `uc-io::platform`.

pub mod accounts;
pub mod config;
pub mod error;
pub mod format;
pub mod keymap;
pub mod mask;
pub mod natural;
pub mod panel;
pub mod path;
pub mod text;
pub mod vfs;
pub mod viewer;

pub use accounts::{Account, Accounts};
pub use error::{VfsError, VfsErrorKind, VfsResult};
pub use path::VfsPath;
pub use vfs::{
    CreateOptions, FileEntry, FileId, FileKind, FileMetadata, ReadSeek, SpaceInfo, Vfs,
    VfsCapabilities, VfsRef, VfsWrite, write_file,
};
