use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, Ordering::Relaxed},
    },
    time::{Duration, SystemTime},
};
use uc_core::{mask::Mask, *};
use uc_io::LocalVfs;
use uc_ops::{JobCtx, TransferOptions, sync::*};

fn ctx() -> JobCtx {
    JobCtx::detached(|q| panic!("unexpected question {q:?}"))
}

fn put(p: &Path, data: &str, age: u64) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 - age);
    fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
}

struct Two(tempfile::TempDir);

impl Two {
    fn new() -> Self {
        let d = tempfile::tempdir().unwrap();
        for s in ["l", "r"] {
            fs::create_dir(d.path().join(s)).unwrap();
        }
        let t = Self(d);
        put(&t.p("l/same"), "x", 0);
        put(&t.p("r/same"), "x", 1);
        put(&t.p("l/newer"), "new", 0);
        put(&t.p("r/newer"), "old", 100);
        put(&t.p("l/older"), "old", 100);
        put(&t.p("r/older"), "newer", 0);
        put(&t.p("l/undecided"), "a", 0);
        put(&t.p("r/undecided"), "bb", 0);
        put(&t.p("l/sub/deep/left only.txt"), "l", 0);
        put(&t.p("r/other/right only.txt"), "r", 0);
        fs::create_dir(t.p("l/empty")).unwrap();
        put(&t.p("l/clash"), "file", 0);
        put(&t.p("r/clash/inside"), "dir", 0);
        t
    }
    fn p(&self, s: &str) -> std::path::PathBuf {
        self.0.path().join(s)
    }
    fn sides(&self) -> (Side, Side) {
        let vfs: VfsRef = Arc::new(LocalVfs);
        let s = |n| Side { vfs: vfs.clone(), path: VfsPath::local(self.p(n)) };
        (s("l"), s("r"))
    }
    fn compare(&self, o: &SyncOptions) -> Vec<SyncItem> {
        let (l, r) = self.sides();
        compare(&ctx(), &l, &r, o).unwrap()
    }
    fn execute(&self, items: &[SyncItem]) {
        let (l, r) = self.sides();
        execute(&ctx(), &l, &r, items, false, &TransferOptions::default()).unwrap();
    }
}

fn actions(items: &[SyncItem]) -> BTreeMap<String, Action> {
    items.iter().map(|i| (i.name(), i.action)).collect()
}

#[test]
fn symmetric() {
    let t = Two::new();
    let items = t.compare(&SyncOptions::default());
    use Action::*;
    let want = [
        ("clash", Undecided),
        ("empty", ToRight),
        ("newer", ToRight),
        ("older", ToLeft),
        ("other", ToLeft),
        ("other/right only.txt", ToLeft),
        ("same", Equal),
        ("sub", ToRight),
        ("sub/deep", ToRight),
        ("sub/deep/left only.txt", ToRight),
        ("undecided", Undecided),
    ];
    assert_eq!(actions(&items), want.map(|(n, a)| (n.to_string(), a)).into());
    t.execute(&items);
    let rest: Vec<_> =
        t.compare(&SyncOptions::default()).into_iter().filter(|i| i.action != Equal).collect();
    // Undecided items are left alone.
    assert_eq!(actions(&rest).into_keys().collect::<Vec<_>>(), ["clash", "undecided"]);
    assert_eq!(fs::read_to_string(t.p("l/older")).unwrap(), "newer");
    assert!(t.p("r/empty").is_dir() && t.p("r/clash/inside").is_file());
}

#[test]
fn an_hour_is_no_difference() {
    let t = Two::new();
    put(&t.p("l/summer"), "same", 3600);
    put(&t.p("r/summer"), "same", 0);
    assert_eq!(actions(&t.compare(&SyncOptions::default()))["summer"], Action::ToLeft);
    let o = SyncOptions { ignore_hour: true, ..Default::default() };
    let a = actions(&t.compare(&o));
    assert_eq!((a["summer"], a["older"]), (Action::Equal, Action::ToLeft));
}

