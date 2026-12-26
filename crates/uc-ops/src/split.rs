//! Split a file into parts and put parts together again. The parts are called
//! `name.001`, `name.002`…; `name.crc` next to them keeps the original name,
//! the size and the checksum, as Total Commander does it.

use crate::{JobCtx, transfer::check_name};
use std::io::{Read, Write};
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
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        to.write_all(&buf[..got])?;
        hash.update(&buf[..got]);
        (n, done) = (n - got as u64, done + got as u64);
        ctx.advance(got as u64)?;
    }
    Ok(done)
}

/// Existing files are never replaced. After a failure nothing is left behind.
pub fn split(
    ctx: &JobCtx,
    (src, file): (&dyn Vfs, &FileEntry),
    (dst, dir): (&dyn Vfs, &VfsPath),
    part: u64,
) -> VfsResult<()> {
    let size = src.metadata(&file.path)?.size;
    if part == 0 || size.div_ceil(part) > MAX_PARTS {
        let m = "too many parts, choose a larger size";
        return Err(VfsError::new(VfsErrorKind::InvalidInput, m).at(&file.path));
    }
    ctx.add_total(size.div_ceil(part).max(1), size);
    // Not the label, which may be a path.
    let name = file.name.to_string_lossy();
    let stem = split_extension(&name).0;
    let mut made = Vec::new();
    let r = (|| {
        let mut from = src.open_read(&file.path, 0)?;
        let mut hash = Hasher::new(Algorithm::Crc32);
        let mut total = 0;
        for i in 1..=size.div_ceil(part).max(1) {
            let to = dir.join(format!("{stem}.{i:03}"));
            ctx.set_current(to.to_string());
            total += write_file(dst, &to, CreateOptions::default(), |w| {
                pour(ctx, &mut *from, w, part, &mut hash)
            })?;
            made.push(to);
            ctx.file_done();
        }
        if total != size {
            return Err(VfsError::io("the file changed meanwhile").at(&file.path));
        }
        let to = dir.join(format!("{stem}.crc"));
        let crc = hash.finish().to_uppercase();
        write_file(dst, &to, CreateOptions::default(), |w| {
            Ok(write!(w, "filename={name}\r\nsize={size}\r\ncrc32={crc}\r\n")?)
        })
    })();
    if r.is_err() {
        made.iter().for_each(|p| drop(dst.remove_file(p)));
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

/// Is this the first part?
pub fn is_first(name: &str) -> bool {
    split_extension(name).1 == "001"
}

/// All parts that belong to `first`.
pub fn find_parts(vfs: &dyn Vfs, first: &VfsPath) -> VfsResult<Parts> {
    let (stem, ext) = split_extension(&file_name(first));
    let dir = first.parent().filter(|_| ext == "001").ok_or_else(|| {
        VfsError::new(VfsErrorKind::InvalidInput, "not the first part (name.001)").at(first)
    })?;
    let mut files = Vec::new();
    for i in 1..=MAX_PARTS {
        let p = dir.join(format!("{stem}.{i:03}"));
        match vfs.metadata(&p) {
            Ok(m) if m.kind == FileKind::File => files.push(FileEntry::new(p, m)),
            Ok(_) => break,
            Err(e) if e.kind == VfsErrorKind::NotFound => break,
            Err(e) => return Err(e),
        }
    }
    let mut text = Vec::new();
    let label = dir.join(format!("{stem}.crc"));
    if let Ok(r) = vfs.open_read(&label, 0) {
        r.take(64 << 10).read_to_end(&mut text)?;
    }
    let label = read_label(&String::from_utf8_lossy(&text));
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
            pour(ctx, &mut *src.open_read(&f.path, 0)?, w, u64::MAX, &mut hash)?;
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
}
