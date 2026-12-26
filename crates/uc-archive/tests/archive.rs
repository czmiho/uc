use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, SystemTime},
};
use uc_archive::*;
use uc_core::*;
use uc_io::LocalVfs;
#[cfg(unix)]
use uc_ops::Question;
use uc_ops::{Answer, JobCtx, Transfer, TransferOptions};

fn local() -> VfsRef {
    Arc::new(LocalVfs)
}
fn ctx() -> JobCtx {
    JobCtx::detached(|q| panic!("unexpected question {q:?}"))
}
fn open(p: &Path, password: Option<&str>) -> VfsResult<ArchiveVfs> {
    let o = ArchiveOptions { password: password.map(Into::into), ..Default::default() };
    ArchiveVfs::open(&local(), &VfsPath::local(p), o, &|| Ok(()))
}
fn read(v: &dyn Vfs, p: &str) -> VfsResult<Vec<u8>> {
    let mut b = Vec::new();
    v.open_read(&VfsPath::posix(p), 0)?.read_to_end(&mut b)?;
    Ok(b)
}
fn entries(dir: &Path) -> Vec<FileEntry> {
    let mut l = local().read_dir(&VfsPath::local(dir)).unwrap();
    l.sort_by(|a, b| a.name.cmp(&b.name));
    l
}

/// Not compressible, different for each seed.
fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn sample(root: &Path) {
    fs::create_dir_all(root.join("dir/inner")).unwrap();
    fs::create_dir_all(root.join("empty dir")).unwrap();
    fs::write(root.join("a.txt"), "hello").unwrap();
    fs::write(root.join("zero"), "").unwrap();
    fs::write(root.join("dir/Příliš žluťoučký.txt"), "kůň\n".repeat(1000)).unwrap();
    fs::write(root.join("dir/inner/big.bin"), noise(5 << 20, 7)).unwrap();
    for i in 0..40 {
        fs::write(root.join(format!("dir/inner/{i:02}.dat")), noise(3000 + i, i as u64)).unwrap();
    }
    let f = fs::File::options().write(true).open(root.join("a.txt")).unwrap();
    f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_001)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o750)).unwrap();
        symlink("dir/inner", root.join("link")).unwrap();
        fs::hard_link(root.join("dir/inner/00.dat"), root.join("dir/inner/hard")).unwrap();
    }
}

/// Relative path -> content; directories and links included.
fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn go(d: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            let n = format!("{prefix}{}", e.file_name().to_string_lossy());
            let t = e.file_type().unwrap();
            if t.is_symlink() {
                let to = fs::read_link(e.path()).unwrap();
                out.insert(n, format!("-> {}", to.display()).into_bytes());
            } else if t.is_dir() {
                out.insert(format!("{n}/"), vec![]);
                go(&e.path(), &format!("{n}/"), out);
            } else {
                out.insert(n, fs::read(e.path()).unwrap());
            }
        }
    }
    let mut m = BTreeMap::new();
    go(root, "", &mut m);
    m
}

fn unpack(a: ArchiveVfs, to: &Path) {
    let a: VfsRef = Arc::new(a);
    let items = a.read_dir(&a.root()).unwrap();
    let t = Transfer {
        src: a,
        items,
        dst: local(),
        dst_dir: VfsPath::local(to),
        rename_to: None,
        keep_structure_from: None,
        remove_source: false,
        options: TransferOptions::default(),
    };
    let c = ctx();
    t.run(&c).unwrap();
    assert_eq!(c.job.log(), Vec::<String>::new());
}

fn pack_dir(root: &Path, archive: &Path, password: Option<&str>) {
    let kind = ArchiveKind::from_name(archive.to_str().unwrap()).unwrap();
    let o = PackOptions { password: password.map(Into::into), level: 3, ..Default::default() };
    let v = local();
    pack(&ctx(), &v, entries(root), &v, &VfsPath::local(archive), kind, &o).unwrap();
}

fn tool(name: &str, args: &[&str], dir: &Path) -> Option<String> {
    let o = Command::new(name).args(args).current_dir(dir).output().ok()?;
    let t = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "{name} {args:?}: {t} {}", String::from_utf8_lossy(&o.stderr));
    Some(t)
}

