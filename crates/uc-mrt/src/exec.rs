//! Carrying out the renames.
//!
//! Files whose current name is wanted by another file of the batch first move
//! to a temporary name; then everybody takes the final one. This handles
//! chains, cycles (`a -> b`, `b -> a`) and changes of case only, and every
//! single step refuses to replace an existing file.

use crate::check::{Preview, Status};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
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
                let tmp = dir.join(format!(".uc-mrt-{stamp:x}-{n:x}"));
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
    steps
        .iter()
        .rev()
        .filter_map(|s| Some((s.clone(), vfs.rename(&s.to, &s.from, false).err()?)))
        .collect()
}

/// Reverse a batch that was interrupted at an unknown point. In a cycle the
/// names look the same before and after, so files are recognised by identity.
fn recover(vfs: &dyn Vfs, steps: &[Step], ids: &[Option<(u64, u64)>]) -> Undone {
    let id = |p: &VfsPath| vfs.symlink_metadata(p).ok().and_then(|m| m.id).map(|i| (i.dev, i.ino));
    let (mut failed, mut done) = (Vec::new(), Vec::new());
    let back = |s: &Step| vfs.rename(&s.to, &s.from, false).map(|()| true);
    for (s, want) in steps.iter().zip(ids).rev() {
        let r = match want {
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
            Err(e) => failed.push((s.clone(), e)),
        }
    }
    Undone { failed, moved: moved_back(done) }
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

/// One executed batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub time: u64,
    /// [`Vfs::id`] of the file system.
    pub vfs: String,
    steps: Vec<(String, String)>,
    /// Identity of the file each step moves.
    ids: Vec<Option<(u64, u64)>>,
    /// False while running; true afterwards. A record left at false tells that
    /// the application died in the middle.
    pub complete: bool,
}

impl Record {
    pub fn new(vfs: &dyn Vfs, steps: &[Step]) -> Self {
        let mut at: HashMap<&VfsPath, Option<(u64, u64)>> = HashMap::new();
        let mut ids = Vec::new();
        for s in steps {
            // Second step of a detour: the file is still at its old name.
            let id = at.remove(&s.from).unwrap_or_else(|| {
                let m = vfs.symlink_metadata(&s.from).ok()?;
                m.id.map(|i| (i.dev, i.ino))
            });
            at.insert(&s.to, id);
            ids.push(id);
        }
        Self {
            ids,
            time: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            vfs: vfs.id(),
            steps: steps.iter().map(|s| (s.from.encode(), s.to.encode())).collect(),
            complete: false,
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

impl History {
    pub fn open(file: PathBuf) -> VfsResult<Self> {
        let records = match std::fs::read(&file) {
            Ok(b) => serde_json::from_slice(&b)
                .map_err(|e| VfsError::io(e.to_string()).at(file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(VfsError::from(e).at(file.display())),
        };
        Ok(Self { file, records })
    }

    fn save(&self) -> VfsResult<()> {
        let b = serde_json::to_vec(&self.records).map_err(|e| VfsError::io(e.to_string()))?;
        write_atomic(&self.file, &b, true).map_err(|e| VfsError::from(e).at(self.file.display()))
    }

    pub fn run(
        &mut self,
        vfs: &dyn Vfs,
        steps: &[Step],
        check: &dyn Fn() -> VfsResult<()>,
    ) -> Result<(), Failure> {
        self.records.push(Record::new(vfs, steps));
        if self.records.len() > KEEP {
            self.records.remove(0);
        }
        let fail = |error| Failure { error, stuck: Vec::new() };
        if let Err(e) = self.save() {
            self.records.pop();
            return Err(fail(e));
        }
        let r = execute(vfs, steps, check);
        match &r {
            Ok(()) => self.records.last_mut().expect("just added").complete = true,
            Err(f) if f.stuck.is_empty() => {
                self.records.pop();
            }
            Err(_) => {}
        }
        // The renames are done; an unwritten "complete" flag is harmless.
        let _ = self.save();
        r
    }

    /// Undo the newest batch of this file system.
    pub fn undo_last(&mut self, vfs: &dyn Vfs) -> VfsResult<Undone> {
        let id = vfs.id();
        let i = self
            .records
            .iter()
            .rposition(|r| r.vfs == id)
            .ok_or_else(|| VfsError::new(VfsErrorKind::NotFound, "nothing to undo"))?;
        let r = &self.records[i];
        let steps = r.steps().ok_or_else(|| VfsError::io("the undo history cannot be read"))?;
        let out = if r.complete {
            let failed = undo(vfs, &steps);
            let bad: HashSet<_> = failed.iter().map(|(s, _)| (&s.from, &s.to)).collect();
            let done = steps.iter().rev().filter(|s| !bad.contains(&(&s.from, &s.to)));
            let moved = moved_back(done);
            Undone { moved, failed }
        } else {
            recover(vfs, &steps, &r.ids)
        };
        if out.failed.is_empty() {
            self.records.remove(i);
            self.save()?;
        }
        Ok(out)
    }
}
