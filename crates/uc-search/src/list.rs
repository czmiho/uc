use crate::Hit;
use parking_lot::Mutex;
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};
use uc_core::*;

/// "Feed to Listbox": search results as a panel. Entries keep their real
/// paths; [`Vfs::underlying`] gives the file system operations work on, so
/// view, copy, delete and Multi-Rename need no special code.
pub struct ListVfs {
    id: u64,
    base: VfsRef,
    title: String,
    /// Where the search started; paths are shown relative to it.
    pub origin: VfsPath,
    entries: Mutex<Vec<FileEntry>>,
}

impl ListVfs {
    pub fn new(base: VfsRef, title: String, origin: VfsPath, entries: Vec<FileEntry>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut seen = HashSet::new();
        let entries = entries
            .into_iter()
            .filter(|e| seen.insert(e.path.clone()))
            .map(|e| labelled(e, &origin))
            .collect();
        Self { id: NEXT.fetch_add(1, Relaxed), base, title, origin, entries: Mutex::new(entries) }
    }

    /// A hit inside an archive is represented by the archive itself.
    pub fn from_hits(base: VfsRef, title: String, origin: VfsPath, hits: Vec<Hit>) -> Self {
        let entries = hits.into_iter().map(|h| h.archive.map_or(h.entry, |a| *a)).collect();
        Self::new(base, title, origin, entries)
    }

    /// Follow files that were renamed by us, all at once: names may have been
    /// exchanged.
    pub fn renamed(&self, names: &HashMap<VfsPath, VfsPath>) {
        for e in self.entries.lock().iter_mut() {
            if let Some(to) = e.path.renamed(names) {
                *e = labelled(FileEntry::new(to, e.meta.clone()), &self.origin);
            }
        }
    }
}

fn labelled(mut e: FileEntry, origin: &VfsPath) -> FileEntry {
    e.label = Some(match e.path.relative_to(origin).filter(|r| !r.is_empty()) {
        Some(r) => r.iter().map(|n| n.to_string_lossy()).collect::<Vec<_>>().join("/"),
        None => e.path.to_string(),
    });
    e
}

impl Vfs for ListVfs {
    fn id(&self) -> String {
        format!("list:{}", self.id)
    }
    fn label(&self) -> String {
        self.title.clone()
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities { virtual_list: true, ..self.base.capabilities() }
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }
    fn leave(&self) -> Option<(VfsRef, VfsPath, Option<std::ffi::OsString>)> {
        Some((self.base.clone(), self.origin.clone(), None))
    }
    fn underlying(&self) -> Option<VfsRef> {
        Some(self.base.clone())
    }
    /// Looks at every file again; deleted ones disappear from the list.
    fn read_dir(&self, _: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        // Not under the lock: a remote server may take long.
        let old = self.entries.lock().clone();
        let mut in_dir: HashMap<VfsPath, usize> = HashMap::new();
        if self.base.capabilities().remote {
            for d in old.iter().filter_map(|e| e.path.parent()) {
                *in_dir.entry(d).or_default() += 1;
            }
        }
        // One listing instead of a request for each of many files.
        let mut listed: HashMap<VfsPath, FileMetadata> = HashMap::new();
        in_dir.retain(|d, n| {
            let list = if *n > 3 { self.base.read_dir(d).ok() } else { None };
            let found = list.is_some();
            listed.extend(list.into_iter().flatten().map(|e| (e.path, e.meta)));
            found
        });
        let mut gone = HashSet::new();
        let mut out = Vec::with_capacity(old.len());
        for mut e in old {
            let m = match listed.remove(&e.path) {
                Some(m) => Ok(m),
                None if e.path.parent().is_some_and(|d| in_dir.contains_key(&d)) => {
                    Err(VfsError::new(VfsErrorKind::NotFound, "file is gone"))
                }
                None => self.base.symlink_metadata(&e.path),
            };
            match m {
                Ok(m) => {
                    e.meta = m;
                    out.push(e);
                }
                Err(x) if x.kind == VfsErrorKind::NotFound => {
                    gone.insert(e.path);
                }
                Err(_) => out.push(e),
            }
        }
        self.entries.lock().retain(|e| !gone.contains(&e.path));
        Ok(out)
    }
    fn symlink_metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
        self.base.symlink_metadata(p)
    }
    fn metadata(&self, p: &VfsPath) -> VfsResult<FileMetadata> {
        self.base.metadata(p)
    }
    fn open_read(&self, p: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        self.base.open_read(p, offset)
    }
    fn open_seek(&self, p: &VfsPath) -> VfsResult<Box<dyn ReadSeek>> {
        self.base.open_seek(p)
    }
    fn local_path(&self, p: &VfsPath) -> Option<PathBuf> {
        self.base.local_path(p)
    }
}
