//! What NTFS and ReFS know beyond names and data: further streams, holes,
//! links to directories, compression and shared blocks.

use super::{FILE_ATTRIBUTE_SPARSE_FILE, check, control, last_error, wide};
use std::{
    ffi::{OsStr, OsString},
    fs::{File, Metadata, OpenOptions},
    io::{self, Read, Write},
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt, symlink_dir, symlink_file},
        io::AsRawHandle,
    },
    path::Path,
    ptr::null_mut,
};
use uc_core::VfsResult;
use windows_sys::Win32::{
    Foundation::{ERROR_HANDLE_EOF, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        EncryptFileW, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_ENCRYPTED, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard,
        GetVolumeInformationByHandleW, WIN32_FIND_STREAM_DATA,
    },
    System::{
        IO::DeviceIoControl,
        Ioctl::{
            DUPLICATE_EXTENTS_DATA, FILE_ALLOCATED_RANGE_BUFFER, FILE_SET_SPARSE_BUFFER,
            FSCTL_DUPLICATE_EXTENTS_TO_FILE, FSCTL_GET_INTEGRITY_INFORMATION,
            FSCTL_GET_INTEGRITY_INFORMATION_BUFFER, FSCTL_GET_REPARSE_POINT,
            FSCTL_QUERY_ALLOCATED_RANGES, FSCTL_SET_COMPRESSION, FSCTL_SET_INTEGRITY_INFORMATION,
            FSCTL_SET_INTEGRITY_INFORMATION_BUFFER, FSCTL_SET_REPARSE_POINT, FSCTL_SET_SPARSE,
        },
        SystemServices::{
            FILE_NAMED_STREAMS, FILE_SUPPORTS_BLOCK_REFCOUNTING, IO_REPARSE_TAG_MOUNT_POINT,
        },
    },
};

pub fn data_segments(f: &File, size: u64) -> Option<Vec<(u64, u64)>> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    let mut pos = 0;
    while pos < size {
        let ask =
            FILE_ALLOCATED_RANGE_BUFFER { FileOffset: pos as i64, Length: (size - pos) as i64 };
        let mut ranges = [FILE_ALLOCATED_RANGE_BUFFER::default(); 256];
        // More of them than fit is reported as an error, with the first ones filled in.
        let mut n = 0;
        // SAFETY: the types belong to this code and the buffers are valid.
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle() as _,
                FSCTL_QUERY_ALLOCATED_RANGES,
                (&raw const ask).cast(),
                size_of_val(&ask) as u32,
                ranges.as_mut_ptr().cast(),
                size_of_val(&ranges) as u32,
                &mut n,
                null_mut(),
            )
        };
        const MORE: i32 = 234;
        if ok == 0 && last_error().raw_os_error() != Some(MORE) {
            return None;
        }
        let n = n as usize / size_of::<FILE_ALLOCATED_RANGE_BUFFER>();
        for r in &ranges[..n] {
            let (start, end) = (r.FileOffset as u64, (r.FileOffset + r.Length) as u64);
            out.push((start, end.min(size) - start));
            pos = end;
        }
        if ok != 0 || n == 0 {
            break;
        }
    }
    Some(out)
}

pub fn make_sparse(f: &File) -> io::Result<()> {
    let on = FILE_SET_SPARSE_BUFFER { SetSparse: true };
    // SAFETY: the type belongs to this code, which writes nothing.
    unsafe { control(f, FSCTL_SET_SPARSE, Some(&on), &mut ()) }.map(drop)
}

