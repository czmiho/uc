use std::io::{Seek, SeekFrom, Write};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};
use uc_core::{FileMetadata, Vfs, VfsError, VfsErrorKind, VfsPath, config::IoConfig};
#[cfg(unix)]
use uc_io::Strategy;
use uc_io::{CopyOptions, LocalVfs, copy_file};

fn data(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 + i / 251) as u8).collect()
}

fn opts(clone: bool, threshold: u64, verify: bool) -> CopyOptions {
    CopyOptions {
        io: IoConfig {
            direct_io_threshold: threshold,
            buffer_size: 64 * 1024,
            verify_after_copy: verify,
            use_clone: clone,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Real disk (target dir) and, on Linux, tmpfs.
fn dirs() -> Vec<tempfile::TempDir> {
    let mut v = vec![tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()];
    if Path::new("/dev/shm").is_dir() {
        v.extend(tempfile::tempdir_in("/dev/shm"));
    }
    v
}

fn only(dir: &Path, names: &[&str]) {
    let mut n: Vec<_> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    n.sort();
    assert_eq!(n, names, "leftover files");
}

#[test]
fn every_strategy_copies_exactly() {
    for d in dirs() {
        let src = d.path().join("src");
        for size in [0, 1, 4095, 4096, 4097, 65535, 65536, 65537, 300_001, 1 << 20] {
            fs::write(&src, data(size)).unwrap();
            for (clone, threshold, verify) in [
                (true, u64::MAX, false),
                (false, u64::MAX, false),
                (false, u64::MAX, true),
                (false, 1, false),
                (false, 1, true),
            ] {
                let dst = d.path().join("dst");
                let seen = AtomicU64::new(0);
                let r = copy_file(&src, &dst, &opts(clone, threshold, verify), &|n| {
                    seen.fetch_add(n, Ordering::Relaxed);
                    Ok(())
                })
                .unwrap();
                assert!(fs::read(&dst).unwrap() == data(size), "{size} {r:?}");
                // Without it, everything could quietly fall back to the slowest
                // way. A real disk can do both; other systems have own tests.
                #[cfg(target_os = "linux")]
                if size > 0 && !d.path().starts_with("/dev/shm") {
                    let want = match (threshold, verify) {
                        (1, _) => Some(Strategy::Direct),
                        (_, true) => Some(Strategy::Buffered),
                        // Nothing else keeps the two files apart.
                        _ if !clone => Some(Strategy::Buffered),
                        _ => None,
                    };
                    assert!(want.is_none_or(|w| w == r.strategy), "{size} {r:?}");
                }
                assert_eq!(seen.into_inner(), size as u64);
                assert_eq!(
                    fs::metadata(&src).unwrap().modified().unwrap(),
                    fs::metadata(&dst).unwrap().modified().unwrap()
                );
                fs::remove_file(&dst).unwrap();
            }
        }
        only(d.path(), &["src"]);
    }
}

#[test]
fn cancel_and_errors_leave_the_target_alone() {
    for d in dirs() {
        let (src, dst) = (d.path().join("src"), d.path().join("dst"));
        fs::write(&src, data(1 << 20)).unwrap();
        fs::write(&dst, b"precious").unwrap();
        for threshold in [1, u64::MAX] {
            let mut o = opts(false, threshold, false);
            let e = copy_file(&src, &dst, &o, &|_| Ok(())).unwrap_err();
            assert_eq!(e.kind, VfsErrorKind::AlreadyExists);
            o.overwrite = true;
            let n = AtomicU64::new(0);
            let e = copy_file(&src, &dst, &o, &|b| {
                if n.fetch_add(b, Ordering::Relaxed) > 200_000 {
                    return Err(VfsError::cancelled());
                }
                Ok(())
            })
            .unwrap_err();
            assert!(e.is_cancelled());
            assert_eq!(fs::read(&dst).unwrap(), b"precious");
            only(d.path(), &["dst", "src"]);
        }
        copy_file(
            &src,
            &dst,
            &CopyOptions { overwrite: true, ..opts(true, 1, false) },
            &|_| Ok(()),
        )
        .unwrap();
        assert!(fs::read(&dst).unwrap() == data(1 << 20));
    }
}

/// The disk says that all is well, but it is not.
#[test]
fn a_damaged_copy_is_found_out() {
    for d in dirs() {
        let (src, dst) = (d.path().join("src"), d.path().join("dst"));
        fs::write(&src, data(5000)).unwrap();
        fs::write(&dst, b"precious").unwrap();
        let hurt = AtomicU64::new(0);
        let o = CopyOptions { overwrite: true, ..opts(false, u64::MAX, true) };
        let e = copy_file(&src, &dst, &o, &|n| {
            if n > 0 && hurt.fetch_add(1, Ordering::Relaxed) == 0 {
                let mut files = fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().path());
                let part = files.find(|p| *p != src && *p != dst).unwrap();
                let mut f = fs::File::options().write(true).open(part).unwrap();
                f.seek(SeekFrom::Start(100)).unwrap();
                f.write_all(&[!data(5000)[100]]).unwrap();
            }
            Ok(())
        })
        .unwrap_err();
        assert!(e.message.contains("verification"), "{e}");
        assert!(fs::read(&src).unwrap() == data(5000));
        assert_eq!(fs::read(&dst).unwrap(), b"precious");
        only(d.path(), &["dst", "src"]);
    }
}

#[test]
fn same_file_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a"), d.path().join("b"));
    fs::write(&a, b"x").unwrap();
    fs::hard_link(&a, &b).unwrap();
    let o = CopyOptions { overwrite: true, ..Default::default() };
    for t in [&a, &b] {
        assert_eq!(copy_file(&a, t, &o, &|_| Ok(())).unwrap_err().kind, VfsErrorKind::InvalidInput);
    }
    assert_eq!(fs::read(&a).unwrap(), b"x");
}

#[cfg(unix)]
#[test]
fn sparse_files_stay_sparse() {
    use std::os::unix::fs::MetadataExt;
    for d in dirs() {
        let (src, dst) = (d.path().join("src"), d.path().join("dst"));
        let mut f = fs::File::create(&src).unwrap();
        f.write_all(b"head").unwrap();
        f.seek(SeekFrom::Start(20 << 20)).unwrap();
        f.write_all(b"middle").unwrap();
        f.set_len(50 << 20).unwrap();
        drop(f);
        for verify in [false, true] {
            let seen = AtomicU64::new(0);
            let r = copy_file(&src, &dst, &opts(false, 1, verify), &|n| {
                seen.fetch_add(n, Ordering::Relaxed);
                Ok(())
            })
            .unwrap();
            assert_eq!(r.strategy, Strategy::Sparse);
            assert_eq!(seen.into_inner(), 50 << 20);
            let m = fs::metadata(&dst).unwrap();
            assert_eq!(m.len(), 50 << 20);
            assert!(m.blocks() * 512 < 1 << 20);
            assert!(fs::read(&src).unwrap() == fs::read(&dst).unwrap());
            fs::remove_file(&dst).unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn attributes_and_special_files() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (src, dst) = (d.path().join("src"), d.path().join("dst"));
    fs::write(&src, b"x").unwrap();
    let name = if cfg!(target_os = "macos") { "uc" } else { "user.uc" };
    rustix::fs::setxattr(&src, name, b"tag", rustix::fs::XattrFlags::empty()).unwrap();
    fs::set_permissions(&src, fs::Permissions::from_mode(0o440)).unwrap();
    for clone in [true, false] {
        let r = copy_file(&src, &dst, &opts(clone, u64::MAX, false), &|_| Ok(())).unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let mut buf = [0; 16];
        let n = rustix::fs::getxattr(&dst, name, &mut buf[..]).unwrap();
        assert_eq!(&buf[..n], b"tag");
        assert_eq!(fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o440);
        fs::remove_file(&dst).unwrap();

        let mut o = opts(clone, u64::MAX, false);
        o.io.copy_extended = false;
        let r = copy_file(&src, &dst, &o, &|_| Ok(())).unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(rustix::fs::getxattr(&dst, name, &mut buf[..]).is_err());
        fs::remove_file(&dst).unwrap();
    }
    assert_eq!(
        copy_file(Path::new("/dev/null"), &dst, &opts(true, 1, false), &|_| Ok(()))
            .unwrap_err()
            .kind,
        VfsErrorKind::Unsupported
    );
}

#[cfg(unix)]
#[test]
fn fifo_never_blocks() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("pipe");
    uc_io::local::make_fifo(&p, 0o600).unwrap();
    let e = copy_file(&p, &d.path().join("x"), &CopyOptions::default(), &|_| Ok(())).unwrap_err();
    assert_eq!(e.kind, VfsErrorKind::Unsupported);
    use uc_core::Vfs;
    assert!(uc_io::LocalVfs.open_read(&uc_core::VfsPath::local(&p), 0).is_err());
}

#[test]
fn longest_file_name_works() {
    let d = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = d.path().join("s");
    fs::write(&src, b"x").unwrap();
    let dst = d.path().join("n".repeat(255));
    copy_file(&src, &dst, &CopyOptions::default(), &|_| Ok(())).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), b"x");
    // The other calls of the system must take such a name as well.
    use uc_core::{Vfs, VfsPath};
    let v = uc_io::LocalVfs;
    let to = d.path().join("m".repeat(255));
    v.rename(&VfsPath::local(&dst), &VfsPath::local(&to), false).unwrap();
    assert!(v.symlink_metadata(&VfsPath::local(&to)).unwrap().id.is_some());
    assert!(v.allocated(&VfsPath::local(&to)).is_some());
}

