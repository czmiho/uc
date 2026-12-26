use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::Arc,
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
    let o = SyncOptions { only: Some(vec!["nowhere".into()]), ..Default::default() };
    assert_eq!(names(&o).len(), 0);
    let o = SyncOptions { only: Some(vec!["newer".into()]), ..Default::default() };
    assert_eq!(names(&o).keys().collect::<Vec<_>>(), ["newer"]);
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

/// A file written while others are being copied.
#[test]
fn files_that_appear_during_the_copy_are_left_alone() {
    let t = Two::new();
    put(&t.p("l/a"), &"x".repeat(2 << 20), 0);
    put(&t.p("l/zz"), "left", 0);
    let items = t.compare(&SyncOptions::default());
    let (l, r) = t.sides();
    let c = ctx();
    c.job.set_speed_limit(4 << 20);
    std::thread::scope(|s| {
        let job = s.spawn(|| execute(&c, &l, &r, &items, false, &TransferOptions::default()));
        while c.job.progress().bytes_done == 0 && !job.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        put(&t.p("r/zz"), "appeared", 0);
        c.job.set_speed_limit(0);
        job.join().unwrap().unwrap();
    });
    assert_eq!(fs::read_to_string(t.p("r/zz")).unwrap(), "appeared", "{:?}", c.job.log());
    assert_eq!(fs::read_to_string(t.p("r/newer")).unwrap(), "new");
}

/// Somebody saves the target while its replacement is being copied.
#[test]
fn target_changed_during_its_own_copy_is_kept() {
    let t = Two::new();
    put(&t.p("l/big"), &"x".repeat(4 << 20), 0);
    put(&t.p("r/big"), "old", 100);
    let items = t.compare(&SyncOptions::default());
    let (l, r) = t.sides();
    let c = ctx();
    c.job.set_speed_limit(4 << 20);
    let mut o = TransferOptions::default();
    // A clone would be done at once.
    o.io.use_clone = false;
    std::thread::scope(|s| {
        let job = s.spawn(|| execute(&c, &l, &r, &items, false, &o));
        while c.job.progress().bytes_done == 0 && !job.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        put(&t.p("r/big"), "saved meanwhile", 0);
        c.job.set_speed_limit(0);
        job.join().unwrap().unwrap();
    });
    assert_eq!(fs::read_to_string(t.p("r/big")).unwrap(), "saved meanwhile");
    assert_eq!(fs::read_to_string(t.p("r/newer")).unwrap(), "new");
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