fn round_trip(ext: &str, password: Option<&str>) {
    let d = tempfile::tempdir().unwrap();
    let (src, out, arc) =
        (d.path().join("src"), d.path().join("out"), d.path().join(format!("x.{ext}")));
    sample(&src);
    fs::create_dir(&out).unwrap();
    pack_dir(&src, &arc, password);
    let left: Vec<_> = fs::read_dir(d.path()).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left.len(), 3, "leftovers: {left:?}");

    let a = open(&arc, password).unwrap();
    assert_eq!(a.is_encrypted(), password.is_some());
    a.check_password().unwrap();
    assert!(test(&ctx(), &a).unwrap().is_empty());
    let m = a.symlink_metadata(&VfsPath::posix("/a.txt")).unwrap();
    assert_eq!(m.size, 5);
    assert_eq!(m.modified, Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_001)));
    if cfg!(unix) {
        assert_eq!(m.mode, Some(0o750));
        let through = read(&a, "/link/01.dat");
        // Links of a 7z are only known after decoding.
        assert!(ext == "7z" || through.unwrap().len() == 3001);
        assert_eq!(a.read_link(&VfsPath::posix("/link")).unwrap(), "dir/inner");
    }
    unpack(a, &out);
    assert_eq!(
        snapshot(&src).keys().collect::<Vec<_>>(),
        snapshot(&out).keys().collect::<Vec<_>>()
    );
    assert!(snapshot(&src) == snapshot(&out));

    // Other programs must agree.
    let arg = format!("-p{}", password.unwrap_or("x"));
    if ext.starts_with("tar") {
        let t = tool("tar", &["tvf", arc.to_str().unwrap()], d.path());
        assert!(t.is_none_or(|t| t.contains("a.txt")));
    } else if !cfg!(target_os = "linux") && ext == "zip" && password.is_some_and(|p| !p.is_ascii())
    {
        // On Windows 7-Zip takes passwords of ZIP in the old code page, which
        // may not have the letter. The old p7zip for macOS changes it as well.
    } else {
        let t = tool("7z", &["t", &arg, arc.to_str().unwrap()], d.path());
        assert!(t.is_none_or(|t| t.contains("Everything is Ok")));
    }
}

#[test]
fn zip() {
    round_trip("zip", None);
}
#[test]
fn zip_encrypted() {
    round_trip("zip", Some("heslo č"));
    round_trip("zip", Some("heslo"));
}
#[test]
fn sevenz() {
    round_trip("7z", None);
}
#[test]
fn sevenz_encrypted() {
    round_trip("7z", Some("heslo č"));
}
#[test]
fn tar_plain_and_gz() {
    round_trip("tar", None);
    round_trip("tar.gz", None);
}
#[test]
fn tar_bz2_and_zst() {
    round_trip("tar.bz2", None);
    round_trip("tar.zst", None);
}
#[test]
fn tar_xz() {
    round_trip("tar.xz", None);
}

#[test]
fn wrong_password() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    sample(&src);
    for ext in ["zip", "7z"] {
        let arc = d.path().join(format!("x.{ext}"));
        pack_dir(&src, &arc, Some("right"));
        for p in [None, Some("wrong")] {
            let e = open(&arc, p).and_then(|a| a.check_password()).unwrap_err();
            assert_eq!(e.kind, VfsErrorKind::Auth, "{ext} {p:?}: {e}");
        }
    }
}

