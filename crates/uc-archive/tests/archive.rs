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

/// Output of another program, `None` when it is not installed.
fn tool(name: &str, args: &[&str], dir: &Path) -> Option<String> {
    let o = match Command::new(name).args(args).current_dir(dir).output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("{name} is not installed, not tested with it");
            return None;
        }
        Err(e) => panic!("{name}: {e}"),
    };
    let t = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "{name} {args:?}: {t} {}", String::from_utf8_lossy(&o.stderr));
    Some(t)
}

/// An open file would keep its disk from being ejected.
fn nobody_holds(dir: &Path) {
    let held = || {
        let open = fs::read_dir("/proc/self/fd").ok()?;
        let mut open = open.flatten().filter_map(|f| fs::read_link(f.path()).ok());
        open.find(|f| f.starts_with(dir))
    };
    // Threads that unpack may need a moment to end.
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while held().is_some() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(held(), None);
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
    nobody_holds(d.path());
    assert_eq!(a.is_encrypted(), password.is_some());
    a.check_password(&|| Ok(())).unwrap();
    assert!(test(&ctx(), &a).unwrap().is_empty());
    nobody_holds(d.path());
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
        // It fails when something is wrong.
        tool("7z", &["t", &arg, arc.to_str().unwrap()], d.path());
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
            let e = open(&arc, p).and_then(|a| a.check_password(&|| Ok(()))).unwrap_err();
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
    // It cannot be read from any place, as the holes are not in there.
    assert!(!a.capabilities().random_access);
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
        nobody_holds(d.path());
        // Backwards, against the order of a solid archive.
        assert_eq!(read(&a, "/dir/last").unwrap(), b"end");
        assert!(read(&a, "/big").unwrap() == big);
        assert_eq!(read(&a, "/dir/ž.txt").unwrap().len(), 3000);
        let m = a.symlink_metadata(&VfsPath::posix("/dir/ž.txt")).unwrap();
        assert_eq!(m.mode, Some(0o640));
        assert_eq!(m.modified, Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_001)));
        assert!(test(&ctx(), &a).unwrap().is_empty());
        nobody_holds(d.path());
    };
    for solid in [false, true] {
        let p = d.path().join(format!("{solid}.rar"));
        fs::write(&p, build(solid, None).to_bytes().unwrap()).unwrap();
        check(open(&p, None).unwrap());
        fs::write(&p, build(solid, Some("pw")).to_bytes().unwrap()).unwrap();
        check(open(&p, Some("pw")).unwrap());
        for w in [None, Some("no")] {
            let e = open(&p, w).and_then(|a| a.check_password(&|| Ok(()))).unwrap_err();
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
fn change_archives() {
    for name in ["x.zip", "x.7z", "x.tar", "x.tar.gz", "x.tar.zst"] {
        change_one(name);
    }
}

fn change_one(name: &str) {
    let d = tempfile::tempdir().unwrap();
    let (src, more, arc) = (d.path().join("src"), d.path().join("more"), d.path().join(name));
    sample(&src);
    fs::create_dir(&more).unwrap();
    pack_dir(&src, &arc, None);
    let v = local();
    let p = VfsPath::local(&arc);
    let o = PackOptions::default();
    let update = |c: &JobCtx, remove: &[VfsPath], add| {
        let seen = open(&arc, None).unwrap();
        let remove = (!remove.is_empty()).then_some((&seen, remove));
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
    others_agree(name, d.path());
}

fn others_agree(name: &str, dir: &Path) {
    match name.contains(".tar") {
        true => tool("tar", &["-tf", name], dir),
        false => tool("7z", &["t", name], dir),
    };
}

#[test]
fn rename_and_replace_in_archives() {
    for name in ["x.zip", "x.7z", "x.tar", "x.tar.xz"] {
        rename_in(name);
    }
}

fn rename_in(name: &str) {
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join(name));
    sample(&src);
    pack_dir(&src, &arc, None);
    let v = local();
    let p = VfsPath::local(&arc);
    let alter = |c: Changes| {
        let deny = JobCtx::detached(|q| panic!("{q:?}"));
        change(&deny, &v, &p, c, OemCodepage::default(), &PackOptions::default())
    };
    let seen = open(&arc, None).unwrap();
    let dir = VfsPath::posix("/dir");
    let rename = |to| Changes { rename: Some((&seen, &dir, to)), ..Default::default() };
    // Taken, and no name at all.
    for bad in ["a.txt", "x/y", ".."] {
        assert!(alter(rename(bad)).is_err(), "{bad}");
    }
    alter(rename("ž")).unwrap();
    let a = open(&arc, None).unwrap();
    assert!(!a.exists(&dir).unwrap());
    let long = read(&a, "/ž/Příliš žluťoučký.txt").unwrap();
    assert!(long.len() > 1000);
    // The archive is not the one that was seen.
    assert!(alter(rename("y")).is_err());

    // An edited file takes the place of the old one without a question.
    let (file, new) = ([VfsPath::posix("/a.txt")], d.path().join("a.txt"));
    fs::write(&new, "edited").unwrap();
    let m = v.symlink_metadata(&VfsPath::local(&new)).unwrap();
    let entry = FileEntry::new(VfsPath::local(&new), m);
    let (root, made) = (VfsPath::posix("/"), [VfsPath::posix("/m/n")]);
    alter(Changes {
        remove: Some((&a, &file)),
        add: Some((&v, vec![entry], &root)),
        make: &made,
        ..Default::default()
    })
    .unwrap();
    let a = open(&arc, None).unwrap();
    assert_eq!(read(&a, "/a.txt").unwrap(), b"edited");
    assert!(a.metadata(&made[0]).unwrap().is_dir());
    assert!(test(&ctx(), &a).unwrap().is_empty());
    others_agree(name, d.path());
}

/// What this program does not know about stays in a tar.
#[test]
fn a_changed_tar_keeps_the_rest_as_it_was() {
    let d = tempfile::tempdir().unwrap();
    let arc = d.path().join("x.tar");
    let mut b = tar::Builder::new(Vec::new());
    let header = |size: u64| {
        let mut h = tar::Header::new_ustar();
        h.set_size(size);
        h.set_mode(0o640);
        h.set_uid(123);
        h.set_gid(456);
        h.set_mtime(1000);
        h.set_username("somebody").unwrap();
        h
    };
    let long = "very-long-name/".repeat(12) + "end";
    for (n, text) in [("a", "first"), ("b", "second"), ("c", "third")] {
        b.append_pax_extensions([("SCHILY.xattr.user.x", text.as_bytes())]).unwrap();
        b.append_data(&mut header(text.len() as u64), n, text.as_bytes()).unwrap();
    }
    let mut h = header(0);
    h.set_entry_type(tar::EntryType::Link);
    b.append_link(&mut h, "linked", "a").unwrap();
    let mut h = header(0);
    h.set_entry_type(tar::EntryType::Link);
    b.append_link(&mut h, "other", "b").unwrap();
    b.append_data(&mut header(4), &long, &b"deep"[..]).unwrap();
    fs::write(&arc, b.into_inner().unwrap()).unwrap();

    let (v, p) = (local(), VfsPath::local(&arc));
    let seen = open(&arc, None).unwrap();
    let gone = [VfsPath::posix("/a")];
    let (made, old, o) = ([VfsPath::posix("/new")], VfsPath::posix("/c"), PackOptions::default());
    let c = Changes { remove: Some((&seen, &gone)), make: &made, ..Default::default() };
    change(&ctx(), &v, &p, c, OemCodepage::default(), &o).unwrap();
    let seen = open(&arc, None).unwrap();
    let c = Changes { rename: Some((&seen, &old, "C")), ..Default::default() };
    change(&ctx(), &v, &p, c, OemCodepage::default(), &o).unwrap();

    let mut names = Vec::new();
    let mut a = tar::Archive::new(fs::File::open(&arc).unwrap());
    for e in a.entries().unwrap() {
        let mut e = e.unwrap();
        let name = e.path().unwrap().to_string_lossy().into_owned();
        let mut text = String::new();
        e.read_to_string(&mut text).unwrap();
        let h = e.header().clone();
        if name != "new" {
            assert_eq!((h.uid().unwrap(), h.gid().unwrap()), (123, 456), "{name}");
            assert_eq!(h.username().unwrap(), Some("somebody"));
        }
        if name == "b" {
            let mut x = e.pax_extensions().unwrap().unwrap();
            assert_eq!(x.next().unwrap().unwrap().value_bytes(), b"second");
        }
        names.push((name.trim_end_matches('/').to_string(), h.entry_type(), text));
    }
    let f = tar::EntryType::Regular;
    let want = [
        ("b", f, "second"),
        ("other", tar::EntryType::Link, ""),
        (&long, f, "deep"),
        // Its data were those of the deleted file.
        ("linked", f, "first"),
        ("new", tar::EntryType::Directory, ""),
        ("C", f, "third"),
    ];
    assert_eq!(names, want.map(|(n, t, d)| (n.to_string(), t, d.to_string())));
}

#[test]
#[cfg(target_os = "linux")]
fn a_changed_tar_keeps_files_with_holes() {
    use std::os::unix::fs::FileExt;
    let d = tempfile::tempdir().unwrap();
    let f = fs::File::create(d.path().join("holes")).unwrap();
    for i in 0..40 {
        f.write_at(&[7; 4096], i << 20).unwrap();
    }
    fs::write(d.path().join("after"), "x").unwrap();
    fs::write(d.path().join("z"), "z").unwrap();
    if tool("tar", &["-S", "--format=gnu", "-cf", "x.tar", "holes", "after", "z"], d.path())
        .is_none()
    {
        return;
    }
    let arc = d.path().join("x.tar");
    let before = read(&open(&arc, None).unwrap(), "/holes").unwrap();
    remove_from_zip(&open(&arc, None).unwrap(), &arc, "/after").unwrap();
    let a = open(&arc, None).unwrap();
    assert!(!a.exists(&VfsPath::posix("/after")).unwrap());
    assert_eq!(read(&a, "/z").unwrap(), b"z");
    assert!(read(&a, "/holes").unwrap() == before && before.len() == (39 << 20) + 4096);
    assert!(fs::metadata(&arc).unwrap().len() < 1 << 20);
}

#[test]
fn a_program_that_unpacks_itself_stays_one() {
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join("x.exe"));
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a"), "a").unwrap();
    fs::write(src.join("b"), "b").unwrap();
    pack_dir(&src, &d.path().join("x.zip"), None);
    let program = [b"MZ".to_vec(), noise(5000, 3)].concat();
    fs::write(&arc, [program.clone(), fs::read(d.path().join("x.zip")).unwrap()].concat()).unwrap();
    remove_from_zip(&open(&arc, None).unwrap(), &arc, "/a").unwrap();
    assert!(fs::read(&arc).unwrap().starts_with(&program));
    let a = open(&arc, None).unwrap();
    assert!(!a.exists(&VfsPath::posix("/a")).unwrap());
    assert_eq!(read(&a, "/b").unwrap(), b"b");
    tool("7z", &["t", "x.exe"], d.path());
}

#[test]
fn archives_in_several_parts() {
    for name in ["x.zip", "x.7z", "x.tar.gz"] {
        let d = tempfile::tempdir().unwrap();
        let (src, out) = (d.path().join("src"), d.path().join("out"));
        sample(&src);
        fs::create_dir(&out).unwrap();
        let (v, to) = (local(), VfsPath::local(d.path().join(name)));
        let kind = ArchiveKind::from_name(name).unwrap();
        let make = |volume, overwrite| {
            let o = PackOptions { volume: Some(volume), overwrite, level: 1, ..Default::default() };
            pack(&ctx(), &v, entries(&src), &v, &to, kind, &o)
        };
        make(1 << 20, false).unwrap();
        let first = d.path().join(format!("{name}.001"));
        assert_eq!(fs::metadata(&first).unwrap().len(), 1 << 20);
        assert!(!d.path().join(name).exists());
        assert!(make(1 << 20, false).is_err());
        assert_eq!(ArchiveKind::from_name(&format!("{name}.001")), Some(kind));
        if kind != ArchiveKind::from_name("x.tar.gz").unwrap() {
            tool("7z", &["t", &format!("{name}.001")], d.path());
        }
        // Fewer of them now: nothing of the old ones may stay.
        make(3 << 20, true).unwrap();
        assert!(!d.path().join(format!("{name}.003")).exists());
        let a = open(&first, None).unwrap();
        assert!(!a.can_change());
        assert!(test(&ctx(), &a).unwrap().is_empty());
        unpack(a, &out);
        assert!(snapshot(&src) == snapshot(&out), "{name}");
        make(1 << 30, true).unwrap();
        assert!(d.path().join(name).exists());
    }
}

#[test]
fn a_zip_on_several_disks() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    fs::create_dir(&src).unwrap();
    for i in 0..8 {
        fs::write(src.join(format!("{i}")), noise(100_000, i + 1)).unwrap();
    }
    if tool("zip", &["-s", "200k", "-r", "../x.zip", "."], &src).is_none() {
        return;
    }
    assert!(d.path().join("x.z03").exists());
    let a = open(&d.path().join("x.zip"), None).unwrap();
    assert!(!a.can_change());
    for i in 0..8 {
        assert!(read(&a, &format!("/{i}")).unwrap() == noise(100_000, i + 1), "{i}");
    }
    fs::remove_file(d.path().join("x.z02")).unwrap();
    assert!(open(&d.path().join("x.zip"), None).is_err());
}

