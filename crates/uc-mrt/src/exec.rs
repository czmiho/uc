//! Carrying out the renames.
//!
//! Files whose current name is wanted by another file of the batch first move
//! to a temporary name; then everybody takes the final one. This handles
//! chains, cycles (`a -> b`, `b -> a`) and changes of case only, and every
//! single step refuses to replace an existing file.

use crate::check::{Preview, Status};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uc_core::{
    FileEntry, Vfs, VfsError, VfsErrorKind, VfsPath, VfsResult, config::write_atomic, text::fold,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub from: VfsPath,
    pub to: VfsPath,
}

pub fn plan(previews: &[Preview], case_insensitive: bool) -> VfsResult<Vec<Step>> {
    if let Some(p) = previews.iter().find(|p| p.status.is_error()) {
        return Err(
            VfsError::new(VfsErrorKind::InvalidInput, "resolve all conflicts first").at(&p.path)
        );
    }
    let key = |n: &str| if case_insensitive { fold(n) } else { n.to_string() };
    // One directory at a time, the deepest first: renaming a directory must
    // not invalidate the paths of files inside it.
    let mut dirs: BTreeMap<VfsPath, Vec<&Preview>> = BTreeMap::new();
    for p in previews.iter().filter(|p| p.status == Status::Ok) {
        if let Some(d) = p.path.parent() {
            dirs.entry(d).or_default().push(p);
        }
    }
    let mut order: Vec<_> = dirs.into_iter().collect();
    let depth = |p: &VfsPath| std::iter::successors(p.parent(), VfsPath::parent).count();
    order.sort_by_key(|(d, _)| std::cmp::Reverse(depth(d)));

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let (mut steps, mut n) = (Vec::new(), 0);
    for (dir, items) in order {
        let wanted: HashSet<String> = items.iter().map(|p| key(&p.new)).collect();
        let (mut first, mut second) = (Vec::new(), Vec::new());
        for p in items {
            let to = dir.join(&p.new);
            if wanted.contains(&key(&p.old)) {
                n += 1;
                // Documents of Google cannot be without their extension.
                let ext = match uc_core::vfs::split_extension(&p.old).1 {
                    e if e.is_empty() => e,
                    e => format!(".{e}"),
                };
                let tmp = dir.join(format!(".uc-mrt-{stamp:x}-{n:x}{ext}"));
                first.push(Step { from: p.path.clone(), to: tmp.clone() });
                second.push(Step { from: tmp, to });
            } else {
                second.push(Step { from: p.path.clone(), to });
            }
        }
        steps.append(&mut first);
        steps.append(&mut second);
    }
    Ok(steps)
}

#[derive(Debug)]
pub struct Failure {
    pub error: VfsError,
    /// Renames that could not be taken back. Empty: everything is as before.
    pub stuck: Vec<Step>,
}

/// Those of `entries` whose name belongs to another file by now, as they are.
pub fn exchanged(
    vfs: &dyn Vfs,
    entries: &[FileEntry],
    previews: &[Preview],
) -> VfsResult<Vec<FileEntry>> {
    // Without identities there would be little to compare, for a question to
    // the server each.
    if vfs.capabilities().remote {
        return Ok(Vec::new());
    }
    let wanted: HashSet<_> =
        previews.iter().filter(|p| p.status == Status::Ok).map(|p| &p.path).collect();
    let mut out = Vec::new();
    for e in entries.iter().filter(|e| wanted.contains(&e.path)) {
        let now = vfs.symlink_metadata(&e.path)?;
        if !now.is_same_file(&e.meta) {
            out.push(FileEntry { meta: now, ..e.clone() });
        }
    }
    Ok(out)
}

/// All or nothing: a failing step takes back the previous ones.
pub fn execute(
    vfs: &dyn Vfs,
    steps: &[Step],
    check: &dyn Fn() -> VfsResult<()>,
) -> Result<(), Failure> {
    for (i, s) in steps.iter().enumerate() {
        if let Err(error) = check().and_then(|()| vfs.rename(&s.from, &s.to, false)) {
            let stuck = undo(vfs, &steps[..i]).into_iter().map(|(s, _)| s).collect();
            return Err(Failure { error, stuck });
        }
    }
    Ok(())
}

