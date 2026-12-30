#![cfg(not(target_os = "macos"))]
use std::fs;
use uc_core::{Vfs, VfsErrorKind, VfsPath};
use uc_io::{
    LocalVfs,
    trashcan::{System, Trashcan, Trashed},
};

/// On Linux in a trash of its own. This is the only test in the process.
#[test]
fn there_and_back() {
    // Another disk than that of the trash would have one of its own.
    let d = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    #[cfg(target_os = "linux")]
    // SAFETY: no other thread runs yet that could read the environment.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", d.path().join("data"));
    }
    let dir = d.path().join("dir");
    fs::create_dir_all(dir.join("full")).unwrap();
    fs::write(dir.join("a é.txt"), "one").unwrap();
    fs::write(dir.join("full/b"), "two").unwrap();
    let trash = |n: &str| LocalVfs.trash(&VfsPath::local(dir.join(n))).unwrap();
    trash("a é.txt");
    trash("full");
    let ours = || -> Vec<Trashed> {
        let mut l = System.list().unwrap();
        l.retain(|t| t.from == dir);
        l.sort_by(|a, b| a.name.cmp(&b.name));
        l
    };
    let l = ours();
    assert_eq!(l.iter().map(|t| &t.name[..]).collect::<Vec<_>>(), ["a é.txt", "full"]);
    assert_eq!((l[0].size, l[1].size), (Some(3), None));
    let age = l[0].deleted.unwrap().elapsed().map_or(0, |d| d.as_secs());
    assert!(age < 100, "{age}");

    // Something new has its name.
    fs::write(dir.join("a é.txt"), "new").unwrap();
    assert_eq!(System.restore(&l[0]).unwrap_err().kind, VfsErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(dir.join("a é.txt")).unwrap(), "new");
    fs::remove_file(dir.join("a é.txt")).unwrap();
    System.restore(&l[0]).unwrap();
    assert_eq!(fs::read_to_string(dir.join("a é.txt")).unwrap(), "one");
    System.restore(&l[1]).unwrap();
    assert_eq!(fs::read_to_string(dir.join("full/b")).unwrap(), "two");
    assert!(ours().is_empty());

    trash("full");
    System.purge(&ours()[0]).unwrap();
    assert!(ours().is_empty() && !dir.join("full").exists());
}
