use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime},
};
use uc_core::{mask::Mask, *};
use uc_io::{LocalVfs, copy};
use uc_ops::{delete::delete, *};

/// A "remote" file system on top of a real directory, with faults on demand.
struct Faulty {
    root: PathBuf,
    /// Fail with this kind after so many written/read bytes, n times.
    write_fault: Mutex<Option<(VfsErrorKind, usize, u32)>>,
    read_fault: Mutex<Option<(VfsErrorKind, usize, u32)>>,
    deny: Mutex<HashMap<String, VfsErrorKind>>,
    read_offsets: Mutex<Vec<u64>>,
    opens: AtomicU32,
    /// Like S3: a file appears when it is finished, and nothing is renamed.
    atomic: bool,
    /// Writes one byte wrong and tells nobody.
    damaged: AtomicBool,
    /// Copies files by itself, and moves them like S3 does.
    copies: AtomicBool,
    copied: AtomicU32,
    /// Seems to be another disk.
    disk: Mutex<Option<String>>,
    /// Happens right before the error above.
    before_fault: Hook,
}

type Hook = Mutex<Option<Arc<dyn Fn() + Send + Sync>>>;

/// Goes to its place at the end.
struct Upload(Box<dyn VfsWrite>, tempfile::TempPath, VfsPath, bool);
impl Write for Upload {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl VfsWrite for Upload {
    fn finish(self: Box<Self>) -> VfsResult<()> {
        self.0.finish()?;
        LocalVfs.rename(&VfsPath::local(self.1.to_path_buf()), &self.2, self.3)
    }
}

impl Faulty {
    fn atomic(root: &Path) -> Arc<Self> {
        Arc::new(Self { atomic: true, ..Arc::into_inner(Self::new(root)).unwrap() })
    }
    fn new(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            root: root.into(),
            write_fault: Mutex::default(),
            read_fault: Mutex::default(),
            deny: Mutex::default(),
            read_offsets: Mutex::default(),
            opens: AtomicU32::new(0),
            atomic: false,
            damaged: AtomicBool::new(false),
            copies: AtomicBool::new(false),
            copied: AtomicU32::new(0),
            disk: Mutex::default(),
            before_fault: Mutex::default(),
        })
    }
    fn map(&self, p: &VfsPath) -> VfsPath {
        VfsPath::local(self.root.join(p.as_posix().unwrap().trim_start_matches('/')))
    }
    fn denied(&self, op: &str) -> VfsResult<()> {
        match self.deny.lock().unwrap().get(op) {
            Some(k) => Err(VfsError::new(*k, "injected")),
            None => Ok(()),
        }
    }
}

struct Damaged(Box<dyn VfsWrite>);
impl Write for Damaged {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let mut b = b.to_vec();
        b[0] ^= 1;
        self.0.write_all(&b)?;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl VfsWrite for Damaged {
    fn finish(self: Box<Self>) -> VfsResult<()> {
        self.0.finish()
    }
}

struct Limited<T> {
    inner: T,
    left: Option<(VfsErrorKind, usize)>,
    hook: Option<Arc<dyn Fn() + Send + Sync>>,
}
impl<T> Limited<T> {
    fn arm(inner: T, f: &Mutex<Option<(VfsErrorKind, usize, u32)>>, hook: &Hook) -> Self {
        let mut f = f.lock().unwrap();
        let left = f.map(|(k, n, _)| (k, n));
        *f = f.and_then(|(k, n, times)| (times > 1).then_some((k, n, times - 1)));
        Self { inner, left, hook: hook.lock().unwrap().clone() }
    }
    fn take(&mut self, want: usize) -> io::Result<usize> {
        match &mut self.left {
            None => Ok(want),
            Some((k, 0)) => {
                if let Some(f) = self.hook.take() {
                    f();
                }
                Err(VfsError::new(*k, "injected").into())
            }
            Some((_, n)) => {
                let k = want.min(*n);
                *n -= k;
                Ok(k)
            }
        }
    }
}
impl Read for Limited<Box<dyn Read + Send>> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.take(b.len())?;
        self.inner.read(&mut b[..n])
    }
}
impl Write for Limited<Box<dyn VfsWrite>> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.take(b.len())?;
        self.inner.write(&b[..n])
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
impl VfsWrite for Limited<Box<dyn VfsWrite>> {
    fn finish(self: Box<Self>) -> VfsResult<()> {
        self.inner.finish()
    }
}

impl Faulty {
    /// What is in `disk` seems to be somewhere else.
    fn moved(&self, p: &VfsPath, mut m: FileMetadata) -> FileMetadata {
        let disk = self.disk.lock().unwrap();
        if disk.as_ref().is_some_and(|d| p.to_string().split('/').any(|x| x == d)) {
            m.id = m.id.map(|i| FileId { dev: i.dev + 1, ..i });
        }
        m
    }
}

impl Vfs for Faulty {
    fn id(&self) -> String {
        format!("faulty:{}", self.root.display())
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities {
            trash: false,
            remote: true,
            rename: !self.atomic,
            rename_copies: self.copies.load(Relaxed),
            append: !self.atomic,
            atomic_create: self.atomic,
            ..LocalVfs.capabilities()
        }
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }
    fn read_dir(&self, p: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        let l = LocalVfs.read_dir(&self.map(p))?;
        let entry = |e: FileEntry| {
            let p = p.join(&e.name);
            let meta = self.moved(&p, e.meta);
            FileEntry::new(p, meta)
        };
        Ok(l.into_iter().map(entry).collect())
    }
    fn symlink_metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
        Ok(self.moved(p, LocalVfs.symlink_metadata(&self.map(p))?))
    }
    fn metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
        Ok(self.moved(p, LocalVfs.metadata(&self.map(p))?))
    }
    fn open_read(&self, p: &VfsPath, o: u64) -> VfsResult<Box<dyn Read + Send>> {
        self.denied("read")?;
        self.opens.fetch_add(1, Relaxed);
        self.read_offsets.lock().unwrap().push(o);
        Ok(Box::new(Limited::arm(
            LocalVfs.open_read(&self.map(p), o)?,
            &self.read_fault,
            &self.before_fault,
        )))
    }
    fn create(&self, p: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        self.denied("create")?;
        if self.atomic {
            assert!(o.append_at.is_none());
            let to = self.map(p);
            if !o.overwrite && LocalVfs.exists(&to)? {
                return Err(VfsError::new(VfsErrorKind::AlreadyExists, "exists"));
            }
            let t = tempfile::NamedTempFile::new_in(self.root.parent().unwrap())?;
            let w = Limited::arm(Box::new(t.reopen()?) as _, &self.write_fault, &self.before_fault);
            return Ok(Box::new(Upload(Box::new(w), t.into_temp_path(), to, o.overwrite)));
        }
        let w = LocalVfs.create(&self.map(p), o)?;
        if self.damaged.load(Relaxed) {
            return Ok(Box::new(Damaged(w)));
        }
        Ok(Box::new(Limited::arm(w, &self.write_fault, &self.before_fault)))
    }
    fn windows_names(&self, _: &VfsPath) -> bool {
        true
    }
    fn mkdir(&self, p: &VfsPath) -> VfsResult<()> {
        LocalVfs.mkdir(&self.map(p))
    }
    fn remove_file(&self, p: &VfsPath) -> VfsResult<()> {
        self.denied("remove")?;
        LocalVfs.remove_file(&self.map(p))
    }
    fn remove_dir(&self, p: &VfsPath) -> VfsResult<()> {
        LocalVfs.remove_dir(&self.map(p))
    }
    fn rename(&self, a: &VfsPath, b: &VfsPath, o: bool) -> VfsResult<()> {
        self.denied("rename")?;
        let ours = |p: &VfsPath| p.to_string().contains(copy::TEMP_PREFIX);
        if self.copies.load(Relaxed) && !ours(a) {
            self.copy_file(a, b, o)?;
            return self.remove_file(a);
        }
        LocalVfs.rename(&self.map(a), &self.map(b), o)
    }
    fn copy_file(&self, a: &VfsPath, b: &VfsPath, o: bool) -> VfsResult<()> {
        if !self.copies.load(Relaxed) {
            return Err(VfsError::unsupported("copying"));
        }
        if !o && self.exists(b)? {
            return Err(VfsError::new(VfsErrorKind::AlreadyExists, "exists"));
        }
        self.copied.fetch_add(1, Relaxed);
        let mut data = fs::read(self.map(a).as_local().unwrap())?;
        if self.damaged.load(Relaxed) {
            data[0] ^= 1;
        }
        Ok(fs::write(self.map(b).as_local().unwrap(), data)?)
    }
    fn read_link(&self, p: &VfsPath) -> VfsResult<OsString> {
        LocalVfs.read_link(&self.map(p))
    }
    fn symlink(&self, t: &OsString, l: &VfsPath) -> VfsResult<()> {
        self.denied("symlink")?;
        LocalVfs.symlink(t, &self.map(l))
    }
    fn set_mode(&self, p: &VfsPath, m: u32) -> VfsResult<()> {
        LocalVfs.set_mode(&self.map(p), m)
    }
    fn set_modified(&self, p: &VfsPath, t: SystemTime) -> VfsResult<()> {
        LocalVfs.set_modified(&self.map(p), t)
    }
}

struct Env {
    _t: tempfile::TempDir,
    a: PathBuf,
    b: PathBuf,
}

fn env() -> Env {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    Env { _t: t, a, b }
}

fn put(root: &Path, files: &[(&str, &str)]) {
    for (n, c) in files {
        let p = root.join(n);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, c).unwrap();
    }
}

/// `path` or `path=content`, `path>target` for links; sorted.
fn tree(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            let n = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let m = p.symlink_metadata().unwrap();
            if m.is_symlink() {
                out.push(format!("{n}>{}", fs::read_link(&p).unwrap().display()));
            } else if m.is_dir() {
                out.push(n);
                stack.push(p);
            } else if m.is_file() {
                out.push(format!("{n}={}", fs::read_to_string(&p).unwrap()));
            } else {
                out.push(format!("{n}|"));
            }
        }
    }
    out.sort();
    out
}