/// Archives made by the usual tools, including a solid 7z with many files.
#[test]
fn foreign_archives() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    sample(&src);
    let want = snapshot(&src);
    let cases: &[(&str, &str, &[&str])] = &[
        ("7z", "s.7z", &["a", "-snl", "-ms=on", "-mx=1", "../s.7z", "."]),
        ("7z", "d.zip", &["a", "-snl", "-mm=Deflate64", "-mx=1", "../d.zip", "."]),
        ("7z", "p.zip", &["a", "-snl", "-mm=PPMd", "-mx=1", "../p.zip", "."]),
        ("zip", "z.zip", &["-qry", "../z.zip", "."]),
        ("tar", "t.tar.xz", &["cJf", "../t.tar.xz", "."]),
        ("tar", "p.tar", &["--format=pax", "-cf", "../p.tar", "."]),
        ("tar", "v7.tar.gz", &["--format=v7", "-czf", "../v7.tar.gz", "."]),
    ];
    for (t, file, args) in cases {
        // There, tar puts names into this old format without their accents.
        if cfg!(windows) && file.starts_with("v7") {
            continue;
        }
        if tool(t, args, &src).is_none() {
            eprintln!("{t} is not installed, {file} not tested");
            continue;
        }
        let out = d.path().join(format!("out-{file}"));
        fs::create_dir(&out).unwrap();
        unpack(open(&d.path().join(file), None).unwrap(), &out);
        let got = snapshot(&out);
        let differs = |n: &&String| got.get(*n) != want.get(*n);
        let names: Vec<_> = got.keys().chain(want.keys()).filter(differs).collect();
        assert!(names.is_empty(), "{file}: {names:?}");
    }
}

#[test]
fn directories_of_the_oldest_tar() {
    let d = tempfile::tempdir().unwrap();
    let mut b = tar::Builder::new(fs::File::create(d.path().join("v7.tar")).unwrap());
    let mut h = tar::Header::new_old();
    h.set_path("empty/").unwrap();
    h.set_entry_type(tar::EntryType::new(0));
    h.set_mode(0o755);
    h.set_size(0);
    h.set_cksum();
    b.append(&h, &[][..]).unwrap();
    b.into_inner().unwrap();
    let a = open(&d.path().join("v7.tar"), None).unwrap();
    let l = a.read_dir(&a.root()).unwrap();
    assert!(matches!(&l[..], [e] if e.name == "empty" && e.meta.is_dir()), "{l:?}");
}

#[test]
fn sparse_tar() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    fs::create_dir(&src).unwrap();
    let f = fs::File::create(src.join("s")).unwrap();
    f.set_len(8 << 20).unwrap();
    use std::io::{Seek, Write};
    (&f).seek(std::io::SeekFrom::Start(5 << 20)).unwrap();
    (&f).write_all(b"middle").unwrap();
    drop(f);
    // Windows and macOS come with another one, which cannot write these.
    if tool("tar", &["--version"], &src).is_none_or(|v| !v.contains("GNU")) {
        return eprintln!("skipped: no GNU tar");
    }
    if tool("tar", &["--format=gnu", "-Scf", "../s.tar", "s"], &src).is_none() {
        return;
    }
    let a = open(&d.path().join("s.tar"), None).unwrap();
    assert!(read(&a, "/s").unwrap() == fs::read(src.join("s")).unwrap());
}

#[test]
fn single_file_and_nested() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("notes.txt"), "text ".repeat(9999)).unwrap();
    for c in Codec::ALL {
        let arc = d.path().join(format!("notes.txt.{}", c.extension()));
        pack_dir(&src, &arc, None);
        let a = open(&arc, None).unwrap();
        assert_eq!(a.kind(), ArchiveKind::Single(c));
        let l = a.read_dir(&a.root()).unwrap();
        assert_eq!(
            (l.len(), l[0].display_name().as_str(), l[0].meta.size),
            (1, "notes.txt", 49995)
        );
        assert_eq!(read(&a, "/notes.txt").unwrap().len(), 49995);
    }
    // A ZIP inside a tar.gz inside a 7z.
    let (one, two) = (d.path().join("one"), d.path().join("two"));
    fs::create_dir_all(&one).unwrap();
    fs::create_dir_all(&two).unwrap();
    pack_dir(&src, &one.join("in.zip"), None);
    pack_dir(&one, &two.join("mid.tar.gz"), None);
    pack_dir(&two, &d.path().join("out.7z"), None);
    let mut v: VfsRef = Arc::new(open(&d.path().join("out.7z"), None).unwrap());
    for n in ["/mid.tar.gz", "/in.zip"] {
        let next = ArchiveVfs::open(&v, &VfsPath::posix(n), ArchiveOptions::default(), &|| Ok(()));
        v = Arc::new(next.unwrap());
    }
    assert_eq!(read(&*v, "/notes.txt").unwrap().len(), 49995);
}

