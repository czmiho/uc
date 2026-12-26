//! Split a file into parts and put parts together again. The parts are called
//! `name.001`, `name.002`…; `name.crc` next to them keeps the original name,
//! the size and the checksum, as Total Commander does it.

use crate::{JobCtx, transfer::check_name};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::{BufRead, BufReader, Read, Write},
};
use uc_core::{vfs::split_extension, *};
use uc_io::hash::{Algorithm, Hasher};

const MAX_PARTS: u64 = 999;

fn file_name(p: &VfsPath) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// `n` bytes at most, and how many there were.
fn pour(
    ctx: &JobCtx,
    from: &mut dyn Read,
    to: &mut dyn Write,
    mut n: u64,
    hash: &mut Hasher,
) -> VfsResult<u64> {
    let mut buf = vec![0; 256 << 10];
    let mut done = 0;
    while n > 0 {
        let want = n.min(buf.len() as u64) as usize;
        let got = match from.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(got) => got,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                ctx.check()?;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        to.write_all(&buf[..got])?;
        hash.update(&buf[..got]);
        (n, done) = (n - got as u64, done + got as u64);
        ctx.advance(got as u64)?;
    }
    Ok(done)
}

fn at_end(r: &mut impl BufRead) -> VfsResult<bool> {
    loop {
        match r.fill_buf() {
            Ok(b) => return Ok(b.is_empty()),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Existing files are never replaced. After a failure nothing is left behind.
pub fn split(
    ctx: &JobCtx,
    (src, file): (&dyn Vfs, &FileEntry),
    (dst, dir): (&dyn Vfs, &VfsPath),
    part: u64,
) -> VfsResult<()> {
    // Only an estimate for some files in archives and texts from servers.
    let size = src.metadata(&file.path)?.size;
    let known = !src.converts(&file.path);
    let too_many = || {
        let m = "too many parts, choose a larger size";
        VfsError::new(VfsErrorKind::InvalidInput, m).at(&file.path)
    };
    if part == 0 || known && size.div_ceil(part) > MAX_PARTS {
        return Err(too_many());
    }
    ctx.add_total(size.div_ceil(part).max(1), size);
    // Not the label, which may be a path.
    let name = file.name.to_string_lossy();
    let stem = split_extension(&name).0;
    let mut made = Vec::new();
    let r = (|| {
        let mut from = BufReader::with_capacity(256 << 10, src.open_read(&file.path, 0)?);
        let mut hash = Hasher::new(Algorithm::Crc32);
        let mut total = 0;
        for i in 1.. {
            let to = dir.join(format!("{stem}.{i:03}"));
            ctx.set_current(to.to_string());
            total += write_file(dst, &to, CreateOptions::default(), |w| {
                pour(ctx, &mut from, w, part, &mut hash)
            })?;
            let now = dst.symlink_metadata(&to).ok();
            made.push((to, now));
            ctx.file_done();
            // Up to the real end, where servers and archives report errors.
            if at_end(&mut from)? {
                break;
            }
            if i == MAX_PARTS {
                return Err(too_many());
            }
        }
        if known && total != size {
            return Err(VfsError::io("the file changed meanwhile").at(&file.path));
        }
        let to = dir.join(format!("{stem}.crc"));
        let crc = hash.finish().to_uppercase();
        write_file(dst, &to, CreateOptions::default(), |w| {
            Ok(write!(w, "filename={name}\r\nsize={total}\r\ncrc32={crc}\r\n")?)
        })
    })();
    if r.is_err() {
        for (p, as_made) in &made {
            // Somebody may have put another file there.
            let ours =
                |m: &FileMetadata| dst.symlink_metadata(p).is_ok_and(|now| now.is_same_version(m));
            if as_made.as_ref().is_some_and(ours) {
                let _ = dst.remove_file(p);
            }
        }
    }
    r
}

/// What `name.crc` says.
#[derive(Debug, Default, PartialEq)]
struct Label {
    name: Option<String>,
    size: Option<u64>,
    crc: Option<String>,
}

fn read_label(text: &str) -> Label {
    let mut l = Label::default();
    for (k, v) in text.lines().filter_map(|x| x.split_once('=')) {
        let v = v.trim();
        match k.trim().to_lowercase().as_str() {
            // The file may come from anywhere: only a plain name is good.
            "filename" => {
                l.name = Some(v.to_string()).filter(|n| check_name(n).is_ok() && !n.contains('\\'))
            }
            "size" => l.size = v.parse().ok(),
            "crc32" => l.crc = Some(v.to_lowercase()),
            _ => {}
        }
    }
    l
}

pub struct Parts {
    pub files: Vec<FileEntry>,
    /// The original name, when it is known, otherwise the one of the parts.
    pub name: String,
    label: Label,
}

/// The name before the extension, exactly as it is, and the extension.
fn cut(name: &OsStr) -> (&[u8], String) {
    let b = name.as_encoded_bytes();
    match b.iter().rposition(|c| *c == b'.').filter(|i| *i > 0) {
        Some(i) => (&b[..i], String::from_utf8_lossy(&b[i + 1..]).into_owned()),
        None => (b, String::new()),
    }
}

/// Is this the first part?
pub fn is_first(name: &str) -> bool {
    split_extension(name).1 == "001"
}

/// All parts that belong to `first`. A gap is an error, unless the label says
/// that what is before it is everything.
pub fn find_parts(vfs: &dyn Vfs, first: &VfsPath) -> VfsResult<Parts> {
    let (stem, ext) = split_extension(&file_name(first));
    let dir = first.parent().filter(|_| ext == "001").ok_or_else(|| {
        VfsError::new(VfsErrorKind::InvalidInput, "not the first part (name.001)").at(first)
    })?;
    let chosen = first.file_name().unwrap_or_default();
    let base = cut(&chosen).0;
    let fold = |b: &[u8]| std::str::from_utf8(b).ok().map(str::to_lowercase);
    let mut parts = BTreeMap::new();
    let mut label = None;
    let list = vfs.read_dir(&dir)?;
    // Windows does not care about the case, and copies come from there. Two
    // first parts belong to two files, though.
    let similar = |s: &[u8]| fold(s).is_some_and(|s| fold(base) == Some(s));
    let firsts = list.iter().map(|e| cut(&e.name)).filter(|(s, ext)| ext == "001" && similar(s));
    let several = firsts.count() > 1;
    for e in list {
        let (s, ext) = cut(&e.name);
        let exact = s == base;
        if !exact && (several || !similar(s)) {
            continue;
        }
        if ext.eq_ignore_ascii_case("crc") {
            if exact || label.is_none() {
                label = Some(e.path);
            }
        } else if ext.len() == 3
            && let Ok(i @ 1..) = ext.parse::<u64>()
            && (exact || !parts.contains_key(&i))
        {
            parts.insert(i, e.path);
        }
    }
    let mut files = Vec::new();
    while let Some(p) = parts.remove(&(files.len() as u64 + 1)) {
        match vfs.metadata(&p)? {
            m if m.kind == FileKind::File => files.push(FileEntry::new(p, m)),
            _ => break,
        }
    }
    let mut text = Vec::new();
    if let Some(p) = label {
        vfs.open_read(&p, 0)?.take(64 << 10).read_to_end(&mut text)?;
    }
    let label = read_label(&String::from_utf8_lossy(&text));
    let size: u64 = files.iter().map(|f| f.meta.size).sum();
    if files.is_empty() || !parts.is_empty() && label.size != Some(size) {
        let m = format!("part {:03} is missing", files.len() + 1);
        return Err(VfsError::new(VfsErrorKind::NotFound, m).at(first));
    }
    Ok(Parts { files, name: label.name.clone().unwrap_or(stem), label })
}

/// Put the parts together as a new file. A wrong size or checksum is an error,
/// and no file is left then.
pub fn combine(
    ctx: &JobCtx,
    src: &dyn Vfs,
    parts: &Parts,
    (dst, to): (&dyn Vfs, &VfsPath),
) -> VfsResult<()> {
    let size = parts.files.iter().map(|f| f.meta.size).sum();
    ctx.add_total(parts.files.len() as u64, size);
    if parts.label.size.is_some_and(|s| s != size) {
        return Err(VfsError::io("some parts are missing or incomplete").at(to));
    }
    let options = CreateOptions { size_hint: Some(size), ..Default::default() };
    write_file(dst, to, options, |w| {
        let mut hash = Hasher::new(Algorithm::Crc32);
        for f in &parts.files {
            ctx.set_current(f.path.to_string());
            let n = pour(ctx, &mut *src.open_read(&f.path, 0)?, w, u64::MAX, &mut hash)?;
            if n != f.meta.size && !src.converts(&f.path) {
                return Err(VfsError::io("the file changed meanwhile").at(&f.path));
            }
            ctx.file_done();
        }
        if parts.label.crc.as_ref().is_some_and(|c| *c != hash.finish().to_lowercase()) {
            return Err(VfsError::io("the checksum does not match, a part is damaged").at(to));
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uc_io::LocalVfs;

    #[test]
    fn there_and_back() {
        let d = tempfile::tempdir().unwrap();
        let at = |n: &str| VfsPath::local(d.path().join(n));
        let ctx = JobCtx::detached(|_| crate::Answer::Cancel);
        let entry = |n: &str| FileEntry::new(at(n), LocalVfs.metadata(&at(n)).unwrap());
        for size in [0usize, 10, 25] {
            let data: Vec<u8> = (0..size as u8).collect();
            fs::write(d.path().join("a.bin"), &data).unwrap();
            split(&ctx, (&LocalVfs, &entry("a.bin")), (&LocalVfs, &at("")), 10).unwrap();
            assert_eq!(d.path().join("a.003").exists(), size == 25);
            // Never over existing files, and these stay as they are.
            assert!(split(&ctx, (&LocalVfs, &entry("a.bin")), (&LocalVfs, &at("")), 10).is_err());
            let parts = find_parts(&LocalVfs, &at("a.001")).unwrap();
            assert_eq!(parts.name, "a.bin");
            combine(&ctx, &LocalVfs, &parts, (&LocalVfs, &at("b"))).unwrap();
            assert_eq!(fs::read(d.path().join("b")).unwrap(), data);
            if size == 25 {
                fs::remove_file(d.path().join("b")).unwrap();
                fs::write(d.path().join("a.002"), [7; 10]).unwrap();
                let parts = find_parts(&LocalVfs, &at("a.001")).unwrap();
                assert!(combine(&ctx, &LocalVfs, &parts, (&LocalVfs, &at("b"))).is_err());
                assert!(!d.path().join("b").exists());
            }
            for f in fs::read_dir(d.path()).unwrap() {
                fs::remove_file(f.unwrap().path()).unwrap();
            }
        }
        // From a list with files of many directories.
        fs::write(d.path().join("a.bin"), [1; 5]).unwrap();
        fs::create_dir(d.path().join("to")).unwrap();
        let e = FileEntry { label: Some("sub/a.bin".into()), ..entry("a.bin") };
        split(&ctx, (&LocalVfs, &e), (&LocalVfs, &at("to")), 10).unwrap();
        assert!(d.path().join("to/a.001").exists());
        fs::remove_dir_all(d.path().join("to")).unwrap();
        fs::remove_file(d.path().join("a.bin")).unwrap();
        fs::write(d.path().join("big"), [0; 1000]).unwrap();
        assert!(split(&ctx, (&LocalVfs, &entry("big")), (&LocalVfs, &at("")), 1).is_err());
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_missing_or_changed_part_is_found_without_a_label() {
        let d = tempfile::tempdir().unwrap();
        let at = |n: &str| VfsPath::local(d.path().join(n));
        let ctx = JobCtx::detached(|_| crate::Answer::Cancel);
        let put = |n: &str, data: &str| fs::write(d.path().join(n), data).unwrap();
        for n in ["a.001", "a.002", "a.003"] {
            put(n, "0123456789");
        }
        let parts = find_parts(&LocalVfs, &at("a.001")).unwrap();
        for changed in ["01234", "0123456789abc"] {
            put("a.002", changed);
            combine(&ctx, &LocalVfs, &parts, (&LocalVfs, &at("whole"))).unwrap_err();
            assert_eq!(fs::read_dir(d.path()).unwrap().count(), 3);
        }
        fs::remove_file(d.path().join("a.002")).unwrap();
        let e = find_parts(&LocalVfs, &at("a.001")).err().unwrap();
        assert_eq!(e.kind, VfsErrorKind::NotFound);
        assert!(e.message.contains("002"), "{e}");
    }

    /// `a.001` and `A.001` are parts of two files.
    #[cfg(target_os = "linux")]
    #[test]
    fn parts_of_two_files_are_not_mixed() {
        let d = tempfile::tempdir().unwrap();
        for (n, data) in [("a.001", "1"), ("a.002", "2"), ("A.001", "x"), ("A.002", "y")] {
            fs::write(d.path().join(n), data).unwrap();
        }
        fs::write(d.path().join("A.003"), "z").unwrap();
        let count =
            |n: &str| find_parts(&LocalVfs, &VfsPath::local(d.path().join(n))).unwrap().files.len();
        assert_eq!((count("a.001"), count("A.001")), (2, 3));
    }

    /// Servers tell about an error where the end should be.
    #[test]
    fn an_error_after_the_last_byte_leaves_no_parts() {
        struct Fails;
        impl Read for Fails {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(VfsError::io("the end is missing").into())
            }
        }
        struct Server;
        impl Vfs for Server {
            fn id(&self) -> String {
                "server".into()
            }
            fn capabilities(&self) -> uc_core::VfsCapabilities {
                LocalVfs.capabilities()
            }
            fn root(&self) -> VfsPath {
                LocalVfs.root()
            }
            fn read_dir(&self, p: &VfsPath) -> VfsResult<Vec<FileEntry>> {
                LocalVfs.read_dir(p)
            }
            fn symlink_metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
                LocalVfs.symlink_metadata(p)
            }
            fn open_read(&self, p: &VfsPath, at: u64) -> VfsResult<Box<dyn Read + Send>> {
                Ok(Box::new(LocalVfs.open_read(p, at)?.chain(Fails)))
            }
        }
        let d = tempfile::tempdir().unwrap();
        let at = |n: &str| VfsPath::local(d.path().join(n));
        fs::write(d.path().join("a"), [1; 20]).unwrap();
        let e = FileEntry::new(at("a"), LocalVfs.metadata(&at("a")).unwrap());
        let ctx = JobCtx::detached(|_| crate::Answer::Cancel);
        split(&ctx, (&Server, &e), (&LocalVfs, &at("")), 10).unwrap_err();
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn labels_from_elsewhere() {
        let l = read_label("filename=x y.iso\r\nsize=12\r\ncrc32=00AB\r\n");
        assert_eq!(
            (l.name.as_deref(), l.size, l.crc.as_deref()),
            (Some("x y.iso"), Some(12), Some("00ab"))
        );
        for bad in ["../x", "/etc/x", "..\\x", ""] {
            assert_eq!(read_label(&format!("filename={bad}")).name, None);
        }
    }

    /// A server that does not identify files and is used by others, too.
    struct Shared {
        /// Asking about the first part fails.
        silent: bool,
    }

    impl Vfs for Shared {
        fn id(&self) -> String {
            "shared".into()
        }
        fn capabilities(&self) -> uc_core::VfsCapabilities {
            uc_core::VfsCapabilities { atomic_create: false, ..LocalVfs.capabilities() }
        }
        fn root(&self) -> VfsPath {
            LocalVfs.root()
        }
        fn read_dir(&self, p: &VfsPath) -> VfsResult<Vec<FileEntry>> {
            LocalVfs.read_dir(p)
        }
        fn symlink_metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
            let m = LocalVfs.symlink_metadata(p)?;
            if self.silent && p.file_name().is_some_and(|n| n == "a.001") {
                return Err(VfsError::io("no answer"));
            }
            Ok(FileMetadata { id: None, ..m })
        }
        fn open_read(&self, p: &VfsPath, at: u64) -> VfsResult<Box<dyn Read + Send>> {
            LocalVfs.open_read(p, at)
        }
        fn create(
            &self,
            p: &VfsPath,
            o: CreateOptions,
        ) -> VfsResult<Box<dyn uc_core::vfs::VfsWrite>> {
            let w = LocalVfs.create(p, o)?;
            let dir = p.parent().unwrap();
            if LocalVfs.exists(&dir.join("a.001"))? {
                for n in ["a.001", "a.002"] {
                    fs::write(dir.join(n).as_local().unwrap(), "foreign")?;
                }
            }
            Ok(w)
        }
        fn rename(&self, a: &VfsPath, b: &VfsPath, overwrite: bool) -> VfsResult<()> {
            LocalVfs.rename(a, b, overwrite)
        }
        fn remove_file(&self, p: &VfsPath) -> VfsResult<()> {
            LocalVfs.remove_file(p)
        }
    }

    /// After an error only the parts go away that are surely ours.
    #[test]
    fn foreign_files_in_place_of_parts_stay() {
        for silent in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let at = |n: &str| VfsPath::local(d.path().join(n));
            fs::write(d.path().join("a.bin"), [1; 25]).unwrap();
            let e = FileEntry::new(at("a.bin"), LocalVfs.metadata(&at("a.bin")).unwrap());
            let ctx = JobCtx::detached(|_| crate::Answer::Cancel);
            let v = Shared { silent };
            assert!(split(&ctx, (&LocalVfs, &e), (&v, &at("")), 10).is_err());
            for n in ["a.001", "a.002"] {
                assert_eq!(fs::read(d.path().join(n)).unwrap(), b"foreign", "{silent} {n}");
            }
            assert_eq!(fs::read(d.path().join("a.bin")).unwrap(), [1; 25]);
            assert_eq!(fs::read_dir(d.path()).unwrap().count(), 3);
        }
    }
}