fn list(v: &dyn Vfs, dir: &VfsPath) -> Vec<FileEntry> {
    let mut l = v.read_dir(dir).unwrap();
    l.sort_by(|a, b| a.name.cmp(&b.name));
    l
}

fn transfer(a: &Path, b: &Path, mv: bool) -> Transfer {
    let src = VfsPath::local(a);
    Transfer {
        items: list(&LocalVfs, &src),
        src: Arc::new(LocalVfs),
        dst: Arc::new(LocalVfs),
        dst_dir: VfsPath::local(b),
        rename_to: None,
        keep_structure_from: None,
        remove_source: mv,
        options: TransferOptions { retry_delay: Duration::from_millis(1), ..Default::default() },
    }
}

fn never(q: &Question) -> Answer {
    panic!("unexpected question {q:?}")
}

fn run(t: &Transfer, f: impl Fn(&Question) -> Answer + Send + Sync + 'static) -> VfsResult<JobCtx> {
    let c = JobCtx::detached(f);
    t.run(&c)?;
    let p = c.job.progress();
    assert_eq!((p.files_done, p.bytes_done), (p.files_total, p.bytes_total), "progress adds up");
    Ok(c)
}

const SAMPLE: &[(&str, &str)] = &[("d/x/deep.txt", "1"), ("d/y.txt", "22"), ("top.txt", "333")];