#[test]
fn a_7z_behind_a_program() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    sample(&src);
    for password in [None, Some("pw")] {
        let arc = d.path().join("x.7z");
        let _ = fs::remove_file(&arc);
        pack_dir(&src, &arc, password);
        // Something that looks like an archive is in the program as well.
        let program =
            [b"MZ".to_vec(), noise(3000, 3), b"7z\xBC\xAF\x27\x1C\0".to_vec(), noise(99, 4)];
        let all = [program.concat(), fs::read(&arc).unwrap()].concat();
        fs::write(d.path().join("x.exe"), all).unwrap();
        let a = open(&d.path().join("x.exe"), password).unwrap();
        assert_eq!((a.kind(), a.can_change()), (ArchiveKind::SevenZ, false));
        assert_eq!(read(&a, "/a.txt").unwrap(), b"hello");
        if password.is_some() {
            let e = open(&d.path().join("x.exe"), None).err().unwrap();
            assert_eq!(e.kind, VfsErrorKind::Auth);
        }
    }
    fs::write(d.path().join("no.exe"), [b"MZ".to_vec(), noise(9000, 3)].concat()).unwrap();
    let e = open(&d.path().join("no.exe"), None).err().unwrap();
    assert_eq!(e.kind, VfsErrorKind::Unsupported);
}

