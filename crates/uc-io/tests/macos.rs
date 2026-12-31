//! What only macOS keeps with a file.
#![cfg(target_os = "macos")]

use std::{
    fs,
    io::Write,
    os::macos::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};
use uc_core::{Vfs, VfsErrorKind, VfsPath, config::IoConfig};
use uc_io::{
    CopyOptions, LocalVfs, Strategy, VolumeKind, copy_file,
    volumes::{eject, volumes},
};

const HIDDEN: u32 = 0x8000;
const LOCKED: u32 = 2;

fn run(program: &str, args: &[&str], file: &Path) -> String {
    let o = Command::new(program).args(args).arg(file).output().unwrap();
    assert!(o.status.success(), "{program}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn options(clone: bool, security: bool) -> CopyOptions {
    let io = IoConfig { use_clone: clone, ..IoConfig::default() };
    CopyOptions { io, security, ..CopyOptions::default() }
}

fn copy(a: &Path, b: &Path, o: &CopyOptions) -> Strategy {
    let r = copy_file(a, b, o, &|_| Ok(())).unwrap();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    r.strategy
}

fn meta(p: &Path) -> uc_core::FileMetadata {
    LocalVfs.symlink_metadata(&VfsPath::local(p)).unwrap()
}

#[test]
fn without_tags_the_mark_of_the_internet_stays() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    fs::write(&src, b"data").unwrap();
    fs::write(src.join("..namedfork/rsrc"), b"fork").unwrap();
    run("xattr", &["-w", "com.apple.metadata:_kMDItemUserTags", "Red"], &src);
    run("xattr", &["-w", "com.apple.quarantine", "0081;00000000;Test;"], &src);
    for clone in [true, false] {
        let dst = d.path().join(format!("dst-{clone}"));
        let mut o = options(clone, false);
        o.io.copy_extended = false;
        assert_eq!(copy(&src, &dst, &o) == Strategy::Clone, clone);
        let left = run("xattr", &[], &dst);
        assert!(!left.contains("Tags") && left.contains("com.apple.quarantine"), "{left}");
        assert_eq!(fs::read(dst.join("..namedfork/rsrc")).unwrap(), b"fork");
    }
}

#[test]
fn flags_tags_and_lists_are_copied() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    fs::write(&src, b"data").unwrap();
    // Larger than any other system would allow.
    let fork = vec![7u8; 300 << 10];
    fs::write(src.join("..namedfork/rsrc"), &fork).unwrap();
    run("xattr", &["-w", "com.apple.metadata:_kMDItemUserTags", "Red"], &src);
    run("chmod", &["+a", "everyone deny delete"], &src);
    fs::set_permissions(&src, std::os::unix::fs::PermissionsExt::from_mode(0o440)).unwrap();
    LocalVfs.set_attributes(&VfsPath::local(&src), HIDDEN | LOCKED, 0).unwrap();
    assert!(meta(&src).hidden);

    for clone in [true, false] {
        for security in [false, true] {
            let dst = d.path().join(format!("dst-{clone}-{security}"));
            let s = copy(&src, &dst, &options(clone, security));
            assert_eq!(s == Strategy::Clone, clone);
            assert_eq!(fs::read(dst.join("..namedfork/rsrc")).unwrap(), fork);
            assert!(run("xattr", &[], &dst).contains("_kMDItemUserTags"));
            let m = fs::metadata(&dst).unwrap();
            assert_eq!(m.st_flags() & (HIDDEN | LOCKED), HIDDEN | LOCKED);
            assert_eq!(m.st_mode() & 0o777, 0o440);
            assert_eq!(run("ls", &["-le"], &dst).contains("deny delete"), security);

            // Locked: the error says so.
            let p = VfsPath::local(&dst);
            let e = LocalVfs.remove_file(&p).unwrap_err();
            assert_eq!(e.kind, VfsErrorKind::PermissionDenied);
            assert!(e.message.contains("locked"), "{e}");
            LocalVfs.set_attributes(&p, 0, LOCKED).unwrap();
            assert!(!e.message.contains("Privacy"));
        }
    }
    LocalVfs.set_attributes(&VfsPath::local(&src), 0, LOCKED).unwrap();
}

/// Who may do what with a file survives its replacement.
#[test]
fn a_replaced_file_keeps_its_list() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a"), d.path().join("b"));
    fs::write(&a, "new").unwrap();
    fs::write(&b, "old").unwrap();
    run("chmod", &["+a", "everyone deny execute"], &b);
    copy(&a, &b, &CopyOptions { overwrite: true, ..options(true, false) });
    assert_eq!(fs::read(&b).unwrap(), b"new");
    assert!(run("ls", &["-le"], &b).contains("deny execute"));
}

#[test]
fn packages_and_ordinary_directories() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("photos.2026");
    fs::create_dir(&dir).unwrap();
    assert!(!uc_io::is_package(&dir) && !uc_io::is_package(d.path()));
    assert!(uc_io::is_package(Path::new("/System/Applications/Calculator.app")));
}

/// A mounted disk image that may be written to and ejected:
/// `UC_DISK=/Volumes/UCTEST`.
#[test]
#[ignore]
fn another_disk() {
    let disk = PathBuf::from(std::env::var_os("UC_DISK").expect("UC_DISK"));
    let find = || volumes().into_iter().find(|v| v.path == disk);
    let v = find().expect("the disk is not in the list");
    eprintln!("{v:?}");
    assert!(v.kind == VolumeKind::Removable && v.can_eject() && v.space.is_some());

    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    let mut f = fs::File::create(&src).unwrap();
    (0..20u8).for_each(|i| f.write_all(&vec![i; 1 << 20]).unwrap());
    drop(f);
    run("xattr", &["-w", "uc", "tag"], &src);
    let dst = disk.join("žluťoučký kůň.bin");
    let s = copy(&src, &dst, &options(true, false));
    eprintln!("{s:?}");
    assert!(s != Strategy::Clone && fs::read(&src).unwrap() == fs::read(&dst).unwrap());
    assert!(run("xattr", &[], &dst).contains("uc"));

    let p = VfsPath::local(&dst);
    assert!(LocalVfs.has_trash(&p));
    LocalVfs.trash(&p).unwrap();
    assert!(!dst.exists());
    // It went to the trash of this disk, not to that of the user.
    // The directory cannot be listed, but whoever knows the name gets in.
    let mine = disk.join(".Trashes").join(meta(&src).owner.unwrap().0.to_string());
    assert!(mine.join(dst.file_name().unwrap()).exists());
    eject(&v).unwrap();
    assert!(find().is_none());
}
