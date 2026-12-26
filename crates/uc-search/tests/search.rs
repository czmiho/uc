use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::SystemTime,
};
use uc_core::*;
use uc_io::LocalVfs;
use uc_search::*;

fn put(root: &Path, files: &[(&str, &[u8])]) {
    for (n, c) in files {
        let p = root.join(n);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, c).unwrap();
    }
}

fn hits(root: &Path, q: &Query) -> Vec<Hit> {
    let out = Mutex::new(Vec::new());
    search(
        Scope {
            vfs: Arc::new(LocalVfs),
            roots: vec![VfsPath::local(root)],
            depth: q.depth,
            follow_links: q.follow_links,
            archives: None,
            among: None,
        },
        &q.compile(SystemTime::now()).unwrap(),
        &SearchStats::default(),
        &|| Ok(()),
        &|h| out.lock().unwrap().push(h),
    )
    .unwrap();
    out.into_inner().unwrap()
}

fn names(root: &Path, q: &Query) -> Vec<String> {
    let mut v: Vec<_> = hits(root, q)
        .iter()
        .map(|h| {
            let r = h.entry.path.relative_to(&VfsPath::local(root)).unwrap();
            r.iter().map(|n| n.to_string_lossy()).collect::<Vec<_>>().join("/")
        })
        .collect();
    v.sort();
    v
}