/// With a limit of one byte per second, the job stands after its first block
/// until the limit is lifted.
fn under_way(j: &Job) {
    let end = Instant::now() + Duration::from_secs(30);
    while j.progress().bytes_done == 0 {
        assert!(!j.state().is_finished() && Instant::now() < end, "{:?}", j.state());
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn copy_and_move_trees_everywhere() {
    for remote_src in [false, true] {
        for remote_dst in [false, true] {
            for mv in [false, true] {
                let e = env();
                put(&e.a, SAMPLE);
                fs::create_dir(e.a.join("empty")).unwrap();
                let before = tree(&e.a);
                let mut t = transfer(&e.a, &e.b, mv);
                if remote_src {
                    t.src = Faulty::new(&e.a);
                    t.items = list(&*t.src, &VfsPath::posix("/"));
                }
                if remote_dst {
                    t.dst = Faulty::new(&e.b);
                    t.dst_dir = VfsPath::posix("/");
                }
                run(&t, never).unwrap();
                assert_eq!(tree(&e.b), before, "{remote_src} {remote_dst} {mv}");
                assert_eq!(tree(&e.a), if mv { vec![] } else { before });
            }
        }
    }
}

#[test]
fn an_hour_makes_nothing_older() {
    for (ignore_hour, gap, want) in
        [(false, 3600, "new"), (true, 3600, "old"), (true, 3601, "old"), (true, 7200, "new")]
    {
        let e = env();
        put(&e.a, &[("f", "new")]);
        put(&e.b, &[("f", "old")]);
        let earlier = SystemTime::now() - Duration::from_secs(gap);
        let f = fs::File::options().write(true).open(e.b.join("f")).unwrap();
        f.set_modified(earlier).unwrap();
        let mut t = transfer(&e.a, &e.b, false);
        t.options.conflict = ConflictPolicy::OverwriteOlder;
        t.options.io.ignore_hour = ignore_hour;
        // Asks for nothing when the disk cannot be pulled out.
        t.options.io.flush_removable = true;
        run(&t, never).unwrap();
        assert_eq!(tree(&e.b), [format!("f={want}")], "{ignore_hour} {gap}");
    }
}

#[test]
fn conflicts() {
    let cases: &[(Answer, &str, &[&str])] = &[
        (Answer::Overwrite, "new", &["f.txt=new"]),
        (Answer::Skip, "new", &["f.txt=old"]),
        (Answer::Rename("g".into()), "new", &["f.txt=old", "g=new"]),
        (Answer::AutoRenameAll, "new", &["f (2).txt=new", "f.txt=old"]),
        (Answer::OverwriteOlderAll, "new", &["f.txt=old"]),
        (Answer::OverwriteSmallerAll, "longer", &["f.txt=longer"]),
        (Answer::OverwriteSmallerAll, "new", &["f.txt=old"]),
        (Answer::OverwriteLargerAll, "n", &["f.txt=n"]),
        (Answer::OverwriteLargerAll, "new", &["f.txt=old"]),
    ];
    for remote in [false, true] {
        for mv in [false, true] {
            for (a, content, want) in cases {
                let e = env();
                put(&e.a, &[("f.txt", content)]);
                put(&e.b, &[("f.txt", "old")]);
                // The target is newer than the source.
                let old = SystemTime::now() - Duration::from_secs(1000);
                fs::File::options()
                    .write(true)
                    .open(e.a.join("f.txt"))
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
                let mut t = transfer(&e.a, &e.b, mv);
                if remote {
                    t.dst = Faulty::new(&e.b);
                    t.dst_dir = VfsPath::posix("/");
                }
                let a2 = a.clone();
                run(&t, move |q| {
                    assert!(matches!(q, Question::Conflict { suggested_name, .. }
                        if suggested_name == "f (2).txt"));
                    a2.clone()
                })
                .unwrap();
                assert_eq!(tree(&e.b), *want, "{a:?} {remote} {mv}");
                let skipped = want[..] == ["f.txt=old"];
                assert_eq!(tree(&e.a).is_empty(), mv && !skipped, "{a:?}");
            }
        }
    }
}

#[test]
fn merge_directories_and_type_clashes() {
    for mv in [false, true] {
        let e = env();
        put(&e.a, &[("d/a", "1"), ("d/same", "new"), ("clash/in", "x"), ("file", "f")]);
        put(&e.b, &[("d/b", "2"), ("d/same", "old"), ("clash", "a file"), ("file/keep", "k")]);
        // `clash`: directory over file -> renamed. `file`: file over directory
        // must never delete the directory, even with "overwrite".
        let t = transfer(&e.a, &e.b, mv);
        run(&t, |q| match q {
            Question::Conflict { target, .. } if target.path.file_name().unwrap() == "clash" => {
                Answer::Rename("clash2".into())
            }
            Question::Conflict { .. } => Answer::Overwrite,
            Question::Error { error } => {
                assert_eq!(error.kind, VfsErrorKind::IsADirectory);
                Answer::Skip
            }
        })
        .unwrap();
        assert_eq!(
            tree(&e.b),
            [
                "clash2",
                "clash2/in=x",
                "clash=a file",
                "d",
                "d/a=1",
                "d/b=2",
                "d/same=new",
                "file",
                "file/keep=k"
            ]
        );
        assert_eq!(tree(&e.a).len(), if mv { 1 } else { 6 });
    }
}

#[test]
fn skipped_directory_keeps_its_source() {
    let e = env();
    put(&e.a, &[("d/x", "1"), ("d/y/z", "2")]);
    put(&e.b, &[("d", "file")]);
    run(&transfer(&e.a, &e.b, true), |_| Answer::Skip).unwrap();
    assert_eq!(tree(&e.b), ["d=file"]);
    assert_eq!(tree(&e.a), ["d", "d/x=1", "d/y", "d/y/z=2"]);
}

#[test]
fn into_itself_is_refused() {
    let e = env();
    put(&e.a, &[("d/sub/x", "1")]);
    let t = transfer(&e.a, &e.a.join("d/sub"), false);
    let err = run(&t, never).err().unwrap();
    assert_eq!(err.kind, VfsErrorKind::InvalidInput);
    #[cfg(unix)]
    {
        let mut t = t;
        std::os::unix::fs::symlink(e.a.join("d/sub"), e.b.join("alias")).unwrap();
        t.dst_dir = VfsPath::local(e.b.join("alias"));
        t.remove_source = true;
        assert_eq!(run(&t, never).err().unwrap().kind, VfsErrorKind::InvalidInput);
    }
    assert_eq!(tree(&e.a), ["d", "d/sub", "d/sub/x=1"]);
}

#[cfg(unix)]
#[test]
fn links_pipes_and_hard_links() {
    use std::os::unix::fs::{MetadataExt, symlink};
    let e = env();
    put(&e.a, &[("d/f", "data")]);
    fs::hard_link(e.a.join("d/f"), e.a.join("d/hard")).unwrap();
    symlink("f", e.a.join("d/rel")).unwrap();
    symlink("missing", e.a.join("d/dangling")).unwrap();
    symlink("l2", e.a.join("d/l1")).unwrap();
    symlink("l1", e.a.join("d/l2")).unwrap();
    symlink("..", e.a.join("d/up")).unwrap();
    let mut pipe = false;
    if cfg!(target_os = "linux") {
        uc_io::local::make_fifo(&e.a.join("d/pipe"), 0o600).unwrap();
        pipe = true;
    }
    run(&transfer(&e.a, &e.b, false), never).unwrap();
    assert_eq!(tree(&e.b), tree(&e.a));
    let ino = |n: &str| fs::metadata(e.b.join(n)).unwrap().ino();
    assert_eq!(ino("d/f"), ino("d/hard"));
    assert_eq!(tree(&e.b).contains(&"d/pipe|".to_string()), pipe);
    // Deleting removes the links, not their targets.
    let c = JobCtx::detached(never);
    put(&e.a, &[("outside/keep", "k")]);
    symlink(e.a.join("outside"), e.b.join("d/out")).unwrap();
    delete(&c, &LocalVfs, list(&LocalVfs, &VfsPath::local(&e.b)), true).unwrap();
    assert!(tree(&e.b).is_empty());
    assert!(e.a.join("outside/keep").exists());
}

#[test]
fn follow_links_copies_content() {
    #[cfg(unix)]
    {
        let e = env();
        put(&e.a, &[("f", "data")]);
        std::os::unix::fs::symlink("f", e.a.join("l")).unwrap();
        let mut t = transfer(&e.a, &e.b, false);
        t.options.follow_links = true;
        run(&t, never).unwrap();
        assert_eq!(tree(&e.b), ["f=data", "l=data"]);
    }
}

#[test]
fn faults_leave_nothing_behind() {
    use VfsErrorKind::*;
    for kind in [NoSpace, PermissionDenied, Io] {
        for on_write in [true, false] {
            for exists in [false, true] {
                let e = env();
                put(&e.a, &[("f", &"x".repeat(600_000)), ("g", "ok")]);
                if exists {
                    put(&e.b, &[("f", "old")]);
                }
                let (src, dst) = (Faulty::new(&e.a), Faulty::new(&e.b));
                let f = Some((kind, 300_000, 1));
                *(if on_write { &dst.write_fault } else { &src.read_fault }).lock().unwrap() = f;
                let mut t = transfer(&e.a, &e.b, true);
                (t.src, t.dst, t.dst_dir) = (src.clone(), dst, VfsPath::posix("/"));
                t.items = list(&*src, &VfsPath::posix("/"));
                t.options.conflict = ConflictPolicy::Overwrite;
                let c = run(&t, move |q| match q {
                    Question::Error { error } => {
                        assert_eq!(error.kind, kind);
                        Answer::Skip
                    }
                    q => panic!("{q:?}"),
                })
                .unwrap();
                let want: &[&str] = if exists { &["f=old", "g=ok"] } else { &["g=ok"] };
                assert_eq!(tree(&e.b), want);
                assert_eq!(tree(&e.a).len(), 1, "failed file stays, moved file is gone");
                assert_eq!((c.job.log().len(), c.job.skipped()), (1, 1));
            }
        }
    }
}

#[test]
fn retry_after_an_error_succeeds() {
    let e = env();
    put(&e.a, &[("f", "content")]);
    let dst = Faulty::new(&e.b);
    *dst.write_fault.lock().unwrap() = Some((VfsErrorKind::NoSpace, 3, 1));
    let mut t = transfer(&e.a, &e.b, false);
    (t.dst, t.dst_dir) = (dst, VfsPath::posix("/"));
    run(&t, |_| Answer::Retry).unwrap();
    assert_eq!(tree(&e.b), ["f=content"]);
}

#[test]
fn lost_connection_resumes_where_it_stopped() {
    let e = env();
    let data: String = (0..200_000).map(|i| format!("{i},")).collect();
    put(&e.a, &[("f", &data)]);
    let src = Faulty::new(&e.a);
    *src.read_fault.lock().unwrap() = Some((VfsErrorKind::Connection, 400_000, 2));
    let mut t = transfer(&e.a, &e.b, false);
    t.src = src.clone();
    t.items = list(&*src, &VfsPath::posix("/"));
    run(&t, never).unwrap();
    assert!(fs::read_to_string(e.b.join("f")).unwrap() == data);
    // Each time the last 64 KB are read again and compared.
    let again = 400_000 - 65_536;
    assert_eq!(*src.read_offsets.lock().unwrap(), [0, again, 2 * again]);

    // Giving up keeps the partial file; the next attempt continues it.
    fs::remove_file(e.b.join("f")).unwrap();
    *src.read_fault.lock().unwrap() = Some((VfsErrorKind::Connection, 400_000, 1));
    t.options.retries = 0;
    let c = JobCtx::detached(|_| Answer::Cancel);
    assert!(t.run(&c).unwrap_err().is_cancelled());
    assert!(!e.b.join("f").exists());
    src.read_offsets.lock().unwrap().clear();
    run(&t, never).unwrap();
    assert_eq!(*src.read_offsets.lock().unwrap(), [400_000 - 65_536]);
    assert!(fs::read_to_string(e.b.join("f")).unwrap() == data);

    // Nor what somebody has done to the partial file.
    fs::remove_file(e.b.join("f")).unwrap();
    *src.read_fault.lock().unwrap() = Some((VfsErrorKind::Connection, 400_000, 1));
    assert!(t.run(&JobCtx::detached(|_| Answer::Cancel)).unwrap_err().is_cancelled());
    let part = fs::read_dir(&e.b).unwrap().next().unwrap().unwrap().path();
    let mut b = fs::read(&part).unwrap();
    b[399_000] ^= 1;
    fs::write(&part, b).unwrap();
    src.read_offsets.lock().unwrap().clear();
    run(&t, never).unwrap();
    assert_eq!(*src.read_offsets.lock().unwrap(), [400_000 - 65_536, 0]);
    assert!(fs::read_to_string(e.b.join("f")).unwrap() == data);
    assert_eq!(fs::read_dir(&e.b).unwrap().count(), 1);

    // A changed source must not be glued to the old beginning.
    fs::remove_file(e.b.join("f")).unwrap();
    *src.read_fault.lock().unwrap() = Some((VfsErrorKind::Connection, 400_000, 1));
    let _ = t.run(&JobCtx::detached(|_| Answer::Cancel));
    fs::write(e.a.join("f"), data.replace('1', "2")).unwrap();
    t.items = list(&*src, &VfsPath::posix("/"));
    run(&t, never).unwrap();
    assert!(fs::read_to_string(e.b.join("f")).unwrap() == data.replace('1', "2"));
}

#[test]
fn failed_source_removal_does_not_copy_twice() {
    let e = env();
    put(&e.a, &[("f", "1")]);
    let src = Faulty::new(&e.a);
    src.deny.lock().unwrap().insert("remove".into(), VfsErrorKind::PermissionDenied);
    let mut t = transfer(&e.a, &e.b, true);
    t.src = src.clone();
    t.items = list(&*src, &VfsPath::posix("/"));
    run(&t, |q| {
        assert!(matches!(q, Question::Error { .. }));
        Answer::Skip
    })
    .unwrap();
    assert_eq!(src.opens.load(Relaxed), 1);
    assert_eq!((tree(&e.a), tree(&e.b)), (vec!["f=1".to_string()], vec!["f=1".to_string()]));
}

#[test]
fn structure_and_rename_to() {
    let e = env();
    put(&e.a, SAMPLE);
    let flat = walk::flat(&LocalVfs, &VfsPath::local(&e.a), None, &|| Ok(())).unwrap();
    assert_eq!(
        flat.iter().filter_map(|e| e.label.clone()).collect::<Vec<_>>(),
        ["d/x/deep.txt", "d/y.txt", "top.txt"]
    );
    let mut t = transfer(&e.a, &e.b, false);
    t.items = flat;
    t.keep_structure_from = Some(VfsPath::local(&e.a));
    run(&t, never).unwrap();
    assert_eq!(tree(&e.a), tree(&e.b));
    let e2 = env();
    put(&e2.a, &[("f", "1")]);
    let mut t = transfer(&e2.a, &e2.b, true);
    t.rename_to = Some("g".into());
    run(&t, never).unwrap();
    assert_eq!(tree(&e2.b), ["g=1"]);
    t.rename_to = Some("../evil".into());
    assert!(run(&t, never).is_err());
}

#[test]
fn background_cancel_is_clean() {
    let e = env();
    put(&e.a, &[("f", &"x".repeat(3_000_000))]);
    let m = JobManager::default();
    let mut t = transfer(&e.a, &e.b, false);
    t.options.io.use_clone = false;
    let q = t.queue_name();
    let j = m.submit("copy", q, Start::Queue, move |c| {
        c.job.set_speed_limit(1);
        t.run(c)
    });
    under_way(&j);
    j.set_paused(true);
    j.set_paused(false);
    j.cancel();
    assert_eq!(j.wait(), JobState::Cancelled);
    assert!(tree(&e.b).is_empty());
}

/// The server has stored the file, but its answer got lost. That is no reason
/// for a question.
#[test]
fn a_file_that_has_arrived_is_not_a_stranger() {
    let content = "x".repeat(300_000);
    for (verify, foreign) in [(false, false), (true, false), (true, true)] {
        let e = env();
        put(&e.a, &[("f", &content)]);
        let dst = Faulty::atomic(&e.b);
        *dst.write_fault.lock().unwrap() = Some((VfsErrorKind::Connection, 200_000, 1));
        let (to, c) = (e.b.join("f"), if foreign { "y".repeat(300_000) } else { content.clone() });
        *dst.before_fault.lock().unwrap() = Some(Arc::new(move || fs::write(&to, &c).unwrap()));
        let mut t = transfer(&e.a, &e.b, true);
        (t.dst, t.dst_dir) = (dst, VfsPath::posix("/"));
        t.options.io.verify_after_copy = verify;
        let asked = Arc::new(AtomicU32::new(0));
        let count = asked.clone();
        let c = JobCtx::detached(move |_| {
            count.fetch_add(1, Relaxed);
            Answer::Skip
        });
        t.run(&c).unwrap();
        assert_eq!(asked.load(Relaxed), foreign as u32, "{verify} {foreign}");
        assert_eq!(e.a.join("f").exists(), foreign);
        let p = c.job.progress();
        assert_eq!((p.files_done, p.bytes_done), (p.files_total, p.bytes_total));
    }
}

/// An answer for all files holds for all parts of a job. What an earlier part
/// has made is not replaced: both files are there in the end.
#[test]
fn parts_of_a_job_share_answers() {
    let e = env();
    put(&e.a, &[("1/f", "1"), ("1/x", "1"), ("2/g", "2"), ("2/x", "2")]);
    put(&e.b, &[("f", "old"), ("g", "old")]);
    let asked = Arc::new(Mutex::new(0));
    let count = asked.clone();
    let c = JobCtx::detached(move |_| {
        *count.lock().unwrap() += 1;
        Answer::OverwriteAll
    });
    let mut answers = uc_ops::transfer::Answers::default();
    for d in ["1", "2"] {
        transfer(&e.a.join(d), &e.b, false).run_part(&c, &mut answers).unwrap();
    }
    assert_eq!(tree(&e.b), ["f=1", "g=2", "x (2)=2", "x=1"]);
    assert_eq!(*asked.lock().unwrap(), 1);
}

/// Looking at the files before the first one is deleted can be stopped.
#[test]
fn deleting_can_be_cancelled_early() {
    let e = env();
    put(&e.a, &[("a", "1"), ("b", "2")]);
    let c = JobCtx::detached(never);
    c.job.cancel();
    let items = list(&LocalVfs, &VfsPath::local(&e.a));
    let visible = delete(&c, &LocalVfs, items, true).unwrap_err();
    assert_eq!(visible.kind, VfsErrorKind::Cancelled);
    assert_eq!(tree(&e.a), ["a=1", "b=2"]);
}

#[test]
fn make_directories() {
    let e = env();
    let base = VfsPath::local(&e.a);
    assert_eq!(make_dirs(&LocalVfs, &base, "a/b/c|d").unwrap(), "a");
    assert_eq!(make_dirs(&LocalVfs, &base, "a/b/e").unwrap(), "a");
    assert_eq!(tree(&e.a), ["a", "a/b", "a/b/c", "a/b/e", "d"]);
    assert_eq!(make_dirs(&LocalVfs, &base, "d").unwrap_err().kind, VfsErrorKind::AlreadyExists);
    assert!(make_dirs(&LocalVfs, &base, "../x").is_err());
    assert!(make_dirs(&LocalVfs, &base, " ").is_err());
}

#[test]
fn deep_tree_does_not_overflow() {
    let e = env();
    let mut p = e.a.clone();
    // macOS refuses paths over 1024 bytes.
    for _ in 0..if cfg!(target_os = "macos") { 400 } else { 1200 } {
        p.push("d");
        LocalVfs.mkdir(&VfsPath::local(&p)).unwrap();
    }
    run(&transfer(&e.a, &e.b, false), never).unwrap();
    let copy = VfsPath::local(e.b.join(p.strip_prefix(&e.a).unwrap()));
    assert!(LocalVfs.metadata(&copy).unwrap().is_dir());
    let c = JobCtx::detached(never);
    delete(&c, &LocalVfs, list(&LocalVfs, &VfsPath::local(&e.b)), true).unwrap();
    assert!(tree(&e.b).is_empty());
}

#[test]
fn checksums() {
    use uc_io::hash::Algorithm;
    let e = env();
    put(&e.a, SAMPLE);
    let base = VfsPath::local(&e.a);
    let c = JobCtx::detached(never);
    let l =
        checksum::create(&c, &LocalVfs, &base, list(&LocalVfs, &base), Algorithm::Sha256).unwrap();
    fs::write(e.a.join("top.txt"), "changed").unwrap();
    fs::remove_file(e.a.join("d/y.txt")).unwrap();
    let v = checksum::verify(&c, &LocalVfs, &base, &l, Algorithm::Sha256).unwrap();
    use checksum::Verdict::*;
    assert!(matches!(&v[..], [(_, Ok), (_, Unreadable(_)), (_, Mismatch)]), "{v:?}");
}

#[test]
fn windows_names() {
    let p = |n: &str| uc_core::path::windows_name_problem(n.as_ref()).is_some();
    for n in ["CON", "nul.txt", "com1", "a.", "a ", "a:b", "x?"] {
        assert!(p(n), "{n}");
    }
    for n in ["CONSOLE", "com10", "com", "a.b", "č"] {
        assert!(!p(n), "{n}");
    }
}

/// Other systems store such names, but say so.
#[cfg(unix)]
#[test]
fn windows_names_are_reported() {
    let e = env();
    put(&e.a, &[("d/a:b", "1"), ("d/fine", "2"), ("nul.txt", "3")]);
    let mut t = transfer(&e.a, &e.b, false);
    assert!(run(&t, never).unwrap().job.log().is_empty(), "a Linux or macOS disk");
    (t.dst, t.dst_dir) = (Faulty::new(&e.b), VfsPath::posix("/"));
    t.options.conflict = ConflictPolicy::Overwrite;
    let log = run(&t, never).unwrap().job.log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(tree(&e.b), tree(&e.a));
}

/// Another volume to move to; the usual temporary directory is on a disk or
/// on its own tmpfs.
fn other_volume(e: &Env) -> Option<tempfile::TempDir> {
    let id = |p: &Path| LocalVfs.metadata(&VfsPath::local(p)).unwrap().id.unwrap().dev;
    let found = [env!("CARGO_TARGET_TMPDIR"), "/dev/shm"]
        .iter()
        .filter_map(|d| tempfile::tempdir_in(d).ok())
        .find(|d| id(d.path()) != id(&e.a));
    // Elsewhere there may be only one disk.
    assert!(found.is_some() || !cfg!(target_os = "linux"), "no other volume to test with");
    found
}

#[test]
fn moves_between_volumes() {
    let e = env();
    let Some(other) = other_volume(&e) else { return };
    put(&e.a, &[("d/x", "1"), ("d/e/y", "2"), ("z", "3")]);
    fs::create_dir(e.a.join("empty")).unwrap();
    let before = tree(&e.a);
    run(&transfer(&e.a, other.path(), true), never).unwrap();
    assert_eq!(tree(other.path()), before);
    assert!(tree(&e.a).is_empty());
}

/// Somebody else writes to a file while it is being moved.
#[test]
fn changed_source_is_not_removed() {
    let e = env();
    let Some(other) = other_volume(&e) else { return };
    put(&e.a, &[("f", &"x".repeat(3 << 20))]);
    let mut t = transfer(&e.a, other.path(), true);
    t.options.io.direct_io_threshold = 1;
    t.options.io.buffer_size = 64 << 10;
    let m = JobManager::default();
    let f = e.a.join("f");
    let job = m.submit("move", "q", Start::Now, move |c| {
        c.job.set_speed_limit(1);
        t.run(c)
    });
    under_way(&job);
    fs::OpenOptions::new().append(true).open(&f).unwrap().write_all(b"new").unwrap();
    job.set_speed_limit(0);
    assert_eq!(job.wait(), JobState::Done);
    assert!(fs::read(&f).unwrap().ends_with(b"xnew"));
    assert_eq!(job.log().len(), 1, "{:?}", job.log());
    assert_eq!(job.skipped(), 0);
}

#[cfg(unix)]
#[test]
fn followed_links_to_directories() {
    use std::os::unix::fs::symlink;
    let e = env();
    let outside = e.a.parent().unwrap().join("outside");
    put(&outside, &[("f", "data")]);
    symlink(&outside, e.a.join("l")).unwrap();
    let mut t = transfer(&e.a, &e.b, false);
    t.options.follow_links = true;
    run(&t, never).unwrap();
    assert_eq!(tree(&e.b), ["l", "l/f=data"]);
    let e3 = env();
    let mut t = transfer(&e.a, &e3.b, false);
    t.options.follow_links = true;
    t.options.only = Some(Mask::parse("f"));
    run(&t, never).unwrap();
    assert_eq!(tree(&e3.b), ["l", "l/f=data"]);

    // A move must not empty a directory that only a link leads to.
    let e2 = env();
    let mut t = transfer(&e.a, &e2.b, true);
    t.options.follow_links = true;
    run(&t, never).unwrap();
    assert_eq!(tree(&outside), ["f=data"]);
    assert_eq!(tree(&e2.b), [format!("l>{}", outside.display())]);

    // A link to its own parent ends somehow, with an answer or without.
    let e = env();
    put(&e.a, &[("d/f", "x")]);
    symlink("..", e.a.join("d/up")).unwrap();
    let mut t = transfer(&e.a, &e.b, false);
    t.options.follow_links = true;
    let _ = run(&t, |_| Answer::SkipAll);
    assert_eq!(fs::read_to_string(e.b.join("d/f")).unwrap(), "x");
}

/// While a question waits, a link takes the place of a directory that is still
/// to be deleted or moved.
#[cfg(unix)]
#[test]
fn exchanged_directory_is_not_entered() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    for mv in [false, true] {
        let e = env();
        let other = other_volume(&e);
        if mv && other.is_none() {
            return;
        }
        put(&e.a, &[("a/locked", "1"), ("b/report", "2")]);
        put(&e.b, &[("report", "foreign")]);
        let mode = |m| fs::set_permissions(e.a.join("a"), fs::Permissions::from_mode(m)).unwrap();
        mode(0o555);
        if fs::write(e.a.join("a/probe"), "").is_ok() {
            // Running as root, nothing is refused.
            return;
        }
        let (a, b) = (e.a.clone(), e.b.clone());
        let c = JobCtx::detached(move |_| {
            if a.join("b").is_dir() && !a.join("b").is_symlink() {
                fs::rename(a.join("b"), a.join("old")).unwrap();
                symlink(&b, a.join("b")).unwrap();
            }
            Answer::Skip
        });
        if mv {
            transfer(&e.a, other.as_ref().unwrap().path(), true).run(&c).unwrap();
        } else {
            delete(&c, &LocalVfs, list(&LocalVfs, &VfsPath::local(&e.a)), true).unwrap();
        }
        mode(0o755);
        assert_eq!(tree(&e.b), ["report=foreign"], "move: {mv}");
        assert!(e.a.join("old/report").exists());
    }
}

/// The name of a partial file can be guessed.
#[cfg(unix)]
#[test]
fn exchanged_partial_file_leads_nowhere() {
    let data = "0123456789".repeat(150_000);
    for hard in [false, true] {
        for victim in ["short".to_string(), "same".repeat(300_000), "long".repeat(400_000)] {
            let e = env();
            put(&e.a, &[("f", &data)]);
            put(&e.b, &[("victim", &victim)]);
            let src = Faulty::new(&e.a);
            *src.read_fault.lock().unwrap() = Some((VfsErrorKind::Connection, 1_200_000, 1));
            let mut t = transfer(&e.a, &e.b, false);
            t.src = src.clone();
            t.items = list(&*src, &VfsPath::posix("/"));
            t.options.retries = 0;
            t.run(&JobCtx::detached(|_| Answer::Cancel)).unwrap_err();
            let is_part = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().starts_with(".uc");
            let mut names = fs::read_dir(&e.b).unwrap().map(|e| e.unwrap().path());
            let part = names.find(is_part).unwrap();
            fs::remove_file(&part).unwrap();
            if hard {
                fs::hard_link(e.b.join("victim"), &part).unwrap();
            } else {
                std::os::unix::fs::symlink("victim", &part).unwrap();
            }
            let c = JobCtx::detached(|_| Answer::Retry);
            t.run(&c).unwrap();
            assert!(fs::read_to_string(e.b.join("victim")).unwrap() == victim, "{hard}");
            assert!(fs::read_to_string(e.b.join("f")).unwrap() == data);
            assert_eq!(fs::read_dir(&e.b).unwrap().count(), 2);
        }
    }
}

#[cfg(unix)]
#[test]
fn new_version_of_a_hard_link_is_moved_as_such() {
    let e = env();
    let Some(other) = other_volume(&e) else { return };
    put(&e.a, &[("a", "old"), ("b", "")]);
    fs::hard_link(e.a.join("a"), e.a.join("z")).unwrap();
    let t = transfer(&e.a, other.path(), true);
    // Saved by an editor after the list was made.
    put(&e.a, &[("new", "new")]);
    fs::rename(e.a.join("new"), e.a.join("z")).unwrap();
    let ask = |q: &Question| match q {
        Question::Error { .. } => Answer::Retry,
        q => panic!("{q:?}"),
    };
    t.run(&JobCtx::detached(ask)).unwrap();
    assert_eq!(tree(other.path()), ["a=old", "b=", "z=new"]);
}

#[cfg(unix)]
#[test]
fn exchanged_directory_of_a_search_result_is_not_entered() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let e = env();
    put(&e.a, &[("a/locked", "1"), ("b/report", "2")]);
    put(&e.b, &[("report", "foreign")]);
    let mode = |m| fs::set_permissions(e.a.join("a"), fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    if fs::write(e.a.join("a/probe"), "").is_ok() {
        return;
    }
    // Files, not the directories they are in.
    let items = ["a", "b"].map(|d| list(&LocalVfs, &VfsPath::local(e.a.join(d)))).concat();
    let (a, b) = (e.a.clone(), e.b.clone());
    let c = JobCtx::detached(move |_| {
        if !a.join("b").is_symlink() {
            fs::rename(a.join("b"), a.join("old")).unwrap();
            symlink(&b, a.join("b")).unwrap();
        }
        Answer::Skip
    });
    delete(&c, &LocalVfs, items, true).unwrap();
    mode(0o755);
    assert_eq!(tree(&e.b), ["report=foreign"]);
}

/// The source cannot be removed at first, and is edited before trying again.
#[cfg(unix)]
#[test]
fn source_changed_while_waiting_is_not_removed() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    let Some(other) = other_volume(&e) else { return };
    put(&e.a, &[("d/f", "old")]);
    let d = e.a.join("d");
    fs::set_permissions(&d, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(d.join("probe"), "").is_ok() {
        return;
    }
    let t = transfer(&d, other.path(), true);
    let f = d.clone();
    let c = JobCtx::detached(move |_| {
        fs::write(f.join("f"), "edited").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
        Answer::Retry
    });
    t.run(&c).unwrap();
    assert_eq!(tree(&e.a), ["d", "d/f=edited"]);
    assert_eq!(tree(other.path()), ["f=old"]);
}

#[cfg(unix)]
#[test]
fn hard_links_survive_a_move_to_another_volume() {
    use std::os::unix::fs::MetadataExt;
    let e = env();
    let Some(other) = other_volume(&e) else { return };
    put(&e.a, &[("a", "x")]);
    fs::hard_link(e.a.join("a"), e.a.join("z")).unwrap();
    run(&transfer(&e.a, other.path(), true), never).unwrap();
    let ino = |n: &str| fs::metadata(other.path().join(n)).unwrap().ino();
    assert_eq!(ino("a"), ino("z"));
    assert!(tree(&e.a).is_empty());
}

#[test]
fn appends_to_a_file_but_not_to_itself() {
    for mv in [false, true] {
        let e = env();
        put(&e.a, &[("f", "two")]);
        put(&e.b, &[("f", "one")]);
        let append = |q: &Question| {
            assert!(matches!(q, Question::Conflict { can_append: true, .. }));
            Answer::Append
        };
        run(&transfer(&e.a, &e.b, mv), append).unwrap();
        assert_eq!(tree(&e.b), ["f=onetwo"]);
        assert_eq!(tree(&e.a).is_empty(), mv);
    }
    let e = env();
    put(&e.a, &[("f", "one")]);
    fs::hard_link(e.a.join("f"), e.b.join("f")).unwrap();
    let refuse = |q: &Question| {
        assert!(matches!(q, Question::Conflict { can_append: false, .. }));
        Answer::Append
    };
    run(&transfer(&e.a, &e.b, false), refuse).unwrap();
    assert_eq!(tree(&e.a), ["f=one"]);

    // It becomes the same file while the question is on the screen.
    let e = env();
    put(&e.a, &[("f", "one")]);
    put(&e.b, &[("f", "two")]);
    let (a, b) = (e.a.join("f"), e.b.join("f"));
    let swap = move |q: &Question| match q {
        Question::Conflict { .. } => {
            fs::remove_file(&a).unwrap();
            fs::hard_link(&b, &a).unwrap();
            Answer::Append
        }
        _ => Answer::Cancel,
    };
    assert!(run(&transfer(&e.a, &e.b, false), swap).is_err());
    assert_eq!(tree(&e.b), ["f=two"]);
}

#[test]
fn only_files_of_one_kind() {
    for mv in [false, true] {
        let e = env();
        let all = [("a.txt", "1"), ("b.jpg", "2"), ("d/e/c.txt", "3"), ("d/x.jpg", "4")];
        put(&e.a, &all);
        put(&e.a, &[("jpg/only.jpg", "5"), ("skip/s.txt", "6")]);
        let mut t = transfer(&e.a, &e.b, mv);
        t.options.only = Some(Mask::parse("*.txt | skip\\"));
        run(&t, |_| Answer::Cancel).unwrap();
        assert_eq!(tree(&e.b), ["a.txt=1", "d", "d/e", "d/e/c.txt=3"]);
        assert_eq!(tree(&e.a).len(), if mv { 7 } else { 10 });
    }
}

/// Straight under the real name, so the old file must survive every failure.
#[test]
fn writing_without_a_temporary_file() {
    let new = |old: bool| {
        let e = env();
        put(&e.a, &[("f", "new content"), ("g", "g")]);
        if old {
            put(&e.b, &[("f", "old")]);
        }
        let dst = Faulty::atomic(&e.b);
        let mut t = transfer(&e.a, &e.b, false);
        t.dst = dst.clone();
        t.dst_dir = VfsPath::posix("/");
        t.options.conflict = ConflictPolicy::Overwrite;
        (e, dst, t)
    };
    for old in [false, true] {
        let (e, _, t) = new(old);
        run(&t, never).unwrap();
        assert_eq!(tree(&e.b), ["f=new content", "g=g"]);
        // Full in the middle.
        let (e, dst, t) = new(old);
        *dst.write_fault.lock().unwrap() = Some((VfsErrorKind::NoSpace, 3, 1));
        run(&t, |_| Answer::Skip).unwrap();
        assert_eq!(tree(&e.b), if old { vec!["f=old", "g=g"] } else { vec!["g=g"] });
        // The connection comes back.
        let (e, dst, t) = new(old);
        *dst.write_fault.lock().unwrap() = Some((VfsErrorKind::Connection, 3, 2));
        run(&t, never).unwrap();
        assert_eq!(tree(&e.b), ["f=new content", "g=g"]);
        // The source ends too soon.
        let (e, _, mut t) = new(old);
        let src = Faulty::new(&e.a);
        t.items = list(&*src, &VfsPath::posix("/"));
        t.src = src;
        t.items[0].meta.size += 1;
        run(&t, |_| Answer::Skip).unwrap();
        assert_eq!(tree(&e.b), if old { vec!["f=old", "g=g"] } else { vec!["g=g"] });
    }
    // Somebody else writes there while the copy is under way.
    let (e, _, mut t) = new(true);
    t.options.conflict = ConflictPolicy::Ask;
    t.items.truncate(1);
    put(&e.a, &[("f", &"x".repeat(3 << 20))]);
    t.items = vec![list(&LocalVfs, &VfsPath::local(&e.a)).remove(0)];
    let (file, asked) = (e.b.join("f"), Arc::new(AtomicU32::new(0)));
    let n = asked.clone();
    let c = Arc::new(JobCtx::detached(move |_| match n.fetch_add(1, Relaxed) {
        0 => Answer::Overwrite,
        _ => Answer::Skip,
    }));
    c.job.set_speed_limit(1);
    std::thread::scope(|s| {
        s.spawn(|| t.run(&c).unwrap());
        under_way(&c.job);
        fs::write(file, "by somebody else").unwrap();
        c.job.set_speed_limit(0);
    });
    assert_eq!(asked.load(Relaxed), 2);
    assert_eq!(tree(&e.b), ["f=by somebody else"]);
}

/// Both a copy and a move, on this computer and as if on a server.
#[cfg(unix)]
fn each_way(f: impl Fn(bool, bool)) {
    for mv in [false, true] {
        for remote in [false, true] {
            f(mv, remote);
        }
    }
}

#[cfg(unix)]
#[test]
fn link_never_replaces_what_it_leads_to() {
    use std::os::unix::fs::symlink;
    each_way(|mv, remote| {
        let e = env();
        put(&e.b, &[("f", "data")]);
        symlink("../b/f", e.a.join("f")).unwrap();
        let mut t = transfer(&e.a, &e.b, mv);
        if remote {
            let v = Faulty::new(e.a.parent().unwrap());
            t.items = list(&*v, &VfsPath::posix("/a"));
            t.dst_dir = VfsPath::posix("/b");
            (t.src, t.dst) = (v.clone(), v);
        }
        t.options.conflict = ConflictPolicy::Overwrite;
        let c = run(&t, |q| match q {
            Question::Error { error } => {
                assert_eq!(error.kind, VfsErrorKind::InvalidInput);
                Answer::Skip
            }
            q => panic!("{q:?}"),
        })
        .unwrap();
        assert_eq!(c.job.skipped(), 1);
        assert_eq!((tree(&e.a), tree(&e.b)), (vec!["f>../b/f".into()], vec!["f=data".into()]));
    });
}

#[cfg(unix)]
#[test]
fn link_that_cannot_be_made_leaves_the_target() {
    let e = env();
    put(&e.b, &[("f", "data")]);
    std::os::unix::fs::symlink("elsewhere", e.a.join("f")).unwrap();
    let mut t = transfer(&e.a, &e.b, false);
    let v = Faulty::new(&e.b);
    v.deny.lock().unwrap().insert("symlink".into(), VfsErrorKind::PermissionDenied);
    (t.dst, t.dst_dir) = (v.clone(), VfsPath::posix("/"));
    t.options.conflict = ConflictPolicy::Overwrite;
    run(&t, |_| Answer::Skip).unwrap();
    assert_eq!(tree(&e.b), ["f=data"]);
    v.deny.lock().unwrap().clear();
    run(&t, never).unwrap();
    assert_eq!(tree(&e.b), ["f>elsewhere"]);
}

#[cfg(unix)]
#[test]
fn onto_itself() {
    use std::os::unix::fs::symlink;
    for policy in [ConflictPolicy::Overwrite, ConflictPolicy::AutoRename] {
        for mv in [false, true] {
            let e = env();
            put(&e.a, &[("d/f", "1")]);
            symlink("f", e.a.join("d/l")).unwrap();
            symlink(&e.a, e.b.join("alias")).unwrap();
            let before = tree(&e.a);
            // Under its own path, through a link, and a link in the way.
            symlink(e.a.join("d"), e.b.join("d")).unwrap();
            for to in [e.a.clone(), e.b.join("alias"), e.b.clone()] {
                let mut t = transfer(&e.a, &to, mv);
                t.options.conflict = policy;
                let _ = run(&t, |_| Answer::Skip);
                // A copy next to the original gets another name.
                let copy = e.a.join("d (2)");
                if policy == ConflictPolicy::AutoRename && !mv && to == e.a {
                    assert_eq!(tree(&copy), tree(&e.a.join("d")));
                    std::fs::remove_dir_all(&copy).unwrap();
                }
                assert_eq!(tree(&e.a), before, "{policy:?} {mv} {to:?}");
            }
            // A single link.
            let mut t = transfer(&e.a.join("d"), &e.b.join("alias/d"), mv);
            t.items.retain(|i| i.name == "l");
            t.options.conflict = ConflictPolicy::Overwrite;
            let _ = run(&t, |_| Answer::Skip);
            assert_eq!(tree(&e.a), before);
        }
    }
}

#[test]
fn same_names_from_different_directories() {
    for remote in [false, true] {
        for mv in [false, true] {
            for upfront in [false, true] {
                let e = env();
                // `x` is moved as a whole, and meets another one.
                put(
                    &e.a,
                    &[("1/f.txt", "one"), ("2/f.txt", "two"), ("1/x/y", "3"), ("2/x/y", "4")],
                );
                put(&e.b, &[("f.txt", "old")]);
                let mut t = transfer(&e.a, &e.b, mv);
                t.items = ["1", "2"]
                    .iter()
                    .flat_map(|d| list(&LocalVfs, &VfsPath::local(e.a.join(d))))
                    .collect();
                if remote {
                    (t.dst, t.dst_dir) = (Faulty::new(&e.b), VfsPath::posix("/"));
                }
                if upfront {
                    t.options.conflict = ConflictPolicy::Overwrite;
                }
                let c = run(&t, |_| Answer::OverwriteAll).unwrap();
                assert_eq!(tree(&e.b), ["f (2).txt=two", "f.txt=one", "x", "x/y (2)=4", "x/y=3"]);
                assert_eq!(c.job.log().len(), 2);
            }
        }
    }
}

#[test]
fn target_changed_while_the_question_was_open() {
    for remote in [false, true] {
        for mv in [false, true] {
            let e = env();
            put(&e.a, &[("f", "new")]);
            put(&e.b, &[("f", "old")]);
            let mut t = transfer(&e.a, &e.b, mv);
            if remote {
                let v = Faulty::new(e.a.parent().unwrap());
                t.items = list(&*v, &VfsPath::posix("/a"));
                t.dst_dir = VfsPath::posix("/b");
                (t.src, t.dst) = (v.clone(), v);
            }
            let (asked, f) = (AtomicU32::new(0), e.b.join("f"));
            run(&t, move |q| {
                assert!(matches!(q, Question::Conflict { .. }));
                if asked.fetch_add(1, Relaxed) == 0 {
                    fs::write(&f, "somebody else's").unwrap();
                    return Answer::Overwrite;
                }
                Answer::Skip
            })
            .unwrap();
            assert_eq!(tree(&e.b), ["f=somebody else's"], "{remote} {mv}");
            assert_eq!(tree(&e.a), ["f=new"]);
        }
    }
}

#[test]
fn overwriting_all_does_not_turn_files_into_directories() {
    let e = env();
    put(&e.a, &[("d/f", "1"), ("g", "2")]);
    put(&e.b, &[("d", "a file"), ("g", "old")]);
    let mut t = transfer(&e.a, &e.b, false);
    t.options.conflict = ConflictPolicy::Overwrite;
    run(&t, |q| match q {
        Question::Conflict { target, .. } if target.path.file_name().unwrap() == "d" => {
            Answer::Skip
        }
        q => panic!("{q:?}"),
    })
    .unwrap();
    assert_eq!(tree(&e.b), ["d=a file", "g=2"]);
}

/// A name that looks like that of a partial file is not our partial file.
#[test]
fn a_file_named_like_a_partial_one_is_replaced_safely() {
    let e = env();
    let name = ".uc-part-report";
    put(&e.a, &[(name, "new content")]);
    put(&e.b, &[(name, "old")]);
    let dst = Faulty::atomic(&e.b);
    let mut t = transfer(&e.a, &e.b, true);
    (t.dst, t.dst_dir) = (dst.clone(), VfsPath::posix("/"));
    t.options.conflict = ConflictPolicy::Overwrite;
    *dst.write_fault.lock().unwrap() = Some((VfsErrorKind::NoSpace, 3, 1));
    run(&t, |_| Answer::Skip).unwrap();
    assert_eq!(fs::read_to_string(e.b.join(name)).unwrap(), "old");
    assert_eq!(fs::read_to_string(e.a.join(name)).unwrap(), "new content");
    run(&t, never).unwrap();
    assert_eq!(fs::read_to_string(e.b.join(name)).unwrap(), "new content");
    assert!(!e.a.join(name).exists());
}

/// The disk says that all is well, but it is not.
#[test]
fn a_damaged_copy_is_found_out() {
    let e = env();
    put(&e.a, &[("f", "new content")]);
    put(&e.b, &[("f", "old")]);
    let dst = Faulty::new(&e.b);
    dst.damaged.store(true, Relaxed);
    let mut t = transfer(&e.a, &e.b, true);
    (t.dst, t.dst_dir) = (dst.clone(), VfsPath::posix("/"));
    t.options.conflict = ConflictPolicy::Overwrite;
    t.options.io.verify_after_copy = true;
    let asked = Arc::new(AtomicU32::new(0));
    let n = asked.clone();
    run(&t, move |q| {
        assert!(matches!(q, Question::Error { .. }), "{q:?}");
        n.fetch_add(1, Relaxed);
        Answer::Skip
    })
    .unwrap();
    assert_eq!(asked.load(Relaxed), 1);
    assert_eq!((tree(&e.a), tree(&e.b)), (vec!["f=new content".into()], vec!["f=old".into()]));
    dst.damaged.store(false, Relaxed);
    run(&t, never).unwrap();
    assert_eq!(tree(&e.b), ["f=new content"]);
}

/// The names were chosen from a list; by now they may belong to others.
#[cfg(unix)]
#[test]
fn exchanged_files_are_asked_about() {
    let e = env();
    put(&e.a, &[("f", "seen"), ("g", "seen"), ("was-file", "seen"), ("grown", "1")]);
    let mut moving = transfer(&e.a, &e.b, true);
    fs::remove_file(e.a.join("was-file")).unwrap();
    // While the old one is there, so that they cannot have the same number.
    put(&e.a, &[("new", "another"), ("was-file/in", "unseen"), ("grown", "12")]);
    fs::rename(e.a.join("new"), e.a.join("f")).unwrap();
    let ask = |answer: Answer| {
        move |q: &Question| match q {
            Question::Error { .. } => answer.clone(),
            q => panic!("{q:?}"),
        }
    };
    let items = moving.items.clone();
    let c = JobCtx::detached(ask(Answer::Skip));
    delete(&c, &LocalVfs, items.iter().filter(|i| i.name != "grown").cloned().collect(), true)
        .unwrap();
    assert_eq!(c.job.skipped(), 2);
    assert_eq!(tree(&e.a), ["f=another", "grown=12", "was-file", "was-file/in=unseen"]);
    moving.items.retain(|i| i.name != "g");
    assert_eq!(run(&moving, ask(Answer::SkipAll)).unwrap().job.skipped(), 2);
    assert_eq!(tree(&e.b), ["grown=12"]);
    run(
        &{
            moving.items.retain(|i| i.name != "grown");
            moving
        },
        ask(Answer::Retry),
    )
    .unwrap();
    assert_eq!(tree(&e.b), ["f=another", "grown=12", "was-file", "was-file/in=unseen"]);
}

#[cfg(unix)]
#[test]
fn pipe_replaces_a_file_and_hard_links_stay() {
    let e = env();
    uc_io::local::make_fifo(&e.a.join("p"), 0o600).unwrap();
    put(&e.b, &[("p", "file")]);
    let mut t = transfer(&e.a, &e.b, false);
    t.options.conflict = ConflictPolicy::Overwrite;
    run(&t, never).unwrap();
    assert_eq!(tree(&e.b), ["p|"]);

    let e = env();
    put(&e.a, &[("f", "1")]);
    fs::hard_link(e.a.join("f"), e.b.join("f")).unwrap();
    let mut t = transfer(&e.a, &e.b, true);
    t.options.conflict = ConflictPolicy::Overwrite;
    assert_eq!(run(&t, |_| Answer::Skip).unwrap().job.skipped(), 1);
    assert_eq!((tree(&e.a), tree(&e.b)), (vec!["f=1".into()], vec!["f=1".to_string()]));
}

#[cfg(unix)]
#[test]
fn deletes_another_disk_only_after_a_question() {
    for go_on in [false, true] {
        let e = env();
        put(&e.a, &[("d/disk/file", "1"), ("d/other/file", "2"), ("d/file", "3")]);
        let v = Faulty::new(&e.a);
        *v.disk.lock().unwrap() = Some("disk".into());
        let c = JobCtx::detached(move |q| match q {
            Question::Error { error } if error.path.as_deref() == Some("/d/disk") => {
                if go_on {
                    Answer::Retry
                } else {
                    Answer::Skip
                }
            }
            q => panic!("{q:?}"),
        });
        delete(&c, &*v, list(&*v, &VfsPath::posix("/")), true).unwrap();
        let left: &[&str] = if go_on { &[] } else { &["d", "d/disk", "d/disk/file=1"] };
        assert_eq!(tree(&e.a), left);
        assert_eq!(c.job.skipped(), !go_on as usize);
    }
}

#[cfg(unix)]
#[test]
fn permissions_of_the_others_change_when_one_file_fails() {
    use std::os::unix::fs::PermissionsExt;
    use uc_ops::attributes::Change;
    let e = env();
    put(&e.a, &[("1", ""), ("2", ""), ("3", ""), ("d/4", "")]);
    let items = list(&LocalVfs, &VfsPath::local(&e.a));
    fs::remove_file(e.a.join("2")).unwrap();
    // Changed since it was listed; only the wanted bit is to be different.
    fs::set_permissions(e.a.join("3"), fs::Permissions::from_mode(0o700)).unwrap();
    let c = JobCtx::detached(|q| match q {
        Question::Error { error } if error.kind == VfsErrorKind::NotFound => Answer::Skip,
        q => panic!("{q:?}"),
    });
    let change = Change { set: 0o004, deep: true, ..Change::default() };
    change.run(&c, &LocalVfs, items).unwrap();
    let mode = |f: &str| fs::metadata(e.a.join(f)).unwrap().permissions().mode() & 0o777;
    assert!(["1", "d/4"].iter().all(|f| mode(f) & 4 == 4));
    assert_eq!((mode("3"), c.job.skipped()), (0o704, 1));
}

/// Somebody moves the partial file away and puts another one there. Neither an
/// error nor the end of the copy may take it.
#[cfg(unix)]
#[test]
fn a_foreign_file_in_place_of_the_partial_one_stays() {
    for (old, lost, denied) in
        [(false, false, false), (true, false, false), (true, true, false), (true, true, true)]
    {
        let e = env();
        put(&e.a, &[("f", &"x".repeat(600_000))]);
        if old {
            put(&e.b, &[("f", "old")]);
        }
        let src = Faulty::new(&e.a);
        let kind = if lost { VfsErrorKind::Connection } else { VfsErrorKind::Io };
        *src.read_fault.lock().unwrap() = Some((kind, 300_000, 1));
        let (dir, again) = (e.b.clone(), Arc::downgrade(&src));
        *src.before_fault.lock().unwrap() = Some(Arc::new(move || {
            let is_part = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().starts_with(".uc");
            let mut names = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
            let part = names.find(is_part).unwrap();
            fs::rename(&part, dir.join("away")).unwrap();
            fs::write(part, "foreign").unwrap();
            // The next attempt does not get as far as to write.
            if let Some(src) = again.upgrade().filter(|_| denied) {
                src.deny.lock().unwrap().insert("read".into(), VfsErrorKind::PermissionDenied);
            }
        }));
        let mut t = transfer(&e.a, &e.b, true);
        (t.src, t.items) = (src.clone(), list(&*src, &VfsPath::posix("/")));
        t.options.conflict = ConflictPolicy::Overwrite;
        run(&t, |_| Answer::Skip).unwrap();
        let left: Vec<_> = fs::read_dir(&e.b).unwrap().map(|f| f.unwrap().path()).collect();
        assert!(left.iter().any(|f| fs::read(f).unwrap() == b"foreign"), "{left:?}");
        assert_eq!(fs::read_to_string(e.b.join("f")).ok().as_deref(), old.then_some("old"));
        assert_eq!(fs::metadata(e.a.join("f")).unwrap().len(), 600_000);
    }
}

/// Further names of a file become links to its first copy, unless somebody has
/// changed that one meanwhile.
#[cfg(unix)]
#[test]
fn a_changed_copy_gets_no_further_names() {
    use std::os::unix::fs::MetadataExt;
    let e = env();
    let Some(other) = other_volume(&e) else { return };
    put(&e.a, &[("a", "data"), ("b", "new")]);
    put(other.path(), &[("b", "old")]);
    fs::hard_link(e.a.join("a"), e.a.join("z")).unwrap();
    let first = other.path().join("a");
    let mut t = transfer(&e.a, other.path(), true);
    t.items.sort_by(|a, b| a.name.cmp(&b.name));
    let ino = |n: &str| fs::metadata(other.path().join(n)).unwrap().ino();
    run(&t, move |q| {
        assert!(matches!(q, Question::Conflict { .. }), "{q:?}");
        fs::write(&first, "edited meanwhile").unwrap();
        Answer::Overwrite
    })
    .unwrap();
    assert_eq!(tree(other.path()), ["a=edited meanwhile", "b=new", "z=data"]);
    assert_ne!(ino("a"), ino("z"));
    assert!(tree(&e.a).is_empty());
}

/// While a question was open, somebody has put a link to another directory in
/// place of one that is still to be opened.
#[cfg(unix)]
#[test]
fn permissions_do_not_change_behind_a_new_link() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use uc_ops::attributes::Change;
    let e = env();
    put(&e.a, &[("a", ""), ("d/x", "")]);
    put(&e.b, &[("other/y", "")]);
    fn set(p: &Path, m: u32) {
        fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
    }
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let (d, other) = (e.a.join("d"), e.b.join("other"));
    // Closed even for us, so that they have to be opened first.
    set(&d, 0o400);
    set(&other, 0o400);
    let mut items = list(&LocalVfs, &VfsPath::local(&e.a));
    items.sort_by(|a, b| a.name.cmp(&b.name));
    let v = OneDenied(e.a.join("a"));
    let (a, to) = (e.a.clone(), other.clone());
    let c = JobCtx::detached(move |_| {
        if !a.join("d").is_symlink() {
            // macOS writes into a directory that is renamed.
            set(&a.join("d"), 0o700);
            fs::rename(a.join("d"), a.join("away")).unwrap();
            set(&a.join("away"), 0o400);
            symlink(&to, a.join("d")).unwrap();
        }
        Answer::Skip
    });
    let change = Change { set: 0o705, deep: true, ..Change::default() };
    change.run(&c, &v, items).unwrap();
    assert_eq!((mode(&other), mode(&e.a.join("away"))), (0o400, 0o400));
    set(&other, 0o755);
    set(&e.a.join("away"), 0o755);
    assert_ne!(mode(&other.join("y")) & 0o705, 0o705);
}