/// To a disk that knows neither streams nor files with holes, such as a USB
/// stick with exFAT: `UC_SIMPLE_DISK=G:/`.
#[cfg(windows)]
#[test]
fn to_a_simple_disk() {
    use std::io::{Seek, SeekFrom, Write};
    let Some(disk) = std::env::var_os("UC_SIMPLE_DISK") else { return };
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir_in(disk).unwrap());
    let (src, dst) = (from.path().join("a"), to.path().join("a"));
    let mut f = fs::File::create(&src).unwrap();
    let ok = std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(&src).status();
    assert!(ok.unwrap().success());
    f.seek(SeekFrom::Start(20 << 20)).unwrap();
    f.write_all(b"end").unwrap();
    drop(f);
    // `join` would take it for a file on drive A.
    fs::write(format!("{}:note", src.display()), "more").unwrap();
    for verify in [false, true] {
        let r = copy_file(&src, &dst, &opts(true, 1 << 20, verify), &|_| Ok(())).unwrap();
        assert!(fs::read(&src).unwrap() == fs::read(&dst).unwrap());
        // It is said, but a move is still possible.
        assert!(!r.keep_source && r.warnings.len() == 1, "{:?}", r.warnings);
        fs::remove_file(&dst).unwrap();
    }
    only(to.path(), &[]);
}