/// Serial number and features.
fn volume_of(f: &File) -> io::Result<(u32, u32)> {
    let (mut serial, mut flags) = (0, 0);
    // SAFETY: open handle and valid output pointers.
    check(unsafe {
        GetVolumeInformationByHandleW(
            f.as_raw_handle() as _,
            null_mut(),
            0,
            &mut serial,
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    })?;
    Ok((serial, flags))
}

/// Shares the blocks of the source, on ReFS and so on a Dev Drive.
pub fn try_clone(src: &File, dst: &Path) -> io::Result<(bool, Option<File>)> {
    let Ok((volume, flags)) = volume_of(src) else { return Ok((false, None)) };
    if flags & FILE_SUPPORTS_BLOCK_REFCOUNTING == 0 {
        return Ok((false, None));
    }
    let to = OpenOptions::new().read(true).write(true).create_new(true).open(dst)?;
    if volume_of(&to).is_ok_and(|v| v.0 != volume) {
        return Ok((false, Some(to)));
    }
    if clone_blocks(src, &to).is_ok() {
        return Ok((true, Some(to)));
    }
    // It may have got its size already.
    drop(to);
    std::fs::remove_file(dst)?;
    Ok((false, None))
}

fn clone_blocks(src: &File, dst: &File) -> io::Result<()> {
    let m = src.metadata()?;
    let size = m.len();
    if m.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0 {
        make_sparse(dst)?;
    }
    let mut now = FSCTL_GET_INTEGRITY_INFORMATION_BUFFER::default();
    // Both files must have their checksums the same way.
    // SAFETY: the types belong to these codes.
    unsafe {
        control::<(), _>(src, FSCTL_GET_INTEGRITY_INFORMATION, None, &mut now)?;
        let same = FSCTL_SET_INTEGRITY_INFORMATION_BUFFER {
            ChecksumAlgorithm: now.ChecksumAlgorithm,
            Reserved: 0,
            Flags: now.Flags,
        };
        control(dst, FSCTL_SET_INTEGRITY_INFORMATION, Some(&same), &mut ())?;
    }
    dst.set_len(size)?;
    let cluster = u64::from(now.ClusterSizeInBytes.max(4096));
    let mut pos = 0;
    while pos < size {
        // Whole clusters, also at the end, and less than 4 GiB at once.
        let n = (size - pos).next_multiple_of(cluster).min(1 << 30);
        let part = DUPLICATE_EXTENTS_DATA {
            FileHandle: src.as_raw_handle() as _,
            SourceFileOffset: pos as i64,
            TargetFileOffset: pos as i64,
            ByteCount: n as i64,
        };
        // SAFETY: the type belongs to this code and the handle in it is open.
        unsafe { control(dst, FSCTL_DUPLICATE_EXTENTS_TO_FILE, Some(&part), &mut ()) }?;
        pos += n;
    }
    Ok(())
}

/// Names like `:Zone.Identifier:$DATA`, without that of the data itself.
fn streams(path: &Path) -> io::Result<Vec<OsString>> {
    let mut d = WIN32_FIND_STREAM_DATA::default();
    // SAFETY: valid string and a structure of the kind that was asked for.
    let h = unsafe {
        FindFirstStreamW(wide(path).as_ptr(), FindStreamInfoStandard, (&raw mut d).cast(), 0)
    };
    if h == INVALID_HANDLE_VALUE {
        return match last_error() {
            // A directory without any.
            e if e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) => Ok(Vec::new()),
            // The file system has none.
            e if matches!(e.raw_os_error(), Some(1 | 50 | 87)) => Ok(Vec::new()),
            e => Err(e),
        };
    }
    let mut out = Vec::new();
    let end = loop {
        let n = d.cStreamName.iter().position(|c| *c == 0).unwrap_or(d.cStreamName.len());
        let name = OsString::from_wide(&d.cStreamName[..n]);
        if name != "::$DATA" {
            out.push(name);
        }
        // SAFETY: open search and the same structure.
        if unsafe { FindNextStreamW(h, (&raw mut d).cast()) } == 0 {
            break last_error();
        }
    };
    // SAFETY: closed once.
    unsafe { FindClose(h) };
    match end.raw_os_error() {
        Some(e) if e == ERROR_HANDLE_EOF as i32 => Ok(out),
        _ => Err(end),
    }
}

fn with_stream(path: &Path, stream: &OsStr) -> OsString {
    // Without the prefix, `a:b` would be the file `b` on drive `a`.
    let mut p = std::path::absolute(path).map_or_else(|_| path.into(), |p| p.into_os_string());
    p.push(stream);
    p
}

/// Further streams, compression and encryption. Returns false when data was
/// lost that the target could have kept.
pub fn copy_attributes(
    src: &Path,
    dst: &Path,
    _: bool,
    warnings: &mut Vec<String>,
    check_cancelled: &dyn Fn() -> VfsResult<()>,
) -> VfsResult<bool> {
    let mut whole = true;
    let names = streams(src).unwrap_or_else(|e| {
        warnings.push(format!("alternate data streams not read: {e}"));
        whole = false;
        Vec::new()
    });
    let possible = names.is_empty() || has_streams(dst);
    let mut buf = Vec::new();
    for name in names {
        let shown = name.to_string_lossy();
        let shown = shown.trim_start_matches(':').trim_end_matches(":$DATA");
        let copy = || -> io::Result<()> {
            let mut from = File::open(with_stream(src, &name))?;
            let mut to = File::create(with_stream(dst, &name))?;
            buf.resize(256 << 10, 0);
            loop {
                check_cancelled().map_err(io::Error::from)?;
                let n = from.read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                to.write_all(&buf[..n])?;
            }
        };
        if let Err(e) = { copy }() {
            check_cancelled()?;
            // The mark of a downloaded file: other file systems cannot keep it.
            if shown != "Zone.Identifier" {
                warnings.push(format!("stream {shown} not kept: {e}"));
                whole &= !possible;
            }
        }
    }
    let has = |p: &Path, what| {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & what != 0)
    };
    let missing = |what| has(src, what) && !has(dst, what);
    if missing(FILE_ATTRIBUTE_COMPRESSED) {
        // Other file systems cannot, which harms nobody.
        let _ = set_compression(dst, true);
    }
    // SAFETY: the string is NUL-terminated.
    if missing(FILE_ATTRIBUTE_ENCRYPTED) && unsafe { EncryptFileW(wide(dst).as_ptr()) } == 0 {
        warnings.push(format!("the copy is not encrypted: {}", last_error()));
    }
    Ok(whole)
}