/// Reverse steps that were all carried out. Returns what could not be undone.
pub fn undo(vfs: &dyn Vfs, steps: &[Step]) -> Vec<(Step, VfsError)> {
    let mut stuck = Stuck::default();
    for s in steps.iter().rev() {
        if let Err(e) = stuck.way(s).and_then(|()| vfs.rename(&s.to, &s.from, false)) {
            stuck.add(s, e);
        }
    }
    stuck.failed
}

/// Steps that could not be taken back. When a directory keeps its new name,
/// another one may be in its old place, and what is in there is not ours.
#[derive(Default)]
struct Stuck {
    failed: Vec<(Step, VfsError)>,
    /// Paths that do not lead to our files.
    missing: HashSet<VfsPath>,
}

impl Stuck {
    fn add(&mut self, s: &Step, e: VfsError) {
        self.missing.insert(s.from.clone());
        self.failed.push((s.clone(), e));
    }
    fn way(&self, s: &Step) -> VfsResult<()> {
        if self.missing.is_empty()
            || !std::iter::successors(Some(s.to.clone()), VfsPath::parent)
                .any(|p| self.missing.contains(&p))
        {
            return Ok(());
        }
        Err(VfsError::new(VfsErrorKind::NotFound, "the directory still has its new name").at(&s.to))
    }
}

/// Reverse a batch that was interrupted at an unknown point. In a cycle the
/// names look the same before and after, so files are recognised by identity.
fn recover(vfs: &dyn Vfs, steps: &[Step], ids: &[Option<(u64, u64)>]) -> Undone {
    let id = |p: &VfsPath| vfs.symlink_metadata(p).ok().and_then(|m| m.id).map(|i| (i.dev, i.ino));
    let (mut stuck, mut done) = (Stuck::default(), Vec::new());
    let back = |s: &Step| vfs.rename(&s.to, &s.from, false).map(|()| true);
    for (s, want) in steps.iter().zip(ids).rev() {
        let r = match want {
            _ if let Err(e) = stuck.way(s) => Err(e),
            Some(w) if id(&s.to) == Some(*w) => back(s),
            // Never carried out: the file still waits where this step, or an
            // earlier one of its detour, would have picked it up.
            Some(w) if steps.iter().zip(ids).any(|(o, i)| i == want && id(&o.from) == Some(*w)) => {
                Ok(false)
            }
            Some(_) => Err(VfsError::new(VfsErrorKind::NotFound, "file is gone").at(&s.to)),
            // No identities on this server: act only when the names leave no
            // doubt.
            None => {
                let reused = steps.iter().any(|o| o.from == s.to);
                match (vfs.exists(&s.from), vfs.exists(&s.to)) {
                    (Ok(true), Ok(false)) => Ok(false),
                    (Ok(false), Ok(true)) if !reused => back(s),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                    _ => Err(VfsError::io("cannot tell whether this file was renamed").at(&s.to)),
                }
            }
        };
        match r {
            Ok(true) => done.push(s),
            Ok(false) => {}
            Err(e) => stuck.add(s, e),
        }
    }
    Undone { failed: stuck.failed, moved: moved_back(done) }
}

/// Those of the failed steps, in the order of the undo, whose files do not exist
/// any more. Trying them again would not help.
fn gone<'a>(vfs: &dyn Vfs, failed: &'a [(Step, VfsError)]) -> Vec<&'a Step> {
    let missing =
        |p: &VfsPath| vfs.symlink_metadata(p).is_err_and(|e| e.kind == VfsErrorKind::NotFound);
    let mut waiting: Vec<&VfsPath> = Vec::new();
    let mut out = Vec::new();
    for (s, _) in failed {
        // The file may wait where another step has left it, and its whole disk
        // may be away.
        let here = s.to.parent().is_some_and(|d| vfs.metadata(&d).is_ok());
        if here && missing(&s.to) && !waiting.iter().any(|w| s.to.starts_with(w)) {
            out.push(s);
        } else {
            waiting.push(&s.from);
        }
    }
    out
}

/// Nothing but missing files, perhaps with their directory or the whole disk.
fn away(failed: &[(Step, VfsError)]) -> bool {
    failed.iter().all(|(_, e)| e.kind == VfsErrorKind::NotFound)
}

/// Where files went that these steps, in this order, brought back.
fn moved_back<'a>(done: impl IntoIterator<Item = &'a Step>) -> HashMap<VfsPath, VfsPath> {
    // By the present name: the name before the undo.
    let mut at: HashMap<&VfsPath, &VfsPath> = HashMap::new();
    for s in done {
        let start = at.remove(&s.to).unwrap_or(&s.to);
        at.insert(&s.from, start);
    }
    // Directories were renamed after the files in them.
    let at = at.into_iter().map(|(now, before)| (now.clone(), before.clone())).collect();
    final_names(&at).into_iter().map(|(now, before)| (before, now)).collect()
}

