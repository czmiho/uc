//! F5/F6: copy and move between any two file systems.

use crate::{
    Answer, JobCtx, Question,
    delete::{ask_unreadable, current, guarded},
    job::{FileInfo, Place},
    walk::{Visited, walk, walk_following},
};
use parking_lot::Mutex;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::Read,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use uc_core::{config::IoConfig, mask::Mask, panel::is_older, path::windows_name_problem, *};
use uc_i18n::t;
use uc_io::{CopyOptions, copy::TEMP_PREFIX};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    #[default]
    Ask,
    Overwrite,
    OverwriteOlder,
    OverwriteSmaller,
    OverwriteLarger,
    Skip,
    AutoRename,
}

#[derive(Debug, Clone)]
pub struct TransferOptions {
    pub conflict: ConflictPolicy,
    /// Leave out all other files, and directories without any of these.
    pub only: Option<Mask>,
    /// New names for the chosen files and directories, such as `*.bak`.
    pub rename_mask: Option<String>,
    /// Copy what links point to instead of the links. Not used for a move,
    /// which would have to delete what the links point to.
    pub follow_links: bool,
    pub io: IoConfig,
    /// Attempts after a lost connection.
    pub retries: u32,
    pub retry_delay: Duration,
    /// What the user saw at the target when they agreed to replace it. Files
    /// that have appeared or changed since are left alone, and so are files to
    /// copy that are not what the user saw any more.
    pub expected: Option<Arc<HashMap<VfsPath, FileMetadata>>>,
    /// The version of the target that a single file was made from. Replacing
    /// another one is asked about, whatever `conflict` says.
    pub based_on: Option<FileMetadata>,
    /// Gets the path under which the last file was really stored.
    pub stored: Option<Arc<Mutex<Option<VfsPath>>>>,
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self {
            conflict: ConflictPolicy::Ask,
            only: None,
            rename_mask: None,
            follow_links: false,
            io: IoConfig::default(),
            retries: 4,
            retry_delay: Duration::from_secs(1),
            expected: None,
            based_on: None,
            stored: None,
        }
    }
}

pub struct Transfer {
    pub src: VfsRef,
    pub items: Vec<FileEntry>,
    pub dst: VfsRef,
    pub dst_dir: VfsPath,
    /// New name when a single item is copied or moved.
    pub rename_to: Option<String>,
    /// Keep the directory structure below this path (search results).
    pub keep_structure_from: Option<VfsPath>,
    pub remove_source: bool,
    pub options: TransferOptions,
}

struct Node {
    src: FileEntry,
    dst: VfsPath,
}

/// What to do about one target.
enum Decision {
    Write { to: VfsPath, overwrite: bool },
    Append,
    Skip,
}

/// So much of a partial file is compared before it is continued.
const TAIL: u64 = 64 << 10;

/// Smaller files start again after an interruption.
const RESUME: u64 = 1 << 20;

/// A partial file that one job writes. A second transfer of the same file to the
/// same place must not touch it, also while the first one is paused.
struct Part(String, VfsPath);

static PARTS: Mutex<BTreeSet<(String, VfsPath)>> = Mutex::new(BTreeSet::new());

impl Part {
    fn claim(dst: &VfsRef, dir: &VfsPath, name: &str, ext: &str) -> Self {
        let mut taken = PARTS.lock();
        let id = dst.id();
        for i in 0u32.. {
            let more = if i == 0 { String::new() } else { format!("-{i}") };
            let part = dir.join(format!("{name}{more}{ext}"));
            if taken.insert((id.clone(), part.clone())) {
                return Self(id, part);
            }
        }
        unreachable!()
    }
}
impl Drop for Part {
    fn drop(&mut self) {
        PARTS.lock().remove(&(std::mem::take(&mut self.0), self.1.clone()));
    }
}

struct Twin {
    /// What was copied.
    source: FileMetadata,
    copy: VfsPath,
    /// A later file of the same name may have replaced it, and somebody may
    /// have changed it.
    made: FileMetadata,
}

/// Jobs on the same server wait for each other, and so do those on the disks of
/// this computer.
pub fn queue_name(places: &[&VfsRef]) -> String {
    places.iter().find(|v| v.capabilities().remote).map_or("local".into(), |v| v.id())
}

struct Run<'a> {
    t: &'a Transfer,
    ctx: &'a JobCtx,
    conflict: ConflictPolicy,
    skip_errors: bool,
    same_fs: bool,
    /// The target follows the naming rules of Windows.
    windows_names: bool,
    /// First copy of a file with several hard links.
    links: HashMap<FileId, Twin>,
    visited: Visited,
    /// The target that was last agreed to be replaced, as it was then.
    agreed: Option<FileMetadata>,
    /// Where `free_name` goes on for a name it has numbered before.
    numbers: HashMap<VfsPath, u32>,
    /// What this job has already put somewhere, as hashes of the paths.
    made: HashSet<u64>,
}

/// Wait until a removable disk has everything, when the user wants that.
pub fn flush(ctx: &JobCtx, dst: &VfsRef, at: &VfsPath, options: &TransferOptions) -> VfsResult<()> {
    let Some(dir) = dst.local_path(at) else { return Ok(()) };
    if !options.io.flush_removable {
        return Ok(());
    }
    ctx.set_current(t!("job-flush"));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(uc_io::volumes::flush_removable(&dir)));
    loop {
        // A slow disk may take minutes, and only this end can be stopped.
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Err(e)) => return Err(VfsError::from(e).at(at)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => ctx.check()?,
            _ => return Ok(()),
        }
    }
}

/// What the parts of one job know from those before them.
#[derive(Default)]
pub struct Answers {
    pub skip_all: bool,
    pub(crate) conflict: Option<ConflictPolicy>,
    /// Files made by this job are not replaced without asking.
    pub(crate) made: HashSet<u64>,
}

impl Transfer {
    pub fn queue_name(&self) -> String {
        queue_name(&[&self.src, &self.dst])
    }

    pub fn run(&self, ctx: &JobCtx) -> VfsResult<()> {
        self.run_part(ctx, &mut Answers::default())?;
        flush(ctx, &self.dst, &self.dst_dir, &self.options)
    }

    /// One of several that belong to one job: answers for all files hold for
    /// all of them. [`flush`] comes after the last one.
    pub fn run_part(&self, ctx: &JobCtx, answers: &mut Answers) -> VfsResult<()> {
        let mut r = Run {
            t: self,
            ctx,
            conflict: answers.conflict.unwrap_or(self.options.conflict),
            skip_errors: answers.skip_all,
            same_fs: self.src.id() == self.dst.id(),
            windows_names: self.dst.windows_names(&self.dst_dir),
            links: HashMap::new(),
            visited: Visited::default(),
            agreed: None,
            numbers: HashMap::new(),
            made: std::mem::take(&mut answers.made),
        };
        if !self.dst.capabilities().write {
            return Err(VfsError::unsupported("writing").at(&self.dst_dir));
        }
        let mut roots = Vec::new();
        for e in &self.items {
            let mut to = self.target_of(e)?;
            // Next to the original. Files get their other name later.
            let copy = !self.remove_source && r.conflict == ConflictPolicy::AutoRename;
            if copy && r.same_fs && e.meta.is_dir() && to == e.path {
                to = r.free_name(&to)?;
            }
            r.refuse_into_itself(e, &to)?;
            if self.remove_source {
                r.visited.note_parent(&*self.src, &e.path);
            }
            roots.push(Node { src: e.clone(), dst: to });
        }
        for n in roots {
            r.root(n)?;
        }
        answers.skip_all = r.skip_errors;
        if r.conflict != self.options.conflict {
            answers.conflict = Some(r.conflict);
        }
        answers.made = r.made;
        Ok(())
    }