fn has_streams(path: &Path) -> bool {
    let f = OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path);
    f.and_then(|f| volume_of(&f)).is_ok_and(|(_, flags)| flags & FILE_NAMED_STREAMS != 0)
}

pub fn set_compression(path: &Path, on: bool) -> io::Result<()> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    // SAFETY: this code reads a 16 bit number.
    unsafe { control(&f, FSCTL_SET_COMPRESSION, Some(&(on as u16)), &mut ()) }.map(drop)
}

/// Header of a link: tag, length of the rest, reserved.
const HEADER: usize = 8;

/// The same link once more. One to a directory stays one even if it leads
/// nowhere, and a junction stays a junction, for which nobody needs rights.
pub fn copy_link(src: &Path, dst: &Path) -> io::Result<()> {
    let m = std::fs::symlink_metadata(src)?;
    let dir = m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
    if let Some(data) = junction(src)? {
        std::fs::create_dir(dst)?;
        let r = set_reparse_data(dst, &data);
        if r.is_err() {
            let _ = std::fs::remove_dir(dst);
        }
        return r;
    }
    let target = std::fs::read_link(src)?;
    if dir { symlink_dir(target, dst) } else { symlink_file(target, dst) }
}

fn open_link(path: &Path, write: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn junction(path: &Path) -> io::Result<Option<Vec<u32>>> {
    // The largest size there is; aligned for the numbers at its start.
    let mut buf = Box::new([0u32; 4096]);
    // SAFETY: the code writes at most as much as fits.
    let n = unsafe {
        control::<(), _>(&open_link(path, false)?, FSCTL_GET_REPARSE_POINT, None, &mut *buf)
    }? as usize;
    Ok((n > HEADER && buf[0] == IO_REPARSE_TAG_MOUNT_POINT).then(|| buf[..n.div_ceil(4)].to_vec()))
}

fn set_reparse_data(path: &Path, data: &[u32]) -> io::Result<()> {
    let len = HEADER + (data[1] & 0xffff) as usize;
    let mut n = 0;
    // SAFETY: the buffer is as long as its header tells.
    check(unsafe {
        DeviceIoControl(
            open_link(path, true)?.as_raw_handle() as _,
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            len.min(size_of_val(data)) as u32,
            null_mut(),
            0,
            &mut n,
            null_mut(),
        )
    })
}

/// Is it compressed or sparse, so that it may take less room than its size?
pub fn is_thin(m: &Metadata) -> bool {
    m.file_attributes() & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE) != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::allocated;
    use std::io::{Seek, SeekFrom};
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY;

    fn fine() -> VfsResult<()> {
        Ok(())
    }

    #[test]
    fn streams_are_copied() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, "data").unwrap();
        std::fs::write(&b, "data").unwrap();
        std::fs::write(with_stream(&a, OsStr::new(":note")), "more").unwrap();
        let mut w = Vec::new();
        copy_attributes(&a, &b, true, &mut w, &fine).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(std::fs::read(with_stream(&b, OsStr::new(":note"))).unwrap(), b"more");
        assert_eq!(std::fs::read(&b).unwrap(), b"data");
    }

    #[test]
    fn holes_are_found() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s");
        let mut f = File::options().read(true).write(true).create_new(true).open(&p).unwrap();
        make_sparse(&f).unwrap();
        f.set_len(8 << 20).unwrap();
        f.seek(SeekFrom::Start(4 << 20)).unwrap();
        f.write_all(&[1; 65536]).unwrap();
        assert_eq!(data_segments(&f, 8 << 20).unwrap(), [(4 << 20, 65536)]);
        drop(f);
        assert!(allocated(&p).unwrap() < 1 << 20);
    }

    #[test]
    fn compression_can_be_switched() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c");
        std::fs::write(&p, vec![b'x'; 1 << 20]).unwrap();
        set_compression(&p, true).unwrap();
        assert!(allocated(&p).unwrap() < 1 << 19);
        // A copy keeps it.
        let q = d.path().join("copy");
        crate::copy_file(&p, &q, &Default::default(), &|_| Ok(())).unwrap();
        assert!(allocated(&q).unwrap() < 1 << 19);
        set_compression(&p, false).unwrap();
        assert!(allocated(&p).unwrap() >= 1 << 20);
        // Also of a file that nobody may write to.
        let attributes = || std::fs::metadata(&p).unwrap().file_attributes();
        super::super::set_attributes(&p, FILE_ATTRIBUTE_READONLY, 0).unwrap();
        super::super::set_attributes(&p, FILE_ATTRIBUTE_COMPRESSED, 0).unwrap();
        assert!(attributes() & FILE_ATTRIBUTE_READONLY != 0);
        assert!(attributes() & FILE_ATTRIBUTE_COMPRESSED != 0);
        super::super::set_attributes(&p, 0, FILE_ATTRIBUTE_READONLY).unwrap();
    }
}