#[cfg(unix)]
#[test]
fn hostile_archive_stays_inside() {
    let d = tempfile::tempdir().unwrap();
    let (out, victim) = (d.path().join("out"), d.path().join("victim"));
    fs::create_dir(&out).unwrap();
    fs::create_dir(&victim).unwrap();
    let mut b = tar::Builder::new(fs::File::create(d.path().join("evil.tar")).unwrap());
    let mut add = |name: &str, kind: tar::EntryType, link: &str, data: &[u8]| {
        let mut h = tar::Header::new_gnu();
        h.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
        h.as_gnu_mut().unwrap().linkname[..link.len()].copy_from_slice(link.as_bytes());
        h.set_entry_type(kind);
        h.set_mode(0o644);
        h.set_size(data.len() as u64);
        h.set_cksum();
        b.append(&h, data).unwrap();
    };
    add("../victim/a", tar::EntryType::Regular, "", b"x");
    add("/abs", tar::EntryType::Regular, "", b"x");
    // First a link out of the directory, then a file "below" it.
    add("esc", tar::EntryType::Symlink, "../victim", b"");
    add("esc/b", tar::EntryType::Regular, "", b"x");
    add("sub/c", tar::EntryType::Regular, "", b"x");
    add("sub", tar::EntryType::Symlink, "../victim", b"");
    b.into_inner().unwrap();
    let a = open(&d.path().join("evil.tar"), None).unwrap();
    assert_eq!(a.warnings().len(), 1);
    unpack(a, &out);
    assert_eq!(fs::read_dir(&victim).unwrap().count(), 0);
    let all: Vec<_> = snapshot(&out).into_keys().collect();
    assert_eq!(all, ["__/", "__/victim/", "__/victim/a", "abs", "esc/", "esc/b", "sub/", "sub/c"]);
}

#[test]
fn rar() {
    use rars::{ArchiveVersion, Builder};
    let d = tempfile::tempdir().unwrap();
    let big = noise(700_000, 3);
    let build = |solid: bool, pw: Option<&str>| {
        let mut b = Builder::new(ArchiveVersion::Rar50).solid(solid).password(pw.map(|p| p.into()));
        let t = rars::Timestamp::from_unix_seconds(1_500_000_001);
        b.add_directory(b"dir".to_vec(), Some(t), Some(0o755)).unwrap();
        b.add_bytes("dir/ž.txt".into(), b"hello ".repeat(500), Some(t), Some(0o640)).unwrap();
        b.add_bytes(b"big".to_vec(), big.clone(), Some(t), None).unwrap();
        b.add_bytes(b"dir/last".to_vec(), b"end".to_vec(), Some(t), None).unwrap();
        b
    };
    let check = |a: ArchiveVfs| {
        // Backwards, against the order of a solid archive.
        assert_eq!(read(&a, "/dir/last").unwrap(), b"end");
        assert!(read(&a, "/big").unwrap() == big);
        assert_eq!(read(&a, "/dir/ž.txt").unwrap().len(), 3000);
        let m = a.symlink_metadata(&VfsPath::posix("/dir/ž.txt")).unwrap();
        assert_eq!(m.mode, Some(0o640));
        assert_eq!(m.modified, Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_001)));
        assert!(test(&ctx(), &a).unwrap().is_empty());
    };
    for solid in [false, true] {
        let p = d.path().join(format!("{solid}.rar"));
        fs::write(&p, build(solid, None).to_bytes().unwrap()).unwrap();
        check(open(&p, None).unwrap());
        fs::write(&p, build(solid, Some("pw")).to_bytes().unwrap()).unwrap();
        check(open(&p, Some("pw")).unwrap());
        for w in [None, Some("no")] {
            let e = open(&p, w).and_then(|a| a.check_password()).unwrap_err();
            assert_eq!(e.kind, VfsErrorKind::Auth, "{e}");
        }
    }
    let parts = build(false, None).volume_size(Some(200_000)).build_volumes(None).unwrap();
    assert!(parts.len() > 2);
    for (i, p) in parts.iter().enumerate() {
        fs::write(d.path().join(format!("v.part{}.rar", i + 1)), p).unwrap();
    }
    check(open(&d.path().join("v.part1.rar"), None).unwrap());
    assert!(open(&d.path().join("v.part2.rar"), None).is_err());
}

