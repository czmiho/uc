use crate::query::Compiled;
use parking_lot::{Condvar, Mutex};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    io::{self, Read},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};
use uc_core::{FileEntry, FileKind, VfsError, VfsPath, VfsRef, VfsResult};

#[derive(Clone)]
pub struct Hit {
    pub vfs: VfsRef,
    pub entry: FileEntry,
    /// Where the text was found.
    pub offset: Option<u64>,
    /// The archive file, when the hit lies inside one.
    pub archive: Option<Box<FileEntry>>,
    /// Same number: duplicates of each other.
    pub group: Option<u32>,
}

type Check<'a> = &'a (dyn Fn() -> VfsResult<()> + Sync);

/// How to look into archives.
#[derive(Clone, Copy)]
pub struct Archives<'a> {
    /// By name, without touching the file.
    pub is_archive: fn(&str) -> bool,
    /// `None` when it cannot be opened, and whether all of it can be read.
    pub open: &'a (dyn Fn(&VfsRef, &FileEntry, Check) -> Option<(VfsRef, bool)> + Sync),
}

#[derive(Default)]
pub struct SearchStats {
    pub dirs: AtomicU64,
    pub files: AtomicU64,
    /// Directories and files that could not be read.
    pub errors: AtomicU64,
}

enum Task {
    /// Results of an earlier search, all of one archive or none.
    Among {
        vfs: VfsRef,
        archive: Option<Box<FileEntry>>,
        entries: Vec<FileEntry>,
    },
    Dir {
        vfs: VfsRef,
        path: VfsPath,
        depth: u32,
        linked: bool,
        archive: Option<Box<FileEntry>>,
    },
    /// Opened only when its turn comes: unpacked archives take disk space.
    Archive {
        vfs: VfsRef,
        entry: Box<FileEntry>,
        depth: u32,
    },
    Content {
        vfs: VfsRef,
        entry: FileEntry,
        archive: Option<Box<FileEntry>>,
    },
}

struct Queue {
    tasks: Vec<Task>,
    /// Tasks being worked on; they may still produce new ones.
    active: usize,
    failed: Option<VfsError>,
}

pub struct Scope<'a> {
    pub vfs: VfsRef,
    pub roots: Vec<VfsPath>,
    pub depth: Option<u32>,
    pub follow_links: bool,
    pub archives: Option<Archives<'a>>,
    /// Look only at these files, each with the archive it is in.
    pub among: Option<Vec<(FileEntry, Option<Box<FileEntry>>)>>,
}

/// Runs until everything is searched or `check` fails (cancel). `on_hit` is
/// called from several threads as soon as something is found.
pub fn search(
    scope: Scope<'_>,
    query: &Compiled,
    stats: &SearchStats,
    check: Check,
    on_hit: &(dyn Fn(Hit) + Sync),
) -> VfsResult<()> {
    let threads = if scope.vfs.capabilities().remote {
        1
    } else {
        std::thread::available_parallelism().map_or(4, |n| n.get()).min(16)
    };
    let mut tasks = Vec::new();
    let mut seen = HashSet::new();
    for p in scope.roots.iter().rev() {
        // The same directory given twice is searched once.
        if seen.insert(p.clone()) {
            tasks.push(Task::Dir {
                vfs: scope.vfs.clone(),
                path: p.clone(),
                depth: 0,
                linked: false,
                archive: None,
            });
        }
    }
    if let Some(files) = &scope.among {
        tasks.clear();
        let mut archives: Vec<(&FileEntry, Vec<FileEntry>)> = Vec::new();
        let mut at = HashMap::new();
        let mut plain = Vec::new();
        for (e, archive) in files {
            let Some(a) = archive else {
                plain.push(e.clone());
                continue;
            };
            let i = *at.entry(&a.path).or_insert_with(|| {
                archives.push((a, Vec::new()));
                archives.len() - 1
            });
            archives[i].1.push(e.clone());
        }
        let vfs = &scope.vfs;
        tasks.extend(archives.into_iter().map(|(a, entries)| Task::Among {
            vfs: vfs.clone(),
            archive: Some(Box::new(a.clone())),
            entries,
        }));
        tasks.extend(plain.chunks(200).map(|c| Task::Among {
            vfs: vfs.clone(),
            archive: None,
            entries: c.to_vec(),
        }));
    }
    let queue = Mutex::new(Queue { tasks, active: 0, failed: None });
    let wake = Condvar::new();
    // Directories entered so far and how deep they were, against cycles.
    let entered = Mutex::new(HashMap::new());
    let w = Worker { scope: &scope, query, stats, check, on_hit, entered: &entered };

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut q = queue.lock();
                loop {
                    if q.failed.is_some() {
                        return;
                    }
                    let Some(task) = q.tasks.pop() else {
                        if q.active == 0 {
                            return;
                        }
                        wake.wait(&mut q);
                        continue;
                    };
                    q.active += 1;
                    drop(q);
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.run(task)));
                    q = queue.lock();
                    q.active -= 1;
                    match r {
                        Ok(Ok(new)) => q.tasks.extend(new),
                        Ok(Err(e)) => q.failed = Some(e),
                        Err(_) => q.failed = Some(VfsError::io("internal error in search")),
                    }
                    wake.notify_all();
                }
            });
        }
    });
    queue.into_inner().failed.map_or(Ok(()), Err)
}