/// `names` as each file and directory was renamed in its own place. When both
/// a directory and something in it get a new name, the full path has both.
pub fn final_names(names: &HashMap<VfsPath, VfsPath>) -> HashMap<VfsPath, VfsPath> {
    let mut order: Vec<_> = names.iter().collect();
    // A directory comes before what is in it.
    order.sort_unstable();
    let mut out = HashMap::with_capacity(names.len());
    for (from, to) in order {
        let dir = to.parent().and_then(|d| d.renamed(&out));
        let to = dir.zip(to.file_name()).map_or_else(|| to.clone(), |(d, n)| d.join(n));
        out.insert(from.clone(), to);
    }
    out
}

#[derive(Debug)]
pub struct Undone {
    pub failed: Vec<(Step, VfsError)>,
    /// Names before the undo and after it.
    pub moved: HashMap<VfsPath, VfsPath>,
}

/// The time, but never the same twice in this program.
fn unique() -> u64 {
    static LAST: Mutex<u64> = Mutex::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let mut last = LAST.lock();
    *last = now.max(*last + 1);
    *last
}

/// One executed batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Several windows work with one history.
    #[serde(default)]
    id: u64,
    pub time: u64,
    /// [`Vfs::id`] of the file system.
    pub vfs: String,
    steps: Vec<(String, String)>,
    /// Identity of the file each step moves.
    ids: Vec<Option<(u64, u64)>>,
    /// False while running; true afterwards. A record left at false tells that
    /// the application died in the middle.
    pub complete: bool,
    /// Its files were not there the last time. Older ones go first.
    #[serde(default)]
    stuck: bool,
}

impl Record {
    pub fn new(vfs: &dyn Vfs, steps: &[Step]) -> Self {
        let mut at: HashMap<&VfsPath, Option<(u64, u64)>> = HashMap::new();
        let mut ids = Vec::new();
        // Most servers have no identities, and asking about each file is slow.
        let (remote, mut none) = (vfs.capabilities().remote, false);
        for s in steps {
            // Second step of a detour: the file is still at its old name.
            let id = at.remove(&s.from).unwrap_or_else(|| {
                if none {
                    return None;
                }
                let m = vfs.symlink_metadata(&s.from).ok()?;
                none = remote && m.id.is_none();
                m.id.map(|i| (i.dev, i.ino))
            });
            at.insert(&s.to, id);
            ids.push(id);
        }
        let id = unique();
        Self {
            id,
            ids,
            time: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            vfs: vfs.id(),
            steps: steps.iter().map(|s| (s.from.encode(), s.to.encode())).collect(),
            complete: false,
            stuck: false,
        }
    }
    /// All or nothing: the steps depend on each other. `None` for a record that
    /// this version cannot read.
    pub fn steps(&self) -> Option<Vec<Step>> {
        self.steps
            .iter()
            .map(|(a, b)| Some(Step { from: VfsPath::decode(a)?, to: VfsPath::decode(b)? }))
            .collect()
    }
}

/// Undo history on disk. The record is written before the first rename.
pub struct History {
    file: PathBuf,
    pub records: Vec<Record>,
}

const KEEP: usize = 50;

/// Batches that are being carried out or taken back by this program.
static RUNNING: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// One change of the file at a time.
static FILE: Mutex<()> = Mutex::new(());

struct Running(u64);

impl Running {
    fn start(id: u64) -> VfsResult<Self> {
        let mut r = RUNNING.lock();
        if r.contains(&id) {
            return Err(VfsError::io("the renaming is still running"));
        }
        r.push(id);
        Ok(Self(id))
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.lock().retain(|r| *r != self.0);
    }
}

impl History {
    pub fn open(file: PathBuf) -> VfsResult<Self> {
        let records = Self::read(&file)?;
        Ok(Self { file, records })
    }