#[test]
fn synchronizes_into_archives() {
    use uc_ops::sync::{Side, SyncOptions, compare};
    for name in ["x.zip", "x.tar.gz", "x.7z"] {
        let d = tempfile::tempdir().unwrap();
        let (src, dir, arc) = (d.path().join("src"), d.path().join("dir"), d.path().join(name));
        fs::create_dir_all(src.join("in/sub/old")).unwrap();
        fs::create_dir_all(dir.join("sub/deep")).unwrap();
        for (p, text) in [
            ("in/sub/same", "s"),
            ("in/sub/old/x", "x"),
            ("in/newer", "from the archive"),
            ("in/older", "o"),
            ("out", "o"),
        ] {
            fs::write(src.join(p), text).unwrap();
        }
        let time = |p: &Path, t: u64| {
            let f = fs::File::options().write(true).open(p).unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(t)).unwrap();
        };
        for (p, text) in
            [("sub/same", "s"), ("newer", "?"), ("older", "changed"), ("sub/deep/n", "n")]
        {
            fs::write(dir.join(p), text).unwrap();
        }
        for (p, t) in [
            ("in/newer", 2_000_000_000),
            ("in/older", 1_000_000_000),
            ("in/sub/same", 1_500_000_000),
        ] {
            time(&src.join(p), t);
        }
        for (p, t) in
            [("newer", 1_500_000_000), ("older", 1_500_000_000), ("sub/same", 1_500_000_000)]
        {
            time(&dir.join(p), t);
        }
        pack_dir(&src, &arc, None);
        let ar = Arc::new(open(&arc, None).unwrap());
        let left = Side { vfs: local(), path: VfsPath::local(&dir) };
        let right = Side { vfs: ar.clone(), path: VfsPath::posix("/in") };
        let mut items = compare(&ctx(), &left, &right, &SyncOptions::default()).unwrap();
        for i in &mut items {
            if i.left.is_none() {
                i.action = uc_ops::sync::Action::DeleteRight;
            }
        }
        let o = TransferOptions::default();
        let mut changed = [false; 2];
        sync(
            &ctx(),
            [&left, &right],
            &[None, Some(ar)],
            &items,
            false,
            &o,
            &PackOptions::default(),
            &mut changed,
        )
        .unwrap();
        assert_eq!(changed, [false, true]);
        assert_eq!(fs::read(dir.join("newer")).unwrap(), b"from the archive", "{name}");
        let ar = Arc::new(open(&arc, None).unwrap());
        assert_eq!(read(&*ar, "/in/older").unwrap(), b"changed");
        assert_eq!(read(&*ar, "/in/sub/deep/n").unwrap(), b"n");
        assert_eq!(read(&*ar, "/out").unwrap(), b"o");
        assert!(!ar.exists(&VfsPath::posix("/in/sub/old")).unwrap());
        let right = Side { vfs: ar, path: VfsPath::posix("/in") };
        let left = compare(&ctx(), &left, &right, &SyncOptions::default()).unwrap();
        assert!(left.iter().all(|i| i.action == uc_ops::sync::Action::Equal), "{left:?}");
    }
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
        std::thread::scope(|s| {
            // It stands after the first block until the limit is lifted.
            c.job.set_speed_limit(1);
            let work =
                s.spawn(|| pack(&c, &v, entries(&src), &v, &arc, ArchiveKind::Zip, &o).unwrap());
            while c.job.progress().bytes_done == 0 {
                assert!(!work.is_finished());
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
    update_zip(&c, &v, &p, None, Some((&v, entries(&more), &root)), OemCodepage::default(), &o)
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
    update_zip(&c, &v, &p, None, add, OemCodepage::default(), &PackOptions::default()).unwrap();
    assert_eq!(read(&open(&arc, None).unwrap(), "/a").unwrap(), b"old");
}

/// Next to the originals, also in the order of a search, and as the files are
/// by the time the work begins.
#[test]
fn added_files_find_their_places() {
    for name in ["x.zip", "x.tar", "x.7z"] {
        let d = tempfile::tempdir().unwrap();
        let (src, arc) = (d.path().join("src"), d.path().join(name));
        fs::create_dir_all(src.join("dir")).unwrap();
        fs::write(src.join("dir/a.txt"), "").unwrap();
        pack_dir(&src, &arc, None);
        let (v, p, root) = (local(), VfsPath::local(&arc), VfsPath::posix("/"));
        let c = JobCtx::detached(|q| panic!("{q:?}"));
        let add = |src: &VfsRef, items: Vec<FileEntry>, o: PackOptions| {
            let changes = Changes { add: Some((src, items, &root)), ..Default::default() };
            change(&c, &v, &p, changes, OemCodepage::default(), &o).unwrap();
        };
        for _ in 0..2 {
            let ar: VfsRef = Arc::new(open(&arc, None).unwrap());
            let mut items = ar.read_dir(&root).unwrap();
            items.retain(|e| e.name == "dir");
            add(&ar, items, PackOptions { beside: true, ..Default::default() });
        }
        // The directory and what is in it, which has got longer in the queue.
        fs::rename(src.join("dir"), src.join("new")).unwrap();
        let items = [entries(&src), entries(&src.join("new"))].concat();
        fs::write(src.join("new/a.txt"), "longer").unwrap();
        let keep = Some(VfsPath::local(&src));
        add(&v, items.clone(), PackOptions { keep_structure_from: keep, ..Default::default() });
        add(&v, items[1..].to_vec(), PackOptions::default());
        let a = open(&arc, None).unwrap();
        for (p, want) in [
            ("/dir/a.txt", ""),
            ("/dir (2)/a.txt", ""),
            ("/dir (3)/a.txt", ""),
            ("/new/a.txt", "longer"),
            ("/a.txt", "longer"),
        ] {
            assert_eq!(read(&a, p).unwrap(), want.as_bytes(), "{name} {p}");
        }
        assert_eq!(a.read_dir(&root).unwrap().len(), 5);
    }
}

/// While the question is open, somebody writes into the file.
#[test]
fn an_empty_file_gets_longer_before_it_is_stored() {
    for name in ["x.zip", "x.tar", "x.7z"] {
        let d = tempfile::tempdir().unwrap();
        let (src, arc) = (d.path().join("src"), d.path().join(name));
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a"), "old").unwrap();
        pack_dir(&src, &arc, None);
        fs::write(src.join("a"), "").unwrap();
        let file = src.join("a");
        let c = JobCtx::detached(move |_| {
            fs::write(&file, "longer").unwrap();
            Answer::Overwrite
        });
        let (v, p, root) = (local(), VfsPath::local(&arc), VfsPath::posix("/"));
        let changes = Changes { add: Some((&v, entries(&src), &root)), ..Default::default() };
        change(&c, &v, &p, changes, OemCodepage::default(), &PackOptions::default()).unwrap();
        // A tar has to say the size first, so it can only tell.
        let (want, warnings) = if name == "x.tar" { ("", 1) } else { ("longer", 0) };
        assert_eq!(read(&open(&arc, None).unwrap(), "/a").unwrap(), want.as_bytes(), "{name}");
        assert_eq!(c.job.log().len(), warnings);
    }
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
    let seen = open(&arc, None).unwrap();
    update_zip(&ctx(), &v, &p, Some((&seen, &[at])), None, OemCodepage::default(), &o).unwrap();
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
        update_zip(c, &v, &p, None, Some((&v, entries(from), &root)), OemCodepage::default(), &o)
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
        let c = ctx();
        let job = c.job.clone();
        let second = s.spawn(move || add(&c, two));
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !job.progress().current.contains("x.zip") {
            assert!(!second.is_finished() && std::time::Instant::now() < end, "does not wait");
            std::thread::sleep(Duration::from_millis(5));
        }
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
    assert!(update_zip(&c, &v, &p, None, add, OemCodepage::default(), &o).is_err());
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
    for (mode, gone) in [(0o600, "/a.txt"), (0o640, "/dir/inner"), (0o444, "/zero")] {
        fs::set_permissions(&arc, fs::Permissions::from_mode(mode)).unwrap();
        let gone = [VfsPath::posix(gone)];
        let (v, p, o) = (local(), VfsPath::local(&link), PackOptions::default());
        let seen = open(&arc, None).unwrap();
        let gone = Some((&seen, &gone[..]));
        update_zip(&ctx(), &v, &p, gone, None, OemCodepage::default(), &o).unwrap();
        assert_eq!(fs::metadata(&arc).unwrap().permissions().mode() & 0o7777, mode);
        assert!(link.is_symlink());
    }
    assert!(!open(&arc, None).unwrap().exists(&VfsPath::posix("/a.txt")).unwrap());
}

/// Deleting what the panel shows must not delete what came there later.
#[test]
fn only_the_files_that_were_seen_are_deleted_from_a_zip() {
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join("x.zip"));
    sample(&src);
    pack_dir(&src, &arc, None);
    let seen = open(&arc, None).unwrap();
    fs::write(src.join("a.txt"), "something else").unwrap();
    fs::write(src.join("dir/new"), "new").unwrap();
    fs::remove_file(&arc).unwrap();
    pack_dir(&src, &arc, None);
    let before = fs::read(&arc).unwrap();
    let delete = |names: &[&str]| {
        let (v, p, o) = (local(), VfsPath::local(&arc), PackOptions::default());
        let gone: Vec<_> = names.iter().map(|n| VfsPath::posix(*n)).collect();
        update_zip(&ctx(), &v, &p, Some((&seen, &gone)), None, OemCodepage::default(), &o)
    };
    for names in [&["/a.txt"][..], &["/zero", "/dir"]] {
        assert!(delete(names).is_err(), "{names:?}");
        assert_eq!(fs::read(&arc).unwrap(), before);
    }
    delete(&["/zero", "/dir/inner"]).unwrap();
    let now = open(&arc, None).unwrap();
    let has = |n: &str| now.exists(&VfsPath::posix(n)).unwrap();
    assert!(!has("/zero") && !has("/dir/inner/00.dat") && has("/dir/new") && has("/a.txt"));
}

#[test]
fn an_archive_is_not_packed_into_itself() {
    let d = tempfile::tempdir().unwrap();
    let all = [
        ("x.zip", ArchiveKind::Zip),
        ("x.7z", ArchiveKind::SevenZ),
        ("x.tar", ArchiveKind::Tar(None)),
    ];
    for (name, kind) in all {
        let arc = d.path().join(name);
        fs::write(&arc, "not to be lost").unwrap();
        let c = JobCtx::detached(|_| Answer::Overwrite);
        let to = VfsPath::local(&arc);
        let one = entries(d.path()).into_iter().filter(|e| e.path == to).collect();
        let o = PackOptions { overwrite: true, ..Default::default() };
        let r = pack(&c, &local(), one, &local(), &to, kind, &o);
        assert!(r.is_err(), "{name}");
        assert_eq!(fs::read(&arc).unwrap(), b"not to be lost");
    }
}

/// Files in one ZIP may have different passwords, or none.
#[test]
fn password_is_tried_on_an_encrypted_file() {
    use std::io::Write;
    let d = tempfile::tempdir().unwrap();
    let arc = d.path().join("x.zip");
    let mut z = zip::ZipWriter::new(fs::File::create(&arc).unwrap());
    let o = zip::write::SimpleFileOptions::default();
    z.start_file("open", o).unwrap();
    z.write_all(b"1").unwrap();
    z.start_file("locked", o.with_aes_encryption(zip::AesMode::Aes256, "right")).unwrap();
    z.write_all(b"longer content").unwrap();
    z.finish().unwrap();
    let a = open(&arc, Some("wrong")).and_then(|a| a.check_password(&|| Ok(())));
    assert_eq!(a.unwrap_err().kind, VfsErrorKind::Auth);
    open(&arc, Some("right")).unwrap().check_password(&|| Ok(())).unwrap();
}

/// What is missing at the end of an archive is a damage, although all that is
/// left of it can be read.
#[test]
fn a_tar_that_ends_too_early_is_damaged() {
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join("x.tar"));
    fs::create_dir(&src).unwrap();
    for n in ["a", "b"] {
        fs::write(src.join(n), noise(5000, 1)).unwrap();
    }
    pack_dir(&src, &arc, None);
    let whole = open(&arc, None).unwrap();
    assert!(whole.damage().is_empty() && uc_archive::test(&ctx(), &whole).unwrap().is_empty());
    let f = fs::File::options().write(true).open(&arc).unwrap();
    // In the middle of the header of the second file.
    f.set_len(512 + 5120 + 100).unwrap();
    let a = open(&arc, None).unwrap();
    assert_eq!(a.read_dir(&a.root()).unwrap().len(), 1);
    assert!(!a.damage().is_empty());
    assert!(!uc_archive::test(&ctx(), &a).unwrap().is_empty());
}