    fn target_of(&self, e: &FileEntry) -> VfsResult<VfsPath> {
        if let (Some(n), 1) = (&self.rename_to, self.items.len()) {
            check_name(n)?;
            return Ok(self.dst_dir.join(n));
        }
        let name = match &self.options.rename_mask {
            Some(m) => {
                let new = uc_core::mask::renamed(m, &e.name.to_string_lossy());
                check_name(&new)?;
                new.into()
            }
            None => e.name.clone(),
        };
        if let Some(mut rel) = self.keep_structure_from.as_ref().and_then(|b| e.path.relative_to(b))
        {
            rel.pop();
            return Ok(self.dst_dir.join_all(rel).join(name));
        }
        Ok(self.dst_dir.join(name))
    }
}

pub fn check_name(n: &str) -> VfsResult<()> {
    if n.is_empty() || n == "." || n == ".." || n.contains(['/', '\0']) {
        return Err(VfsError::new(VfsErrorKind::InvalidName, "invalid name").at(n));
    }
    Ok(())
}

/// So many bytes, or an error when there are fewer. The end is read as well,
/// since servers and archives report their errors there.
struct Exactly {
    from: Box<dyn Read + Send>,
    left: u64,
    more: bool,
}

impl Read for Exactly {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 {
            self.more = self.more || self.from.read(&mut [0])? > 0;
            return Ok(0);
        }
        let n = buf.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.from.read(&mut buf[..n])?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

impl Run<'_> {
    fn follow(&self) -> bool {
        self.t.options.follow_links && !self.t.remove_source
    }

    /// `cp /a/b /a/b/c`. Compares identities along the real path, so symlinks
    /// cannot hide it; plain paths where there are no identities. Should a
    /// bind mount slip through, the copy still ends, because the list of files
    /// is complete before the first one is written.
    fn refuse_into_itself(&self, e: &FileEntry, to: &VfsPath) -> VfsResult<()> {
        let dir = e.meta.is_dir() || (self.follow() && e.meta.kind.is_dir_like());
        if dir {
            self.refuse_twin(e, to)?;
        }
        if !self.same_fs || !dir {
            return Ok(());
        }
        let id = self.t.src.metadata(&e.path).ok().and_then(|m| m.id);
        // Through a link as well, since it would be entered.
        let to_id = || self.t.dst.metadata(to).ok()?.id;
        // Only the name itself may change that way.
        let renames = self.t.remove_source && e.path.parent() == to.parent();
        if !renames && (e.path == *to || id.is_some() && to_id() == id) {
            return Err(same_file(to));
        }
        let mut p = to.parent();
        if let Some(real) =
            p.as_ref().and_then(|d| self.t.dst.local_path(d)).and_then(|d| d.canonicalize().ok())
        {
            p = Some(VfsPath::Local(real));
        }
        while let Some(d) = p {
            let same = match (id, self.t.dst.metadata(&d).ok().and_then(|m| m.id)) {
                (Some(a), Some(b)) => a == b,
                _ => d == e.path,
            };
            if same {
                return Err(VfsError::new(
                    VfsErrorKind::InvalidInput,
                    "a directory cannot be copied into itself",
                )
                .at(&e.path));
            }
            p = d.parent();
        }
        Ok(())
    }

    fn root(&mut self, mut n: Node) -> VfsResult<()> {
        // The job may have waited in a queue. A link that has replaced the
        // directory is moved itself, not what it leads to.
        if self.t.remove_source && (n.src.meta.is_dir() || n.src.meta.id.is_some()) {
            let now = current(self.ctx, &mut self.skip_errors, &*self.t.src, &n.src)?;
            let Some(m) = now else { return Ok(()) };
            n.src.meta = m;
        }
        // Moving within one file system is a single rename.
        let is_dir = n.src.meta.is_dir() || (self.follow() && n.src.meta.kind.is_dir_like());
        let whole = match &self.t.options.only {
            Some(m) if is_dir => m.is_everything(),
            Some(m) if !m.matches(&n.src.name.to_string_lossy()) => return Ok(()),
            _ => true,
        };
        if whole && self.t.remove_source && self.renames() && self.quick_move(&n)? {
            return Ok(());
        }
        let mut nodes = Vec::new();
        let (base, dst) = (n.src.path.clone(), n.dst.clone());
        let ctx = self.ctx;
        ctx.set_current(base.to_string());
        let walk = if self.follow() { walk_following } else { walk };
        let (src, visited) = (&*self.t.src, &mut self.visited);
        let mut visit = |e: FileEntry| {
            let rel = e.path.relative_to(&base).unwrap_or_default();
            if let Some(m) = &self.t.options.only {
                let name = e.name.to_string_lossy();
                if if e.meta.is_dir() { m.excludes_dir(&name) } else { !m.matches(&name) } {
                    return Ok(false);
                }
            }
            ctx.add_total(1, if e.meta.kind == FileKind::File { e.meta.size } else { 0 });
            if self.t.remove_source {
                visited.note(src, &e);
            }
            nodes.push(Node { dst: dst.join_all(rel), src: e });
            Ok(true)
        };
        walk(
            src,
            vec![n.src],
            &|| ctx.check(),
            &mut |e| ask_unreadable(ctx, &mut self.skip_errors, e),
            &mut visit,
        )?;
        if !whole {
            // Only the way to the files that were found. Parents come first.
            let mut way = HashSet::new();
            let found = nodes.len();
            nodes.reverse();
            nodes.retain(|n| {
                let keep = !n.src.meta.is_dir() || way.contains(&n.dst);
                way.extend(n.dst.parent().filter(|_| keep));
                keep
            });
            nodes.reverse();
            for _ in nodes.len()..found {
                ctx.file_done();
            }
            if nodes.is_empty() {
                return Ok(());
            }
        }
        if self.t.keep_structure_from.is_some() {
            self.make_parents(&dst)?;
        }

        // Where a directory really went, when a conflict renamed or skipped it
        // or one above it.
        let mut moved: HashMap<VfsPath, Option<VfsPath>> = HashMap::new();
        let mut dirs = Vec::new();
        for mut n in nodes {
            ctx.check()?;
            ctx.set_current(n.src.path.to_string());
            let size = if n.src.meta.kind == FileKind::File { n.src.meta.size } else { 0 };
            let planned = n.src.meta.is_dir().then(|| n.dst.clone());
            let above = n.dst.parent().and_then(|d| moved.get(&d));
            if let Some(Some(d)) = above {
                n.dst = d.join(n.dst.file_name().unwrap_or_default());
            }
            if above == Some(&None) || !self.name_fits(&n)? {
                if let Some(d) = planned {
                    moved.insert(d, None);
                }
                ctx.credit(size);
                ctx.file_done();
                continue;
            }
            if let Some(planned) = planned {
                let made = self.directory(&n)?;
                let to = made.as_ref().map(|d| d.0.clone());
                if to.as_ref() != Some(&planned) {
                    moved.insert(planned, to);
                }
                if let Some((to, created)) = made {
                    dirs.push((n.src, to, created));
                }
            } else {
                self.leaf(&n, size)?;
            }
            ctx.file_done();
        }
        // Attributes last: writing into a directory changes its time, and a
        // read-only one could not be filled.
        for (src, dst, created) in dirs.into_iter().rev() {
            // A directory that was already there keeps its own attributes.
            ctx.check()?;
            let whole = !created || self.directory_attributes(&src, &dst)?;
            if self.t.remove_source && whole {
                let known = self.visited.check(&*self.t.src, &src.path);
                match known.and_then(|()| self.t.src.remove_dir(&src.path)) {
                    Ok(()) => {}
                    // Something was skipped; it has to stay.
                    Err(e) if e.kind == VfsErrorKind::DirectoryNotEmpty => {}
                    Err(e) => ctx.warn(e.to_string()),
                }
            }
        }
        Ok(())
    }