/// The permissions of one file cannot be changed.
#[cfg(unix)]
struct OneDenied(PathBuf);

#[cfg(unix)]
impl Vfs for OneDenied {
    fn id(&self) -> String {
        "local".into()
    }
    fn capabilities(&self) -> VfsCapabilities {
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
        LocalVfs.open_read(p, at)
    }
    fn set_mode(&self, p: &VfsPath, m: u32) -> VfsResult<()> {
        if p.as_local() == Some(&self.0) {
            return Err(VfsError::new(VfsErrorKind::PermissionDenied, "injected"));
        }
        LocalVfs.set_mode(p, m)
    }
}

/// The same server through a proxy and without it.
struct Way(&'static str);

impl Vfs for Way {
    fn id(&self) -> String {
        self.0.into()
    }
    fn address(&self, p: &VfsPath) -> Option<String> {
        Some(format!("server{p}"))
    }
    fn capabilities(&self) -> VfsCapabilities {
        LocalVfs.capabilities()
    }
    fn root(&self) -> VfsPath {
        LocalVfs.root()
    }
    fn read_dir(&self, p: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        LocalVfs.read_dir(p)
    }
    fn symlink_metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
        // Servers do not identify files.
        LocalVfs.symlink_metadata(p).map(|m| FileMetadata { id: None, ..m })
    }
    fn open_read(&self, p: &VfsPath, at: u64) -> VfsResult<Box<dyn Read + Send>> {
        LocalVfs.open_read(p, at)
    }
    fn create(&self, p: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        LocalVfs.create(p, o)
    }
    fn remove_file(&self, p: &VfsPath) -> VfsResult<()> {
        LocalVfs.remove_file(p)
    }
    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        LocalVfs.rename(from, to, overwrite)
    }
    fn set_modified(&self, p: &VfsPath, t: SystemTime) -> VfsResult<()> {
        LocalVfs.set_modified(p, t)
    }
}

