use std::fs;
use uc_core::*;
use uc_io::LocalVfs;

fn p(d: &tempfile::TempDir, n: &str) -> VfsPath {
    VfsPath::local(d.path()).join(n)
}

#[test]
fn rename_never_overwrites_silently() {
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("a"), "a").unwrap();
    fs::write(d.path().join("b"), "b").unwrap();
    let e = LocalVfs.rename(&p(&d, "a"), &p(&d, "b"), false).unwrap_err();
    assert_eq!(e.kind, VfsErrorKind::AlreadyExists);
    assert_eq!(fs::read(d.path().join("b")).unwrap(), b"b");
    LocalVfs.rename(&p(&d, "a"), &p(&d, "A"), false).unwrap();
    LocalVfs.rename(&p(&d, "A"), &p(&d, "b"), true).unwrap();
    assert_eq!(fs::read(d.path().join("b")).unwrap(), b"a");
}

#[test]
fn create_is_exclusive_and_resumes() {
    let d = tempfile::tempdir().unwrap();
    let f = p(&d, "f");
    let write = |o: CreateOptions, s: &[u8]| -> VfsResult<()> {
        let mut w = LocalVfs.create(&f, o)?;
        w.write_all(s)?;
        w.finish()
    };
    write(CreateOptions::default(), b"hello").unwrap();
    assert_eq!(
        write(CreateOptions::default(), b"x").unwrap_err().kind,
        VfsErrorKind::AlreadyExists
    );
    write(CreateOptions { append_at: Some(3), ..Default::default() }, b"p!").unwrap();
    assert_eq!(fs::read(d.path().join("f")).unwrap(), b"help!");
}

#[cfg(unix)]
#[test]
fn odd_entries_are_listed() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let d = tempfile::tempdir().unwrap();
    fs::create_dir(d.path().join("dir")).unwrap();
    symlink("nowhere", d.path().join("dangling")).unwrap();
    symlink("dir", d.path().join("todir")).unwrap();
    symlink("loop2", d.path().join("loop1")).unwrap();
    symlink("loop1", d.path().join("loop2")).unwrap();
    let raw = std::ffi::OsStr::from_bytes(b"bad\xff");
    let has_raw = fs::write(d.path().join(raw), "x").is_ok(); // APFS refuses it
    let l = LocalVfs.read_dir(&VfsPath::local(d.path())).unwrap();
    let kind = |n: &str| l.iter().find(|e| e.name == n).unwrap().meta.kind;
    assert_eq!(kind("dangling"), FileKind::Symlink { to_dir: false });
    assert_eq!(kind("todir"), FileKind::Symlink { to_dir: true });
    assert_eq!(kind("loop1"), FileKind::Symlink { to_dir: false });
    if has_raw {
        let e = l.iter().find(|e| e.name == raw).unwrap();
        LocalVfs.remove_file(&e.path).unwrap();
    }
    assert!(LocalVfs.space(&VfsPath::local(d.path())).unwrap().unwrap().total > 0);
}
