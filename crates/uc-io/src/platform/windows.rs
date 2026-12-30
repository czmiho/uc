mod com;
mod locks;
mod menu;
mod ntfs;
mod security;
mod server;
mod shell;
mod volumes;
pub use com::shortcut;
pub use locks::explain;
pub use menu::system_menu;
pub use ntfs::{copy_attributes, copy_link, data_segments, make_sparse, try_clone};
pub use security::{access_list, copy_security, keep_security, reset_access};
pub use server::shares;
pub use shell::{log_in, map_drive, open_with, show_properties};
use volumes::control;
pub use volumes::{VolumeWatcher, describe, eject, has_trash, is_network, list_volumes, share_of};

use std::{
    borrow::Cow,
    ffi::OsStr,
    fs::{File, Metadata, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{FileTimesExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
};
use uc_core::{Accounts, FileId, FileKind, FileMetadata, SpaceInfo};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_COMPRESSED,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SPARSE_FILE, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FLAG_SEQUENTIAL_SCAN, GetCompressedFileSizeW, GetDiskFreeSpaceExW,
    GetFileInformationByHandle, INVALID_FILE_SIZE, MoveFileExW, SetFileAttributesW,
};

/// For system calls. Long paths get the prefix that lifts the limit of 260
/// characters, as the standard library does it.
fn wide(p: &Path) -> Vec<u16> {
    let plain: Vec<u16> = p.as_os_str().encode_wide().collect();
    let full = if plain.len() < 240 { None } else { std::path::absolute(p).ok() };
    let mut out = full.map_or(plain, |f| {
        let f: Vec<u16> = f.as_os_str().encode_wide().collect();
        verbatim(&f)
    });
    out.push(0);
    out
}

fn verbatim(full: &[u16]) -> Vec<u16> {
    let prefixed =
        |prefix: &str, rest: &[u16]| prefix.encode_utf16().chain(rest.iter().copied()).collect();
    let starts = |s: &str| s.encode_utf16().eq(full.iter().copied().take(s.len()));
    if starts(r"\\?\") || starts(r"\\.\") {
        full.to_vec()
    } else if starts(r"\\") {
        prefixed(r"\\?\UNC\", &full[2..])
    } else {
        prefixed(r"\\?\", full)
    }
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(last_error()) } else { Ok(()) }
}

fn file_id(path: &Path) -> Option<(FileId, u64)> {
    let f = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `i` is a valid output buffer.
    check(unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut i) }).ok()?;
    let ino = (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64;
    Some((FileId { dev: i.dwVolumeSerialNumber as u64, ino, born: 0 }, i.nNumberOfLinks as u64))
}

pub fn convert(m: &Metadata, path: &Path) -> FileMetadata {
    let id = file_id(path);
    FileMetadata {
        id: id.map(|i| i.0),
        nlink: id.map_or(1, |i| i.1),
        allocated: ntfs::is_thin(m).then(|| allocated(path).ok()).flatten(),
        ..convert_listed(m, path)
    }
}

/// For listings: the identity would mean opening every single file.
pub fn convert_listed(m: &Metadata, _path: &Path) -> FileMetadata {
    let t = m.file_type();
    let kind = if t.is_symlink() {
        FileKind::Symlink { to_dir: t.is_symlink_dir() }
    } else if t.is_dir() {
        FileKind::Dir
    } else {
        FileKind::File
    };
    FileMetadata {
        kind,
        size: if t.is_dir() { 0 } else { m.len() },
        allocated: None,
        modified: m.modified().ok(),
        accessed: m.accessed().ok(),
        mode: None,
        owner: None,
        attributes: Some(m.file_attributes()),
        readonly: m.permissions().readonly(),
        hidden: m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0,
        id: None,
        nlink: 1,
        unknown: false,
    }
}

/// Without `MOVEFILE_REPLACE_EXISTING` the call fails when the target exists.
pub fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    // SAFETY: both strings are NUL-terminated and outlive the call.
    check(unsafe { MoveFileExW(wide(from).as_ptr(), wide(to).as_ptr(), 0) })
}

pub fn rename_replace(from: &Path, to: &Path) -> io::Result<()> {
    without_readonly(to, || std::fs::rename(from, to))
}

