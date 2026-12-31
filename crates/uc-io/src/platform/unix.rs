//! Shared by Linux and macOS.

use rustix::fs::{self as rfs, CWD, OFlags, RenameFlags};
use std::{
    ffi::OsStr,
    fs::{File, Metadata, OpenOptions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
};
use uc_core::{Accounts, FileId, FileKind, FileMetadata, SpaceInfo, VfsResult};

pub fn convert(m: &Metadata, path: &Path) -> FileMetadata {
    let t = m.file_type();
    let kind = if t.is_dir() {
        FileKind::Dir
    } else if t.is_symlink() {
        FileKind::Symlink { to_dir: std::fs::metadata(path).is_ok_and(|m| m.is_dir()) }
    } else if t.is_fifo() {
        FileKind::Fifo
    } else if t.is_socket() {
        FileKind::Socket
    } else if t.is_block_device() {
        FileKind::BlockDevice
    } else if t.is_char_device() {
        FileKind::CharDevice
    } else {
        FileKind::File
    };
    let born = m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let born = born.map_or(0, |d| d.as_nanos() as u64);
    let name_hides = path.file_name().is_some_and(|n| n.as_bytes().starts_with(b"."));
    FileMetadata {
        kind,
        size: if t.is_dir() { 0 } else { m.len() },
        allocated: Some(m.blocks() * 512),
        modified: m.modified().ok(),
        accessed: m.accessed().ok(),
        mode: Some(m.mode() & 0o7777),
        owner: Some((m.uid(), m.gid())),
        attributes: super::flags(m),
        readonly: m.mode() & 0o222 == 0,
        hidden: name_hides || super::is_hidden(m),
        id: Some(FileId { dev: m.dev(), ino: m.ino(), born }),
        nlink: m.nlink(),
        unknown: false,
    }
}

pub use convert as convert_listed;

/// Atomic rename that never replaces the target.
pub fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    match rfs::renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        // File system without the flag (NFS, some FUSE).
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS | rustix::io::Errno::NOTSUP) => {
            rename_by_link(from, to)
        }
        Err(e) => Err(e.into()),
    }
}

/// A second name can be made only where there is none yet. Directories, and
/// file systems without hard links, are left with a check before the rename.
fn rename_by_link(from: &Path, to: &Path) -> io::Result<()> {
    if to.symlink_metadata().is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    if !from.symlink_metadata()?.is_dir() {
        match std::fs::hard_link(from, to) {
            Ok(()) => {
                return std::fs::remove_file(from).inspect_err(|_| {
                    let _ = std::fs::remove_file(to);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) => {}
        }
    }
    std::fs::rename(from, to)
}

#[cfg(test)]
#[test]
fn exclusive_without_the_flag() {
    let d = tempfile::tempdir().unwrap();
    let p = |n: &str| d.path().join(n);
    std::fs::write(p("a"), "a").unwrap();
    std::fs::write(p("b"), "b").unwrap();
    std::fs::create_dir(p("dir")).unwrap();
    assert_eq!(rename_by_link(&p("a"), &p("b")).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    rename_by_link(&p("a"), &p("c")).unwrap();
    rename_by_link(&p("dir"), &p("dir2")).unwrap();
    assert_eq!(std::fs::read_to_string(p("c")).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(p("b")).unwrap(), "b");
    assert!(!p("a").exists() && p("dir2").is_dir());
}

pub fn rename_replace(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}

pub fn space(path: &Path) -> io::Result<SpaceInfo> {
    let s = rfs::statvfs(path)?;
    Ok(SpaceInfo { total: s.f_blocks * s.f_frsize, free: s.f_bavail * s.f_frsize })
}

pub fn allocated(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt as _;
    Ok(std::fs::symlink_metadata(path)?.blocks() * 512)
}

/// `NONBLOCK`: if the file was swapped for a FIFO since it was listed, open
/// returns instead of waiting for a writer.
pub(super) fn open_plain(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NONBLOCK | OFlags::NOCTTY).bits() as i32)
        .open(path)
}

/// Open flag: a link is an error instead of a way to another file.
pub const NO_FOLLOW: i32 = OFlags::NOFOLLOW.bits() as i32;

pub(super) fn create_plain(path: &Path) -> io::Result<File> {
    // Private until the final permissions are applied.
    OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(path)
}

pub fn data_segments(f: &File, size: u64) -> Option<Vec<(u64, u64)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < size {
        let start = match rfs::seek(f, rfs::SeekFrom::Data(pos)) {
            Ok(s) => s,
            Err(rustix::io::Errno::NXIO) => break,
            Err(_) => return None,
        };
        let end = rfs::seek(f, rfs::SeekFrom::Hole(start)).ok()?.min(size);
        if end <= start {
            break;
        }
        out.push((start, end - start));
        pos = end;
    }
    rfs::seek(f, rfs::SeekFrom::Start(0)).ok()?;
    Some(out)
}

