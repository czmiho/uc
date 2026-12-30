//! Archives as directories.
//!
//! [`ArchiveVfs`] shows the contents of an archive as a read-only file system,
//! so copying out of it, viewing and searching need no special code. [`pack`]
//! creates archives and [`update_zip`] changes an existing ZIP.

mod codec;
mod names;
mod pack;
mod parts;
mod plugins;
mod source;
mod spool;
mod sync;
mod tree;
mod vfs;

pub use codec::Codec;
pub use names::OemCodepage;
pub use pack::{Changes, Originals, PackOptions, change, pack, update_zip};
pub use plugins::{set_plugins, try_plugin};
pub use sync::{Archives, sync};
pub use vfs::{ArchiveOptions, ArchiveVfs, test};

/// Kind of container, or a single compressed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    SevenZ,
    Rar,
    Tar(Option<Codec>),
    /// One compressed file, e.g. `notes.txt.gz`.
    Single(Codec),
    /// Read by a plugin of Total Commander.
    Plugin,
}

impl ArchiveKind {
    /// By name. Enter uses this, so documents that merely happen to be ZIP
    /// files (`.docx`, `.jar`) still open in their application.
    pub fn from_name(name: &str) -> Option<Self> {
        // The first of several parts.
        let name = parts::whole_name(name).unwrap_or(name);
        let n = name.to_ascii_lowercase();
        let has = |s: &str| n.len() > s.len() && n.ends_with(s);
        for (suffix, codec) in [
            (".tar", None),
            (".tar.gz", Some(Codec::Gzip)),
            (".tgz", Some(Codec::Gzip)),
            (".tar.bz2", Some(Codec::Bzip2)),
            (".tbz2", Some(Codec::Bzip2)),
            (".tbz", Some(Codec::Bzip2)),
            (".tar.xz", Some(Codec::Xz)),
            (".txz", Some(Codec::Xz)),
            (".tar.zst", Some(Codec::Zstd)),
            (".tzst", Some(Codec::Zstd)),
        ] {
            if has(suffix) {
                return Some(Self::Tar(codec));
            }
        }
        for (suffix, kind) in [
            (".zip", Self::Zip),
            (".7z", Self::SevenZ),
            (".rar", Self::Rar),
            (".gz", Self::Single(Codec::Gzip)),
            (".bz2", Self::Single(Codec::Bzip2)),
            (".xz", Self::Single(Codec::Xz)),
            (".zst", Self::Single(Codec::Zstd)),
        ] {
            if has(suffix) {
                return Some(kind);
            }
        }
        crate::plugins::by_name(name).map(|_| Self::Plugin)
    }

    /// By the first bytes. A compressed tar reports as `Single`; only
    /// decompression can tell the two apart.
    pub fn from_magic(head: &[u8]) -> Option<Self> {
        let is = |m: &[u8]| head.starts_with(m);
        if is(b"PK\x03\x04") || is(b"PK\x05\x06") || is(b"PK\x07\x08") {
            Some(Self::Zip)
        } else if is(b"7z\xBC\xAF\x27\x1C") {
            Some(Self::SevenZ)
        } else if is(b"Rar!\x1a\x07") || is(b"RE~^") {
            Some(Self::Rar)
        } else if let Some(c) = Codec::from_magic(head) {
            Some(Self::Single(c))
        } else if codec::is_tar(head) {
            Some(Self::Tar(None))
        } else {
            None
        }
    }
}