#[test]
fn change_a_zip() {
    let d = tempfile::tempdir().unwrap();
    let (src, more, arc) = (d.path().join("src"), d.path().join("more"), d.path().join("x.zip"));
    sample(&src);
    fs::create_dir(&more).unwrap();
    pack_dir(&src, &arc, None);
    let v = local();
    let p = VfsPath::local(&arc);
    let o = PackOptions::default();
    let update = |c: &JobCtx, remove: &[VfsPath], add| {
        update_zip(c, &v, &p, remove, add, OemCodepage::default(), &o)
    };
    // Delete a directory.
    update(&ctx(), &[VfsPath::posix("/dir/inner")], None).unwrap();
    let a = open(&arc, None).unwrap();
    assert!(!a.exists(&VfsPath::posix("/dir/inner/01.dat")).unwrap());
    assert_eq!(read(&a, "/a.txt").unwrap(), b"hello");
    // Add into a subdirectory, and replace after a question.
    fs::write(more.join("a.txt"), "changed").unwrap();
    fs::write(more.join("new"), "n").unwrap();
    let inner = VfsPath::posix("/dir");
    update(&ctx(), &[], Some((&v, entries(&more), &inner))).unwrap();
    let root = VfsPath::posix("/");
    let c = JobCtx::detached(|_| Answer::Skip);
    update(&c, &[], Some((&v, entries(&more), &root))).unwrap();
    assert_eq!(read(&open(&arc, None).unwrap(), "/a.txt").unwrap(), b"hello");
    let c = JobCtx::detached(|_| Answer::OverwriteAll);
    update(&c, &[], Some((&v, entries(&more), &root))).unwrap();
    let a = open(&arc, None).unwrap();
    assert_eq!(read(&a, "/a.txt").unwrap(), b"changed");
    assert_eq!(read(&a, "/dir/new").unwrap(), b"n");
    assert!(read(&a, "/dir/Příliš žluťoučký.txt").unwrap().len() > 1000);
    assert!(test(&ctx(), &a).unwrap().is_empty());
    tool("7z", &["t", "x.zip"], d.path());
}

#[test]
fn cancel_and_existing_target() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    sample(&src);
    let v = local();
    let arc = VfsPath::local(d.path().join("x.zip"));
    let c = ctx();
    c.job.cancel();
    let run = |c: &JobCtx| {
        pack(c, &v, entries(&src), &v, &arc, ArchiveKind::Zip, &PackOptions::default())
    };
    assert!(run(&c).unwrap_err().is_cancelled());
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    run(&ctx()).unwrap();
    assert_eq!(run(&ctx()).unwrap_err().kind, VfsErrorKind::AlreadyExists);
}

#[test]
fn moving_into_an_archive_removes_the_originals() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    sample(&src);
    let v = local();
    let arc = VfsPath::local(d.path().join("x.tar.zst"));
    let o = PackOptions { move_files: true, ..Default::default() };
    let kind = ArchiveKind::from_name("x.tar.zst").unwrap();
    pack(&ctx(), &v, entries(&src), &v, &arc, kind, &o).unwrap();
    assert_eq!(fs::read_dir(&src).unwrap().count(), 0);
}

#[test]
fn originals_changed_while_packing_are_kept() {
    for added in [true, false] {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        sample(&src);
        let v = local();
        let arc = VfsPath::local(d.path().join("x.zip"));
        let o = PackOptions { move_files: true, ..Default::default() };
        let c = ctx();
        c.job.set_speed_limit(8 << 20);
        std::thread::scope(|s| {
            s.spawn(|| pack(&c, &v, entries(&src), &v, &arc, ArchiveKind::Zip, &o).unwrap());
            while c.job.progress().bytes_done < 1 << 20 {
                std::thread::sleep(Duration::from_millis(1));
            }
            let f = src.join(if added { "dir/new" } else { "a.txt" });
            fs::write(f, "written meanwhile").unwrap();
            c.job.set_speed_limit(0);
        });
        assert_eq!(c.job.log().len(), 1, "{:?}", c.job.log());
        assert!(src.join("dir/inner/big.bin").exists() && src.join("a.txt").exists());
    }
}

