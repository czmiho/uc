//! What only Windows and NTFS have.
#![cfg(windows)]

use std::{
    fs,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::Command,
};
use uc_core::{FileKind, Vfs, VfsPath, config::IoConfig};
use uc_io::{CopyOptions, CopyReport, LocalVfs, Strategy, copy_file, local};

fn copy(a: &Path, b: &Path, io: IoConfig) -> CopyReport {
    let o = CopyOptions { io, overwrite: true, ..CopyOptions::default() };
    let r = copy_file(a, b, &o, &|_| Ok(())).unwrap();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    r
}

fn cmd(args: &[&str]) {
    let o = Command::new("cmd").arg("/c").args(args).output().unwrap();
    assert!(o.status.success(), "{o:?}");
}

#[test]
fn keeps_attributes_streams_and_creation_time() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a.txt"), d.path().join("b.txt"));
    fs::write(&a, "data").unwrap();
    fs::write(d.path().join("a.txt:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    LocalVfs.set_attributes(&VfsPath::local(&a), 7, 0).unwrap();
    copy(&a, &b, IoConfig::default());
    let (m, n) = (fs::metadata(&a).unwrap(), fs::metadata(&b).unwrap());
    assert_eq!(n.file_attributes() & 0x27, 0x27);
    assert_eq!(m.creation_time(), n.creation_time());
    assert_eq!(m.last_write_time(), n.last_write_time());
    let zone = fs::read_to_string(d.path().join("b.txt:Zone.Identifier")).unwrap();
    assert!(zone.ends_with("ZoneId=3\r\n"));
    // Once more over the read-only copy, then away with it.
    copy(&a, &b, IoConfig::default());
    LocalVfs.remove_file(&VfsPath::local(&b)).unwrap();
}

#[test]
fn holes_stay_holes() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a"), d.path().join("b"));
    let mut data = vec![0u8; 32 << 20];
    data[(20 << 20) + 5] = 9;
    fs::write(&a, "").unwrap();
    cmd(&["fsutil", "sparse", "setflag", a.to_str().unwrap()]);
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut f = fs::OpenOptions::new().write(true).open(&a).unwrap();
        f.set_len(data.len() as u64).unwrap();
        f.seek(SeekFrom::Start((20 << 20) + 5)).unwrap();
        f.write_all(&[9]).unwrap();
    }
    for verify in [false, true] {
        let io = IoConfig { verify_after_copy: verify, ..IoConfig::default() };
        assert_eq!(copy(&a, &b, io).strategy, Strategy::Sparse);
        assert!(fs::read(&b).unwrap() == data);
        assert!(LocalVfs.allocated(&VfsPath::local(&b)).unwrap() < 1 << 20);
    }
}

#[test]
fn large_files_go_past_the_cache() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a"), d.path().join("b"));
    // Whole blocks, one byte more, one less, and an odd size.
    for size in [4 << 20, (4 << 20) + 1, (4 << 20) - 1, 5_000_001] {
        let data: Vec<u8> = (0..size).map(|i| (i * 7 + i / 4096) as u8).collect();
        fs::write(&a, &data).unwrap();
        for verify in [false, true] {
            let io = IoConfig {
                direct_io_threshold: 1,
                verify_after_copy: verify,
                ..IoConfig::default()
            };
            let r = copy(&a, &b, io);
            assert_eq!((r.strategy, r.bytes), (Strategy::Direct, size as u64));
            assert!(fs::read(&b).unwrap() == data);
        }
    }
}

#[test]
fn junctions_stay_junctions() {
    let d = tempfile::tempdir().unwrap();
    let (dir, a, b) = (d.path().join("dir"), d.path().join("a"), d.path().join("b"));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("f"), "x").unwrap();
    cmd(&["mklink", "/J", a.to_str().unwrap(), dir.to_str().unwrap()]);
    let (va, vb) = (VfsPath::local(&a), VfsPath::local(&b));
    assert!(LocalVfs.symlink_metadata(&va).unwrap().kind.is_symlink());
    local::copy_link(&a, &b).unwrap();
    assert_eq!(LocalVfs.symlink_metadata(&vb).unwrap().kind, FileKind::Symlink { to_dir: true });
    assert_eq!(fs::read_link(&a).unwrap(), fs::read_link(&b).unwrap());
    assert_eq!(fs::read(b.join("f")).unwrap(), b"x");
    LocalVfs.remove_file(&vb).unwrap();
    assert!(!b.exists() && dir.join("f").exists());
}

#[test]
fn odd_names_do_not_hit_their_neighbours() {
    let d = tempfile::tempdir().unwrap();
    let dir = VfsPath::local(d.path());
    for name in ["name", "name.", "name ", "nul", "com1.txt"] {
        let p = dir.join(name);
        std::io::Write::write_all(
            &mut LocalVfs.create(&p, Default::default()).unwrap(),
            name.as_bytes(),
        )
        .unwrap();
    }
    let list = LocalVfs.read_dir(&dir).unwrap();
    assert_eq!(list.len(), 5);
    for e in list {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut LocalVfs.open_read(&e.path, 0).unwrap(), &mut s)
            .unwrap();
        assert_eq!(s, e.name.to_string_lossy());
    }
    assert!(LocalVfs.trash(&dir.join("name.")).is_err());
    LocalVfs.remove_file(&dir.join("name.")).unwrap();
    assert!(LocalVfs.exists(&dir.join("name")).unwrap());
    assert!(!LocalVfs.exists(&dir.join("name.")).unwrap());
    for name in ["name ", "nul", "com1.txt"] {
        LocalVfs.remove_file(&dir.join(name)).unwrap();
    }
}

#[test]
fn says_who_is_in_the_way() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a");
    fs::write(&p, "x").unwrap();
    let _mine = fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
    let me = format!("({})", std::process::id());
    let e = LocalVfs.remove_file(&VfsPath::local(&p)).unwrap_err().to_string();
    assert!(e.contains(&me), "{e}");
    let o = CopyOptions::default();
    let e = copy_file(&p, &d.path().join("b"), &o, &|_| Ok(())).unwrap_err().to_string();
    assert!(e.contains(&me), "{e}");
}
