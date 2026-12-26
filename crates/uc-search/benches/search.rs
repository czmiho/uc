//! Search by name and by content over a tree of small text files.

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, SystemTime},
};
use uc_core::VfsPath;
use uc_search::{Query, Scope, SearchStats, TextQuery, search};

fn benches(c: &mut Criterion) {
    let d = tempfile::tempdir().unwrap();
    let line = "the quick brown fox jumps over the lazy dog\n";
    for i in 0..1000 {
        let sub = d.path().join(format!("dir{i}"));
        std::fs::create_dir(&sub).unwrap();
        for k in 0..100 {
            let mut text = line.repeat(20);
            if k == 7 {
                text += "Needle\n";
            }
            std::fs::write(sub.join(format!("file{k}.txt")), text).unwrap();
        }
    }
    let mut g = c.benchmark_group("search 100 000 files");
    g.throughput(Throughput::Elements(100_000))
        .sample_size(10)
        .measurement_time(Duration::from_secs(3));
    let text = |t: TextQuery| Query { text: Some(t), ..Default::default() };
    let plain = TextQuery { pattern: "needle".into(), ..Default::default() };
    let cases = [
        ("name", Query { name: "file7.*".into(), ..Default::default() }),
        ("text", text(plain.clone())),
        (
            "text, case sensitive",
            text(TextQuery { pattern: "Needle".into(), case_sensitive: true, ..plain }),
        ),
    ];
    for (name, q) in cases {
        let q = q.compile(SystemTime::now()).unwrap();
        g.bench_function(name, |b| {
            b.iter(|| {
                let hits = AtomicUsize::new(0);
                let scope = Scope {
                    vfs: Arc::new(uc_io::LocalVfs),
                    roots: vec![VfsPath::local(d.path())],
                    depth: None,
                    follow_links: false,
                    archives: None,
                    among: None,
                };
                let count = |_| {
                    hits.fetch_add(1, Relaxed);
                };
                search(scope, &q, &SearchStats::default(), &|| Ok(()), &count).unwrap();
                assert_eq!(hits.load(Relaxed), 1000);
            })
        });
    }
}

criterion_group!(all, benches);
criterion_main!(all);
