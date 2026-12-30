//! Directory traversal without recursion, so depth cannot exhaust the stack.

use std::collections::{HashMap, HashSet};
use uc_core::{FileEntry, FileId, Vfs, VfsError, VfsPath, VfsResult};
use uc_i18n::t;

/// The directories that a job has listed. Until it deletes something in one of
/// them, a question may have waited for an hour, and a link to somewhere else
/// may stand in its place. Servers do not identify files, so nothing is
/// noticed there.
#[derive(Default)]
pub struct Visited(HashMap<VfsPath, FileId>);

impl Visited {
    pub fn note(&mut self, vfs: &dyn Vfs, e: &FileEntry) {
        if e.meta.is_dir()
            && let Some(id) = identity(vfs, e)
        {
            self.0.insert(e.path.clone(), id);
        }
    }

    /// Whether `e` starts another disk than the directory it is in. It has been
    /// noted, and so has that one.
    pub fn is_other_disk(&self, e: &FileEntry) -> bool {
        let up = e.path.parent().and_then(|d| self.0.get(&d));
        self.0.get(&e.path).zip(up).is_some_and(|(a, b)| a.dev != b.dev)
    }

    /// For something that was not found by walking, such as a search result.
    pub fn note_parent(&mut self, vfs: &dyn Vfs, p: &VfsPath) {
        if let Some(dir) = p.parent()
            && !vfs.capabilities().remote
            && !self.0.contains_key(&dir)
            && let Some(id) = vfs.metadata(&dir).ok().and_then(|m| m.id)
        {
            self.0.insert(dir, id);
        }
    }

    /// The directory of `p` is the one that was listed. An exchange further up
    /// shows here as well, because it leads to another directory.
    pub fn check(&self, vfs: &dyn Vfs, p: &VfsPath) -> VfsResult<()> {
        let Some(dir) = p.parent() else { return Ok(()) };
        let Some(id) = self.0.get(&dir) else { return Ok(()) };
        // The user may have come through a link; it only has to lead to the
        // same directory.
        if vfs.metadata(&dir)?.id == Some(*id) {
            return Ok(());
        }
        Err(VfsError::io("another directory has taken the place of this one").at(dir))
    }
}

/// Listings on Windows leave the identity out, as it is slow to get.
fn identity(vfs: &dyn Vfs, e: &FileEntry) -> Option<FileId> {
    if e.meta.id.is_some() || vfs.capabilities().remote {
        return e.meta.id;
    }
    vfs.symlink_metadata(&e.path).ok()?.id
}

/// Visit everything below `roots`, parents before children. Symlinks are
/// reported but never entered, which also rules out endless loops.
/// `on_error` decides about an unreadable directory: `true` reads it again,
/// `false` leaves it out, an error ends the walk.
pub fn walk(
    vfs: &dyn Vfs,
    roots: Vec<FileEntry>,
    check: &dyn Fn() -> VfsResult<()>,
    on_error: OnError,
    visit: &mut dyn FnMut(FileEntry) -> VfsResult<bool>,
) -> VfsResult<()> {
    let mut stack: Vec<FileEntry> = roots.into_iter().rev().collect();
    while let Some(e) = stack.pop() {
        check()?;
        let dir = e.meta.is_dir().then(|| (e.path.clone(), e.meta.id));
        let descend = visit(e)?;
        if let Some((d, id)) = dir.filter(|_| descend) {
            stack.append(&mut children(vfs, &d, id, on_error)?);
        }
    }
    Ok(())
}

/// Like [`walk`], but links are replaced by what they point to. A directory is
/// not entered again inside of itself. Without file identities that cannot be
/// told, so there links to directories stay links.
pub fn walk_following(
    vfs: &dyn Vfs,
    roots: Vec<FileEntry>,
    check: &dyn Fn() -> VfsResult<()>,
    on_error: OnError,
    visit: &mut dyn FnMut(FileEntry) -> VfsResult<bool>,
) -> VfsResult<()> {
    let mut stack: Vec<_> = roots.into_iter().rev().map(|e| (e, 0)).collect();
    // The directories above the current entry.
    let mut above: Vec<Option<FileId>> = Vec::new();
    while let Some((mut e, depth)) = stack.pop() {
        check()?;
        above.truncate(depth);
        let inside = |id: Option<FileId>| id.is_some() && above.contains(&id);
        if e.meta.kind.is_symlink()
            && let Ok(m) = vfs.metadata(&e.path)
            && (!m.is_dir() || (m.id.is_some() && !inside(m.id)))
        {
            e.meta = m;
        }
        if e.meta.is_dir() {
            e.meta.id = identity(vfs, &e);
        }
        let dir = (e.meta.is_dir() && !inside(e.meta.id)).then(|| (e.path.clone(), e.meta.id));
        let descend = visit(e)?;
        if let Some((d, id)) = dir.filter(|_| descend) {
            above.push(id);
            stack.extend(children(vfs, &d, id, on_error)?.into_iter().map(|e| (e, depth + 1)));
        }
    }
    Ok(())
}

