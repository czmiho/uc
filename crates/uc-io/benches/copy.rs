//! Copying through each strategy, and the time to list and hash.
//! `UC_BENCH_DIR` chooses the disk; the default is the build directory.

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use std::{path::PathBuf, time::Duration};
use uc_core::{Vfs, VfsPath, config::IoConfig};
use uc_io::{CopyOptions, LocalVfs, copy_file, hash};

const MB: u64 = 1 << 20;

fn dir() -> tempfile::TempDir {
    let base = std::env::var_os("UC_BENCH_DIR").map(PathBuf::from);
    tempfile::tempdir_in(base.unwrap_or_else(|| env!("CARGO_TARGET_TMPDIR").into())).unwrap()
}

fn noise(len: u64) -> Vec<u8> {
    let mut x = 1u64;
    (0..len / 8)
        .flat_map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()
        })
        .collect()
}

fn copy(c: &mut Criterion) {
    let d = dir();
    let (src, dst) = (d.path().join("src"), d.path().join("dst"));
    let size = 256 * MB;
    std::fs::write(&src, noise(size)).unwrap();
    let mut g = c.benchmark_group("copy 256 MB");
    g.throughput(Throughput::Bytes(size)).sample_size(10).measurement_time(Duration::from_secs(4));
    let cases = [
        ("clone", IoConfig { ..Default::default() }),
        ("direct", IoConfig { use_clone: false, ..Default::default() }),
        ("cached", IoConfig { use_clone: false, direct_io_threshold: 0, ..Default::default() }),
        ("direct+verify", IoConfig { verify_after_copy: true, ..Default::default() }),
    ];
    for (name, io) in cases {
        let o = CopyOptions { io, ..Default::default() };
        let _ = std::fs::remove_file(&dst);
        let report = copy_file(&src, &dst, &o, &|_| Ok(())).unwrap();
        g.bench_function(format!("{name} ({:?})", report.strategy), |b| {
            b.iter_batched(
                || std::fs::remove_file(&dst).unwrap(),
                |()| copy_file(&src, &dst, &o, &|_| Ok(())).unwrap(),
                BatchSize::PerIteration,
            )
        });
    }
    g.bench_function("std::fs::copy", |b| {
        b.iter_batched(
            || std::fs::remove_file(&dst).unwrap(),
            |()| std::fs::copy(&src, &dst).unwrap(),
            BatchSize::PerIteration,
        )
    });
    g.finish();

    let (from, to) = (d.path().join("small"), d.path().join("small-copy"));
    std::fs::create_dir(&from).unwrap();
    for i in 0..500 {
        std::fs::write(from.join(i.to_string()), noise(4096)).unwrap();
    }
    c.benchmark_group("small files")
        .sample_size(10)
        .throughput(Throughput::Elements(500))
        .bench_function("500 × 4 KB", |b| {
            b.iter_batched(
                || {
                    let _ = std::fs::remove_dir_all(&to);
                    std::fs::create_dir(&to).unwrap();
                },
                |()| {
                    for i in 0..500 {
                        let n = i.to_string();
                        copy_file(&from.join(&n), &to.join(&n), &Default::default(), &|_| Ok(()))
                            .unwrap();
                    }
                },
                BatchSize::PerIteration,
            )
        });
}

fn listing(c: &mut Criterion) {
    let d = dir();
    for i in 0..10_000 {
        std::fs::write(d.path().join(format!("file {i}.txt")), b"").unwrap();
    }
    let p = VfsPath::local(d.path());
    c.benchmark_group("list")
        .sample_size(20)
        .throughput(Throughput::Elements(10_000))
        .bench_function("10 000 files", |b| b.iter(|| LocalVfs.read_dir(&p).unwrap()));
}

fn hashes(c: &mut Criterion) {
    let data = noise(16 * MB);
    let mut g = c.benchmark_group("hash 16 MB");
    g.throughput(Throughput::Bytes(16 * MB))
        .sample_size(10)
        .measurement_time(Duration::from_secs(1));
    for a in hash::Algorithm::ALL {
        g.bench_function(a.name(), |b| {
            b.iter(|| {
                let mut h = hash::Hasher::new(a);
                h.update(&data);
                h.finish()
            })
        });
    }
}

criterion_group!(benches, copy, listing, hashes);
criterion_main!(benches);