#[test]
fn asymmetric_makes_a_copy() {
    let t = Two::new();
    fs::remove_file(t.p("l/clash")).unwrap();
    let o = SyncOptions { asymmetric: true, ..Default::default() };
    let mut items = t.compare(&o);
    let a = actions(&items);
    assert_eq!(
        (a["older"], a["other"], a["undecided"]),
        (Action::ToRight, Action::DeleteRight, Action::ToRight)
    );
    // One file is spared, so its directory has to stay too.
    let spare = items.iter_mut().find(|i| i.name() == "clash/inside").unwrap();
    assert!(spare.allows(Action::Ignore) && !spare.allows(Action::ToRight));
    spare.action = Action::Ignore;
    t.execute(&items);
    assert!(!t.p("r/other").exists());
    assert!(t.p("r/clash/inside").exists());
    assert_eq!(fs::read_to_string(t.p("r/older")).unwrap(), "old");
}

#[test]
fn options() {
    let t = Two::new();
    let names = |o: &SyncOptions| actions(&t.compare(o));
    let o = SyncOptions { by_content: true, ..Default::default() };
    assert_eq!(names(&o)["newer"], Action::ToRight);
    put(&t.p("r/newer"), "new", 5000);
    assert_eq!(names(&o)["newer"], Action::Equal);
    assert_eq!(
        names(&SyncOptions { ignore_time: true, ..Default::default() })["newer"],
        Action::Equal
    );
    let o = SyncOptions { subdirs: false, ..Default::default() };
    assert!(!names(&o).keys().any(|k| k.contains("sub") || k.contains("other")));
    let o =
        SyncOptions { only: Some([vec![vec!["nowhere".into()]], vec![]]), ..Default::default() };
    assert_eq!(names(&o).len(), 0);
    let o = SyncOptions { only: Some([vec![vec!["newer".into()]], vec![]]), ..Default::default() };
    assert_eq!(names(&o).keys().collect::<Vec<_>>(), ["newer"]);
    // From a list of files in many directories.
    let deep = ["sub", "deep", "left only.txt"].map(Into::into).to_vec();
    let o = SyncOptions { only: Some([vec![deep], vec![]]), ..Default::default() };
    assert_eq!(names(&o).keys().collect::<Vec<_>>(), ["sub/deep/left only.txt"]);
    let dir = vec!["sub".into(), "deep".into()];
    let o = SyncOptions { only: Some([vec![dir], vec![]]), ..Default::default() };
    assert_eq!(names(&o).keys().collect::<Vec<_>>(), ["sub/deep", "sub/deep/left only.txt"]);
    let o = SyncOptions { mask: Some(Mask::parse("*.txt")), ..Default::default() };
    assert_eq!(names(&o).len(), 2);
    t.execute(&t.compare(&o));
    assert!(t.p("r/sub/deep/left only.txt").is_file() && !t.p("r/empty").exists());
}

#[test]
fn names_differing_in_case() {
    let t = Two::new();
    put(&t.p("l/README"), "left", 0);
    put(&t.p("r/readme"), "right", 50);
    assert_eq!(actions(&t.compare(&SyncOptions::default())).get("readme"), Some(&Action::ToLeft));
    let o = SyncOptions { ignore_case: true, ..Default::default() };
    let items = t.compare(&o);
    assert_eq!(actions(&items)["README"], Action::ToRight);
    t.execute(&items);
    // The file keeps the name it has over there.
    assert_eq!(fs::read_to_string(t.p("r/readme")).unwrap(), "left");
    if cfg!(target_os = "linux") {
        assert!(!t.p("r/README").exists());
    }
}