/// Neither the end of a copy nor an error may take a file that somebody has put
/// in the place of the unfinished one.
#[cfg(unix)]
#[test]
fn a_foreign_file_in_place_of_the_unfinished_copy_stays() {
    for d in dirs() {
        for fail in [false, true] {
            let (src, dst) = (d.path().join("src"), d.path().join("dst"));
            fs::write(&src, data(3 << 20)).unwrap();
            fs::write(&dst, b"precious").unwrap();
            let once = AtomicU64::new(0);
            let o = CopyOptions { overwrite: true, ..opts(false, u64::MAX, true) };
            copy_file(&src, &dst, &o, &|n| {
                if n == 0 || once.fetch_add(1, Ordering::Relaxed) > 0 {
                    return Ok(());
                }
                let mut files = fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().path());
                let part = files.find(|p| *p != src && *p != dst).unwrap();
                fs::rename(&part, d.path().join("away")).unwrap();
                fs::write(part, "foreign").unwrap();
                if fail { Err(VfsError::cancelled()) } else { Ok(()) }
            })
            .unwrap_err();
            assert_eq!(fs::read(&dst).unwrap(), b"precious");
            let left = |e: fs::DirEntry| fs::read(e.path()).unwrap() == b"foreign";
            assert!(fs::read_dir(d.path()).unwrap().any(|e| left(e.unwrap())), "{fail}");
            for e in fs::read_dir(d.path()).unwrap() {
                fs::remove_file(e.unwrap().path()).unwrap();
            }
        }
    }
}

/// The user has agreed to one version of the file.
#[test]
fn another_version_of_the_source_is_refused() {
    for d in dirs() {
        let (src, dst) = (d.path().join("src"), d.path().join("dst"));
        fs::write(&src, data(5000)).unwrap();
        let seen = LocalVfs.metadata(&VfsPath::local(&src)).unwrap();
        for (clone, threshold) in [(true, u64::MAX), (false, u64::MAX), (false, 1)] {
            let o =
                CopyOptions { only_version: Some(seen.clone()), ..opts(clone, threshold, false) };
            copy_file(&src, &dst, &o, &|_| Ok(())).unwrap();
            fs::remove_file(&dst).unwrap();
            let changed = FileMetadata { size: 4999, ..seen.clone() };
            let o = CopyOptions { only_version: Some(changed), ..o };
            assert!(copy_file(&src, &dst, &o, &|_| Ok(())).is_err());
            only(d.path(), &["src"]);
        }
    }
}
