use proptest::prelude::*;
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs,
    io::Read,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};
use uc_core::*;
use uc_io::LocalVfs;
use uc_mrt::*;

/// File name -> content.
fn state(d: &Path) -> BTreeMap<String, String> {
    fs::read_dir(d)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            (p.file_name().unwrap().to_str().unwrap().into(), fs::read_to_string(&p).unwrap())
        })
        .collect()
}

fn entries(d: &Path) -> Vec<FileEntry> {
    let mut l = LocalVfs.read_dir(&VfsPath::local(d)).unwrap();
    l.sort_by(|a, b| a.name.cmp(&b.name));
    l
}

fn ok() -> VfsResult<()> {
    Ok(())
}

fn rename(d: &Path, map: &[(&str, &str)]) -> Vec<Preview> {
    let e: Vec<_> = entries(d).into_iter().filter(|e| map.iter().any(|m| e.name == m.0)).collect();
    let names = e.iter().map(|e| map.iter().find(|m| e.name == m.0).unwrap().1.into()).collect();
    let ci = is_case_insensitive(&LocalVfs, &e[0]);
    preview(&LocalVfs, &e, names, ci).unwrap()
}

#[test]
fn cycles_chains_and_case() {
    let d = tempfile::tempdir().unwrap();
    for n in ["a", "b", "c", "x", "foo"] {
        fs::write(d.path().join(n), n).unwrap();
    }
    let before = state(d.path());
    let p = rename(d.path(), &[("a", "b"), ("b", "c"), ("c", "a"), ("x", "y"), ("foo", "Foo")]);
    assert!(p.iter().all(|p| p.status == Status::Ok), "{p:?}");
    let steps = plan(&p, false).unwrap();
    assert_eq!(steps.len(), 8, "only the cycle needs temporary names");
    execute(&LocalVfs, &steps, &ok).unwrap();
    let want: BTreeMap<_, _> = [("b", "a"), ("c", "b"), ("a", "c"), ("y", "x"), ("Foo", "foo")]
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .into();
    assert_eq!(state(d.path()), want);
    assert!(undo(&LocalVfs, &steps).is_empty());
    assert_eq!(state(d.path()), before);
    // As if the disk ignored case: a detour, same result.
    let steps = plan(&p, true).unwrap();
    assert_eq!(steps.len(), 9);
    execute(&LocalVfs, &steps, &ok).unwrap();
    assert_eq!(state(d.path()), want);
}

#[test]
fn problems_are_found_before_anything_happens() {
    let d = tempfile::tempdir().unwrap();
    for n in ["a", "b", "c", "d", "stay"] {
        fs::write(d.path().join(n), n).unwrap();
    }
    let long = "x".repeat(256);
    let p = rename(d.path(), &[("a", "same"), ("b", "same"), ("c", "stay"), ("d", &long)]);
    let s: Vec<_> = p.iter().map(|p| p.status.clone()).collect();
    assert_eq!(
        s,
        [Status::Duplicate, Status::Duplicate, Status::Exists, Status::Invalid("name too long")]
    );
    assert!(plan(&p, false).is_err());
    let p = rename(d.path(), &[("a", ""), ("b", "x/y"), ("c", ".."), ("d", "d")]);
    assert!(p[..3].iter().all(|p| matches!(p.status, Status::Invalid(_))));
    assert_eq!(p[3].status, Status::Unchanged);
    // Case-insensitive collisions.
    let e: Vec<_> = entries(d.path()).into_iter().take(2).collect();
    let p = preview(&LocalVfs, &e, vec!["New".into(), "nEW".into()], true).unwrap();
    assert_eq!(p[0].status, Status::Duplicate);
    let p = preview(&LocalVfs, &e, vec!["STAY".into(), "B".into()], true).unwrap();
    assert_eq!((&p[0].status, &p[1].status), (&Status::Exists, &Status::Ok));
    assert_eq!(entries(d.path()).len(), 5);
}

