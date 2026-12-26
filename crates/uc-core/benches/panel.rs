//! Sorting and filtering a very large directory, as a panel does.

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use std::time::{Duration, SystemTime};
use uc_core::{
    FileEntry, FileKind, FileMetadata, Vfs, VfsCapabilities, VfsError, VfsPath, VfsResult,
    panel::{Panel, Sort, SortKey},
};

struct Fake;

impl Vfs for Fake {
    fn id(&self) -> String {
        "fake".into()
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities::READ_ONLY
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }
    fn read_dir(&self, _: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        Ok(vec![])
    }
    fn symlink_metadata(&self, _: &VfsPath) -> VfsResult<FileMetadata> {
        Err(VfsError::unsupported("x"))
    }
    fn open_read(&self, _: &VfsPath, _: u64) -> VfsResult<Box<dyn std::io::Read + Send>> {
        Err(VfsError::unsupported("x"))
    }
}
fn sorting(c: &mut Criterion) {
    let dir = VfsPath::posix("/dir");
    let entries: Vec<_> = (0..100_000u64)
        .map(|i| {
            let n = i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40;
            let mut m = FileMetadata::new(FileKind::File, n);
            m.modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(n));
            FileEntry::new(
                dir.join(format!("Příloha {n}.{}", ["txt", "jpg", "pdf"][i as usize % 3])),
                m,
            )
        })
        .collect();
    let mut g = c.benchmark_group("100 000 files");
    g.sample_size(10).measurement_time(Duration::from_secs(3));
    let mut panel = Panel::new(std::sync::Arc::new(Fake), dir);
    for key in [SortKey::Name, SortKey::Ext, SortKey::Size, SortKey::Date] {
        panel.sort = Sort { key, ..panel.sort };
        g.bench_function(format!("sort by {key:?}"), |b| {
            b.iter_batched(
                || entries.clone(),
                |e| panel.set_entries(e, None),
                BatchSize::PerIteration,
            )
        });
    }
    g.bench_function("filter", |b| {
        b.iter(|| {
            panel.set_filter("99");
            panel.set_filter("");
        })
    });
}

criterion_group!(benches, sorting);
criterion_main!(benches);