#[test]
fn files_and_directories_in_a_zip_do_not_replace_each_other() {
    let d = tempfile::tempdir().unwrap();
    let (src, more, arc) = (d.path().join("src"), d.path().join("more"), d.path().join("x.zip"));
    fs::create_dir_all(src.join("dir")).unwrap();
    fs::write(src.join("dir/inside"), "1").unwrap();
    fs::write(src.join("file"), "2").unwrap();
    pack_dir(&src, &arc, None);
    fs::create_dir_all(more.join("file")).unwrap();
    fs::write(more.join("file/x"), "3").unwrap();
    fs::write(more.join("dir"), "4").unwrap();
    fs::write(more.join("other"), "5").unwrap();
    let v = local();
    let (p, root) = (VfsPath::local(&arc), VfsPath::posix("/"));
    let c = JobCtx::detached(|_| Answer::SkipAll);
    let o = PackOptions { move_files: true, ..Default::default() };
    update_zip(&c, &v, &p, &[], Some((&v, entries(&more), &root)), OemCodepage::default(), &o)
        .unwrap();
    let a = open(&arc, None).unwrap();
    for (n, want) in [("/dir/inside", b"1"), ("/file", b"2"), ("/other", b"5")] {
        assert_eq!(read(&a, n).unwrap(), want, "{n}");
    }
    // What is not in the archive is still in its place.
    assert!(more.join("file/x").exists() && more.join("dir").exists());
}

#[cfg(unix)]
#[test]
fn a_replacement_that_cannot_be_read_keeps_the_old_file() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join("x.zip"));
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a"), "old").unwrap();
    pack_dir(&src, &arc, None);
    fs::write(src.join("a"), "new").unwrap();
    fs::set_permissions(src.join("a"), fs::Permissions::from_mode(0o0)).unwrap();
    if fs::read(src.join("a")).is_ok() {
        return; // root reads everything
    }
    let v = local();
    let (p, root) = (VfsPath::local(&arc), VfsPath::posix("/"));
    let c = JobCtx::detached(|q| match q {
        Question::Conflict { .. } => Answer::Overwrite,
        _ => Answer::Skip,
    });
    let add = Some((&v, entries(&src), &root));
    update_zip(&c, &v, &p, &[], add, OemCodepage::default(), &PackOptions::default()).unwrap();
    assert_eq!(read(&open(&arc, None).unwrap(), "/a").unwrap(), b"old");
}

