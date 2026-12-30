//! Archives in several files: `x.7z.001`, `x.7z.002`…, and ZIP cut into `x.z01`,
//! `x.z02`… and `x.zip`. Also archives behind a program that unpacks them.

use crate::source::{Check, Source};
use std::io::{self, Read, Seek, SeekFrom};
use uc_core::{VfsError, VfsPath, VfsRef, VfsResult};

const MAX_PARTS: usize = 999;

/// The name without its `.001`.
pub fn whole_name(name: &str) -> Option<&str> {
    name.strip_suffix(".001").filter(|n| !n.is_empty())
}

/// `x.zip.007`
pub fn part_path(archive: &VfsPath, n: usize) -> Option<VfsPath> {
    let mut name = archive.file_name()?;
    name.push(format!(".{n:03}"));
    Some(archive.parent()?.join(name))
}

/// Several files read as one.
#[derive(Clone)]
struct Joined {
    parts: Vec<(Source, u64)>,
    len: u64,
    pos: u64,
}

impl Read for Joined {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let mut at = self.pos;
        for (part, len) in &mut self.parts {
            if at < *len {
                part.seek(SeekFrom::Start(at))?;
                let max = (*len - at).min(b.len() as u64) as usize;
                let n = part.read(&mut b[..max])?;
                self.pos += n as u64;
                return Ok(n);
            }
            at -= *len;
        }
        Ok(0)
    }
}

impl Seek for Joined {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        let to = match p {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
        };
        self.pos = to.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

fn join(parts: Vec<Source>) -> Source {
    let parts: Vec<_> = parts.into_iter().map(|p| (p.clone(), p.len)).collect();
    let len = parts.iter().map(|p| p.1).sum();
    let all = Joined { parts, len, pos: 0 };
    Source::from_reader(move || Ok(Box::new(all.clone())), len)
}

/// All parts of `x.7z.001`, as one file, and how many there are.
pub fn numbered(
    vfs: &VfsRef,
    first: &VfsPath,
    temp: &std::path::Path,
    check: Check,
) -> VfsResult<(Source, usize)> {
    let mut parts = vec![Source::open(vfs, first, temp, check)?];
    let name = first.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if let Some(whole) = whole_name(&name).and_then(|n| Some(first.parent()?.join(n))) {
        while parts.len() < MAX_PARTS
            && let Some(p) = part_path(&whole, parts.len() + 1)
            && vfs.exists(&p)?
        {
            parts.push(Source::open(vfs, &p, temp, check)?);
        }
    }
    let n = parts.len();
    Ok(if n == 1 { (parts.remove(0), 1) } else { (join(parts), n) })
}

fn u16_at(b: &[u8], at: usize) -> usize {
    b.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize)
}
fn u32_at(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().expect("four bytes")) as u64)
}

/// The end of the central directory: 22 bytes and a comment.
fn end_of_zip(s: &mut Source) -> io::Result<Option<(u64, Vec<u8>)>> {
    let from = s.len.saturating_sub(22 + 0xffff);
    s.seek(SeekFrom::Start(from))?;
    let mut b = Vec::new();
    s.read_to_end(&mut b)?;
    let at = (0..b.len().saturating_sub(21)).rev().find(|i| b[*i..].starts_with(b"PK\x05\x06"));
    Ok(at.map(|i| (from + i as u64, b[i..].to_vec())))
}

/// A ZIP that says it is the last of several disks. The places in it are told
/// by disk, so its directory is written anew for one long file.
pub fn cut_zip(
    vfs: &VfsRef,
    path: &VfsPath,
    last: &mut Source,
    temp: &std::path::Path,
    check: Check,
) -> VfsResult<Option<(Source, usize)>> {
    let Some((_, end)) = end_of_zip(last)? else { return Ok(None) };
    let disks = u16_at(&end, 4);
    if disks == 0 || disks >= MAX_PARTS {
        return Ok(None);
    }
    let unsupported = || VfsError::unsupported("a divided ZIP of this size");
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let stem = name.get(..name.len().saturating_sub(4)).unwrap_or(&name);
    let dir = path.parent().unwrap_or_else(|| vfs.root());
    let mut parts = Vec::new();
    for n in 1..=disks {
        let small = dir.join(format!("{stem}.z{n:02}"));
        let p = if vfs.exists(&small)? { small } else { dir.join(format!("{stem}.Z{n:02}")) };
        if !vfs.exists(&p)? {
            return Err(VfsError::io(format!("part {n} of the archive is missing")).at(&p));
        }
        parts.push(Source::open(vfs, &p, temp, check)?);
    }
    parts.push(last.clone());
    let starts: Vec<u64> = parts
        .iter()
        .scan(0, |at, p| {
            let start = *at;
            *at += p.len;
            Some(start)
        })
        .collect();
    let mut all = join(parts);
    let place = |disk: usize, at: u64| starts.get(disk).map(|s| s + at).ok_or_else(unsupported);
    let (size, at) = (u32_at(&end, 12), u32_at(&end, 16));
    if size == u32::MAX as u64 || at == u32::MAX as u64 || u16_at(&end, 10) == 0xffff {
        return Err(unsupported());
    }
    let at = place(u16_at(&end, 6), at)?;
    let mut list = Vec::new();
    all.seek(SeekFrom::Start(at))?;
    (&mut all).take(size).read_to_end(&mut list)?;
    let mut i = 0;
    while list[i..].starts_with(b"PK\x01\x02") && list.len() >= i + 46 {
        let start = place(u16_at(&list, i + 34), u32_at(&list, i + 42))?;
        let start = u32::try_from(start).ok().filter(|s| *s != u32::MAX).ok_or_else(unsupported)?;
        list[i + 34..i + 36].fill(0);
        list[i + 42..i + 46].copy_from_slice(&start.to_le_bytes());
        i += 46 + u16_at(&list, i + 28) + u16_at(&list, i + 30) + u16_at(&list, i + 32);
        if i > list.len() {
            return Err(VfsError::io("the archive is damaged").at(path));
        }
    }
    let mut end = end;
    let new = u32::try_from(at).map_err(|_| unsupported())?;
    end[4..8].fill(0);
    end.copy_within(10..12, 8);
    end[16..20].copy_from_slice(&new.to_le_bytes());
    list.extend(end);
    let mut data = all.clone();
    data.len = at;
    Ok(Some((join(vec![data, Source::from_bytes(list)]), disks + 1)))
}

/// Archives begin after the program that unpacks them. All places that look
/// like that.
pub fn behind_program(s: &Source) -> io::Result<Vec<Source>> {
    let mut b = Vec::new();
    s.clone().take(4 << 20).read_to_end(&mut b)?;
    let at = (1..b.len()).filter(|i| {
        b[*i..].starts_with(b"7z\xBC\xAF\x27\x1C\0") || b[*i..].starts_with(b"Rar!\x1a\x07")
    });
    Ok(at.take(8).map(|i| from(s, i as u64)).collect())
}

/// What is behind that many bytes.
fn from(s: &Source, start: u64) -> Source {
    struct Behind(Source, u64);
    impl Read for Behind {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.0.read(b)
        }
    }
    impl Seek for Behind {
        fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
            let to = match p {
                SeekFrom::Start(n) => self.0.seek(SeekFrom::Start(n + self.1))?,
                p => self.0.seek(p)?,
            };
            to.checked_sub(self.1).ok_or(io::ErrorKind::InvalidInput.into())
        }
    }
    let whole = s.clone();
    let open = move || {
        let mut b = Behind(whole.clone(), start);
        b.rewind()?;
        Ok(Box::new(b) as _)
    };
    Source::from_reader(open, s.len - start)
}