/// A ZIP with stored files of the same time. `d_one` becomes `d\\one`, which some
/// programs write for `d/one`.
fn zip_with(arc: &Path, files: &[(&str, &str)]) {
    use std::io::Write;
    let mut z = zip::ZipWriter::new(fs::File::create(arc).unwrap());
    let o =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (n, text) in files {
        z.start_file(*n, o).unwrap();
        z.write_all(text.as_bytes()).unwrap();
    }
    z.finish().unwrap();
    let mut data = fs::read(arc).unwrap();
    while let Some(i) = data.windows(5).position(|w| w == b"d_one") {
        data[i + 1] = b'\\';
    }
    fs::write(arc, &data).unwrap();
}

fn remove_from_zip(seen: &ArchiveVfs, arc: &Path, gone: &str) -> VfsResult<()> {
    let (v, p, o) = (local(), VfsPath::local(arc), PackOptions::default());
    let gone = [VfsPath::posix(gone)];
    update_zip(&ctx(), &v, &p, Some((seen, &gone)), None, OemCodepage::default(), &o).map(drop)
}

/// Two files for one place in a ZIP: the panel shows one of them only, so
/// deleting it must not take the other one, unseen. Of files with exactly the
/// same name the ZIP library tells only about the last one.
#[test]
fn a_place_that_is_in_a_zip_twice() {
    let d = tempfile::tempdir().unwrap();
    let arc = d.path().join("x.zip");
    let one = VfsPath::posix("/d/one");
    // The one that is shown stays the same in all of them.
    zip_with(&arc, &[("d/one", "shown"), ("keep", "k")]);
    let single = open(&arc, None).unwrap();
    zip_with(&arc, &[("d/one", "first"), ("d_one", "shown"), ("keep", "k")]);
    let other = open(&arc, None).unwrap();
    zip_with(&arc, &[("d/one", "third"), ("d_one", "shown"), ("keep", "k")]);
    let now = open(&arc, None).unwrap();
    let data = fs::read(&arc).unwrap();
    for seen in [&single, &other] {
        let (a, b) = (seen.symlink_metadata(&one).unwrap(), now.symlink_metadata(&one).unwrap());
        assert_eq!((a.size, a.modified), (b.size, b.modified));
        // It was not like that when it was listed.
        assert!(remove_from_zip(seen, &arc, "/d/one").is_err());
        assert!(fs::read(&arc).unwrap() == data);
    }
    remove_from_zip(&now, &arc, "/d/one").unwrap();
    let now = open(&arc, None).unwrap();
    let names: Vec<_> =
        now.read_dir(&now.root()).unwrap().iter().map(|e| e.display_name()).collect();
    assert_eq!(names, ["keep"]);
}