/// Files picked from all directories of an archive, with their directories.
#[cfg(unix)]
#[test]
fn kept_structure_does_not_follow_links() {
    let d = tempfile::tempdir().unwrap();
    let (src, out, away) = (d.path().join("src"), d.path().join("out"), d.path().join("away"));
    for p in [src.join("docs"), out.clone(), away.clone()] {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(src.join("docs/report.txt"), "x").unwrap();
    let arc = d.path().join("x.zip");
    pack_dir(&src, &arc, None);
    std::os::unix::fs::symlink(&away, out.join("docs")).unwrap();
    let a: VfsRef = Arc::new(open(&arc, None).unwrap());
    let mut t = Transfer {
        items: a.read_dir(&VfsPath::posix("/docs")).unwrap(),
        src: a.clone(),
        dst: local(),
        dst_dir: VfsPath::local(&out),
        rename_to: None,
        keep_structure_from: Some(a.root()),
        remove_source: false,
        options: TransferOptions::default(),
    };
    assert!(t.run(&ctx()).is_err());
    assert_eq!(fs::read_dir(&away).unwrap().count(), 0);
    let new = d.path().join("new");
    fs::create_dir(&new).unwrap();
    t.dst_dir = VfsPath::local(&new);
    t.run(&ctx()).unwrap();
    assert!(new.join("docs/report.txt").exists());
}

/// The name in the old code page is only a stopgap, the real one stands in an
/// extra field.
#[test]
fn unicode_names_of_other_programs() {
    use uc_io::hash::{Algorithm, Hasher};
    let (raw, real) = (b"r_dek.txt", "řádek.txt");
    let mut crc = Hasher::new(Algorithm::Crc32);
    crc.update(raw);
    let crc = u32::from_str_radix(&crc.finish(), 16).unwrap();
    let mut extra = vec![1];
    extra.extend(crc.to_le_bytes());
    extra.extend(real.as_bytes());
    let extra =
        [&0x7075u16.to_le_bytes()[..], &(extra.len() as u16).to_le_bytes(), &extra].concat();
    // Version, flags, stored, time, date, checksum and sizes of an empty file.
    let mut common = vec![20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
    common.extend([0; 12]);
    common.extend((raw.len() as u16).to_le_bytes());
    common.extend((extra.len() as u16).to_le_bytes());
    let head = [&b"PK\x03\x04"[..], &common, raw, &extra].concat();
    let central = [&b"PK\x01\x02\x14\0"[..], &common, &[0; 14], raw, &extra].concat();
    let mut zip = [&head[..], &central, b"PK\x05\x06\0\0\0\0\x01\0\x01\0"].concat();
    zip.extend((central.len() as u32).to_le_bytes());
    zip.extend((head.len() as u32).to_le_bytes());
    zip.extend([0, 0]);

    let d = tempfile::tempdir().unwrap();
    let arc = d.path().join("x.zip");
    fs::write(&arc, zip).unwrap();
    let at = VfsPath::posix(format!("/{real}"));
    assert!(open(&arc, None).unwrap().exists(&at).unwrap());
    let (v, p, o) = (local(), VfsPath::local(&arc), PackOptions::default());
    update_zip(&ctx(), &v, &p, &[at], None, OemCodepage::default(), &o).unwrap();
    assert!(open(&arc, None).unwrap().read_dir(&VfsPath::posix("/")).unwrap().is_empty());
}

/// The size of what is inside is not known, only the end says it.
#[test]
fn appends_a_file_of_unknown_size() {
    let d = tempfile::tempdir().unwrap();
    let mut data = noise(17 << 20, 3);
    // A part of it is easy, so the size differs from that of the archive.
    data.resize(20 << 20, b' ');
    let (src, to) = (d.path().join("src"), d.path().join("to"));
    fs::create_dir(&src).unwrap();
    fs::create_dir(&to).unwrap();
    fs::write(src.join("big"), &data).unwrap();
    fs::write(to.join("big"), "first").unwrap();
    let arc = d.path().join("big.gz");
    let (v, o) = (local(), PackOptions::default());
    let kind = ArchiveKind::Single(Codec::Gzip);
    pack(&ctx(), &v, entries(&src), &v, &VfsPath::local(&arc), kind, &o).unwrap();
    let a: VfsRef = Arc::new(open(&arc, None).unwrap());
    let items = a.read_dir(&VfsPath::posix("/")).unwrap();
    assert!(a.converts(&items[0].path));
    let t = Transfer {
        src: a,
        items,
        dst: v,
        dst_dir: VfsPath::local(&to),
        rename_to: None,
        keep_structure_from: None,
        remove_source: false,
        options: TransferOptions::default(),
    };
    t.run(&JobCtx::detached(|_| Answer::Append)).unwrap();
    let got = fs::read(to.join("big")).unwrap();
    assert!(got[..5] == *b"first" && got[5..] == data);
}

/// The second change starts while the first one waits for an answer.
#[test]
fn changes_of_one_zip_wait_for_each_other() {
    let d = tempfile::tempdir().unwrap();
    let dirs = ["src", "one", "two"].map(|n| d.path().join(n));
    let arc = d.path().join("x.zip");
    for (dir, file) in dirs.iter().zip(["same", "same", "other"]) {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join(file), dir.file_name().unwrap().as_encoded_bytes()).unwrap();
    }
    pack_dir(&dirs[0], &arc, None);
    let add = |c: &JobCtx, from: &Path| {
        let (v, p, root) = (local(), VfsPath::local(&arc), VfsPath::posix("/"));
        let o = PackOptions { move_files: true, ..Default::default() };
        update_zip(c, &v, &p, &[], Some((&v, entries(from), &root)), OemCodepage::default(), &o)
    };
    std::thread::scope(|s| {
        let (ask, asked) = std::sync::mpsc::sync_channel(0);
        let (reply, answer) = std::sync::mpsc::sync_channel(0);
        let answer = std::sync::Mutex::new(answer);
        let (add, one, two) = (&add, &dirs[1], &dirs[2]);
        let first = s.spawn(move || {
            let c = JobCtx::detached(move |_| {
                ask.send(()).unwrap();
                answer.lock().unwrap().recv().unwrap()
            });
            add(&c, one)
        });
        asked.recv().unwrap();
        let second = s.spawn(move || add(&ctx(), two));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!second.is_finished());
        reply.send(Answer::Overwrite).unwrap();
        first.join().unwrap().unwrap();
        second.join().unwrap().unwrap();
    });
    let a = open(&arc, None).unwrap();
    assert_eq!(read(&a, "/same").unwrap(), b"one");
    assert_eq!(read(&a, "/other").unwrap(), b"two");
}