pub fn space(path: &Path) -> io::Result<SpaceInfo> {
    let (mut free, mut total) = (0, 0);
    // SAFETY: valid string and output pointers.
    check(unsafe {
        GetDiskFreeSpaceExW(wide(path).as_ptr(), &mut free, &mut total, std::ptr::null_mut())
    })?;
    Ok(SpaceInfo { total, free })
}

pub fn allocated(path: &Path) -> io::Result<u64> {
    let mut high = 0;
    // SAFETY: valid string and output pointer.
    let low = unsafe { GetCompressedFileSizeW(wide(path).as_ptr(), &mut high) };
    if low == INVALID_FILE_SIZE {
        let e = io::Error::last_os_error();
        // The low half of a real size may look the same.
        if e.raw_os_error() != Some(0) {
            return Err(e);
        }
    }
    Ok(u64::from(high) << 32 | u64::from(low))
}

pub fn kernel_copy(_: &File, _: &File, _: u64, _: usize) -> io::Result<Option<usize>> {
    Ok(None)
}

pub fn open_source(path: &Path, direct: bool) -> io::Result<(File, bool)> {
    let flags = FILE_FLAG_SEQUENTIAL_SCAN | if direct { FILE_FLAG_NO_BUFFERING } else { 0 };
    match OpenOptions::new().read(true).custom_flags(flags).open(path) {
        Ok(f) => Ok((f, direct)),
        Err(_) if direct => open_source(path, false),
        Err(e) => Err(e),
    }
}

pub fn create_dest(path: &Path, direct: bool) -> io::Result<(File, bool)> {
    let flags = if direct { FILE_FLAG_NO_BUFFERING } else { 0 };
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(flags)
        .open(path)?;
    Ok((f, direct))
}

/// The flag is fixed at open time, so the tail goes through a second handle.
pub fn leave_direct(f: File, path: &Path) -> io::Result<File> {
    drop(f);
    OpenOptions::new().read(true).write(true).open(path)
}

pub fn preallocate(f: &File, size: u64) -> io::Result<()> {
    f.set_len(size)
}

pub fn drop_cache(_: &File) {}

/// Read-only, hidden, system, and the wish not to be indexed. A new file still
/// has to be archived.
pub fn copy_mode(src: &Metadata, dst: &Path) -> io::Result<()> {
    const KEPT: u32 = FILE_ATTRIBUTE_READONLY
        | FILE_ATTRIBUTE_HIDDEN
        | FILE_ATTRIBUTE_SYSTEM
        | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
    let archive = if src.is_dir() { 0 } else { FILE_ATTRIBUTE_ARCHIVE };
    let set = src.file_attributes() & KEPT | archive;
    change_attributes(dst, set, KEPT)
}

pub fn times(m: &Metadata) -> io::Result<std::fs::FileTimes> {
    let t = std::fs::FileTimes::new().set_accessed(m.accessed()?).set_modified(m.modified()?);
    Ok(t.set_created(m.created()?))
}

/// Names that the system would change behind our back: `a.` and `a ` lose
/// their end and mean the file `a`, `nul` is a device. With the prefix they
/// are taken as they are.
pub fn native(p: &Path) -> Cow<'_, Path> {
    use std::path::{Component, Prefix};
    let odd = |n: &OsStr| uc_core::path::windows_name_problem(n).is_some();
    let mut names = p.components();
    // `C:a` is a file in the current directory of that drive.
    if !p.has_root()
        || !names.clone().any(|c| matches!(c, Component::Normal(n) if odd(n)))
        || names.clone().any(|c| c == Component::ParentDir)
    {
        return Cow::Borrowed(p);
    }
    let mut out = match names.next() {
        Some(Component::Prefix(d)) => match d.kind() {
            Prefix::Disk(d) => format!(r"\\?\{}:", d as char).into(),
            Prefix::UNC(server, share) => {
                let mut o = std::ffi::OsString::from(r"\\?\UNC\");
                o.extend([server, OsStr::new("\\"), share]);
                o
            }
            _ => return Cow::Borrowed(p),
        },
        _ => return Cow::Borrowed(p),
    };
    for c in names {
        if let Component::Normal(n) = c {
            out.push("\\");
            out.push(n);
        }
    }
    Cow::Owned(out.into())
}