    fn read(file: &Path) -> VfsResult<Vec<Record>> {
        match std::fs::read(file) {
            Ok(b) => serde_json::from_slice(&b)
                .map_err(|e| VfsError::io(e.to_string()).at(file.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(VfsError::from(e).at(file.display())),
        }
    }

    /// Change the records as they are in the file now: another window may have
    /// added some.
    fn change(&mut self, f: impl FnOnce(&mut Vec<Record>)) -> VfsResult<()> {
        let _one = FILE.lock();
        // Also of other running copies; not every file system can do it.
        let _others = uc_core::config::lock(&self.file);
        let mut now = Self::read(&self.file)?;
        f(&mut now);
        let b = serde_json::to_vec(&now).map_err(|e| VfsError::io(e.to_string()))?;
        write_atomic(&self.file, &b, true)
            .map_err(|e| VfsError::from(e).at(self.file.display()))?;
        self.records = now;
        Ok(())
    }

    pub fn run(
        &mut self,
        vfs: &dyn Vfs,
        steps: &[Step],
        check: &dyn Fn() -> VfsResult<()>,
    ) -> Result<(), Failure> {
        let record = Record::new(vfs, steps);
        let id = record.id;
        let fail = |error| Failure { error, stuck: Vec::new() };
        let _running = Running::start(id).map_err(fail)?;
        self.change(|r| {
            r.push(record);
            if r.len() > KEEP {
                r.remove(0);
            }
        })
        .map_err(fail)?;
        let r = execute(vfs, steps, check);
        // The renames are done; an unwritten "complete" flag is harmless.
        let _ = match &r {
            Ok(()) => self.change(|l| {
                l.iter_mut().filter(|r| r.id == id).for_each(|r| r.complete = true);
            }),
            Err(f) if f.stuck.is_empty() => self.change(|l| l.retain(|r| r.id != id)),
            Err(_) => Ok(()),
        };
        r
    }

    /// Undo the newest batch of this file system. What cannot be taken back
    /// stays in the history, and only that is tried the next time.
    pub fn undo_last(&mut self, vfs: &dyn Vfs) -> VfsResult<Undone> {
        self.records = Self::read(&self.file)?;
        let id = vfs.id();
        // Batches build on each other, so the newest one goes first as soon as
        // any of its files is back.
        let back = |r: &Record| {
            let steps = r.steps().unwrap_or_default();
            steps.iter().take(100).any(|s| vfs.symlink_metadata(&s.to).is_ok())
        };
        let r = self
            .records
            .iter()
            .rfind(|r| r.vfs == id && (!r.stuck || back(r)))
            // Those whose files were away the last time come after all others.
            .or_else(|| self.records.iter().rfind(|r| r.vfs == id))
            .cloned()
            .ok_or_else(|| VfsError::new(VfsErrorKind::NotFound, "nothing to undo"))?;
        let _running = Running::start(r.id)?;
        let same = |x: &Record| (x.id, x.time, &x.steps) == (r.id, r.time, &r.steps);
        let steps = r.steps().ok_or_else(|| VfsError::io("the undo history cannot be read"))?;
        if !r.complete {
            let out = recover(vfs, &steps, &r.ids);
            if gone(vfs, &out.failed).len() == out.failed.len() {
                self.change(|l| l.retain(|x| !same(x)))?;
            } else if away(&out.failed) {
                self.change(|l| l.iter_mut().filter(|x| same(x)).for_each(|x| x.stuck = true))?;
            }
            return Ok(out);
        }
        // Should the program end in the middle, the identities tell what is
        // left to do.
        self.change(|l| l.iter_mut().filter(|x| same(x)).for_each(|x| x.complete = false))?;
        let failed = undo(vfs, &steps);
        let key = |s: &Step| (s.from.clone(), s.to.clone());
        let mut bad: HashSet<_> = failed.iter().map(|(s, _)| key(s)).collect();
        let is_bad = |s: &Step| bad.contains(&key(s));
        let moved = moved_back(steps.iter().rev().filter(|s| !is_bad(s)));
        // They would keep everything older from being taken back.
        for s in gone(vfs, &failed) {
            bad.remove(&key(s));
        }
        let is_bad = |s: &Step| bad.contains(&key(s));
        self.change(|l| {
            if bad.is_empty() {
                return l.retain(|x| !same(x));
            }
            let mut left = r.clone();
            left.stuck = away(&failed);
            let mut keep = steps.iter().map(is_bad);
            left.steps.retain(|_| keep.next() == Some(true));
            let mut keep = steps.iter().map(is_bad);
            left.ids.retain(|_| keep.next() == Some(true));
            l.iter_mut().filter(|x| same(x)).for_each(|x| *x = left.clone());
        })?;
        Ok(Undone { moved, failed })
    }
}