#[test]
fn a_zip_changed_by_somebody_else_is_left_alone() {
    let d = tempfile::tempdir().unwrap();
    let (src, more, arc) = (d.path().join("src"), d.path().join("more"), d.path().join("x.zip"));
    sample(&src);
    fs::create_dir(&more).unwrap();
    fs::write(more.join("a.txt"), "changed").unwrap();
    pack_dir(&src, &arc, None);
    let before = open(&arc, None).unwrap();
    assert!(before.is_current());
    let (v, p, root) = (local(), VfsPath::local(&arc), VfsPath::posix("/"));
    let a2 = arc.clone();
    let c = JobCtx::detached(move |_| {
        fs::write(&a2, "somebody else's").unwrap();
        Answer::Overwrite
    });
    let o = PackOptions { move_files: true, ..Default::default() };
    let add = Some((&v, entries(&more), &root));
    assert!(update_zip(&c, &v, &p, &[], add, OemCodepage::default(), &o).is_err());
    assert_eq!(fs::read(&arc).unwrap(), b"somebody else's");
    assert!(more.join("a.txt").exists());
    // Nothing is read from the wrong places, and nothing is left behind.
    assert!(!before.is_current());
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 3);
}

/// A reader must not find foreign bytes at the places it knows.
#[test]
fn a_replaced_tar_is_not_read() {
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join("x.tar"));
    sample(&src);
    pack_dir(&src, &arc, None);
    let a = open(&arc, None).unwrap();
    assert_eq!(read(&a, "/a.txt").unwrap(), b"hello");
    let len = fs::metadata(&arc).unwrap().len() as usize;
    fs::write(&arc, vec![b'x'; len + 1]).unwrap();
    assert!(read(&a, "/a.txt").is_err());
}

#[cfg(unix)]
#[test]
fn a_changed_zip_keeps_its_permissions_and_links() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let d = tempfile::tempdir().unwrap();
    let (src, dir) = (d.path().join("src"), d.path().join("real"));
    sample(&src);
    fs::create_dir(&dir).unwrap();
    let (arc, link) = (dir.join("x.zip"), d.path().join("link.zip"));
    pack_dir(&src, &arc, None);
    symlink("real/x.zip", &link).unwrap();
    for mode in [0o600, 0o640, 0o444] {
        fs::set_permissions(&arc, fs::Permissions::from_mode(mode)).unwrap();
        let gone = [VfsPath::posix(if mode == 0o600 { "/a.txt" } else { "/dir/inner" })];
        let (v, p, o) = (local(), VfsPath::local(&link), PackOptions::default());
        update_zip(&ctx(), &v, &p, &gone, None, OemCodepage::default(), &o).unwrap();
        assert_eq!(fs::metadata(&arc).unwrap().permissions().mode() & 0o7777, mode);
        assert!(link.is_symlink());
    }
    assert!(!open(&arc, None).unwrap().exists(&VfsPath::posix("/a.txt")).unwrap());
}
