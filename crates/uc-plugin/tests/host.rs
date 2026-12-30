//! Runs the helper with the plugins from `examples`. Elsewhere than on Windows
//! `UC_PLUGIN_HOST` must name a directory with the files built there; without
//! it there is nothing to test.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use uc_plugin::{Error, Host, HostCommand, protocol::Failure};

struct Files {
    host: HostCommand,
    plugins: PathBuf,
}

fn files() -> Option<Files> {
    if cfg!(windows) {
        let program = PathBuf::from(env!("CARGO_BIN_EXE_uc-plugin-host"));
        let plugins = program.parent().unwrap().join("examples");
        return Some(Files { host: HostCommand { program, wine: None }, plugins });
    }
    let Some(plugins) = std::env::var_os("UC_PLUGIN_HOST").map(PathBuf::from) else {
        eprintln!("skipped, UC_PLUGIN_HOST is not set");
        return None;
    };
    let wine = Some(plugins.join("wine"));
    Some(Files { host: HostCommand { program: plugins.join("uc-plugin-host.exe"), wine }, plugins })
}

/// A helper with the plugin, a directory and an archive in it.
fn with(plugin: &str, name: &str, lines: &str) -> Option<(Host, tempfile::TempDir, PathBuf)> {
    let f = files()?;
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join(name);
    std::fs::write(&archive, format!("UCSAMPLE\n{lines}")).unwrap();
    let mut h = Host::start(&f.host).unwrap();
    let p = h.load(&f.plugins.join(plugin), &dir.path().join("my.ini"), &mut || true).unwrap();
    assert_eq!((p.caps, p.unicode), (68, plugin == "sample_wide.dll"));
    Some((h, dir, archive))
}

const LINES: &str = "a.txt|first\ndir\\b.txt|second\nc.txt|third\n";

fn reads(plugin: &str, name: &str) {
    let Some((mut h, dir, archive)) = with(plugin, name, LINES) else { return };
    assert!(h.recognize(&archive, &mut || true).unwrap());
    let l = h.list(&archive, &mut || true).unwrap();
    let names: Vec<_> = l.iter().map(|e| (e.index, e.name.as_str(), e.size)).collect();
    assert_eq!(names, [(0, "a.txt", 5), (1, "dir\\b.txt", 6), (2, "c.txt", 5)]);
    let (a, c) = (dir.path().join("1"), dir.path().join("3"));
    let mut bytes = 0;
    let r = h
        .extract(&archive, &[(2, Some(c.clone())), (0, Some(a.clone())), (1, None)], &mut |p| {
            bytes += p.unwrap_or(0);
            true
        })
        .unwrap();
    assert_eq!(r, [(0, 0), (1, 0), (2, 0)]);
    assert_eq!(bytes, 10);
    assert_eq!(std::fs::read(a).unwrap(), b"first");
    assert_eq!(std::fs::read(c).unwrap(), b"third");
}

#[test]
fn unicode_plugin() {
    reads("sample_wide.dll", "žluťoučký 漢字.ucs");
}

#[test]
fn plugin_without_unicode() {
    reads("sample_ansi.dll", "plain.ucs");
}

#[cfg(unix)]
#[test]
fn names_that_windows_does_not_know() {
    for name in ["a:b?.ucs", "back\\slash.ucs", "space ", "same.ucs"] {
        reads("sample_wide.dll", name);
    }
}

#[test]
fn names_and_sizes() {
    let lines = "čeština\\漢字.txt|x\nhuge|!huge 6000000000\nini|!ini\n";
    let Some((mut h, dir, archive)) = with("sample_wide.dll", "a.ucs", lines) else { return };
    let l = h.list(&archive, &mut || true).unwrap();
    assert_eq!(l[0].name, "čeština\\漢字.txt");
    assert_eq!(l[0].attributes, 0x20);
    assert_eq!(l[0].time, 40 << 25 | 1 << 21 | 2 << 16 | 3 << 11 | 4 << 5 | 3);
    assert_eq!(l[1].size, 6_000_000_000);
    let out = dir.path().join("out");
    h.extract(&archive, &[(2, Some(out.clone()))], &mut |_| true).unwrap();
    assert!(std::fs::read_to_string(out).unwrap().ends_with("my.ini"));
}

#[test]
fn errors() {
    let lines = "bad|!bad\nprints|!print\ngood|x\n";
    let Some((mut h, dir, archive)) = with("sample_wide.dll", "a.ucs", lines) else { return };
    // One bad entry does not stop the others, and what the plugin prints does
    // not pass for a reply.
    let r = h.extract(&archive, &[(0, None), (1, None), (2, None)], &mut |_| true).unwrap();
    assert_eq!(r, [(0, 12), (1, 0), (2, 0)]);
    let e = h.extract(&archive, &[(7, None)], &mut |_| true).unwrap_err();
    assert!(matches!(e, Error::Failed { what: Failure::Missing, .. }), "{e}");
    let other = dir.path().join("other");
    std::fs::write(&other, "x").unwrap();
    assert!(!h.recognize(&other, &mut || true).unwrap());
    let e = h.list(&other, &mut || true).unwrap_err();
    assert!(matches!(e, Error::Failed { what: Failure::Open, code: 14 }), "{e}");
    let e = h.load(&other, Path::new("/x.ini"), &mut || true).unwrap_err();
    assert!(matches!(e, Error::Failed { what: Failure::Load, .. }), "{e}");
    // It still works after all that.
    assert_eq!(h.list(&archive, &mut || true).unwrap().len(), 3);
}

#[test]
fn nothing_written() {
    let lines = "a|!catalog\nb|x\n";
    let Some((mut h, dir, archive)) = with("sample_wide.dll", "a.ucs", lines) else { return };
    let to = |n: &str| Some(dir.path().join(n));
    let r = h.extract(&archive, &[(0, to("0")), (1, to("1"))], &mut |_| true).unwrap();
    assert_eq!(r, [(0, 24), (1, 0)]);
}

#[test]
fn crash() {
    let Some((mut h, _dir, archive)) = with("sample_wide.dll", "a.ucs", "x|!crash\n") else {
        return;
    };
    let e = h.extract(&archive, &[(0, None)], &mut |_| true).unwrap_err();
    assert!(matches!(e, Error::Died(Some(_))), "{e:?}");
    assert!(matches!(h.list(&archive, &mut || true), Err(Error::Died(_))));
}

#[test]
fn cancelled() {
    let Some((mut h, _dir, archive)) = with("sample_wide.dll", "a.ucs", "x|!long\n") else {
        return;
    };
    let t = Instant::now();
    let go = &mut |_| t.elapsed() < Duration::from_millis(300);
    let e = h.extract(&archive, &[(0, None)], go).unwrap_err();
    assert!(matches!(e, Error::Cancelled), "{e:?}");
    assert!(t.elapsed() < Duration::from_secs(3));
    assert_eq!(h.list(&archive, &mut || true).unwrap().len(), 1);
}

#[test]
fn stuck() {
    let Some((mut h, _dir, archive)) = with("sample_wide.dll", "a.ucs", "x|!hang\n") else {
        return;
    };
    let t = Instant::now();
    let e = h.extract(&archive, &[(0, None)], &mut |_| false).unwrap_err();
    assert!(matches!(e, Error::Stuck), "{e:?}");
    assert!(t.elapsed() < Duration::from_secs(10));
}