/// What the user sees in a linked directory is stored in another one.
#[cfg(unix)]
#[test]
fn deletes_behind_a_linked_directory_of_a_zip() {
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join("x.zip"));
    sample(&src);
    pack_dir(&src, &arc, None);
    let seen = open(&arc, None).unwrap();
    assert!(seen.exists(&VfsPath::posix("/link/01.dat")).unwrap());
    remove_from_zip(&seen, &arc, "/link/01.dat").unwrap();
    let now = open(&arc, None).unwrap();
    assert!(!now.exists(&VfsPath::posix("/dir/inner/01.dat")).unwrap());
    assert!(now.exists(&VfsPath::posix("/link/02.dat")).unwrap());
    // Nothing may seem to be deleted that was not found.
    let before = fs::read(&arc).unwrap();
    assert!(remove_from_zip(&now, &arc, "/link/01.dat").is_err());
    assert!(fs::read(&arc).unwrap() == before);
}

/// A link is read in the same way wherever the path to it leads.
#[cfg(unix)]
#[test]
fn a_link_behind_a_linked_directory_is_read() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    fs::create_dir_all(src.join("real")).unwrap();
    std::os::unix::fs::symlink("target", src.join("real/sym")).unwrap();
    std::os::unix::fs::symlink("real", src.join("way")).unwrap();
    for name in ["x.zip", "x.tar"] {
        let arc = d.path().join(name);
        pack_dir(&src, &arc, None);
        let v = open(&arc, None).unwrap();
        for p in ["/real/sym", "/way/sym"] {
            assert_eq!(v.read_link(&VfsPath::posix(p)).unwrap(), "target", "{name} {p}");
        }
    }
}

/// Different on the disk, but one name in the archive.
#[cfg(target_os = "linux")]
#[test]
fn files_do_not_get_lost_behind_one_name() {
    use std::os::unix::ffi::OsStrExt;
    let odd = |b: &[u8]| std::ffi::OsStr::from_bytes(b).to_owned();
    let lists = [
        (vec![odd(b"d/b"), odd(b"d\\b")], ["zip", "7z"].as_slice()),
        (vec![odd(b"x\xff"), odd(b"x\xfe")], &["zip", "7z"]),
        (vec![odd(b"d/b/c"), odd(b"d\\b")], &["zip", "7z"]),
    ];
    for (names, kinds) in lists {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        for n in &names {
            fs::create_dir_all(src.join(n).parent().unwrap()).unwrap();
            fs::write(src.join(n), n.as_bytes()).unwrap();
        }
        for ext in kinds {
            let arc = d.path().join(format!("x.{ext}"));
            let (v, o) = (local(), PackOptions { move_files: true, ..Default::default() });
            let kind = ArchiveKind::from_name(arc.to_str().unwrap()).unwrap();
            let r = pack(&ctx(), &v, entries(&src), &v, &VfsPath::local(&arc), kind, &o);
            assert!(r.is_err() && !arc.exists(), "{names:?} {ext}");
        }
        assert!(names.iter().all(|n| src.join(n).exists()));
        // Others keep them as they are.
        let arc = d.path().join("x.tar");
        pack_dir(&src, &arc, None);
        assert_eq!(uc_archive::test(&ctx(), &open(&arc, None).unwrap()).unwrap().len(), 0);
    }
}

/// The size is found out by unpacking, which also finds out what is wrong.
#[test]
fn a_damaged_gzip_is_told_about() {
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join("f.gz"));
    fs::create_dir(&src).unwrap();
    fs::write(src.join("f"), noise(300_000, 3)).unwrap();
    pack_dir(&src, &arc, None);
    assert!(open(&arc, None).unwrap().damage().is_empty());
    let whole = fs::read(&arc).unwrap();
    let cancelled = ArchiveVfs::open(&local(), &VfsPath::local(&arc), Default::default(), &|| {
        Err(VfsError::cancelled())
    });
    assert!(cancelled.err().unwrap().is_cancelled());
    fs::write(&arc, &whole[..whole.len() / 2]).unwrap();
    let a = open(&arc, None).unwrap();
    assert!(!a.damage().is_empty());
    assert_eq!(a.read_dir(&a.root()).unwrap().len(), 1);
}

/// Unpacking what lies in front of a file must not keep the user waiting.
#[test]
fn reading_from_a_solid_archive_can_be_given_up() {
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join("x.7z"));
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a"), noise(3_000_000, 7)).unwrap();
    fs::write(src.join("b"), "last").unwrap();
    pack_dir(&src, &arc, None);
    let a = open(&arc, None).unwrap();
    // Dropped before anything came out of it.
    drop(a.open_read(&VfsPath::posix("/b"), 0).unwrap());
    let mut r = a.open_read(&VfsPath::posix("/a"), 0).unwrap();
    std::io::Read::read_exact(&mut r, &mut [0; 10]).unwrap();
    drop(r);
    assert_eq!(read(&a, "/b").unwrap(), b"last");
    assert!(read(&a, "/a").unwrap() == noise(3_000_000, 7));
}

