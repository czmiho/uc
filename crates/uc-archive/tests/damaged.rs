//! Apart from the other tests because it silences panic messages.

use std::{fs, io::Read, sync::Arc};
use uc_archive::*;
use uc_core::*;
use uc_io::LocalVfs;
use uc_ops::JobCtx;

fn local() -> VfsRef {
    Arc::new(LocalVfs)
}

fn ctx() -> JobCtx {
    JobCtx::detached(|q| panic!("unexpected question {q:?}"))
}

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

/// Whatever is in the file: an error, never a hang, a crash or wrong data
/// reported as good.
#[test]
fn damaged_archives() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    fs::create_dir(&src).unwrap();
    for i in 0..5 {
        fs::write(src.join(format!("{i}")), noise(4000, i + 1)).unwrap();
    }
    let want: Vec<(String, Vec<u8>)> =
        (0..5).map(|i| (format!("/{i}"), noise(4000, i + 1))).collect();
    std::panic::set_hook(Box::new(|_| {}));
    std::thread::scope(|s| {
        for ext in ["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst"] {
            let (d, src, want) = (d.path(), &src, &want);
            s.spawn(move || {
                let arc = d.join(format!("x.{ext}"));
                let v = local();
                let items = v.read_dir(&VfsPath::local(src)).unwrap();
                let kind = ArchiveKind::from_name(&format!("x.{ext}")).unwrap();
                pack(&ctx(), &v, items, &v, &VfsPath::local(&arc), kind, &PackOptions::default())
                    .unwrap();
                let good = fs::read(&arc).unwrap();
                for k in 0..60 {
                    let mut b = good.clone();
                    let r = noise(24, k * 977 + 5);
                    let at = |i: usize| usize::from_le_bytes(r[i..i + 8].try_into().unwrap());
                    if k % 3 == 0 {
                        b.truncate(at(0) % good.len());
                    } else {
                        let len = b.len();
                        b[at(0) % len] ^= r[17] | 1;
                        b[at(8) % len] ^= r[18] | 1;
                    }
                    let p = d.join(format!("bad{k}.{ext}"));
                    fs::write(&p, b).unwrap();
                    let a =
                        ArchiveVfs::open(&v, &VfsPath::local(&p), Default::default(), &|| Ok(()));
                    let Ok(a) = a else { continue };
                    for (n, data) in want {
                        // tar has no checksum of the contents.
                        let mut got = Vec::new();
                        let r = a.open_read(&VfsPath::posix(n), 0);
                        if r.is_ok_and(|mut r| r.read_to_end(&mut got).is_ok()) && ext != "tar" {
                            assert!(got == *data || !a.warnings().is_empty(), "{ext} {k} {n}");
                        }
                    }
                }
            });
        }
    });
}