#[test]
fn directory_together_with_its_content() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join("dir/sub")).unwrap();
    fs::write(d.path().join("dir/sub/f"), "1").unwrap();
    let root = VfsPath::local(d.path());
    let paths =
        [root.join("dir"), root.join("dir").join("sub"), root.join("dir").join("sub").join("f")];
    let e: Vec<_> = paths
        .iter()
        .map(|p| FileEntry::new(p.clone(), LocalVfs.symlink_metadata(p).unwrap()))
        .collect();
    let p = preview(&LocalVfs, &e, vec!["D".into(), "S".into(), "F".into()], false).unwrap();
    let steps = plan(&p, false).unwrap();
    execute(&LocalVfs, &steps, &ok).unwrap();
    assert_eq!(fs::read(d.path().join("D/S/F")).unwrap(), b"1");
    assert!(undo(&LocalVfs, &steps).is_empty());
    assert!(d.path().join("dir/sub/f").exists());
}

#[test]
fn history_survives_restart_and_crash() {
    let d = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let file = store.path().join("undo.json");
    for n in ["a", "b"] {
        fs::write(d.path().join(n), n).unwrap();
    }
    let before = state(d.path());
    let steps = plan(&rename(d.path(), &[("a", "b"), ("b", "a")]), false).unwrap();
    History::open(file.clone()).unwrap().run(&LocalVfs, &steps, &ok).unwrap();
    assert_ne!(state(d.path()), before);
    let mut h = History::open(file.clone()).unwrap();
    assert!(h.records[0].complete);
    assert!(h.undo_last(&LocalVfs).unwrap().failed.is_empty());
    assert_eq!(state(d.path()), before);
    assert!(h.undo_last(&LocalVfs).is_err());

    // Killed after each possible number of steps.
    for k in 0..=steps.len() {
        let left = [Record::new(&LocalVfs, &steps)];
        fs::write(&file, serde_json::to_vec(&left).unwrap()).unwrap();
        for s in &steps[..k] {
            LocalVfs.rename(&s.from, &s.to, false).unwrap();
        }
        assert!(h.undo_last(&LocalVfs).unwrap().failed.is_empty());
        assert_eq!(state(d.path()), before, "{k}");
    }
}

/// A server that does not tell which file is which.
struct Nameless;
impl Vfs for Nameless {
    fn id(&self) -> String {
        "nameless".into()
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
        LocalVfs.symlink_metadata(p).map(|m| FileMetadata { id: None, ..m })
    }
    fn open_read(&self, p: &VfsPath, o: u64) -> VfsResult<Box<dyn Read + Send>> {
        LocalVfs.open_read(p, o)
    }
    fn rename(&self, a: &VfsPath, b: &VfsPath, o: bool) -> VfsResult<()> {
        LocalVfs.rename(a, b, o)
    }
}