#[test]
fn nothing_moves_onto_itself_in_two_ways() {
    let e = env();
    put(&e.a, &[("f", "the only one")]);
    fs::create_dir(e.a.join("empty")).unwrap();
    let dir = VfsPath::local(&e.a);
    for n in ["f", "empty"] {
        let mut t = transfer(&e.a, &e.a, true);
        (t.src, t.dst) = (Arc::new(Way("direct")), Arc::new(Way("proxy>direct")));
        t.items = list(&*t.src, &dir);
        t.items.retain(|i| i.name == n);
        t.options.conflict = ConflictPolicy::Overwrite;
        let _ = t.run(&JobCtx::detached(|_| Answer::Skip));
        assert!(e.a.join(n).exists(), "{n}");
    }
    assert_eq!(fs::read(e.a.join("f")).unwrap(), b"the only one");
}

/// Nobody would read what a server has copied by itself.
#[test]
fn a_copy_made_by_the_server_is_not_a_verified_one() {
    for remove_source in [false, true] {
        for (verify, damaged) in [(false, false), (true, false), (true, true)] {
            let e = env();
            put(&e.a, &[("from/f", "new content"), ("to/f", "old")]);
            let v = Faulty::new(&e.a);
            v.copies.store(true, Relaxed);
            v.damaged.store(damaged, Relaxed);
            let mut t = transfer(&e.a, &e.b, remove_source);
            (t.src, t.dst, t.dst_dir) = (v.clone(), v.clone(), VfsPath::posix("/to"));
            t.items = list(&*v, &VfsPath::posix("/from"));
            t.options.conflict = ConflictPolicy::Overwrite;
            t.options.io.verify_after_copy = verify;
            let c = JobCtx::detached(|_| Answer::Skip);
            t.run(&c).unwrap();
            assert_eq!(v.copied.load(Relaxed), !verify as u32, "{remove_source} {verify}");
            let there = if damaged { "old" } else { "new content" };
            assert_eq!(fs::read_to_string(e.a.join("to/f")).unwrap(), there);
            assert_eq!(e.a.join("from/f").exists(), damaged || !remove_source);
        }
    }
}

