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
        h.records.push(Record::new(&LocalVfs, &steps));
        for s in &steps[..k] {
            LocalVfs.rename(&s.from, &s.to, false).unwrap();
        }
        assert!(h.undo_last(&LocalVfs).unwrap().failed.is_empty());
        assert_eq!(state(d.path()), before, "{k}");
    }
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
        let e = entries(d.path());
        let names: Vec<String> = new.iter().take(e.len()).cloned().collect();
        let mut p = preview(&LocalVfs, &e, names, false).unwrap();
        // The user removes conflicting items from the list until it is clean.
        while p.iter().any(|p| p.status.is_error()) {
            let keep: Vec<_> = e.iter().zip(&p).filter(|(_, p)| p.status == Status::Ok)
                .map(|(e, p)| (e.clone(), p.new.clone())).collect();
            let (es, ns): (Vec<_>, Vec<_>) = keep.into_iter().unzip();
            if es.len() == p.len() { break; }
            p = preview(&LocalVfs, &es, ns, false).unwrap();
            if p.iter().any(|p| p.status.is_error()) { return Ok(()); }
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