/// Extended attributes; on Linux these include POSIX ACLs, on macOS Finder
/// tags, resource forks and quarantine flags. Failures become warnings.
/// Extended attributes are short, there is nothing to cancel.
pub fn copy_attributes(
    src: &Path,
    dst: &Path,
    extended: bool,
    warnings: &mut Vec<String>,
    _: &dyn Fn() -> VfsResult<()>,
) -> VfsResult<bool> {
    super::copy_extended(src, dst, extended, warnings);
    Ok(true)
}

/// Permission bits for a copy: setuid/setgid survive only when the copy has
/// the same owner, otherwise it would run with someone else's identity.
pub fn copy_mode(src: &Metadata, dst: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let same = std::fs::symlink_metadata(dst)?.uid() == src.uid();
    let mode = src.mode() & if same { 0o7777 } else { 0o1777 };
    std::fs::set_permissions(dst, std::fs::Permissions::from_mode(mode))?;
    super::copy_flags(src, dst)
}

/// What cannot be kept is left out, never the other way round.
pub fn keep_access(old: &Path, new: &Path) {
    let Ok(m) = std::fs::metadata(old) else { return };
    let _ = set_owner(new, Some(m.uid()), Some(m.gid()));
    let _ = set_owner(new, None, Some(m.gid()));
    super::copy_extended(old, new, true, &mut Vec::new());
    let same = std::fs::metadata(new).is_ok_and(|n| n.gid() == m.gid());
    let _ = set_mode(new, m.mode() & if same { 0o777 } else { 0o707 });
}

pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

pub fn set_owner(path: &Path, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
    std::os::unix::fs::lchown(path, uid, gid)
}

pub fn accounts() -> io::Result<Accounts> {
    let (users, groups) = super::account_lists()?;
    let me = rustix::process::geteuid().as_raw();
    let only_groups = if me == 0 {
        None
    } else {
        let mut all: Vec<u32> =
            rustix::process::getgroups()?.into_iter().map(|g| g.as_raw()).collect();
        all.push(rustix::process::getegid().as_raw());
        Some(all)
    };
    Ok(Accounts { users, groups, only_groups, me: Some(me) })
}

pub fn symlink(target: &OsStr, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// See `finish`.
pub fn copy_security(_: &Path, _: &Path, _: &mut Vec<String>) {}

pub fn access_list(_: &Path) -> io::Result<crate::security::AccessList> {
    Err(io::ErrorKind::Unsupported.into())
}
pub fn reset_access(_: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn copy_link(src: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(src)?, dst)
}

/// Every file may have holes.
pub fn make_sparse(_: &File) -> io::Result<()> {
    Ok(())
}

pub fn times(m: &Metadata) -> io::Result<std::fs::FileTimes> {
    Ok(std::fs::FileTimes::new().set_accessed(m.accessed()?).set_modified(m.modified()?))
}

pub use std::fs::{remove_dir, remove_file};