    /// Windows itself would write `a:b` into a hidden stream of `a` and `NUL`
    /// nowhere, so such files are refused there. The other systems can often
    /// store the name; the user only learns that Windows will not open it.
    fn name_fits(&mut self, n: &Node) -> VfsResult<bool> {
        let name = n.dst.file_name().unwrap_or_default();
        let Some(why) = windows_name_problem(&name).filter(|_| self.windows_names) else {
            return Ok(true);
        };
        if !cfg!(windows) {
            self.ctx.warn(t!("warn-name", path = n.dst.to_string(), why = why.to_string()));
            return Ok(true);
        }
        let error = VfsError::new(VfsErrorKind::InvalidName, why).at(&n.dst);
        let r = guarded(self.ctx, &mut self.skip_errors, || Err::<(), _>(error.clone()))?;
        Ok(r.is_some())
    }

    /// Moving is only a new name. Where the server copies the data instead,
    /// nobody would check the copy before the original goes.
    fn renames(&self) -> bool {
        let caps = self.t.src.capabilities();
        let copied = caps.rename_copies && self.t.options.io.verify_after_copy;
        self.same_fs && caps.rename && !copied
    }

    /// True when nothing is left to do for this item.
    fn quick_move(&mut self, n: &Node) -> VfsResult<bool> {
        if n.src.path == n.dst {
            return Ok(true);
        }
        if self.t.keep_structure_from.is_some() {
            self.make_parents(&n.dst)?;
        }
        match self.t.src.rename(&n.src.path, &n.dst, false) {
            Ok(()) => {
                self.note_made(&n.dst);
                self.ctx.add_total(1, 0);
                self.ctx.file_done();
                Ok(true)
            }
            // Conflicts, other volumes and errors: go file by file and ask.
            Err(e) if e.is_cancelled() => Err(e),
            Err(_) => Ok(false),
        }
    }

