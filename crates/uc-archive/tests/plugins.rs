//! Archives read by plugins: the ones from `uc-plugin`, built on Windows. They
//! are looked for in `UC_PLUGIN_HOST`, on Windows also where a build of the
//! whole workspace leaves them. Without them there is nothing to test.

use std::{io::Read, path::PathBuf, sync::Arc};

use uc_archive::{ArchiveKind, ArchiveOptions, ArchiveVfs, set_plugins, try_plugin};
use uc_core::{config::PluginConfig, *};
use uc_io::LocalVfs;

fn plugin(name: &str) -> Option<PathBuf> {
    let dir = match std::env::var_os("UC_PLUGIN_HOST") {
        Some(d) => PathBuf::from(d),
        None if cfg!(windows) => {
            let exe = std::env::current_exe().unwrap();
            let d = exe.ancestors().find(|d| d.join("uc-plugin-host.exe").is_file())?.to_path_buf();
            // SAFETY: the only test here, nothing else runs yet.
            unsafe { std::env::set_var("UC_PLUGIN_HOST", &d) };
            d
        }
        None => return None,
    };
    [dir.join(name), dir.join("examples").join(name)].into_iter().find(|p| p.is_file())
}

fn text(v: &dyn Vfs, path: &str) -> VfsResult<String> {
    let mut r = v.open_read(&VfsPath::posix(path), 0)?;
    let mut s = String::new();
    // Goes on after `Interrupted`.
    r.read_to_string(&mut s)?;
    Ok(s)
}

/// One test, since the list of plugins is common to the whole program.
#[test]
fn plugin_archives() {
    // The helper is chosen by the extension.
    let Some(dll) = plugin("sample_wide.dll") else {
        eprintln!("skipped, there are no plugins");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let wcx = dir.path().join("sample.wcx64");
    std::fs::copy(dll, &wcx).unwrap();
    let config = |extensions: &str, enabled| PluginConfig {
        // The variant with 64 bits next to it is found.
        file: dir.path().join("sample.wcx").display().to_string(),
        extensions: extensions.into(),
        enabled,
    };
    let data = match std::env::var_os("UC_PLUGIN_HOST") {
        // Making a directory of Wine takes long.
        Some(d) if !cfg!(windows) => PathBuf::from(d),
        _ => dir.path().join("data"),
    };
    let set = |c: PluginConfig| set_plugins(&[c], &data);
    set(config("ucs; .other", true));
    assert_eq!(ArchiveKind::from_name("A.UCS"), Some(ArchiveKind::Plugin));
    assert_eq!(ArchiveKind::from_name("a.other"), Some(ArchiveKind::Plugin));
    assert_eq!(ArchiveKind::from_name("ucs"), None);
    try_plugin(&wcx.display().to_string()).unwrap();
    let bad = dir.path().join("bad.wcx64");
    std::fs::write(&bad, "x").unwrap();
    assert!(try_plugin(&bad.display().to_string()).is_err());

    let local: VfsRef = Arc::new(LocalVfs);
    let mut lines = String::from(
        "UCSAMPLE\ndir\\a.txt|first\nempty\\|\n..\\up.txt|up\nbad|!bad\ncrash|!crash\nnone|!catalog\n",
    );
    for i in 0..300 {
        lines += &format!("many\\{i}|text {i}\n");
    }
    let file = |name: &str, text: &str| {
        let p = dir.path().join(name);
        std::fs::write(&p, text).unwrap();
        VfsPath::local(&p)
    };
    let options = || ArchiveOptions { temp_dir: dir.path().into(), ..Default::default() };
    let open = |v: &VfsRef, p: &VfsPath| ArchiveVfs::open(v, p, options(), &|| Ok(()));
    let archive = file("ž漢.ucs", &lines);
    let a = open(&local, &archive).unwrap();
    assert_eq!(a.kind(), ArchiveKind::Plugin);
    let mut names: Vec<_> =
        a.read_dir(&a.root()).unwrap().iter().map(|e| e.display_name()).collect();
    names.sort();
    assert_eq!(names, ["__", "bad", "crash", "dir", "empty", "many", "none"]);
    assert!(a.metadata(&VfsPath::posix("/empty")).unwrap().is_dir());
    assert_eq!(text(&a, "/dir/a.txt").unwrap(), "first");
    assert_eq!(text(&a, "/__/up.txt").unwrap(), "up");
    for p in ["/bad", "/crash", "/none"] {
        assert!(text(&a, p).is_err(), "{p}");
    }
    // Also after the crash, and with the one that crashes among them.
    assert_eq!(text(&a, "/dir/a.txt").unwrap(), "first");
    for i in 0..300 {
        assert_eq!(text(&a, &format!("/many/{i}")).unwrap(), format!("text {i}"));
    }
    std::thread::scope(|s| {
        for i in 0..8 {
            let a = &a;
            s.spawn(move || {
                assert_eq!(text(a, &format!("/many/{i}")).unwrap(), format!("text {i}"))
            });
        }
    });

    // An archive in an archive, and one with another name.
    let inner = file("outer.ucs", "UCSAMPLE\nin.ucs|UCSAMPLE\n");
    let outer: VfsRef = Arc::new(open(&local, &inner).unwrap());
    assert!(
        open(&outer, &VfsPath::posix("/in.ucs")).unwrap().read_dir(&a.root()).unwrap().is_empty()
    );
    assert!(open(&local, &file("other name", &lines)).is_ok());
    let e = open(&local, &file("no.ucs", "nothing")).err().unwrap();
    assert_eq!(e.kind, VfsErrorKind::Unsupported);

    // A change since then is noticed.
    std::fs::write(archive.as_local().unwrap(), "UCSAMPLE\nx|y\n").unwrap();
    assert!(text(&a, "/dir/a.txt").is_err());

    drop((a, outer));
    let left: Vec<_> =
        std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(!left.iter().any(|n| n.to_string_lossy().starts_with("wcx")), "{left:?}");

    set(config("ucs", false));
    assert_eq!(ArchiveKind::from_name("a.ucs"), None);
    assert!(open(&local, &file("b.ucs", &lines)).is_err());
}