#[test]
fn names_depth_and_excluded_directories() {
    let d = tempfile::tempdir().unwrap();
    put(
        d.path(),
        &[("a.rs", b""), ("x/b.rs", b""), ("x/y/c.rs", b""), ("target/t.rs", b""), ("n.txt", b"")],
    );
    let mut q = Query { name: r"*.rs | target\".into(), ..Default::default() };
    assert_eq!(names(d.path(), &q), ["a.rs", "x/b.rs", "x/y/c.rs"]);
    q.depth = Some(1);
    assert_eq!(names(d.path(), &q), ["a.rs", "x/b.rs"]);
    q.depth = Some(0);
    assert_eq!(names(d.path(), &q), ["a.rs"]);
    let q = Query {
        name: "x".into(),
        attrs: AttrFilter { directory: Some(true), ..Default::default() },
        ..Default::default()
    };
    assert_eq!(names(d.path(), &q), ["x"]);
}

#[test]
fn content_and_negation() {
    let d = tempfile::tempdir().unwrap();
    put(d.path(), &[("a", b"hello World"), ("s/b", b"nothing"), ("s/c", b"\0\0world")]);
    let mut q = Query {
        text: Some(TextQuery { pattern: "world".into(), ..Default::default() }),
        ..Default::default()
    };
    assert_eq!(names(d.path(), &q), ["a", "s/c"]);
    q.text.as_mut().unwrap().negate = true;
    assert_eq!(names(d.path(), &q), ["s/b"]);
}

#[cfg(unix)]
#[test]
fn links_cycles_and_pipes() {
    use std::os::unix::fs::symlink;
    let d = tempfile::tempdir().unwrap();
    put(d.path(), &[("a/f", b"text")]);
    symlink("..", d.path().join("a/up")).unwrap();
    symlink("a", d.path().join("b")).unwrap();
    #[cfg(target_os = "linux")]
    uc_io::local::make_fifo(&d.path().join("pipe"), 0o600).unwrap();
    let mut q = Query {
        text: Some(TextQuery { pattern: "text".into(), ..Default::default() }),
        ..Default::default()
    };
    assert_eq!(names(d.path(), &q), ["a/f"]);
    q.follow_links = true;
    assert_eq!(hits(d.path(), &q).len(), 1, "each directory is searched once");
}

#[test]
fn duplicates() {
    let d = tempfile::tempdir().unwrap();
    let big: Vec<u8> = (0..100_000u32).map(|i| i as u8).collect();
    let mut middle = big.clone();
    middle[50_000] ^= 1; // same size, same beginning and end
    put(
        d.path(),
        &[
            ("1/big", &big),
            ("2/BIG", &big),
            ("3/big", &middle),
            ("other", &big),
            ("s1", b"abc"),
            ("s2", b"abc"),
            ("s3", b"abd"),
            ("e1", b""),
            ("e2", b""),
        ],
    );
    let run = |same_name, same_size, same_content| {
        let dup = Duplicates { same_name, same_size, same_content };
        let q = Query { duplicates: Some(dup), ..Default::default() };
        let mut h = hits(d.path(), &q);
        h.sort_by(|a, b| a.entry.path.cmp(&b.entry.path));
        let mut g: Vec<Vec<String>> = Vec::new();
        for h in find_duplicates(h, dup, &|| Ok(())).unwrap() {
            let i = h.group.unwrap() as usize;
            g.resize(g.len().max(i), vec![]);
            g[i - 1].push(
                h.entry
                    .path
                    .relative_to(&VfsPath::local(d.path()))
                    .unwrap()
                    .iter()
                    .map(|n| n.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
        g
    };
    assert_eq!(
        run(false, false, true),
        vec![vec!["1/big", "2/BIG", "other"], vec!["e1", "e2"], vec!["s1", "s2"]]
    );
    assert_eq!(run(true, false, false), vec![vec!["1/big", "2/BIG", "3/big"]]);
    assert_eq!(run(true, false, true), vec![vec!["1/big", "2/BIG"]]);
}

#[test]
fn cancel_stops_everything() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..200 {
        put(d.path(), &[(&format!("{i}/f"), b"x")]);
    }
    let n = std::sync::atomic::AtomicU32::new(0);
    let r = search(
        Scope {
            vfs: Arc::new(LocalVfs),
            roots: vec![VfsPath::local(d.path())],
            depth: None,
            follow_links: false,
            archives: None,
            among: None,
        },
        &Query::default().compile(SystemTime::now()).unwrap(),
        &SearchStats::default(),
        &|| {
            if n.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 20 {
                Err(VfsError::cancelled())
            } else {
                Ok(())
            }
        },
        &|_| {},
    );
    assert!(r.unwrap_err().is_cancelled());
    assert!(n.into_inner() < 100);
}

#[test]
fn result_list_is_live() {
    let d = tempfile::tempdir().unwrap();
    put(d.path(), &[("a/f", b"1"), ("b/f", b"22")]);
    let origin = VfsPath::local(d.path());
    let h = hits(d.path(), &Query { name: "f".into(), ..Default::default() });
    let l = ListVfs::from_hits(Arc::new(LocalVfs), "Search".into(), origin.clone(), h);
    let labels = |l: &ListVfs| {
        let mut v: Vec<_> =
            l.read_dir(&l.root()).unwrap().iter().map(|e| e.display_name()).collect();
        v.sort();
        v
    };
    assert_eq!(labels(&l), ["a/f", "b/f"]);
    // Operations go to the real files.
    let real = l.underlying().unwrap();
    real.remove_file(&origin.join("a").join("f")).unwrap();
    assert_eq!(labels(&l), ["b/f"]);
    let (from, to) = (origin.join("b").join("f"), origin.join("b").join("g"));
    real.rename(&from, &to, false).unwrap();
    l.renamed(&std::collections::HashMap::from([(from.clone(), to.clone())]));
    assert_eq!(labels(&l), ["b/g"]);
}

#[test]
fn presets_round_trip() {
    let mut p = Presets::default();
    p.items.insert(
        "big logs".into(),
        Query {
            name: "*.log".into(),
            size: SizeFilter::parse("> 10 MB"),
            date: DateFilter::NotOlderThan { count: 3, unit: TimeUnit::Weeks },
            text: Some(TextQuery { pattern: "\"quoted\"".into(), ..Default::default() }),
            duplicates: Some(Duplicates { same_content: true, ..Default::default() }),
            ..Default::default()
        },
    );
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("searches.toml");
    config::save(&f, &p).unwrap();
    assert_eq!(config::load::<Presets>(&f).unwrap(), p);
}

#[test]
fn text_across_chunks_and_in_a_chosen_encoding() {
    let d = tempfile::tempdir().unwrap();
    let mut big = b"0123456\n".repeat((1 << 17) - 1);
    big.extend(b"xxbegin\nend");
    // "ž" in ISO 8859-2, where Windows-1250 has another character.
    // The same with a first line longer than what is searched again.
    let mut long = vec![b'x'; (1 << 20) - 6];
    long.extend(b"begin\nend");
    put(d.path(), &[("long", &long)]);
    put(d.path(), &[("big", &big), ("latin", b"p\xf8\xedli\xb9 \xbelu\xbb")]);
    let mut t = TextQuery { pattern: r"begin\nend".into(), ..Default::default() };
    t.mode = TextMode::Regex;
    let q = Query { text: Some(t.clone()), ..Default::default() };
    assert_eq!(names(d.path(), &q), ["big", "long"]);
    // No line starts where the second search does.
    t.pattern = "(?m)^x{9}$|^x{70000}$".into();
    assert!(names(d.path(), &Query { text: Some(t.clone()), ..Default::default() }).is_empty());
    t.pattern = "příliš žluť".into();
    t.encodings = vec![uc_core::text::TextEncoding::Iso8859_2];
    assert_eq!(names(d.path(), &Query { text: Some(t), ..Default::default() }), ["latin"]);
}

#[test]
fn exchanged_names_in_a_result_list() {
    let d = tempfile::tempdir().unwrap();
    put(d.path(), &[("a", b"1"), ("b", b"22")]);
    let vfs: VfsRef = std::sync::Arc::new(LocalVfs);
    let root = VfsPath::local(d.path());
    let l = ListVfs::from_hits(vfs, "x".into(), root.clone(), hits(d.path(), &Query::default()));
    let (a, b) = (root.join("a"), root.join("b"));
    l.renamed(&std::collections::HashMap::from([(a.clone(), b.clone()), (b, a)]));
    let mut got: Vec<_> = l.read_dir(&l.root()).unwrap().iter().map(|e| e.display_name()).collect();
    got.sort();
    assert_eq!(got, ["a", "b"]);
}

/// An archive in which every directory leads to itself twice.
struct Loops;

impl Vfs for Loops {
    fn id(&self) -> String {
        "loops".into()
    }
    fn label(&self) -> String {
        String::new()
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities::READ_ONLY
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }
    fn read_dir(&self, p: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        let link = |n| {
            let m = FileMetadata::new(FileKind::Symlink { to_dir: true }, 0);
            FileEntry::new(p.join(n), m)
        };
        Ok(vec![link("a"), link("b")])
    }
    fn symlink_metadata(&self, _: &VfsPath) -> VfsResult<FileMetadata> {
        Ok(FileMetadata::new(FileKind::Dir, 0))
    }
    fn metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
        self.symlink_metadata(p)
    }
    fn open_read(&self, _: &VfsPath, _: u64) -> VfsResult<Box<dyn std::io::Read + Send>> {
        Err(VfsError::unsupported("reading"))
    }
}

#[test]
fn links_in_an_archive_do_not_multiply() {
    let d = tempfile::tempdir().unwrap();
    put(d.path(), &[("x.tar", b"")]);
    let stats = SearchStats::default();
    let q = Query { follow_links: true, ..Default::default() };
    let open = |_: &VfsRef, _: &FileEntry, _: &(dyn Fn() -> VfsResult<()> + Sync)| {
        Some(Arc::new(Loops) as VfsRef)
    };
    let scope = Scope {
        vfs: Arc::new(LocalVfs),
        roots: vec![VfsPath::local(d.path())],
        depth: None,
        follow_links: true,
        archives: Some(Archives { is_archive: |n| n.ends_with(".tar"), open: &open }),
        among: None,
    };
    search(scope, &q.compile(SystemTime::now()).unwrap(), &stats, &|| Ok(()), &|_| {}).unwrap();
    assert_eq!(stats.dirs.load(std::sync::atomic::Ordering::Relaxed), 4);
}

#[test]
fn searches_among_earlier_results() {
    let d = tempfile::tempdir().unwrap();
    put(
        d.path(),
        &[("a.txt", b"one"), ("s/b.txt", b"two"), ("s/c.txt", b"one"), ("gone.txt", b"one")],
    );
    put(d.path(), &[("in/x.txt", b"one"), ("in/y.txt", b"two"), ("in.tar", b"")]);
    let first = hits(d.path(), &Query { name: "*.txt | in\\ c.txt".into(), ..Default::default() });
    fs::remove_file(d.path().join("gone.txt")).unwrap();
    let mut among: Vec<_> = first.into_iter().map(|h| (h.entry, None)).collect();
    // A directory stands for the content of the archive.
    let dir = d.path().join("in");
    let open = |_: &VfsRef, _: &FileEntry, _: &(dyn Fn() -> VfsResult<()> + Sync)| {
        Some(Arc::new(LocalVfs) as VfsRef)
    };
    let tar = VfsPath::local(d.path().join("in.tar"));
    let tar = Box::new(FileEntry::new(tar.clone(), LocalVfs.metadata(&tar).unwrap()));
    for e in LocalVfs.read_dir(&VfsPath::local(&dir)).unwrap() {
        among.push((e, Some(tar.clone())));
    }
    let text = TextQuery { pattern: "one".into(), ..Default::default() };
    let q = Query { text: Some(text), ..Default::default() };
    let out = Mutex::new(Vec::new());
    let stats = SearchStats::default();
    let scope = Scope {
        vfs: Arc::new(LocalVfs),
        roots: Vec::new(),
        depth: None,
        follow_links: false,
        archives: Some(Archives { is_archive: |_| false, open: &open }),
        among: Some(among),
    };
    let q = q.compile(SystemTime::now()).unwrap();
    search(scope, &q, &stats, &|| Ok(()), &|h| {
        out.lock().unwrap().push((h.entry.name.to_string_lossy().into_owned(), h.archive.is_some()))
    })
    .unwrap();
    let mut found = out.into_inner().unwrap();
    found.sort();
    assert_eq!(found, [("a.txt".to_string(), false), ("x.txt".to_string(), true)]);
    assert_eq!(stats.errors.load(std::sync::atomic::Ordering::Relaxed), 1);
}