#[test]
fn a_name_for_an_archive_that_belongs_to_a_packed_file() {
    let d = tempfile::tempdir().unwrap();
    for n in ["a", "a.zip", "b"] {
        fs::write(d.path().join(n), n).unwrap();
    }
    let (v, items) = (local(), entries(d.path()));
    let at = |n: &str| {
        Originals::new(&ctx(), &v, &items).unwrap().contain(&v, &VfsPath::local(d.path().join(n)))
    };
    assert!(at("a.zip") && !at("b.zip"));
}

/// A disk where one change of a name does not work.
struct Short {
    left: std::sync::atomic::AtomicUsize,
}
impl Vfs for Short {
    fn id(&self) -> String {
        "short".into()
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities { remote: true, ..LocalVfs.capabilities() }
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
    fn open_read(&self, p: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        LocalVfs.open_read(p, offset)
    }
    fn create(&self, p: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        LocalVfs.create(p, o)
    }
    fn remove_file(&self, p: &VfsPath) -> VfsResult<()> {
        LocalVfs.remove_file(p)
    }
    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        if self.left.fetch_sub(1, std::sync::atomic::Ordering::Relaxed) == 1 {
            return Err(VfsError::io("the connection is gone"));
        }
        LocalVfs.rename(from, to, overwrite)
    }
}

/// All parts belong together: with some new and some old ones nothing is left.
#[test]
fn the_old_parts_stay_when_the_new_ones_fail() {
    let d = tempfile::tempdir().unwrap();
    let (src, out) = (d.path().join("src"), d.path().join("out"));
    for p in [&src, &out] {
        fs::create_dir(p).unwrap();
    }
    fs::write(src.join("a"), noise(250_000, 1)).unwrap();
    let to = VfsPath::local(out.join("x.zip"));
    let o = PackOptions { volume: Some(100_000), overwrite: true, ..Default::default() };
    let make = |dst: &VfsRef| {
        pack(&ctx(), &local(), entries(&src), dst, &to, ArchiveKind::Zip, &o).map(drop)
    };
    make(&local()).unwrap();
    let old = snapshot(&out);
    assert_eq!(old.len(), 3);
    fs::write(src.join("a"), noise(350_000, 2)).unwrap();
    // Three are put aside, four take their places.
    let made = (1..20).find(|fails: &usize| {
        let dst: VfsRef = Arc::new(Short { left: (*fails).into() });
        let r = make(&dst);
        assert!(r.is_ok() || snapshot(&out) == old, "{fails}");
        r.is_ok()
    });
    assert!(made.is_some_and(|n| n > 7), "{made:?}");
    assert_eq!(snapshot(&out).len(), 4);
    fs::create_dir(d.path().join("back")).unwrap();
    unpack(open(&out.join("x.zip.001"), None).unwrap(), &d.path().join("back"));
    assert!(snapshot(&d.path().join("back")) == snapshot(&src));
}

/// Both sides as they were compared, and what has happened to them since then.
fn sync_after(name: &str, later: impl Fn(&Path, &Path)) -> (VfsResult<()>, String, String) {
    use uc_ops::sync::{Side, SyncOptions, compare};
    let d = tempfile::tempdir().unwrap();
    let (src, dir, arc) = (d.path().join("src"), d.path().join("dir"), d.path().join(name));
    for p in [&src, &dir] {
        fs::create_dir(p).unwrap();
    }
    fs::write(src.join("a"), "old").unwrap();
    let f = fs::File::options().write(true).open(src.join("a")).unwrap();
    f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
    fs::write(dir.join("a"), "newer").unwrap();
    fs::write(dir.join("b"), "b").unwrap();
    pack_dir(&src, &arc, None);
    let ar = Arc::new(open(&arc, None).unwrap());
    let left = Side { vfs: local(), path: VfsPath::local(&dir) };
    let right = Side { vfs: ar.clone(), path: VfsPath::posix("/") };
    let items = compare(&ctx(), &left, &right, &SyncOptions::default()).unwrap();
    assert!(items.iter().all(|i| i.action == uc_ops::sync::Action::ToRight), "{items:?}");
    later(&dir, &arc);
    let c = JobCtx::detached(|_| Answer::Skip);
    let o = TransferOptions::default();
    let p = PackOptions::default();
    let r = sync(&c, [&left, &right], &[None, Some(ar)], &items, false, &o, &p, &mut [false; 2]);
    let a = open(&arc, None).unwrap();
    let text = |n| String::from_utf8(read(&a, n).unwrap()).unwrap();
    (r, text("/a"), text("/b"))
}

#[test]
fn a_synchronization_changes_only_what_was_compared() {
    for name in ["x.zip", "x.tar", "x.7z"] {
        // The file here has grown: the old one stays, others are stored.
        let (r, a, b) = sync_after(name, |dir, _| fs::write(dir.join("a"), "longer now").unwrap());
        r.unwrap();
        assert_eq!((&a[..], &b[..]), ("old", "b"), "{name}");
        // The same when it is gone.
        let (r, a, b) = sync_after(name, |dir, _| fs::remove_file(dir.join("a")).unwrap());
        r.unwrap();
        assert_eq!((&a[..], &b[..]), ("old", "b"), "{name}");
        // Somebody has put a file there, which nobody has seen.
        let (r, a, b) = sync_after(name, |dir, arc| {
            let more = dir.with_file_name("more");
            fs::create_dir(&more).unwrap();
            fs::write(more.join("b"), "theirs").unwrap();
            let (v, root) = (local(), VfsPath::posix("/"));
            let add = Some((&v, entries(&more), &root));
            let (p, o) = (VfsPath::local(arc), PackOptions::default());
            update_zip(&ctx(), &v, &p, None, add, OemCodepage::default(), &o).unwrap();
        });
        assert!(r.is_err(), "{name}");
        assert_eq!((&a[..], &b[..]), ("old", "theirs"), "{name}");
    }
}

/// A mask, and directories that are kept, for what a search has found.
#[test]
fn new_names_in_an_archive() {
    for name in ["x.zip", "x.tar", "x.7z"] {
        let d = tempfile::tempdir().unwrap();
        let (src, arc) = (d.path().join("src"), d.path().join(name));
        fs::create_dir_all(src.join("one/two")).unwrap();
        fs::write(src.join("start"), "s").unwrap();
        pack_dir(&src, &arc, None);
        fs::write(src.join("one/a.txt"), "a").unwrap();
        fs::write(src.join("one/two/b.txt"), "b").unwrap();
        let found = || {
            let mut l = entries(&src.join("one"));
            l.retain(|e| !e.meta.is_dir());
            l.extend(entries(&src.join("one/two")));
            l
        };
        let (v, p, to) = (local(), VfsPath::local(&arc), VfsPath::posix("/in"));
        let add = |items, mask: &str, keep: bool| {
            let o = PackOptions {
                rename_mask: Some(mask.into()),
                keep_structure_from: keep.then(|| VfsPath::local(&src)),
                ..Default::default()
            };
            let add = Some((&v, items, &to));
            update_zip(&ctx(), &v, &p, None, add, OemCodepage::default(), &o)
        };
        add(found(), "*.bak", true).unwrap();
        add(found(), "*.old", false).unwrap();
        // Two files must not become one.
        assert!(add(found(), "same", false).is_err());
        let a = open(&arc, None).unwrap();
        for (n, want) in
            [("one/a.bak", b"a"), ("one/two/b.bak", b"b"), ("a.old", b"a"), ("b.old", b"b")]
        {
            assert_eq!(read(&a, &format!("/in/{n}")).unwrap(), want, "{name} {n}");
        }
        assert!(!a.exists(&VfsPath::posix("/in/same")).unwrap());
    }
}