/// Read-only files can be deleted and replaced on every other system, if the
/// directory allows it.
fn without_readonly(p: &Path, f: impl Fn() -> io::Result<()>) -> io::Result<()> {
    match f() {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let Ok(old) = std::fs::symlink_metadata(p).map(|m| m.file_attributes()) else {
                return Err(e);
            };
            if old & FILE_ATTRIBUTE_READONLY == 0 {
                return Err(e);
            }
            put_attributes(p, old & !FILE_ATTRIBUTE_READONLY)?;
            f().inspect_err(|_| drop(put_attributes(p, old)))
        }
        r => r,
    }
}

pub fn remove_file(p: &Path) -> io::Result<()> {
    // Links to directories are removed like directories.
    let dir = |m: Metadata| m.is_symlink() && m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
    if std::fs::symlink_metadata(p).is_ok_and(dir) {
        return remove_dir(p);
    }
    without_readonly(p, || std::fs::remove_file(p))
}

pub fn remove_dir(p: &Path) -> io::Result<()> {
    without_readonly(p, || std::fs::remove_dir(p))
}

/// All of it can be done before.
pub fn finish(_: &Path, _: &Metadata, _: &Path, _: bool, _: &mut Vec<String>) {}

pub fn keep_access(old: &Path, new: &Path) {
    keep_security(old, new, &mut Vec::new());
}

pub fn set_mode(_: &Path, _: u32) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn set_owner(_: &Path, _: Option<u32>, _: Option<u32>) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn accounts() -> io::Result<Accounts> {
    Err(io::ErrorKind::Unsupported.into())
}

fn put_attributes(path: &Path, attributes: u32) -> io::Result<()> {
    // SAFETY: the string is NUL-terminated and outlives the call.
    check(unsafe { SetFileAttributesW(wide(path).as_ptr(), attributes) })
}

fn change_attributes(path: &Path, set: u32, clear: u32) -> io::Result<()> {
    let old = std::fs::symlink_metadata(path)?.file_attributes();
    let new = old & !clear | set;
    if new == old { Ok(()) } else { put_attributes(path, new) }
}

/// Compression is not only a mark, the data has to be written again.
pub fn set_attributes(path: &Path, set: u32, clear: u32) -> io::Result<()> {
    let compress = (set | clear) & FILE_ATTRIBUTE_COMPRESSED != 0;
    if compress {
        // A read-only file cannot be written again.
        let old = std::fs::symlink_metadata(path)?.file_attributes();
        change_attributes(path, 0, FILE_ATTRIBUTE_READONLY)?;
        let r = ntfs::set_compression(path, set & FILE_ATTRIBUTE_COMPRESSED != 0);
        change_attributes(path, old & FILE_ATTRIBUTE_READONLY, 0)?;
        r?;
    }
    let rest = !FILE_ATTRIBUTE_COMPRESSED;
    change_attributes(path, set & rest, clear & rest)
}

pub fn symlink(target: &OsStr, link: &Path) -> io::Result<()> {
    let abs = link.parent().unwrap_or(Path::new("")).join(target);
    if abs.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

pub fn make_fifo(_: &Path, _: u32) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn windows_names(_: &Path) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_names_stay_as_they_are() {
        let n = |p: &str| native(Path::new(p)).to_string_lossy().into_owned();
        assert_eq!(n(r"C:\a\b."), r"\\?\C:\a\b.");
        assert_eq!(n(r"C:/a /nul"), r"\\?\C:\a \nul");
        assert_eq!(n(r"\\s\d\x "), r"\\?\UNC\s\d\x ");
        for p in [r"C:\a\.b", r"C:\a\..\b.", "C:\\", r"a.", "C:a.", r"\\?\C:\a."] {
            assert_eq!(n(p), p);
        }
    }

    #[test]
    fn readonly_is_no_obstacle() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        for p in [&a, &b] {
            std::fs::write(p, "x").unwrap();
            put_attributes(p, FILE_ATTRIBUTE_READONLY).unwrap();
        }
        rename_replace(&a, &b).unwrap();
        remove_file(&b).unwrap();
        assert!(!a.exists() && !b.exists());
    }

    #[test]
    fn long_paths() {
        for (p, want) in [
            (r"C:\a\b", r"\\?\C:\a\b"),
            (r"\\server\share\a", r"\\?\UNC\server\share\a"),
            (r"\\?\C:\a", r"\\?\C:\a"),
        ] {
            let wide: Vec<u16> = p.encode_utf16().collect();
            assert_eq!(String::from_utf16(&verbatim(&wide)).unwrap(), want);
        }
    }
}