pub type OnError<'a> = &'a mut dyn FnMut(VfsError) -> VfsResult<bool>;

/// In reverse order, for a stack. `on_error` may wait for the user, and then a
/// link to somewhere else may stand in the place of the directory.
fn children(
    vfs: &dyn Vfs,
    dir: &VfsPath,
    mut id: Option<FileId>,
    on_error: OnError,
) -> VfsResult<Vec<FileEntry>> {
    let now = || vfs.metadata(dir).map(|m| m.id);
    let mut failed = false;
    loop {
        let same = if failed && id.is_some() { now().map(|n| n == id) } else { Ok(true) };
        let list = same.and_then(|same| match same {
            true => vfs.read_dir(dir),
            false => Err(VfsError::io(t!("error-replaced")).at(dir)),
        });
        if !failed && list.is_err() {
            // Listings on Windows do not tell it.
            id = id.or_else(|| now().ok().flatten());
            failed = true;
        }
        match list {
            Ok(mut l) => {
                l.sort_by(|a, b| b.name.cmp(&a.name));
                return Ok(l);
            }
            Err(e) if e.is_cancelled() => return Err(e),
            Err(e) if on_error(e.clone())? => {}
            Err(_) => return Ok(Vec::new()),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    /// What the files take on the disk, as far as that is known.
    pub on_disk: u64,
    pub unreadable: u64,
}

/// Count `items` and everything below them. `step` sees every directory.
pub fn totals(
    vfs: &dyn Vfs,
    items: Vec<FileEntry>,
    disk: bool,
    step: &mut dyn FnMut(&Totals) -> VfsResult<()>,
) -> VfsResult<Totals> {
    let mut t = Totals::default();
    let mut stack = vec![items];
    while let Some(list) = stack.pop() {
        step(&t)?;
        for (i, e) in list.into_iter().enumerate() {
            if i % 256 == 255 {
                step(&t)?;
            }
            if disk {
                // Where the listing does not tell, a link must not be followed.
                let known = e.meta.allocated;
                t.on_disk += match known.is_some() || e.meta.kind.is_symlink() {
                    true => known.unwrap_or(0),
                    false => vfs.allocated(&e.path).unwrap_or(0),
                };
            }
            if e.meta.is_dir() {
                t.dirs += 1;
                match vfs.read_dir(&e.path) {
                    Ok(l) => stack.push(l),
                    Err(_) => t.unreadable += 1,
                }
            } else {
                t.unreadable += u64::from(e.meta.unknown);
                t.files += 1;
                t.bytes += if e.meta.kind.is_special() { 0 } else { e.meta.size };
            }
        }
    }
    Ok(t)
}

/// Branch view: all files below `path`, or only in some of what it has in it,
/// labelled with their relative path.
pub fn flat(
    vfs: &dyn Vfs,
    path: &VfsPath,
    only: Option<&[VfsPath]>,
    check: &dyn Fn() -> VfsResult<()>,
) -> VfsResult<Vec<FileEntry>> {
    let mut out = Vec::new();
    let mut roots = vfs.read_dir(path)?;
    if let Some(only) = only {
        let only: HashSet<&VfsPath> = only.iter().collect();
        roots.retain(|e| only.contains(&e.path));
    }
    roots.sort_by(|a, b| a.name.cmp(&b.name));
    walk(vfs, roots, check, &mut |_| Ok(false), &mut |mut e| {
        if !e.meta.is_dir() {
            e.label = e.path.relative_to(path).map(|names| {
                names.iter().map(|n| n.to_string_lossy()).collect::<Vec<_>>().join("/")
            });
            out.push(e);
        }
        Ok(true)
    })?;
    Ok(out)
}