#[test]
fn a_tar_without_files() {
    for (name, codec) in [("x.tar", None), ("x.tar.gz", Some(Codec::Gzip))] {
        let d = tempfile::tempdir().unwrap();
        let (src, arc) = (d.path().join("src"), d.path().join(name));
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a"), "a").unwrap();
        pack_dir(&src, &arc, None);
        remove_from_zip(&open(&arc, None).unwrap(), &arc, "/a").unwrap();
        let a = open(&arc, None).unwrap();
        assert_eq!(a.kind(), ArchiveKind::Tar(codec));
        assert!(a.read_dir(&a.root()).unwrap().is_empty() && a.can_change());
        let (v, root) = (local(), VfsPath::posix("/"));
        let (p, o) = (VfsPath::local(&arc), PackOptions::default());
        let add = Some((&v, entries(&src), &root));
        update_zip(&ctx(), &v, &p, None, add, OemCodepage::default(), &o).unwrap();
        assert_eq!(read(&open(&arc, None).unwrap(), "/a").unwrap(), b"a");
        // Zeros under another name are nothing.
        let other = d.path().join("zeros.bin");
        fs::write(&other, [0; 10240]).unwrap();
        assert!(open(&other, None).is_err());
    }
}

/// The comparison does not show what is in the directory, on neither side.
#[test]
fn a_file_and_a_directory_do_not_replace_each_other() {
    use uc_ops::sync::{Action, Side, SyncOptions, compare};
    for (name, to) in
        ["x.zip", "x.tar", "x.7z"].iter().flat_map(|n| [(n, Action::ToRight), (n, Action::ToLeft)])
    {
        let d = tempfile::tempdir().unwrap();
        let (src, dir, arc) = (d.path().join("src"), d.path().join("dir"), d.path().join(name));
        fs::create_dir_all(src.join("x")).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(src.join("y"), "y").unwrap();
        fs::write(dir.join("x"), "a file").unwrap();
        pack_dir(&src, &arc, None);
        let ar = Arc::new(open(&arc, None).unwrap());
        let left = Side { vfs: local(), path: VfsPath::local(&dir) };
        let right = Side { vfs: ar.clone(), path: VfsPath::posix("/") };
        let mut items = compare(&ctx(), &left, &right, &SyncOptions::default()).unwrap();
        items.retain(|i| i.left.is_some());
        assert_eq!(items[0].action, Action::Undecided);
        items[0].action = to;
        let (o, p) = (TransferOptions::default(), PackOptions::default());
        let c = JobCtx::detached(|_| Answer::Skip);
        let mut changed = [false; 2];
        sync(&c, [&left, &right], &[None, Some(ar)], &items, false, &o, &p, &mut changed).unwrap();
        assert_eq!(changed, [false; 2]);
        let a = open(&arc, None).unwrap();
        assert!(a.metadata(&VfsPath::posix("/x")).unwrap().is_dir(), "{name}");
        assert_eq!(fs::read(dir.join("x")).unwrap(), b"a file");
    }
}

/// What the user has chosen for the copy holds in archives, too.
#[test]
fn chosen_ways_with_files_that_are_there() {
    use uc_ops::ConflictPolicy::*;
    for name in ["x.zip", "x.tar"] {
        for (conflict, want) in [
            (Overwrite, ["longer", "n"]),
            (OverwriteOlder, ["longer", "older"]),
            (OverwriteSmaller, ["longer", "older"]),
            (OverwriteLarger, ["old", "n"]),
            (Skip, ["old", "older"]),
            (AutoRename, ["old", "older"]),
        ] {
            let d = tempfile::tempdir().unwrap();
            let (src, arc) = (d.path().join("src"), d.path().join(name));
            fs::create_dir(&src).unwrap();
            let put = |n: &str, text: &str, at: u64| {
                fs::write(src.join(n), text).unwrap();
                let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(at);
                let f = fs::File::options().write(true).open(src.join(n)).unwrap();
                f.set_modified(t).unwrap();
            };
            put("a.txt", "old", 1_700_000_000);
            put("b.txt", "older", 1_700_000_000);
            pack_dir(&src, &arc, None);
            put("a.txt", "longer", 1_700_100_000);
            put("b.txt", "n", 1_600_000_000);
            let (v, p, root) = (local(), VfsPath::local(&arc), VfsPath::posix("/"));
            let changes = Changes { add: Some((&v, entries(&src), &root)), ..Default::default() };
            let o = PackOptions { conflict, ..Default::default() };
            change(&ctx(), &v, &p, changes, OemCodepage::default(), &o).unwrap();
            let a = open(&arc, None).unwrap();
            let now = ["/a.txt", "/b.txt"].map(|n| read(&a, n).unwrap());
            assert_eq!(now, want.map(|w| w.as_bytes().to_vec()), "{name} {conflict:?}");
            let more = read(&a, "/a (2).txt").ok();
            assert_eq!(more, (conflict == AutoRename).then(|| b"longer".to_vec()));
        }
    }
}

/// The whole 7z is made again, and the other files stay hidden or read-only.
#[test]
fn a_changed_7z_keeps_attributes() {
    let d = tempfile::tempdir().unwrap();
    let arc = d.path().join("x.7z");
    let mut z = sevenz_rust2::ArchiveWriter::create(&arc).unwrap();
    for (n, attributes) in [("dir/secret", 0x27), ("empty", 0x21), ("gone", 0x20)] {
        let mut e = sevenz_rust2::ArchiveEntry::new_file(n);
        e.has_windows_attributes = true;
        e.windows_attributes = attributes;
        let text: &[u8] = if n == "empty" { b"" } else { b"text" };
        z.push_archive_entry(e, (!text.is_empty()).then_some(text)).unwrap();
    }
    z.finish().unwrap();
    let (v, p) = (local(), VfsPath::local(&arc));
    let a = open(&arc, None).unwrap();
    let gone = [VfsPath::posix("/gone")];
    let changes = Changes { remove: Some((&a, &gone)), ..Default::default() };
    change(&ctx(), &v, &p, changes, OemCodepage::default(), &PackOptions::default()).unwrap();
    let mut f = fs::File::open(&arc).unwrap();
    let now = sevenz_rust2::Archive::read(&mut f, &sevenz_rust2::Password::empty()).unwrap();
    let mut now: Vec<_> =
        now.files.iter().map(|f| (f.name.as_str(), f.windows_attributes)).collect();
    now.sort();
    assert_eq!(
        now.iter().filter(|f| f.0 != "dir").copied().collect::<Vec<_>>(),
        [("dir/secret", 0x27), ("empty", 0x21)]
    );
}