#[cfg(unix)]
#[test]
fn unreadable_directory_is_not_empty() {
    use std::os::unix::fs::PermissionsExt;
    let t = Two::new();
    put(&t.p("r/sub/precious"), "x", 0);
    fs::set_permissions(t.p("l/sub"), fs::Permissions::from_mode(0o0)).unwrap();
    if fs::read_dir(t.p("l/sub")).is_ok() {
        return; // root
    }
    let (l, r) = t.sides();
    let c = JobCtx::detached(|_| uc_ops::Answer::Skip);
    let o = SyncOptions { asymmetric: true, ..Default::default() };
    let items = compare(&c, &l, &r, &o).unwrap();
    fs::set_permissions(t.p("l/sub"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!actions(&items).keys().any(|k| k.contains("precious")));
}

#[test]
fn binary_compare() {
    let t = Two::new();
    let mut data = vec![7u8; 600_000];
    fs::write(t.p("l/a"), &data).unwrap();
    data[10] = 0;
    data[11] = 0;
    data[500_000] = 0;
    data.push(1);
    fs::write(t.p("r/a"), &data).unwrap();
    let (l, r) = t.sides();
    let (pl, pr) = (l.path.join("a"), r.path.join("a"));
    let d = uc_ops::compare::binary(&ctx(), (&*l.vfs, &pl), (&*r.vfs, &pr)).unwrap();
    assert_eq!(d.ranges, [10..12, 500_000..500_001]);
    assert_eq!((d.count, d.left_len, d.right_len, d.is_equal()), (3, 600_000, 600_001, false));
    assert!(uc_ops::compare::same_content(&ctx(), (&*l.vfs, &pl), (&*l.vfs, &pl)).unwrap());
    assert!(!uc_ops::compare::same_content(&ctx(), (&*l.vfs, &pl), (&*r.vfs, &pr)).unwrap());
}

#[test]
fn a_directory_inside_the_other_is_refused() {
    let t = Two::new();
    let vfs: VfsRef = Arc::new(LocalVfs);
    let s = |n: &str| Side { vfs: vfs.clone(), path: VfsPath::local(t.p(n)) };
    for (l, r) in [("l", "l/sub"), ("l/sub", "l"), ("l", "l")] {
        assert!(compare(&ctx(), &s(l), &s(r), &SyncOptions::default()).is_err(), "{l} {r}");
    }
}

#[test]
fn files_changed_since_the_comparison_are_left_alone() {
    let t = Two::new();
    fs::remove_file(t.p("l/clash")).unwrap();
    let items = t.compare(&SyncOptions { asymmetric: true, ..Default::default() });
    // Both would be lost: one replaced, the other deleted.
    put(&t.p("r/newer"), "edited meanwhile", 0);
    put(&t.p("r/other/right only.txt"), "edited meanwhile", 5);
    let (l, r) = t.sides();
    let c = ctx();
    execute(&c, &l, &r, &items, false, &TransferOptions::default()).unwrap();
    assert_eq!(fs::read_to_string(t.p("r/newer")).unwrap(), "edited meanwhile");
    assert_eq!(fs::read_to_string(t.p("r/other/right only.txt")).unwrap(), "edited meanwhile");
    assert_eq!(fs::read_to_string(t.p("r/older")).unwrap(), "old");
    assert!(c.job.log().len() >= 2, "{:?}", c.job.log());
}

#[cfg(unix)]
#[test]
fn links_that_replaced_a_directory_are_not_entered() {
    let t = Two::new();
    put(&t.p("l/docs/new"), "n", 0);
    put(&t.p("l/docs/deep/x"), "n", 0);
    put(&t.p("r/docs/surplus"), "s", 0);
    fs::remove_file(t.p("l/clash")).unwrap();
    let items = t.compare(&SyncOptions { asymmetric: true, ..Default::default() });
    fs::rename(t.p("r/docs"), t.p("away")).unwrap();
    std::os::unix::fs::symlink(t.p("away"), t.p("r/docs")).unwrap();
    let (l, r) = t.sides();
    let c = ctx();
    execute(&c, &l, &r, &items, false, &TransferOptions::default()).unwrap();
    let left: Vec<_> = fs::read_dir(t.p("away")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["surplus"], "{:?}", c.job.log());
    assert_eq!(fs::read_to_string(t.p("r/older")).unwrap(), "old");
}

/// Something happens right when a file of this name starts to be read.
struct During<F>(&'static str, F, AtomicBool);

impl<F: Fn() + Send + Sync> Vfs for During<F> {
    fn id(&self) -> String {
        "during".into()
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
    fn open_read(&self, p: &VfsPath, at: u64) -> VfsResult<Box<dyn std::io::Read + Send>> {
        if p.file_name().is_some_and(|n| n == self.0) && !self.2.swap(true, Relaxed) {
            (self.1)();
        }
        LocalVfs.open_read(p, at)
    }
    fn create(&self, p: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        LocalVfs.create(p, o)
    }
    fn mkdir(&self, p: &VfsPath) -> VfsResult<()> {
        LocalVfs.mkdir(p)
    }
    fn rename(&self, a: &VfsPath, b: &VfsPath, overwrite: bool) -> VfsResult<()> {
        LocalVfs.rename(a, b, overwrite)
    }
    fn set_modified(&self, p: &VfsPath, t: SystemTime) -> VfsResult<()> {
        LocalVfs.set_modified(p, t)
    }
}

/// A file written while others are being copied, and one that somebody saves
/// while its replacement is on the way.
#[test]
fn files_changed_during_the_copy_are_left_alone() {
    for (during, changed, old) in [("a", "r/zz", None), ("big", "r/big", Some("old"))] {
        let t = Two::new();
        put(&t.p("l/a"), "x", 0);
        put(&t.p("l/zz"), "left", 0);
        put(&t.p("l/big"), &"x".repeat(1 << 20), 0);
        if let Some(old) = old {
            put(&t.p(changed), old, 100);
        }
        let items = t.compare(&SyncOptions::default());
        let (mut l, r) = t.sides();
        let target = t.p(changed);
        let hook = move || put(&target, "saved meanwhile", 0);
        let v = Arc::new(During(during, hook, AtomicBool::new(false)));
        l.vfs = v.clone();
        let c = ctx();
        execute(&c, &l, &r, &items, false, &TransferOptions::default()).unwrap();
        assert!(v.2.load(Relaxed), "{during} was not copied");
        assert_eq!(fs::read_to_string(t.p(changed)).unwrap(), "saved meanwhile");
        let name = changed.rsplit('/').next().unwrap();
        let log = c.job.log();
        assert!(log.iter().any(|l| l.contains(name)), "{log:?}");
        assert_eq!(fs::read_to_string(t.p("r/newer")).unwrap(), "new");
    }
}

/// The user has compared a file, not what a link leads to now.
#[cfg(unix)]
#[test]
fn a_source_exchanged_for_a_link_is_not_copied() {
    let t = Two::new();
    put(&t.p("secret"), "not to be copied", 0);
    let items = t.compare(&SyncOptions::default());
    fs::remove_file(t.p("l/newer")).unwrap();
    std::os::unix::fs::symlink(t.p("secret"), t.p("l/newer")).unwrap();
    let (l, r) = t.sides();
    let c = ctx();
    execute(&c, &l, &r, &items, false, &TransferOptions::default()).unwrap();
    assert_eq!(fs::read_to_string(t.p("r/newer")).unwrap(), "old");
    assert!(c.job.log().iter().any(|l| l.contains("newer")), "{:?}", c.job.log());
    assert_eq!(fs::read_to_string(t.p("l/older")).unwrap(), "newer");
}

/// Names that differ only in case, on a disk that tells them apart.
#[cfg(target_os = "linux")]
#[test]
fn two_spellings_are_not_mixed_up() {
    let t = Two::new();
    put(&t.p("l/README"), "exact left", 0);
    put(&t.p("l/readme"), "l", 0);
    put(&t.p("r/README"), "exact right", 100);
    // Nobody can tell which of them it belongs to.
    put(&t.p("l/Notes"), "1", 0);
    put(&t.p("l/NOTES"), "2", 0);
    put(&t.p("r/notes"), "3", 100);
    let items = t.compare(&SyncOptions { ignore_case: true, ..Default::default() });
    t.execute(&items);
    assert_eq!(fs::read_to_string(t.p("r/README")).unwrap(), "exact left");
    assert_eq!(fs::read_to_string(t.p("r/notes")).unwrap(), "3");
}

/// Like a bind mount: `r/<n>` is the same directory as `l/data`.
struct Mounted(VfsPath, &'static str);

impl Mounted {
    fn real(&self, p: &VfsPath) -> VfsPath {
        let from = self.0.join("r").join(self.1);
        p.relative_to(&from).map_or(p.clone(), |r| self.0.join("l").join("data").join_all(&r))
    }
}

impl Vfs for Mounted {
    fn id(&self) -> String {
        "mounted".into()
    }
    fn label(&self) -> String {
        String::new()
    }
    fn capabilities(&self) -> VfsCapabilities {
        LocalVfs.capabilities()
    }
    fn root(&self) -> VfsPath {
        LocalVfs.root()
    }
    fn read_dir(&self, p: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        let list = LocalVfs.read_dir(&self.real(p))?;
        Ok(list
            .into_iter()
            .map(|e| {
                let p = p.join(&e.name);
                let m = self.metadata(&p).unwrap();
                FileEntry::new(p, m)
            })
            .collect())
    }
    fn symlink_metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
        LocalVfs.symlink_metadata(&self.real(p))
    }
    fn metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
        LocalVfs.metadata(&self.real(p))
    }
    fn open_read(&self, p: &VfsPath, o: u64) -> VfsResult<Box<dyn std::io::Read + Send>> {
        LocalVfs.open_read(&self.real(p), o)
    }
}

#[test]
fn one_directory_in_both_trees() {
    for (n, fine) in [("data", true), ("old", false)] {
        let t = Two::new();
        put(&t.p("l/data/a"), "only one", 0);
        fs::create_dir(t.p("r").join(n)).unwrap();
        let root = VfsPath::local(t.0.path());
        let vfs: VfsRef = Arc::new(Mounted(root.clone(), n));
        let s = |d: &str| Side { vfs: vfs.clone(), path: root.join(d) };
        let r = compare(&ctx(), &s("l"), &s("r"), &SyncOptions::default());
        assert_eq!(r.is_ok(), fine, "{n}");
        assert!(r.is_err() || !actions(&r.unwrap()).keys().any(|k| k.starts_with("data")));
    }
}

/// A disk on a server that is lost for a while.
struct Lost {
    name: &'static str,
    /// Asking about the file fails once.
    ask: AtomicBool,
    /// Reading it fails once in the middle.
    read: AtomicBool,
    meanwhile: Box<dyn Fn() + Send + Sync>,
}

struct Broken(std::io::Take<Box<dyn std::io::Read + Send>>);

impl std::io::Read for Broken {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        match self.0.read(b)? {
            0 => Err(VfsError::new(VfsErrorKind::Connection, "lost").into()),
            n => Ok(n),
        }
    }
}

impl Vfs for Lost {
    fn id(&self) -> String {
        "lost".into()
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
        if p.file_name().is_some_and(|n| n == self.name) && self.ask.swap(false, Relaxed) {
            (self.meanwhile)();
            return Err(VfsError::new(VfsErrorKind::Connection, "lost"));
        }
        LocalVfs.symlink_metadata(p)
    }
    fn open_read(&self, p: &VfsPath, at: u64) -> VfsResult<Box<dyn std::io::Read + Send>> {
        let r = LocalVfs.open_read(p, at)?;
        if p.file_name().is_some_and(|n| n == self.name) && self.read.swap(false, Relaxed) {
            (self.meanwhile)();
            return Ok(Box::new(Broken(std::io::Read::take(r, 300_000))));
        }
        Ok(r)
    }
    fn create(&self, p: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        LocalVfs.create(p, o)
    }
    fn mkdir(&self, p: &VfsPath) -> VfsResult<()> {
        LocalVfs.mkdir(p)
    }
    fn rename(&self, a: &VfsPath, b: &VfsPath, overwrite: bool) -> VfsResult<()> {
        LocalVfs.rename(a, b, overwrite)
    }
}

/// Only what was compared may replace the file on the other side, also when the
/// connection was lost before that could be found out.
#[test]
fn a_source_changed_during_an_outage_is_not_copied() {
    for (ask, read) in [(true, false), (false, true)] {
        for answer in [uc_ops::Answer::Skip, uc_ops::Answer::Retry] {
            let t = Two::new();
            put(&t.p("l/big"), &"x".repeat(600_000), 0);
            put(&t.p("r/big"), "old", 100);
            let items = t.compare(&SyncOptions::default());
            let (mut l, r) = t.sides();
            let file = t.p("l/big");
            l.vfs = Arc::new(Lost {
                name: "big",
                ask: ask.into(),
                read: read.into(),
                meanwhile: Box::new(move || put(&file, &"y".repeat(600_000), 5)),
            });
            let c = JobCtx::detached(move |_| answer.clone());
            let o = TransferOptions { retry_delay: Duration::ZERO, ..Default::default() };
            execute(&c, &l, &r, &items, false, &o).unwrap();
            assert_eq!(fs::read_to_string(t.p("r/big")).unwrap(), "old", "{ask} {read}");
            let log = c.job.log();
            assert!(log.iter().any(|l| l.contains("big")), "{log:?}");
            assert_eq!(fs::read_to_string(t.p("r/newer")).unwrap(), "new");
        }
    }
}

/// Only the chosen spelling is touched, on the side where it was chosen.
#[cfg(target_os = "linux")]
#[test]
fn only_the_chosen_spelling_is_synchronized() {
    let all = |side: usize, name: &str| {
        let mut l = [vec![], vec![]];
        l[side].push(vec![name.into()]);
        Some(l)
    };
    for side in 0..2 {
        let t = Two::new();
        for f in ["A", "a"] {
            put(&t.p("l").join(f), &format!("left {f}"), 0);
            put(&t.p("r").join(f), &format!("right {f}"), 100);
        }
        put(&t.p("l/One"), "1", 0);
        let o =
            |only| SyncOptions { asymmetric: true, ignore_case: true, only, ..Default::default() };
        let items = t.compare(&o(all(side, "A")));
        assert_eq!(items.iter().map(SyncItem::name).collect::<Vec<_>>(), ["A"]);
        t.execute(&items);
        assert_eq!(fs::read_to_string(t.p("r/A")).unwrap(), "left A");
        assert_eq!(fs::read_to_string(t.p("r/a")).unwrap(), "right a");
        // Not there, and another spelling is another file.
        assert!(t.compare(&o(all(1, "One"))).is_empty());
        assert!(t.compare(&o(all(0, "one"))).is_empty());
    }
}

/// The user has left out a directory, but not the empty one inside it.
#[test]
fn an_empty_directory_brings_the_ones_around_it() {
    let t = Two::new();
    fs::create_dir_all(t.p("l/a/b")).unwrap();
    put(&t.p("l/z"), "z", 0);
    let mut items = t.compare(&SyncOptions::default());
    items.retain(|i| ["a/b", "z"].contains(&&*i.name()));
    assert_eq!(items.len(), 2);
    t.execute(&items);
    assert!(t.p("r/a/b").is_dir() && t.p("r/z").exists());
}

/// A local disk where something happens around the work of others.
struct Local {
    /// This happens when the path of a file is asked for that many more times.
    given: (&'static str, AtomicI32, Box<dyn Fn() + Send + Sync>),
    /// This file cannot be deleted.
    stuck: &'static str,
}

impl Vfs for Local {
    fn id(&self) -> String {
        LocalVfs.id()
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
    fn metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
        LocalVfs.metadata(p)
    }
    fn local_path(&self, p: &VfsPath) -> Option<std::path::PathBuf> {
        if p.file_name().is_some_and(|n| n == self.given.0)
            && self.given.1.fetch_sub(1, Relaxed) == 0
        {
            (self.given.2)();
        }
        LocalVfs.local_path(p)
    }
    fn open_read(&self, p: &VfsPath, at: u64) -> VfsResult<Box<dyn std::io::Read + Send>> {
        LocalVfs.open_read(p, at)
    }
    fn create(&self, p: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        LocalVfs.create(p, o)
    }
    fn mkdir(&self, p: &VfsPath) -> VfsResult<()> {
        LocalVfs.mkdir(p)
    }
    fn remove_dir(&self, p: &VfsPath) -> VfsResult<()> {
        LocalVfs.remove_dir(p)
    }
    fn remove_file(&self, p: &VfsPath) -> VfsResult<()> {
        if p.file_name().is_some_and(|n| n == self.stuck) {
            return Err(VfsError::new(VfsErrorKind::PermissionDenied, "stuck"));
        }
        LocalVfs.remove_file(p)
    }
}

/// It may change at any moment, the last one is right before it is opened.
#[test]
fn a_local_source_changed_before_it_is_opened_is_not_copied() {
    for n in 0.. {
        let t = Two::new();
        put(&t.p("l/big"), "compared", 0);
        put(&t.p("r/big"), "old", 100);
        let items = t.compare(&SyncOptions::default());
        let (mut l, r) = t.sides();
        let file = t.p("l/big");
        let hook = Box::new(move || put(&file, "exchange", 5));
        l.vfs = Arc::new(Local { given: ("big", AtomicI32::new(n), hook), stuck: "" });
        let c = JobCtx::detached(|_| uc_ops::Answer::Skip);
        execute(&c, &l, &r, &items, false, &TransferOptions::default()).unwrap();
        if fs::read_to_string(t.p("l/big")).unwrap() == "compared" {
            assert!(n > 0, "nobody has asked");
            break;
        }
        assert_eq!(fs::read_to_string(t.p("r/big")).unwrap(), "old", "moment {n}");
        let log = c.job.log();
        assert!(log.iter().any(|l| l.contains("big")), "{log:?}");
        assert_eq!(fs::read_to_string(t.p("r/newer")).unwrap(), "new");
    }
}

/// A question about one file may be open for an hour, and the others live on.
#[test]
fn a_surplus_file_changed_during_a_question_is_not_deleted() {
    let t = Two::new();
    fs::remove_file(t.p("l/clash")).unwrap();
    for n in ["x1", "x2", "x3"] {
        put(&t.p("r").join(n), "surplus", 100);
    }
    let items = t.compare(&SyncOptions { asymmetric: true, ..Default::default() });
    let (l, mut r) = t.sides();
    let nothing = ("", AtomicI32::new(0), Box::new(|| ()) as _);
    r.vfs = Arc::new(Local { given: nothing, stuck: "x1" });
    let file = t.p("r/x2");
    let c = JobCtx::detached(move |_| {
        put(&file, "worked on", 0);
        uc_ops::Answer::Skip
    });
    execute(&c, &l, &r, &items, false, &TransferOptions::default()).unwrap();
    assert_eq!(fs::read_to_string(t.p("r/x2")).unwrap(), "worked on");
    assert!(t.p("r/x1").exists() && !t.p("r/x3").exists(), "{:?}", c.job.log());
}

/// One "skip all" is enough, and what can be copied is copied.
#[cfg(unix)]
#[test]
fn directories_that_cannot_be_made_are_skipped() {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
    };
    let t = Two::new();
    for d in ["one", "two"] {
        put(&t.p(&format!("l/{d}/new/file")), "x", 0);
        fs::create_dir(t.p(&format!("r/{d}"))).unwrap();
        fs::set_permissions(t.p(&format!("r/{d}")), fs::Permissions::from_mode(0o555)).unwrap();
    }
    if fs::write(t.p("r/one/x"), "").is_ok() {
        return; // root
    }
    let items = t.compare(&SyncOptions::default());
    let asked = Arc::new(AtomicUsize::new(0));
    let n = asked.clone();
    let c = JobCtx::detached(move |_| {
        n.fetch_add(1, SeqCst);
        uc_ops::Answer::SkipAll
    });
    let (l, r) = t.sides();
    execute(&c, &l, &r, &items, false, &TransferOptions::default()).unwrap();
    for d in ["one", "two"] {
        fs::set_permissions(t.p(&format!("r/{d}")), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!t.p(&format!("r/{d}/new")).exists());
    }
    assert_eq!(asked.load(SeqCst), 1);
    assert!(t.p("r/sub/deep/left only.txt").exists() && t.p("l/other/right only.txt").exists());
    assert!(c.job.log().iter().any(|w| w.contains("one/new/file")), "{:?}", c.job.log());
}

/// Windows refuses a name like `Why?` even when it is only asked about it, and
/// what is in such a directory is left out with it.
#[test]
fn names_that_the_target_refuses_are_skipped() {
    struct Strict(std::path::PathBuf);
    impl Strict {
        fn real(&self, p: &VfsPath) -> VfsResult<VfsPath> {
            let p = p.as_posix().unwrap().trim_start_matches('/');
            match p.contains('#') {
                true => Err(VfsError::new(VfsErrorKind::InvalidName, "invalid name")),
                false => Ok(VfsPath::local(self.0.join(p))),
            }
        }
    }
    impl Vfs for Strict {
        fn id(&self) -> String {
            "strict".into()
        }
        fn capabilities(&self) -> VfsCapabilities {
            VfsCapabilities { write: true, rename: true, ..VfsCapabilities::READ_ONLY }
        }
        fn root(&self) -> VfsPath {
            VfsPath::posix("/")
        }
        fn read_dir(&self, p: &VfsPath) -> VfsResult<Vec<FileEntry>> {
            let list = LocalVfs.read_dir(&self.real(p)?)?;
            Ok(list.into_iter().map(|e| FileEntry::new(p.join(&e.name), e.meta)).collect())
        }
        fn symlink_metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
            LocalVfs.symlink_metadata(&self.real(p)?)
        }
        fn open_read(&self, p: &VfsPath, at: u64) -> VfsResult<Box<dyn std::io::Read + Send>> {
            LocalVfs.open_read(&self.real(p)?, at)
        }
        fn mkdir(&self, p: &VfsPath) -> VfsResult<()> {
            LocalVfs.mkdir(&self.real(p)?)
        }
        fn create(&self, p: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
            LocalVfs.create(&self.real(p)?, o)
        }
        fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
            LocalVfs.rename(&self.real(from)?, &self.real(to)?, overwrite)
        }
        fn remove_file(&self, p: &VfsPath) -> VfsResult<()> {
            LocalVfs.remove_file(&self.real(p)?)
        }
    }
    let t = tempfile::tempdir().unwrap();
    let (l, r) = (t.path().join("l"), t.path().join("r"));
    fs::create_dir_all(&r).unwrap();
    // A character that every system takes, so that this runs in Windows too.
    for f in ["Why#/deep/er/file", "Why#/file", "good/file"] {
        put(&l.join(f), "x", 0);
    }
    let left = Side { vfs: Arc::new(LocalVfs), path: VfsPath::local(l) };
    let right = Side { vfs: Arc::new(Strict(r.clone())), path: VfsPath::posix("/") };
    let c = JobCtx::detached(|_| uc_ops::Answer::SkipAll);
    let items = compare(&c, &left, &right, &SyncOptions::default()).unwrap();
    execute(&c, &left, &right, &items, false, &TransferOptions::default()).unwrap();
    assert!(r.join("good/file").exists(), "{:?}", c.job.log());
    assert!(c.job.log().iter().any(|w| w.contains("Why#")), "{:?}", c.job.log());
}