    fn make_parents(&self, p: &VfsPath) -> VfsResult<()> {
        if self.t.src.leave().is_some()
            && let Some(rel) = p.relative_to(&self.t.dst_dir)
        {
            for n in 1..rel.len() {
                let d = self.t.dst_dir.join_all(&rel[..n]);
                match self.t.dst.symlink_metadata(&d) {
                    Ok(m) if m.kind.is_symlink() => return Err(link_in_place(&d)),
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
        let mut missing = Vec::new();
        let mut cur = p.parent();
        while let Some(d) = cur {
            if self.t.dst.metadata(&d).is_ok() {
                break;
            }
            cur = d.parent();
            missing.push(d);
        }
        missing.iter().rev().try_for_each(|d| self.t.dst.mkdir(d))
    }

    /// Create or merge. Returns the directory used and whether it is new,
    /// `None` when skipped.
    fn directory(&mut self, n: &Node) -> VfsResult<Option<(VfsPath, bool)>> {
        let mut to = n.dst.clone();
        loop {
            // An existing directory is merged; a link to one is entered, as
            // the user sees it as a directory. Not for an archive: the link
            // may come from another archive and lead anywhere.
            let link = self.t.src.leave().is_some()
                && self.t.dst.symlink_metadata(&to).is_ok_and(|m| m.kind.is_symlink());
            if !link && self.t.dst.metadata(&to).is_ok_and(|m| m.is_dir()) {
                return Ok(Some((to, false)));
            }
            let mut skip = self.skip_errors;
            let r = match self.t.dst.mkdir(&to) {
                Err(_) if link => Err(link_in_place(&to)),
                Ok(()) => return Ok(Some((to, true))),
                Err(e) if e.kind == VfsErrorKind::AlreadyExists => {
                    // "Overwrite all" means files by files.
                    let all = self.conflict;
                    let ask = self.t.options.expected.is_none() && replaces(all);
                    if ask {
                        self.conflict = ConflictPolicy::Ask;
                    }
                    let decision = self.decide(&n.src, &to);
                    if ask {
                        self.conflict = all;
                    }
                    match decision? {
                        Decision::Write { to: t, overwrite: false } => {
                            to = t;
                            continue;
                        }
                        Decision::Write { .. } => match self.still_agreed(&to) {
                            Ok(()) => self.t.dst.remove_file(&to),
                            Err(_) => continue,
                        },
                        Decision::Append | Decision::Skip => return Ok(None),
                    }
                }
                Err(e) => Err(e),
            };
            if let Err(e) = r {
                let mut first = Some(e);
                let done = guarded(self.ctx, &mut skip, || match first.take() {
                    Some(e) => Err(e),
                    None => Ok(()),
                });
                self.skip_errors = skip;
                if done?.is_none() {
                    return Ok(None);
                }
            }
        }
    }

    /// Returns false when the source still has something that the copy lacks.
    fn directory_attributes(&self, src: &FileEntry, dst: &VfsPath) -> VfsResult<bool> {
        let (s, d) = (&self.t.src, &self.t.dst);
        if let (Some(a), Some(b)) = (s.local_path(&src.path), d.local_path(dst)) {
            let mut warnings = Vec::new();
            let check = || self.ctx.check();
            let io = &self.t.options.io;
            let r = uc_io::local::copy_dir_attributes(&a, &b, io, &mut warnings, &check);
            warnings.into_iter().for_each(|w| self.ctx.warn(w));
            return r;
        }
        self.generic_attributes(src, dst);
        Ok(true)
    }

    fn generic_attributes(&self, src: &FileEntry, dst: &VfsPath) {
        let caps = self.t.dst.capabilities();
        // Time before mode: a read-only file could no longer be touched.
        if let (true, Some(t)) = (caps.set_times, src.meta.modified)
            && let Err(e) = self.t.dst.set_modified(dst, t)
        {
            self.ctx.warn(t!("warn-time", error = e.to_string()));
        }
        if let (true, Some(m)) = (caps.chmod, src.meta.mode)
            && let Err(e) = self.t.dst.set_mode(dst, m & 0o1777)
        {
            self.ctx.warn(t!("warn-permissions", error = e.to_string()));
        }
    }

    /// Anything but a directory, with questions on failure.
    fn leaf(&mut self, n: &Node, mut size: u64) -> VfsResult<()> {
        let (mut to, mut seen) = (n.dst.clone(), n.src.clone());
        let (mut overwrite, mut append) = (false, false);
        loop {
            let before = self.ctx.job.progress().bytes_done;
            let ready = self.visited.check(&*self.t.src, &n.src.path);
            let ready = ready.and_then(|()| self.source_as_seen(&seen));
            let once = ready.and_then(|()| match append {
                true => self.append(&seen, &to).map(|keep| self.t.remove_source && !keep),
                false => self.leaf_once(&seen, &to, overwrite),
            });
            if once.is_ok() && !append {
                if let Some(s) = &self.t.options.stored {
                    *s.lock() = Some(to.clone());
                }
                self.note_made(&to);
            }
            let e = match once {
                Ok(false) => return Ok(()),
                Ok(true) => {
                    // The copy is safe; failing to remove the source must not
                    // start it again. Until the user answers, the source may
                    // get new content.
                    let (src, p) = (&self.t.src, &n.src.path);
                    let mut copied: Option<FileMetadata> = None;
                    guarded(self.ctx, &mut self.skip_errors, || {
                        self.visited.check(&**src, p)?;
                        if let Some(c) = &copied
                            && !src.symlink_metadata(p)?.is_same_version(c)
                        {
                            self.ctx.warn(t!("warn-kept", path = p.to_string()));
                            return Ok(());
                        }
                        let r = src.remove_file(p);
                        if r.is_err() && copied.is_none() {
                            copied = src.symlink_metadata(p).ok();
                        }
                        r
                    })?;
                    return Ok(());
                }
                Err(e) if e.is_cancelled() => return Err(e),
                Err(e) => e,
            };
            let now = self.ctx.job.progress().bytes_done;
            self.ctx.retract(now.saturating_sub(before));
            if self.t.options.expected.is_some()
                && let Ok(m) = self.t.src.symlink_metadata(&n.src.path)
                && !m.is_same_version(&n.src.meta)
            {
                self.ctx.warn(t!("warn-changed", path = n.src.path.to_string()));
                self.ctx.credit(size);
                return Ok(());
            }
            if e.kind == VfsErrorKind::AlreadyExists
                && (!overwrite || self.still_agreed(&to).is_err())
            {
                append = false;
                match self.decide(&seen, &to)? {
                    Decision::Write { to: t, overwrite: o } => (to, overwrite) = (t, o),
                    Decision::Append => append = true,
                    Decision::Skip => {
                        self.ctx.credit(size);
                        return Ok(());
                    }
                }
                continue;
            }
            let mut first = Some(e);
            let again = guarded(self.ctx, &mut self.skip_errors, || match first.take() {
                Some(e) => Err(e),
                None => Ok(()),
            })?;
            if again.is_none() {
                self.ctx.credit(size);
                return Ok(());
            }
            // Trying again with an old size would fail in the same way.
            if self.t.options.expected.is_none() && !seen.meta.kind.is_symlink() {
                let now = self.t.src.metadata(&seen.path);
                if let Some(m) = now.ok().filter(|m| m.kind == seen.meta.kind) {
                    self.ctx.credit(size.saturating_sub(m.size));
                    self.ctx.add_total(0, m.size.saturating_sub(size));
                    (size, seen.meta) = (m.size, m);
                }
            }
        }
    }

    /// The user has agreed to a list that was made some time ago: no other
    /// version of the source than the one in it may get to the target.
    fn source_as_seen(&self, e: &FileEntry) -> VfsResult<()> {
        if self.t.options.expected.is_none()
            || self.t.src.symlink_metadata(&e.path)?.is_same_version(&e.meta)
        {
            return Ok(());
        }
        Err(VfsError::io("the source has changed").at(&e.path))
    }

    /// Copying may take hours. The target is only replaced when it is still
    /// what the user, or the chosen rule, has decided about.
    fn still_agreed(&self, to: &VfsPath) -> VfsResult<()> {
        let Some(agreed) = &self.agreed else { return Ok(()) };
        match self.t.dst.symlink_metadata(to) {
            Ok(now) if !now.is_same_version(agreed) => {
                Err(VfsError::new(VfsErrorKind::AlreadyExists, "the target has changed").at(to))
            }
            // Not known is not the same as unchanged.
            Err(e) if e.kind != VfsErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn decide(&mut self, src: &FileEntry, to: &VfsPath) -> VfsResult<Decision> {
        let target =
            guarded(self.ctx, &mut self.skip_errors, || match self.t.dst.symlink_metadata(to) {
                Err(e) if e.kind == VfsErrorKind::NotFound => Ok(None),
                r => r.map(Some),
            })?;
        // Without knowing what is there nothing can be decided about it.
        let Some(target) = target else { return Ok(Decision::Skip) };
        let gone = target.is_none();
        self.agreed = target.clone();
        if let Some(seen) = &self.t.options.expected {
            let same = seen.get(to).zip(target.as_ref()).is_some_and(|(a, b)| a.is_same_version(b));
            if !same {
                self.ctx.warn(t!("warn-changed", path = to.to_string()));
                return Ok(Decision::Skip);
            }
        }
        if gone {
            return Ok(Decision::Write { to: to.clone(), overwrite: false });
        }
        let can_append = self.can_append(src, to, target.as_ref());
        // Two files of one name from different directories: "all" was said
        // about what was there before.
        let ours = self.made_here(to, target.as_ref());
        let base = self.t.options.based_on.as_ref().zip(target.as_ref());
        let changed = base.is_some_and(|(a, b)| !a.is_same_version(b));
        let mut policy = if changed { ConflictPolicy::Ask } else { self.conflict };
        while policy == ConflictPolicy::Ask {
            let suggested = self.free_name(to)?;
            let info = |v: &VfsRef, p: &VfsPath, m: Option<&FileMetadata>| FileInfo {
                place: Some(Place(v.clone())),
                path: p.clone(),
                size: m.map_or(0, |m| m.size),
                modified: m.and_then(|m| m.modified),
            };
            let name = suggested.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let a = self.ctx.ask(Question::Conflict {
                source: info(&self.t.src, &src.path, Some(&src.meta)),
                target: info(&self.t.dst, to, target.as_ref()),
                suggested_name: name,
                can_append,
                changed,
            });
            policy = match a {
                Answer::Overwrite => ConflictPolicy::Overwrite,
                Answer::Skip => ConflictPolicy::Skip,
                Answer::Rename(n) => {
                    if check_name(&n).is_err() {
                        continue;
                    }
                    let to = to.parent().unwrap_or_else(|| self.t.dst_dir.clone()).join(n);
                    return Ok(Decision::Write { to, overwrite: false });
                }
                Answer::OverwriteAll => {
                    self.conflict = ConflictPolicy::Overwrite;
                    self.conflict
                }
                Answer::OverwriteOlderAll => {
                    self.conflict = ConflictPolicy::OverwriteOlder;
                    self.conflict
                }
                Answer::OverwriteSmallerAll => {
                    self.conflict = ConflictPolicy::OverwriteSmaller;
                    self.conflict
                }
                Answer::OverwriteLargerAll => {
                    self.conflict = ConflictPolicy::OverwriteLarger;
                    self.conflict
                }
                Answer::Append if can_append => return Ok(Decision::Append),
                Answer::Append => ConflictPolicy::Skip,
                Answer::SkipAll => {
                    self.conflict = ConflictPolicy::Skip;
                    self.conflict
                }
                Answer::AutoRenameAll => {
                    self.conflict = ConflictPolicy::AutoRename;
                    self.conflict
                }
                // The user cleared the way by other means.
                Answer::Retry => {
                    return Ok(Decision::Write { to: to.clone(), overwrite: false });
                }
                Answer::Cancel => return Err(VfsError::cancelled()),
            };
        }
        if ours && replaces(self.conflict) {
            self.ctx.warn(t!("warn-same-name", path = to.to_string()));
            policy = ConflictPolicy::AutoRename;
        }
        let overwrite_if = |yes| match yes {
            true => Decision::Write { to: to.clone(), overwrite: true },
            false => Decision::Skip,
        };
        let size = target.as_ref().map(|m| m.size);
        Ok(match policy {
            ConflictPolicy::Overwrite => overwrite_if(true),
            ConflictPolicy::OverwriteOlder => overwrite_if(target.as_ref().is_some_and(|t| {
                let source = (src.meta.modified, src.meta.size);
                is_older((t.modified, t.size), source, self.t.options.io.ignore_hour)
            })),
            ConflictPolicy::OverwriteSmaller => overwrite_if(size < Some(src.meta.size)),
            ConflictPolicy::OverwriteLarger => overwrite_if(size > Some(src.meta.size)),
            ConflictPolicy::AutoRename => {
                Decision::Write { to: self.free_name(to)?, overwrite: false }
            }
            ConflictPolicy::Skip | ConflictPolicy::Ask => {
                self.ctx.skip(t!("warn-exists", path = to.to_string()));
                Decision::Skip
            }
        })
    }

    /// Whether this job has put it there, under this name or, where the case
    /// does not matter, under a similar one.
    fn made_here(&self, to: &VfsPath, target: Option<&FileMetadata>) -> bool {
        // Its directory may have been moved as a whole.
        let mut p = Some(to.clone());
        while let Some(q) = p.filter(|q| q.starts_with(&self.t.dst_dir)) {
            if self.made.contains(&path_hash(&q.to_string())) {
                return true;
            }
            p = q.parent();
        }
        if !self.made.contains(&path_hash(&any_case(to))) {
            return false;
        }
        // A disk that finds the file under another case as well?
        let Some((dir, name)) = to.parent().zip(to.file_name()) else { return false };
        let name = name.to_string_lossy();
        [name.to_lowercase(), name.to_uppercase()].iter().any(|n| {
            *n != name && self.t.dst.symlink_metadata(&dir.join(n)).ok().as_ref() == target
        })
    }

    fn note_made(&mut self, p: &VfsPath) {
        self.made.insert(path_hash(&p.to_string()));
        self.made.insert(path_hash(&any_case(p)));
    }

    /// The same server reached in two ways does not look the same. Only moving
    /// would lose the file or the empty directory then.
    fn refuse_twin(&self, e: &FileEntry, to: &VfsPath) -> VfsResult<()> {
        let (src, dst) = (&self.t.src, &self.t.dst);
        if self.same_fs || !self.t.remove_source {
            return Ok(());
        }
        let address = src.address(&e.path);
        if address.is_none() || address != dst.address(to) {
            return Ok(());
        }
        let there = match dst.symlink_metadata(to) {
            Err(e) if e.kind == VfsErrorKind::NotFound => return Ok(()),
            m => m?,
        };
        // Another server may have the same name behind another gate.
        let state = |m: FileMetadata| (m.is_dir(), m.size, m.modified);
        if state(src.symlink_metadata(&e.path)?) == state(there) {
            return Err(same_file(to));
        }
        Ok(())
    }

    /// Replacing a file by itself, or by a link to it, would leave nothing.
    fn refuse_same(&self, e: &FileEntry, to: &VfsPath) -> VfsResult<()> {
        self.refuse_twin(e, to)?;
        if !self.same_fs {
            return Ok(());
        }
        let (src, dst) = (&self.t.src, &self.t.dst);
        let Ok(target) = dst.symlink_metadata(to) else { return Ok(()) };
        let is_target =
            |m: VfsResult<FileMetadata>| target.id.is_some() && m.is_ok_and(|m| m.id == target.id);
        if e.path == *to || is_target(src.symlink_metadata(&e.path)) {
            return Err(same_file(to));
        }
        if !e.meta.kind.is_symlink() {
            return Ok(());
        }
        let by_name = || {
            let link = src.read_link(&e.path).ok()?;
            let link = link.to_str()?;
            let dir = e.path.parent()?;
            let full = if link.starts_with('/') { link.into() } else { format!("{dir}/{link}") };
            Some(VfsPath::posix(full) == *to)
        };
        if is_target(src.metadata(&e.path)) || target.id.is_none() && by_name() == Some(true) {
            let m = "the link leads to the file that it would replace";
            return Err(VfsError::new(VfsErrorKind::InvalidInput, m).at(to));
        }
        Ok(())
    }

    /// Only on this computer, where a failed attempt can be taken back.
    fn can_append(&self, src: &FileEntry, to: &VfsPath, target: Option<&FileMetadata>) -> bool {
        let is_file = |m: &FileMetadata| m.kind == FileKind::File;
        let Some(t) = target.filter(|t| is_file(t) && is_file(&src.meta)) else { return false };
        let id = self.t.src.metadata(&src.path).ok().and_then(|m| m.id);
        let itself = self.same_fs && (src.path == *to || (id.is_some() && id == t.id));
        self.t.dst.local_path(to).is_some() && !itself
    }

    /// Returns whether the source has to stay, because it has changed.
    fn append(&self, e: &FileEntry, to: &VfsPath) -> VfsResult<bool> {
        self.still_agreed(to)?;
        let Some(p) = self.t.dst.local_path(to) else {
            return Err(VfsError::unsupported("adding to a file").at(to));
        };
        // The dialog may have been open for long.
        let now = self.t.dst.symlink_metadata(to)?;
        if !self.can_append(e, to, Some(&now)) {
            return Err(VfsError::new(VfsErrorKind::InvalidInput, "cannot add to this file").at(to));
        }
        let state = || self.t.src.metadata(&e.path).map(|m| (m.size, m.modified, m.id));
        let before = state()?;
        let mut from = self.t.src.open_read(&e.path, 0)?;
        let add = |from: &mut dyn Read| {
            uc_io::local::append(&p, from, &|n| self.ctx.advance(n)).map_err(|x| x.at(to))
        };
        // Without a size it comes from elsewhere, so it is not the target.
        let more = if self.t.src.converts(&e.path) {
            add(&mut *from)?;
            false
        } else {
            let mut from = Exactly { from, left: before.0, more: false };
            add(&mut from)?;
            from.more
        };
        let changed = more || state().ok() != Some(before);
        if changed {
            self.ctx.warn(t!("warn-source", path = e.path.to_string()));
        }
        Ok(changed)
    }

    /// `name (2).ext`
    fn free_name(&mut self, p: &VfsPath) -> VfsResult<VfsPath> {
        let dir = p.parent().unwrap_or_else(|| self.t.dst_dir.clone());
        let name = p.file_name().unwrap_or_default();
        let (stem, ext) = vfs::split_extension(&name.to_string_lossy());
        let from = self.numbers.get(p).copied().unwrap_or(2);
        for i in from..=u32::MAX {
            let n = if ext.is_empty() {
                format!("{stem} ({i})")
            } else {
                format!("{stem} ({i}).{ext}")
            };
            let q = dir.join(n);
            if !self.t.dst.exists(&q)? {
                // Not `i + 1`: the user may still choose another name.
                self.numbers.insert(p.clone(), i);
                return Ok(q);
            }
        }
        Err(VfsError::new(VfsErrorKind::AlreadyExists, "no free name").at(p))
    }

    /// Returns whether the source still has to be removed.
    fn leaf_once(&mut self, e: &FileEntry, to: &VfsPath, overwrite: bool) -> VfsResult<bool> {
        let (src, dst) = (&self.t.src, &self.t.dst);
        if overwrite {
            self.refuse_same(e, to)?;
        }
        if self.t.remove_source && self.renames() {
            // Replacing a directory by a file is never meant by "overwrite".
            if overwrite {
                if dst.symlink_metadata(to).is_ok_and(|m| m.is_dir()) {
                    return Err(is_dir(to));
                }
                self.still_agreed(to)?;
            }
            match src.rename(&e.path, to, overwrite) {
                Ok(()) => {
                    self.ctx.credit(if e.meta.kind == FileKind::File { e.meta.size } else { 0 });
                    return Ok(false);
                }
                Err(e) if e.kind == VfsErrorKind::CrossDevice => {}
                Err(e) => return Err(e),
            }
        }
        match e.meta.kind {
            FileKind::Symlink { .. } => self.link(e, to, overwrite)?,
            FileKind::File => {
                let keep = self.file(e, to, overwrite)?;
                return Ok(self.t.remove_source && !keep);
            }
            FileKind::Fifo => match dst.local_path(to) {
                Some(_) => self.put(to, overwrite, &|p| {
                    let p = dst.local_path(p).unwrap_or_default();
                    uc_io::local::make_fifo(&p, e.meta.mode.unwrap_or(0o600))
                })?,
                None => return Err(VfsError::unsupported("copying a pipe").at(&e.path)),
            },
            _ => return Err(VfsError::unsupported("copying a special file").at(&e.path)),
        }
        Ok(self.t.remove_source)
    }

    fn link(&self, e: &FileEntry, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        let (src, dst) = (&self.t.src, &self.t.dst);
        if !dst.capabilities().symlink {
            return Err(VfsError::unsupported("symbolic links").at(to));
        }
        let target = src.read_link(&e.path)?;
        self.put(to, overwrite, &|p| match (src.local_path(&e.path), dst.local_path(p)) {
            (Some(a), Some(b)) => Ok(uc_io::local::copy_link(&a, &b)?),
            _ => dst.symlink(&target, p),
        })
    }

    /// Make something that is not a plain file. What is there already goes
    /// only when the new one exists: many disks know no links.
    fn put(
        &self,
        to: &VfsPath,
        overwrite: bool,
        make: &dyn Fn(&VfsPath) -> VfsResult<()>,
    ) -> VfsResult<()> {
        let dst = &self.t.dst;
        if !overwrite || !dst.exists(to)? {
            return match make(to) {
                // SFTP servers report a generic failure here.
                Err(x) if x.kind != VfsErrorKind::AlreadyExists && dst.exists(to)? => {
                    Err(VfsError::new(VfsErrorKind::AlreadyExists, "target exists").at(to))
                }
                r => r.map_err(|e| e.at(to)),
            };
        }
        if dst.symlink_metadata(to)?.is_dir() {
            return Err(is_dir(to));
        }
        let dir = to.parent().unwrap_or_else(|| dst.root());
        let beside = || {
            let name = uc_io::copy::temp_name(std::path::Path::new(""));
            dir.join(name.file_name().unwrap_or_default())
        };
        let new = beside();
        make(&new).map_err(|e| VfsError { path: Some(to.to_string()), ..e })?;
        let r = self.still_agreed(to).and_then(|()| match dst.rename(&new, to, true) {
            // Windows does not let a link to a directory replace a file.
            Err(_) if cfg!(windows) => {
                let old = beside();
                dst.rename(to, &old, false)?;
                match dst.rename(&new, to, false) {
                    Ok(()) => dst.remove_file(&old),
                    Err(e) => dst.rename(&old, to, false).and(Err(e)),
                }
            }
            r => r,
        });
        r.inspect_err(|_| {
            let _ = dst.remove_file(&new);
        })
    }

    /// Returns whether the source has to stay, because the copy is not the same.
    fn file(&mut self, e: &FileEntry, to: &VfsPath, overwrite: bool) -> VfsResult<bool> {
        let (src, dst) = (self.t.src.clone(), self.t.dst.clone());
        if overwrite && dst.symlink_metadata(to).is_ok_and(|m| m.is_dir()) {
            return Err(is_dir(to));
        }
        if let (Some(a), Some(b)) = (src.local_path(&e.path), dst.local_path(to)) {
            // Listings on Windows do not tell about other links. Elsewhere the
            // listing may be old: a new file may be there by now.
            let ask = cfg!(windows) || e.meta.nlink > 1;
            let meta = if ask { src.symlink_metadata(&e.path)? } else { e.meta.clone() };
            // A move has already removed the first one, which may leave a single
            // link.
            if let Some(twin) = meta.id.and_then(|id| self.links.get(&id))
                && !overwrite
                && twin.source.is_same_version(&meta)
                && dst.symlink_metadata(&twin.copy).is_ok_and(|m| m.is_same_version(&twin.made))
                && let Some(first) = dst.local_path(&twin.copy)
            {
                match uc_io::local::hard_link(&first, &b) {
                    Ok(()) => {
                        self.ctx.credit(e.meta.size);
                        return Ok(false);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        return Err(VfsError::from(e).at(to));
                    }
                    // No links on this file system: copy the data.
                    Err(_) => {}
                }
            }
            let o = CopyOptions {
                overwrite,
                io: self.t.options.io.clone(),
                security: self.t.options.io.copy_security,
                agreed: self.agreed.clone().filter(|_| overwrite),
                only_version: self.t.options.expected.as_ref().map(|_| e.meta.clone()),
                settle: self.t.remove_source,
            };
            let mut attempt = 0;
            // The disk may be one of a server.
            let r = loop {
                let moved = AtomicU64::new(0);
                let r = uc_io::copy_file(&a, &b, &o, &|n| {
                    moved.fetch_add(n, Relaxed);
                    self.ctx.advance(n)
                });
                match r {
                    Ok(r) => break r,
                    Err(x) => {
                        self.ctx.retract(moved.into_inner());
                        self.again(x, &mut attempt)?;
                    }
                }
            };
            for w in r.warnings {
                self.ctx.warn(format!("{}: {w}", e.path));
            }
            if let Some(id) = meta.id.filter(|_| meta.nlink > 1 && !r.keep_source)
                && let Ok(made) = dst.symlink_metadata(to)
            {
                self.links.insert(id, Twin { source: meta, copy: to.clone(), made });
            }
            return Ok(r.keep_source);
        }
        let converts = src.converts(&e.path) || dst.converts(to);
        // Nobody would read what a server has copied by itself.
        let verify = self.t.options.io.verify_after_copy && !converts;
        if self.same_fs && !verify {
            if overwrite {
                self.still_agreed(to)?;
            }
            match dst.copy_file(&e.path, to, overwrite) {
                Ok(()) => {
                    self.generic_attributes(e, to);
                    self.ctx.credit(e.meta.size);
                    return Ok(false);
                }
                Err(x) if x.kind == VfsErrorKind::Unsupported => {}
                Err(x) => return Err(x),
            }
        }
        // Asked in the same way before and after, since the time in a listing
        // may be less precise.
        let state = || src.metadata(&e.path).map(|m| (m.size, m.modified, m.id));
        let before = if self.t.remove_source { Some(state()?) } else { None };
        self.stream(e, to, overwrite)?;
        let Some(before) = before else { return Ok(false) };
        let changed = before.0 != e.meta.size || state().ok() != Some(before);
        if changed {
            self.ctx.warn(t!("warn-source", path = e.path.to_string()));
        }
        Ok(changed)
    }

    /// Through this process, with resume after a lost connection.
    fn stream(&self, e: &FileEntry, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        let dst = &self.t.dst;
        if !overwrite && dst.exists(to)? {
            return Err(VfsError::new(VfsErrorKind::AlreadyExists, "target exists").at(to));
        }
        let caps = dst.capabilities();
        if !caps.atomic_create && !caps.rename {
            // A failure could not be taken back.
            return Err(VfsError::unsupported("writing").at(to));
        }
        let converts = self.t.src.converts(&e.path) || dst.converts(to);
        let can_resume = !converts
            && caps.append
            && !caps.atomic_create
            && self.t.src.capabilities().read_from
            && !self.t.options.io.verify_after_copy
            && e.meta.size >= RESUME
            && e.meta.modified.is_some();
        // The name depends on the source and its version, so an interrupted
        // transfer is only ever continued with the same content. Others get a
        // name of their own: another running copy of the program must never
        // meet a file that this one starts again.
        let claim = if !caps.atomic_create {
            let own = if can_resume { PathBuf::new() } else { uc_io::copy::temp_name("".as_ref()) };
            let key = format!(
                "{}\0{}\0{}\0{:?}\0{:?}\0{}\0{}",
                self.t.src.id(),
                // Exact: two names that only look the same are two files.
                e.path.encode(),
                e.meta.size,
                e.meta.modified,
                e.meta.id,
                to.encode(),
                own.display(),
            );
            let h = blake3::hash(key.as_bytes()).to_hex();
            let mut ext = String::new();
            if dst.converts(to) {
                // The backend decides by the extension.
                let to = to.file_name().unwrap_or_default();
                ext = format!(".{}", uc_core::vfs::split_extension(&to.to_string_lossy()).1);
            }
            let dir = to.parent().unwrap_or_else(|| dst.root());
            Some(Part::claim(dst, &dir, &format!("{TEMP_PREFIX}{}", &h[..20]), &ext))
        } else {
            None
        };
        let own_name = claim.is_some();
        let part = claim.as_ref().map_or(to, |c| &c.1);
        let mut attempt = 0;
        // Somebody may have put another file there.
        let drop_part = |made: Option<FileId>| {
            if made.is_none() || dst.symlink_metadata(part).is_ok_and(|m| m.id == made) {
                let _ = dst.remove_file(part);
            }
        };
        // What has been written, also by an earlier attempt.
        let mut ours = None;
        let size = loop {
            let r = self.stream_once(e, part, own_name, overwrite, can_resume, converts, &mut ours);
            let err = match r {
                Ok(size) => break size,
                Err(e) => e,
            };
            // The answer of the last attempt was lost, but not the file.
            if attempt > 0
                && !overwrite
                && !own_name
                && !converts
                && err.kind == VfsErrorKind::AlreadyExists
                && self.has_arrived(e, to)?
            {
                self.ctx.credit(e.meta.size);
                break e.meta.size;
            }
            let keep = can_resume && err.kind == VfsErrorKind::Connection;
            let Err(err) = self.again(err, &mut attempt) else { continue };
            // Under the real name there may be the file that was to be replaced.
            if let Some(made) = ours.filter(|_| !keep && own_name) {
                drop_part(made);
            }
            return Err(err);
        };
        let made = ours.flatten();
        // Another instance of the program may continue the same file. Asked
        // before the times are set: macOS changes the time of creation with them.
        if made.is_some() || can_resume {
            let now = dst.symlink_metadata(part)?;
            if made.is_some() && now.id != made || can_resume && now.size != size {
                return Err(exchanged(to));
            }
        }
        self.generic_attributes(e, part);
        if !own_name {
            return Ok(());
        }
        let ready = if overwrite { self.still_agreed(to) } else { Ok(()) };
        if let Err(x) = ready.and_then(|()| dst.rename(part, to, overwrite)) {
            // With the time of creation it has got now.
            let now = made.and_then(|_| dst.symlink_metadata(part).ok()?.id);
            let same = |a: &FileId| made.is_some_and(|b| (a.dev, a.ino) == (b.dev, b.ino));
            if made.is_none() || now.as_ref().is_some_and(same) {
                drop_part(now);
            }
            return Err(x);
        }
        Ok(())
    }

    /// Nothing was there before, so a file like the source is the one that has
    /// just been sent.
    fn has_arrived(&self, e: &FileEntry, to: &VfsPath) -> VfsResult<bool> {
        let dst = &self.t.dst;
        if !dst.metadata(to).is_ok_and(|m| m.kind == FileKind::File && m.size == e.meta.size) {
            return Ok(false);
        }
        self.source_as_seen(e)?;
        if !self.t.options.io.verify_after_copy {
            return Ok(true);
        }
        let done = || self.ctx.job.progress().bytes_done;
        let before = done();
        let same = crate::compare::same_content(self.ctx, (&*self.t.src, &e.path), (&**dst, to));
        // Reading is not sending.
        self.ctx.retract(done().saturating_sub(before));
        same
    }

    /// Whether the partial file ends with what the source has there, so that it
    /// is really ours. Leaves the source where the copy goes on.
    fn goes_on(&self, src: &mut dyn Read, part: &VfsPath, at: u64, len: u64) -> VfsResult<bool> {
        let (mut old, mut new) = (Vec::new(), Vec::new());
        self.t.dst.open_read(part, at)?.take(len + 1).read_to_end(&mut old)?;
        src.take(len).read_to_end(&mut new)?;
        Ok(old == new)
    }

    /// Wait for a lost connection to come back. An error when it is time to
    /// give up, or when it is about something else.
    fn again(&self, err: VfsError, attempt: &mut u32) -> VfsResult<()> {
        if err.kind != VfsErrorKind::Connection || *attempt >= self.t.options.retries {
            return Err(err);
        }
        self.ctx.warn(t!("warn-connection", error = err.to_string()));
        self.pause(self.t.options.retry_delay * 2u32.pow((*attempt).min(5)))?;
        *attempt += 1;
        Ok(())
    }

    fn pause(&self, d: Duration) -> VfsResult<()> {
        let end = std::time::Instant::now() + d;
        while std::time::Instant::now() < end {
            self.ctx.check()?;
            std::thread::sleep(Duration::from_millis(50).min(d));
        }
        self.ctx.check()
    }

    /// Returns the size of the file. `ours` is set as soon as it is there, with
    /// its identity where files have one.
    #[allow(clippy::too_many_arguments)]
    fn stream_once(
        &self,
        e: &FileEntry,
        part: &VfsPath,
        own_name: bool,
        overwrite: bool,
        can_resume: bool,
        converts: bool,
        ours: &mut Option<Option<FileId>>,
    ) -> VfsResult<u64> {
        let (src, dst) = (&self.t.src, &self.t.dst);
        if let Some(Some(made)) = *ours {
            match dst.symlink_metadata(part) {
                Ok(now) if now.id != Some(made) => return Err(exchanged(part)),
                Err(e) if e.kind == VfsErrorKind::NotFound => *ours = None,
                _ => {}
            }
        }
        let mut offset = 0;
        if can_resume
            && dst.exists(part)?
            && let Ok(m) = dst.symlink_metadata(part)
            && m.kind == FileKind::File
        {
            offset = if m.size <= e.meta.size { m.size } else { 0 };
        }
        let mut moved = 0;
        let r = (|| {
            let tail = offset.min(TAIL);
            let mut r = src.open_read(&e.path, offset - tail)?;
            if tail > 0 && !self.goes_on(&mut *r, part, offset - tail, tail)? {
                offset = 0;
                r = src.open_read(&e.path, 0)?;
            }
            let options = CreateOptions {
                overwrite: overwrite && !own_name,
                append_at: (offset > 0).then_some(offset),
                size_hint: (!converts).then_some(e.meta.size),
                mode: e.meta.mode,
            };
            // A remainder that is of no use goes away first. Its name can be
            // guessed, and writing into a link would change another file.
            let mut w = match dst.create(part, options) {
                Err(x) if own_name && offset == 0 && x.kind == VfsErrorKind::AlreadyExists => {
                    dst.remove_file(part)?;
                    dst.create(part, options)?
                }
                w => w?,
            };
            *ours = Some(None);
            if own_name && dst.local_path(part).is_some() {
                *ours = Some(dst.symlink_metadata(part)?.id);
            }
            self.ctx.credit(offset);
            moved = offset;
            let verify = self.t.options.io.verify_after_copy && !converts;
            let mut hash = verify.then(blake3::Hasher::new);
            // Small enough to react to pause, cancel and the speed limit.
            let mut buf = vec![0; 256 * 1024];
            loop {
                let n = read_some(self.ctx, &mut *r, &mut buf)?;
                if n == 0 {
                    break;
                }
                w.write_while(&buf[..n], &|_| self.ctx.check())?;
                if let Some(h) = &mut hash {
                    h.update(&buf[..n]);
                }
                moved += n as u64;
                self.ctx.advance(n as u64)?;
            }
            // Before `finish`, which may already replace the old file.
            if moved < e.meta.size && src.capabilities().remote && !converts {
                return Err(VfsError::io(format!(
                    "incomplete transfer: {moved} of {} bytes",
                    e.meta.size
                ))
                .at(&e.path));
            }
            self.source_as_seen(e)?;
            if moved > e.meta.size && src.capabilities().remote && !converts {
                // Something has been added to it since it was listed. A move
                // says so itself and leaves the source.
                self.ctx.add_total(0, moved - e.meta.size);
                if !self.t.remove_source {
                    self.ctx.warn(t!("warn-source", path = e.path.to_string()));
                }
            }
            if overwrite && !own_name {
                self.still_agreed(part)?;
            }
            w.finish_while(&|n| self.ctx.pace(n))?;
            if let Some(h) = hash {
                let mut back = dst.open_read(part, 0)?;
                let mut check = blake3::Hasher::new();
                loop {
                    let n = read_some(self.ctx, &mut *back, &mut buf)?;
                    if n == 0 {
                        break;
                    }
                    check.update(&buf[..n]);
                    self.ctx.check()?;
                }
                if check.finalize() != h.finalize() {
                    return Err(VfsError::io(
                        "verification failed: the copy differs from the source",
                    )
                    .at(&e.path));
                }
            }
            Ok(moved)
        })();
        if r.is_err() {
            self.ctx.retract(moved);
        }
        r
    }
}

fn link_in_place(p: &VfsPath) -> VfsError {
    let m = "a symbolic link stands in place of a directory";
    VfsError::new(VfsErrorKind::NotADirectory, m).at(p)
}

fn same_file(p: &VfsPath) -> VfsError {
    let m = "source and target are the same file or directory";
    VfsError::new(VfsErrorKind::InvalidInput, m).at(p)
}

fn replaces(p: ConflictPolicy) -> bool {
    use ConflictPolicy::*;
    matches!(p, Overwrite | OverwriteOlder | OverwriteSmaller | OverwriteLarger)
}

/// Never equal to a path.
fn any_case(p: &VfsPath) -> String {
    format!("\0{}", p.to_string().to_lowercase())
}

/// Jobs can have millions of files, so only this is remembered.
fn path_hash(p: &str) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(p)
}

fn is_dir(p: &VfsPath) -> VfsError {
    VfsError::new(VfsErrorKind::IsADirectory, "a directory with this name is in the way").at(p)
}

fn read_some(ctx: &JobCtx, r: &mut dyn Read, buf: &mut [u8]) -> VfsResult<usize> {
    loop {
        match r.read(buf) {
            // Also what waits for the unpacking of other files.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => ctx.check()?,
            r => return Ok(r?),
        }
    }
}

fn exchanged(p: &VfsPath) -> VfsError {
    VfsError::io("another program has replaced the unfinished copy").at(p)
}