/// What is read back is what was put in, on this disk and on a server.
#[test]
fn changed_archives_are_verified() {
    for name in ["x.zip", "x.tar", "x.tar.gz", "x.7z"] {
        for password in [None, Some("secret")] {
            if password.is_some() && name.contains("tar") {
                continue;
            }
            let d = tempfile::tempdir().unwrap();
            let (src, arc) = (d.path().join("src"), d.path().join(name));
            fs::create_dir_all(src.join("dir")).unwrap();
            fs::write(src.join("a"), "old").unwrap();
            pack_dir(&src, &arc, password);
            fs::write(src.join("a"), "new").unwrap();
            fs::write(src.join("dir/b"), vec![7; 300_000]).unwrap();
            let (v, p, root) = (local(), VfsPath::local(&arc), VfsPath::posix("/"));
            let changes = Changes { add: Some((&v, entries(&src), &root)), ..Default::default() };
            let o = PackOptions {
                verify: true,
                move_files: true,
                conflict: uc_ops::ConflictPolicy::Overwrite,
                password: password.map(Into::into),
                ..Default::default()
            };
            let c = ctx();
            change(&c, &v, &p, changes, OemCodepage::default(), &o).unwrap();
            assert!(c.job.log().is_empty(), "{name} {:?}", c.job.log());
            let a = open(&arc, password).unwrap();
            assert_eq!(read(&a, "/a").unwrap(), b"new", "{name}");
            assert_eq!(read(&a, "/dir/b").unwrap().len(), 300_000);
            assert!(!src.join("a").exists() && !src.join("dir").exists());
        }
    }
}

/// A compressed tar is not unpacked for that, and a file that was skipped does
/// not spoil the rest.
#[cfg(unix)]
#[test]
fn verification_of_a_tar_needs_no_room() {
    use std::os::unix::fs::PermissionsExt;
    for name in ["x.tar", "x.tar.gz", "x.tar.zst", "x.tar.xz"] {
        for volume in [None, Some(100_000)] {
            let d = tempfile::tempdir().unwrap();
            let (src, arc) = (d.path().join("src"), d.path().join(name));
            fs::create_dir(&src).unwrap();
            fs::write(src.join("a"), noise(250_000, 3)).unwrap();
            fs::write(src.join("closed"), "x").unwrap();
            fs::set_permissions(src.join("closed"), fs::Permissions::from_mode(0o000)).unwrap();
            // The file system of macOS takes only names in UTF-8.
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::ffi::OsStrExt;
                let old = std::ffi::OsStr::from_bytes(b"p\xf8\xedli\x9a");
                fs::write(src.join(old), "old").unwrap();
            }
            let o = PackOptions {
                verify: true,
                volume,
                temp_dir: d.path().join("none"),
                ..Default::default()
            };
            let c = JobCtx::detached(|_| Answer::Skip);
            let (v, kind) = (local(), ArchiveKind::from_name(name).unwrap());
            pack(&c, &v, entries(&src), &v, &VfsPath::local(&arc), kind, &o).unwrap();
            let first = volume.map_or(arc, |_| d.path().join(format!("{name}.001")));
            assert_eq!(read(&open(&first, None).unwrap(), "/a").unwrap().len(), 250_000);
        }
    }
}

/// What the Finder calls locked is only for reading elsewhere, not hidden.
#[cfg(target_os = "macos")]
#[test]
fn a_locked_file_is_not_hidden_in_a_7z() {
    let d = tempfile::tempdir().unwrap();
    let (src, arc) = (d.path().join("src"), d.path().join("x.7z"));
    fs::create_dir(&src).unwrap();
    for (n, flag) in [("locked", "uchg"), ("secret", "hidden")] {
        fs::write(src.join(n), n).unwrap();
        let s = std::process::Command::new("chflags").arg(flag).arg(src.join(n)).status().unwrap();
        assert!(s.success());
    }
    pack_dir(&src, &arc, None);
    let s = std::process::Command::new("chflags").arg("nouchg").arg(src.join("locked")).status();
    assert!(s.unwrap().success());
    let a = open(&arc, None).unwrap();
    let get = |n: &str| {
        let m = a.metadata(&VfsPath::posix(n)).unwrap();
        (m.hidden, m.readonly)
    };
    assert_eq!((get("/locked"), get("/secret")), ((false, true), (true, false)));
}

/// A new one as well, also in several parts.
#[test]
fn new_archives_are_verified() {
    for name in ["x.zip", "x.tar", "x.tar.gz", "x.7z"] {
        for volume in [None, Some(100_000)] {
            let d = tempfile::tempdir().unwrap();
            let (src, arc) = (d.path().join("src"), d.path().join(name));
            fs::create_dir_all(src.join("dir")).unwrap();
            fs::write(src.join("a"), "text").unwrap();
            fs::write(src.join("dir/b"), noise(350_000, 5)).unwrap();
            let (v, to) = (local(), VfsPath::local(&arc));
            let o = PackOptions { verify: true, move_files: true, volume, ..Default::default() };
            let (c, kind) = (ctx(), ArchiveKind::from_name(name).unwrap());
            pack(&c, &v, entries(&src), &v, &to, kind, &o).unwrap();
            assert!(c.job.log().is_empty(), "{name} {:?}", c.job.log());
            assert!(!src.join("a").exists() && !src.join("dir").exists());
            let first = volume.map_or(arc, |_| d.path().join(format!("{name}.001")));
            assert_eq!(read(&open(&first, None).unwrap(), "/a").unwrap(), b"text");
        }
    }
}

#[cfg(unix)]
#[test]
fn what_links_lead_to_can_be_stored() {
    for name in ["x.zip", "x.tar", "x.7z"] {
        for follow_links in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let (src, arc) = (d.path().join("src"), d.path().join(name));
            fs::create_dir_all(src.join("dir")).unwrap();
            fs::write(src.join("first"), "").unwrap();
            pack_dir(&src, &arc, None);
            fs::create_dir(d.path().join("far")).unwrap();
            fs::write(d.path().join("far/file"), "text").unwrap();
            std::os::unix::fs::symlink("../../far/file", src.join("dir/link")).unwrap();
            std::os::unix::fs::symlink("../far", src.join("tree")).unwrap();
            let mut items = entries(&src);
            items.retain(|e| e.name != "first");
            let (v, p, root) = (local(), VfsPath::local(&arc), VfsPath::posix("/"));
            let changes = Changes { add: Some((&v, items, &root)), ..Default::default() };
            let o = PackOptions { follow_links, ..Default::default() };
            let c = ctx();
            change(&c, &v, &p, changes, OemCodepage::default(), &o).unwrap();
            assert!(c.job.log().is_empty(), "{:?}", c.job.log());
            let a = open(&arc, None).unwrap();
            let kind = |n: &str| a.symlink_metadata(&VfsPath::posix(n)).map(|m| m.kind).ok();
            let is_link = |n: &str| kind(n).is_some_and(|k| k.is_symlink());
            assert_eq!((is_link("/dir/link"), is_link("/tree")), (!follow_links, !follow_links));
            if follow_links {
                assert_eq!(read(&a, "/dir/link").unwrap(), b"text", "{name}");
                assert_eq!(read(&a, "/tree/file").unwrap(), b"text", "{name}");
            }
        }
    }
}