/// The server copies by itself, but the same rules hold: nothing newer than
/// what the user has agreed to is replaced, and the time stays.
#[test]
fn a_copy_made_by_the_server_keeps_the_rules() {
    for exchanged in [false, true] {
        let e = env();
        put(&e.a, &[("from/f", "new content"), ("to/f", "old")]);
        let old = SystemTime::now() - std::time::Duration::from_secs(5000);
        fs::File::options()
            .write(true)
            .open(e.a.join("from/f"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let v = Faulty::new(&e.a);
        v.copies.store(true, Relaxed);
        let mut t = transfer(&e.a, &e.b, false);
        (t.src, t.dst, t.dst_dir) = (v.clone(), v.clone(), VfsPath::posix("/to"));
        t.items = list(&*v, &VfsPath::posix("/from"));
        let (to, asked) = (e.a.join("to/f"), AtomicU32::new(0));
        run(&t, {
            let to = to.clone();
            move |_| match asked.fetch_add(1, Relaxed) {
                0 => {
                    if exchanged {
                        fs::write(&to, "somebody's newer text").unwrap();
                    }
                    Answer::Overwrite
                }
                _ => Answer::Skip,
            }
        })
        .unwrap();
        let text = fs::read_to_string(&to).unwrap();
        assert_eq!(text, if exchanged { "somebody's newer text" } else { "new content" });
        assert_eq!(v.copied.load(Relaxed), !exchanged as u32);
        if !exchanged {
            assert_eq!(
                fs::metadata(&to).unwrap().modified().unwrap(),
                t.items[0].meta.modified.unwrap()
            );
        }
    }
}

/// The place where the last file has really got to.
#[test]
fn tells_where_the_file_was_stored() {
    for (answer, name) in [
        (Answer::Overwrite, Some("f")),
        (Answer::Rename("g".into()), Some("g")),
        (Answer::Skip, None),
    ] {
        let e = env();
        put(&e.a, &[("f", "new")]);
        put(&e.b, &[("f", "old")]);
        let dst = Faulty::new(&e.b);
        let mut t = transfer(&e.a, &e.b, false);
        (t.dst, t.dst_dir) = (dst, VfsPath::posix("/"));
        let stored = Arc::default();
        t.options.stored = Some(Arc::clone(&stored));
        run(&t, move |_| answer.clone()).unwrap();
        assert_eq!(*stored.lock(), name.map(|n| VfsPath::posix("/").join(n)));
    }
}

/// Names that a list cannot hold, or holds only in another way.
#[test]
fn checksums_of_difficult_names() {
    use uc_io::hash::Algorithm;
    let e = env();
    put(&e.a, &[("; no comment", "1"), ("d/;x", "2"), ("plain", "3")]);
    #[cfg(unix)]
    put(&e.a, &[("back\\slash", "4")]);
    let base = VfsPath::local(&e.a);
    let c = JobCtx::detached(never);
    for a in [Algorithm::Crc32, Algorithm::Sha256] {
        let l = checksum::create(&c, &LocalVfs, &base, list(&LocalVfs, &base), a).unwrap();
        let v = checksum::verify(&c, &LocalVfs, &base, &l, a).unwrap();
        assert_eq!(v.len(), fs::read_dir(&e.a).unwrap().count(), "{l}");
        assert!(v.iter().all(|v| matches!(v.1, checksum::Verdict::Ok)), "{v:?}");
        assert!(checksum::verify(&c, &LocalVfs, &base, "; nothing\n", a).is_err());
    }
    #[cfg(target_os = "linux")]
    {
        put(&e.a, &[("two\nlines", "5")]);
        let asked = Arc::new(AtomicU32::new(0));
        let n = asked.clone();
        let c = JobCtx::detached(move |_| {
            n.fetch_add(1, Relaxed);
            Answer::Skip
        });
        let items = list(&LocalVfs, &base);
        let l = checksum::create(&c, &LocalVfs, &base, items, Algorithm::Sha256).unwrap();
        assert_eq!((asked.load(Relaxed), l.contains("two")), (1, false));
    }
}

/// While the user was asked about a directory that cannot be read, a link to
/// somewhere else has taken its place.
#[cfg(unix)]
#[test]
fn another_attempt_does_not_enter_an_exchanged_directory() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let e = env();
    put(&e.a, &[("d/mine", "1")]);
    put(&e.b, &[("foreign", "2")]);
    let d = e.a.join("d");
    let roots = list(&LocalVfs, &VfsPath::local(&e.a));
    fs::set_permissions(&d, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&d).is_ok() {
        return eprintln!("skipped: root may read everything");
    }
    let (mut asked, mut seen) = (0, Vec::new());
    let mut on_error = |_| {
        asked += 1;
        if asked == 1 {
            fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
            fs::rename(&d, e.b.join("away")).unwrap();
            symlink(&e.b, &d).unwrap();
        }
        Ok(asked < 3)
    };
    walk::walk(&LocalVfs, roots, &|| Ok(()), &mut on_error, &mut |e| {
        seen.push(e.display_name());
        Ok(true)
    })
    .unwrap();
    assert_eq!((asked, seen), (3, vec!["d".to_string()]));
}

/// A log on a server has grown since it was listed.
#[test]
fn a_grown_file_is_copied_from_a_server() {
    for mv in [false, true] {
        let e = env();
        put(&e.a, &[("log", "one\n")]);
        let src = Faulty::new(&e.a);
        let mut t = transfer(&e.a, &e.b, mv);
        t.src = src.clone();
        t.items = list(&*src, &VfsPath::posix("/"));
        // Before a move the source is looked at once more, if it has an identity.
        put(&e.a, &[("log", "one\ntwo\n")]);
        let c = run(&t, never).unwrap();
        assert_eq!(tree(&e.b), ["log=one\ntwo\n"]);
        // Whoever does not know the new size says so and keeps the source.
        assert_eq!(c.job.log().len(), tree(&e.a).len(), "{:?}", c.job.log());
        assert!(mv || c.job.log().len() == 1);

        // A shorter one looks like a broken transfer, until it is tried again.
        fs::remove_file(e.b.join("log")).unwrap();
        put(&e.a, &[("log", "one\ntwo\n")]);
        t.remove_source = false;
        t.items = list(&*src, &VfsPath::posix("/"));
        put(&e.a, &[("log", "1")]);
        run(&t, |_| Answer::Retry).unwrap();
        assert_eq!(tree(&e.b), ["log=1"]);
    }
}

#[cfg(unix)]
#[test]
fn checksums_of_links_and_unreadable_files() {
    use std::os::unix::fs::PermissionsExt;
    use uc_io::hash::Algorithm;
    let e = env();
    put(&e.a, &[("a", "a"), ("closed", "c"), ("z", "a")]);
    std::os::unix::fs::symlink("a", e.a.join("link")).unwrap();
    fs::set_permissions(e.a.join("closed"), fs::Permissions::from_mode(0o0)).unwrap();
    if fs::read(e.a.join("closed")).is_ok() {
        return; // root
    }
    let base = VfsPath::local(&e.a);
    let c = JobCtx::detached(|_| Answer::Skip);
    let l = checksum::create(&c, &LocalVfs, &base, list(&LocalVfs, &base), Algorithm::Md5).unwrap();
    let names: Vec<_> = l.lines().map(|l| l.rsplit(['*', ' ']).next().unwrap()).collect();
    assert_eq!(names, ["a", "link", "z"]);
    assert_eq!(c.job.skipped(), 1);
}