/// Unpacking may take long before there is anything to read.
struct Waiting<'a, R> {
    inner: R,
    check: Check<'a>,
}

impl<R: Read> Read for Waiting<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.inner.read(b) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (self.check)()?,
                r => return r,
            }
        }
    }
}

struct Worker<'a> {
    scope: &'a Scope<'a>,
    query: &'a Compiled,
    stats: &'a SearchStats,
    check: Check<'a>,
    on_hit: &'a (dyn Fn(Hit) + Sync),
    entered: &'a Mutex<HashMap<uc_core::FileId, u32>>,
}

impl Worker<'_> {
    fn run(&self, t: Task) -> VfsResult<Vec<Task>> {
        (self.check)()?;
        match t {
            Task::Dir { vfs, path, depth, linked, archive } => {
                self.dir(vfs, path, depth, linked, archive)
            }
            Task::Among { vfs, archive, entries } => self.among(vfs, archive, entries),
            Task::Archive { vfs, entry, depth } => {
                let Some(inner) = self.open(&vfs, &entry) else {
                    (self.check)()?;
                    self.stats.errors.fetch_add(1, Relaxed);
                    return Ok(Vec::new());
                };
                self.dir(inner.clone(), inner.root(), depth, false, Some(entry))
            }
            Task::Content { vfs, entry, archive } => {
                let matcher = self.query.content.as_ref().expect("content task");
                let r = vfs.open_read(&entry.path, 0).and_then(|r| {
                    matcher.find(&mut Waiting { inner: r, check: self.check }, self.check)
                });
                match r {
                    Ok(found) => {
                        if found.is_some() != self.query.negate {
                            (self.on_hit)(Hit { vfs, entry, offset: found, archive, group: None });
                        }
                    }
                    Err(e) if e.is_cancelled() => return Err(e),
                    Err(_) => {
                        self.stats.errors.fetch_add(1, Relaxed);
                    }
                }
                Ok(Vec::new())
            }
        }
    }

    fn open(&self, vfs: &VfsRef, archive: &FileEntry) -> Option<VfsRef> {
        let (inner, whole) = (self.scope.archives?.open)(vfs, archive, self.check)?;
        if !whole {
            self.stats.errors.fetch_add(1, Relaxed);
        }
        Some(inner)
    }

    fn dir(
        &self,
        vfs: VfsRef,
        path: VfsPath,
        depth: u32,
        linked: bool,
        archive: Option<Box<FileEntry>>,
    ) -> VfsResult<Vec<Task>> {
        self.stats.dirs.fetch_add(1, Relaxed);
        let mut follow = self.scope.follow_links;
        // Everything in it was looked at, but the search did not get as deep.
        let mut again = false;
        let deeper = self.scope.depth.is_none_or(|d| depth < d);
        if follow {
            let id = if archive.is_some() { None } else { vfs.metadata(&path).ok() };
            match id.and_then(|m| m.id) {
                Some(id) => match self.entered.lock().entry(id) {
                    Entry::Vacant(e) => {
                        e.insert(depth);
                    }
                    Entry::Occupied(mut e) => {
                        if self.scope.depth.is_none() || !deeper || *e.get() <= depth {
                            return Ok(Vec::new());
                        }
                        e.insert(depth);
                        again = true;
                    }
                },
                // Servers and archives do not identify files, so a cycle would
                // go unnoticed: only one link on the way is followed there.
                None => follow = !linked,
            }
        }
        let list = match vfs.read_dir(&path) {
            Ok(l) => l,
            Err(_) => {
                self.stats.errors.fetch_add(1, Relaxed);
                return Ok(Vec::new());
            }
        };
        let mut out = Vec::new();
        for entry in list {
            (self.check)()?;
            let kind = entry.meta.kind;
            self.stats.files.fetch_add(1, Relaxed);
            let enter = kind == FileKind::Dir || (kind.is_dir_like() && follow);
            if enter && deeper && !self.query.excludes_dir(&entry.name.to_string_lossy()) {
                out.push(Task::Dir {
                    vfs: vfs.clone(),
                    path: entry.path.clone(),
                    depth: depth + 1,
                    linked: linked || kind.is_symlink(),
                    archive: archive.clone(),
                });
            }
            if kind == FileKind::File
                && deeper
                && archive.is_none()
                && self
                    .scope
                    .archives
                    .is_some_and(|a| (a.is_archive)(&entry.name.to_string_lossy()))
            {
                out.push(Task::Archive {
                    vfs: vfs.clone(),
                    entry: Box::new(entry.clone()),
                    depth: depth + 1,
                });
            }
            if !again {
                out.extend(self.test(&vfs, entry, &archive));
            }
        }
        Ok(out)
    }

    /// Everything but the content is checked right away.
    fn test(
        &self,
        vfs: &VfsRef,
        entry: FileEntry,
        archive: &Option<Box<FileEntry>>,
    ) -> Option<Task> {
        let mut kind = entry.meta.kind;
        let link = self.scope.follow_links && kind == FileKind::Symlink { to_dir: false };
        let matches = if link && self.query.behind_links {
            // The name first: asking about each link takes time.
            let file = self.query.matches_name(&entry).then(|| vfs.metadata(&entry.path).ok());
            file.flatten().is_some_and(|m| {
                kind = m.kind;
                self.query.matches(&entry, &m)
            })
        } else {
            self.query.matches_entry(&entry)
        };
        if !matches {
            return None;
        }
        let (vfs, archive) = (vfs.clone(), archive.clone());
        if self.query.content.is_none() {
            (self.on_hit)(Hit { vfs, entry, offset: None, archive, group: None });
            return None;
        }
        (kind == FileKind::File).then_some(Task::Content { vfs, entry, archive })
    }

    fn among(
        &self,
        vfs: VfsRef,
        archive: Option<Box<FileEntry>>,
        entries: Vec<FileEntry>,
    ) -> VfsResult<Vec<Task>> {
        let failed = |n: usize| self.stats.errors.fetch_add(n as u64, Relaxed);
        let vfs = match &archive {
            None => vfs,
            Some(a) => {
                let Some(inner) = self.open(&vfs, a) else {
                    failed(entries.len());
                    return Ok(Vec::new());
                };
                inner
            }
        };
        let mut out = Vec::new();
        // They may have changed since they were found.
        for (mut entry, now) in crate::list::look_again(&*vfs, entries, self.check)? {
            self.stats.files.fetch_add(1, Relaxed);
            match now {
                Ok(m) => entry.meta = m,
                Err(_) => {
                    failed(1);
                    continue;
                }
            }
            out.extend(self.test(&vfs, entry, &archive));
        }
        Ok(out)
    }
}