/// Interrupted on a server without identities of files: simple renames are
/// taken back; where names alone leave a doubt, it says so and loses nothing.
#[test]
fn a_crash_on_a_server_is_taken_back_only_without_doubt() {
    let names = ["a", "b", "x", "y"];
    for map in
        [&[("x", "x1"), ("y", "y1")][..], &[("a", "b"), ("b", "a")], &[("a", "b"), ("b", "c")]]
    {
        let certain = map[0].0 == "x";
        for k in 0.. {
            let (d, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            for n in names {
                fs::write(d.path().join(n), n).unwrap();
            }
            let before = state(d.path());
            let steps = plan(&rename(d.path(), map), false).unwrap();
            if k > steps.len() {
                break;
            }
            let file = store.path().join("undo.json");
            let left = [Record::new(&Nameless, &steps)];
            fs::write(&file, serde_json::to_vec(&left).unwrap()).unwrap();
            for s in &steps[..k] {
                Nameless.rename(&s.from, &s.to, false).unwrap();
            }
            let r = History::open(file).unwrap().undo_last(&Nameless).unwrap();
            let after = state(d.path());
            if r.failed.is_empty() {
                assert_eq!(after, before, "{map:?} {k}");
            } else {
                assert!(!certain, "{map:?} {k}");
            }
            let mut all: Vec<_> = after.values().map(|v| v.as_str()).collect();
            all.sort();
            assert_eq!(all, names, "{map:?} {k}");
        }
    }
}

/// What cannot be taken back now can be taken back later, without touching what
/// already is.
#[test]
fn the_rest_of_an_undo_stays_in_the_history() {
    let (d, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for n in ["a", "b", "c"] {
        fs::write(d.path().join(n), n).unwrap();
    }
    let before = state(d.path());
    let names = [("a", "1"), ("b", "2"), ("c", "3")];
    let steps = plan(&rename(d.path(), &names), false).unwrap();
    let mut h = History::open(store.path().join("undo.json")).unwrap();
    h.run(&Flaky(AtomicUsize::new(100)), &steps, &ok).unwrap();
    let u = h.undo_last(&Flaky(AtomicUsize::new(2))).unwrap();
    assert_eq!((u.failed.len(), u.moved.len()), (1, 2));
    assert_eq!(h.records.len(), 1);
    // A file of the same name as one of those that are done.
    fs::write(d.path().join("1"), "another").unwrap();
    fs::write(d.path().join("3"), "another").unwrap();
    let u = h.undo_last(&Flaky(AtomicUsize::new(100))).unwrap();
    assert!(u.failed.is_empty() && u.moved.len() == 1, "{:?}", u.failed);
    assert!(h.records.is_empty());
    for n in ["1", "3"] {
        assert_eq!(fs::read(d.path().join(n)).unwrap(), b"another");
        fs::remove_file(d.path().join(n)).unwrap();
    }
    assert_eq!(state(d.path()), before);
}

/// A file deleted since then cannot be renamed back, but older batches can.
#[test]
fn a_deleted_file_does_not_stop_the_undo() {
    for finished in [true, false] {
        let (d, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for n in ["a", "b", "c"] {
            fs::write(d.path().join(n), n).unwrap();
        }
        let file = store.path().join("undo.json");
        let mut h = History::open(file.clone()).unwrap();
        for names in [&[("a", "1")][..], &[("b", "2"), ("c", "3")]] {
            let steps = plan(&rename(d.path(), names), false).unwrap();
            h.run(&LocalVfs, &steps, &ok).unwrap();
        }
        if !finished {
            let s = fs::read_to_string(&file).unwrap();
            fs::write(&file, s.replace("\"complete\":true", "\"complete\":false")).unwrap();
        }
        fs::remove_file(d.path().join("2")).unwrap();
        let u = h.undo_last(&LocalVfs).unwrap();
        assert_eq!((u.failed.len(), u.moved.len()), (1, 1), "{:?}", u.failed);
        assert_eq!(h.records.len(), 1);
        assert!(h.undo_last(&LocalVfs).unwrap().failed.is_empty());
        assert!(d.path().join("a").exists() && d.path().join("c").exists());
        assert!(h.records.is_empty());
    }
}

/// Nor does a directory that is gone or has another name, but its batch is
/// kept: it may be on a disk that comes back.
#[test]
fn a_missing_directory_does_not_stop_the_undo() {
    for finished in [true, false] {
        let (d, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for n in ["one", "two"] {
            fs::create_dir(d.path().join(n)).unwrap();
            fs::write(d.path().join(n).join("a"), n).unwrap();
        }
        let file = store.path().join("undo.json");
        let mut h = History::open(file.clone()).unwrap();
        for n in ["one", "two"] {
            let steps = plan(&rename(&d.path().join(n), &[("a", "1")]), false).unwrap();
            h.run(&LocalVfs, &steps, &ok).unwrap();
        }
        if !finished {
            let s = fs::read_to_string(&file).unwrap();
            fs::write(&file, s.replace("\"complete\":true", "\"complete\":false")).unwrap();
        }
        fs::rename(d.path().join("two"), d.path().join("away")).unwrap();
        assert_eq!(h.undo_last(&LocalVfs).unwrap().failed.len(), 1);
        assert!(h.undo_last(&LocalVfs).unwrap().failed.is_empty());
        assert!(d.path().join("one/a").exists());
        assert_eq!(h.records.len(), 1);
        fs::rename(d.path().join("away"), d.path().join("two")).unwrap();
        assert!(h.undo_last(&LocalVfs).unwrap().failed.is_empty());
        assert!(d.path().join("two/a").exists() && h.records.is_empty());
    }
}

/// Batches of one directory are taken back from the newest one, also when the
/// directory was away for a while.
#[test]
fn a_directory_that_is_back_keeps_the_order_of_the_undo() {
    let (d, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (dir, away) = (d.path().join("dir"), d.path().join("away"));
    fs::create_dir(&dir).unwrap();
    for n in ["a", "b"] {
        fs::write(dir.join(n), n).unwrap();
    }
    let before = state(&dir);
    let mut h = History::open(store.path().join("undo.json")).unwrap();
    for names in [[("a", "1"), ("b", "2")], [("1", "2"), ("2", "3")]] {
        h.run(&LocalVfs, &plan(&rename(&dir, &names), false).unwrap(), &ok).unwrap();
    }
    fs::rename(&dir, &away).unwrap();
    assert!(!h.undo_last(&LocalVfs).unwrap().failed.is_empty());
    fs::rename(&away, &dir).unwrap();
    for _ in 0..2 {
        assert!(h.undo_last(&LocalVfs).unwrap().failed.is_empty());
    }
    assert_eq!(state(&dir), before);
    assert!(h.records.is_empty());
}

/// Another directory has come to the old place of one that cannot get back.
/// What is inside of it has nothing to do with us.
#[test]
fn files_of_another_directory_are_not_renamed_back() {
    let d = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let at = |n: &str| d.path().join(n);
    fs::create_dir(at("a")).unwrap();
    fs::write(at("a/x"), "ours").unwrap();
    let step = |from: &str, to: &str| Step {
        from: VfsPath::local(d.path().join(from)),
        to: VfsPath::local(d.path().join(to)),
    };
    let steps = [step("a/x", "a/new-x"), step("a", "new-a")];
    let mut h = History::open(store.path().join("undo.json")).unwrap();
    h.run(&LocalVfs, &steps, &ok).unwrap();
    fs::create_dir(at("a")).unwrap();
    fs::write(at("a/new-x"), "another").unwrap();
    let u = h.undo_last(&LocalVfs).unwrap();
    assert_eq!((u.failed.len(), u.moved.len()), (2, 0), "{:?}", u.failed);
    assert_eq!(fs::read(at("a/new-x")).unwrap(), b"another");
    assert_eq!(fs::read(at("new-a/new-x")).unwrap(), b"ours");
    // Once the place is free, all of it goes back.
    fs::remove_dir_all(at("a")).unwrap();
    assert!(h.undo_last(&LocalVfs).unwrap().failed.is_empty());
    assert_eq!(fs::read(at("a/x")).unwrap(), b"ours");
}

/// Two windows use the same file.
#[test]
fn history_of_two_windows() {
    let (d, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for n in ["a", "b"] {
        fs::write(d.path().join(n), n).unwrap();
    }
    let file = store.path().join("undo.json");
    let step = |a: &str, b: &str| plan(&rename(d.path(), &[(a, b)]), false).unwrap();
    let mut one = History::open(file.clone()).unwrap();
    let mut two = History::open(file.clone()).unwrap();
    one.run(&LocalVfs, &step("a", "1"), &|| {
        // The other one does not take back what is just being done.
        assert!(History::open(file.clone())?.undo_last(&LocalVfs).is_err());
        Ok(())
    })
    .unwrap();
    two.run(&LocalVfs, &step("b", "2"), &ok).unwrap();
    assert_eq!(History::open(file).unwrap().records.len(), 2);
    one.undo_last(&LocalVfs).unwrap();
    two.undo_last(&LocalVfs).unwrap();
    assert!(d.path().join("a").exists() && d.path().join("b").exists());
}

/// Fails at the n-th rename, once.
struct Flaky(AtomicUsize);
impl Vfs for Flaky {
    fn id(&self) -> String {
        "flaky".into()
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
    fn open_read(&self, p: &VfsPath, o: u64) -> VfsResult<Box<dyn Read + Send>> {
        LocalVfs.open_read(p, o)
    }
    fn rename(&self, a: &VfsPath, b: &VfsPath, o: bool) -> VfsResult<()> {
        if self.0.fetch_sub(1, Relaxed) == 1 {
            return Err(VfsError::io("injected"));
        }
        LocalVfs.rename(a, b, o)
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 150, ..Default::default() })]
    /// Whatever the names, the failure point and the case sensitivity: no
    /// file is lost, a failure restores the start, and undo always works.
    #[test]
    fn no_file_is_ever_lost(
        old in prop::collection::btree_set("[a-c]{1,2}|[ěé]\u{30c}?|🦀 [ab]", 1..8),
        new in prop::collection::vec("[a-c]{1,2}|[ěé]\u{30c}?|🦀 [ab]", 8),
        fail_at in 1usize..20,
        detour: bool,
    ) {
        let d = tempfile::tempdir().unwrap();
        for n in &old {
            fs::write(d.path().join(n), n).unwrap();
        }
        let before = state(d.path());
        prop_assume!(before.len() == old.len()); // normalizing file systems
        let mut e = entries(d.path());
        let names: Vec<String> = new.iter().take(e.len()).cloned().collect();
        let mut p = preview(&LocalVfs, &e, names, false).unwrap();
        // The user removes conflicting items from the list until it is clean.
        while p.iter().any(|p| p.status.is_error()) {
            let keep: Vec<_> = e.iter().zip(&p).filter(|(_, p)| p.status == Status::Ok)
                .map(|(e, p)| (e.clone(), p.new.clone())).collect();
            let (es, ns): (Vec<_>, Vec<_>) = keep.into_iter().unzip();
            p = preview(&LocalVfs, &es, ns, false).unwrap();
            e = es;
        }
        let steps = plan(&p, detour).unwrap();
        let flaky = Flaky(AtomicUsize::new(fail_at));
        let called = Cell::new(0);
        let r = execute(&flaky, &steps, &|| { called.set(called.get() + 1); Ok(()) });
        if fail_at <= steps.len() {
            let f = r.unwrap_err();
            prop_assert!(f.stuck.is_empty());
            prop_assert_eq!(state(d.path()), before);
        } else {
            r.unwrap();
            let after = state(d.path());
            let mut a: Vec<_> = after.values().collect();
            let mut b: Vec<_> = before.values().collect();
            a.sort();
            b.sort();
            prop_assert_eq!(a, b);
            for p in p.iter().filter(|p| p.status == Status::Ok) {
                prop_assert_eq!(&after[&p.new], &p.old);
            }
            prop_assert!(undo(&LocalVfs, &steps).is_empty());
            prop_assert_eq!(state(d.path()), before);
        }
    }
}

#[test]
fn directory_renamed_together_with_its_content() {
    let d = tempfile::tempdir().unwrap();
    let root = VfsPath::local(d.path());
    std::fs::create_dir(d.path().join("a")).unwrap();
    for n in ["x", "y"] {
        std::fs::write(d.path().join("a").join(n), n).unwrap();
    }
    let a = root.join("a");
    let step = |from: VfsPath, to: &str| Step { to: from.parent().unwrap().join(to), from };
    let steps = [step(a.join("x"), "new-x"), step(a.clone(), "new-a")];
    let names = final_names(&steps.iter().map(|s| (s.from.clone(), s.to.clone())).collect());
    let after = |n: &str| root.join("new-a").join(n);
    let mut h = History::open(d.path().join("h")).unwrap();
    h.run(&LocalVfs, &steps, &|| Ok(())).unwrap();
    assert_eq!(a.join("x").renamed(&names), Some(after("new-x")));
    assert_eq!(a.join("y").renamed(&names), Some(after("y")));
    assert_eq!(root.join("b").renamed(&names), None);
    assert!(LocalVfs.exists(&after("new-x")).unwrap() && LocalVfs.exists(&after("y")).unwrap());
    let back = h.undo_last(&LocalVfs).unwrap();
    assert_eq!(after("new-x").renamed(&back.moved), Some(a.join("x")));
    assert_eq!(after("y").renamed(&back.moved), Some(a.join("y")));
    assert!(LocalVfs.exists(&a.join("x")).unwrap());
}
