//! Synchronize Dirs: compare two directory trees, then make them equal.

use crate::{
    ConflictPolicy, JobCtx, Transfer, TransferOptions,
    compare::same_content,
    delete::{delete, guarded, has_trash},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet, hash_map::Entry},
    ffi::OsString,
    sync::Arc,
    time::Duration,
};
use uc_core::{mask::Mask, *};
use uc_i18n::t;

#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub subdirs: bool,
    /// Read files of equal size instead of trusting the time.
    pub by_content: bool,
    pub ignore_time: bool,
    /// The right side becomes a copy of the left one: whatever is only on the
    /// right gets deleted.
    pub asymmetric: bool,
    pub mask: Option<Mask>,
    /// Only these names in the two directories themselves, and what is below.
    pub only: Option<Vec<OsString>>,
    pub hidden: bool,
    /// Names differ only in case: the same file. Needed as soon as one of the
    /// sides cannot tell them apart.
    pub ignore_case: bool,
    /// FAT stores even seconds only, many servers no fractions.
    pub tolerance: Duration,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            subdirs: true,
            by_content: false,
            ignore_time: false,
            asymmetric: false,
            mask: None,
            only: None,
            hidden: true,
            ignore_case: false,
            tolerance: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Action {
    Equal,
    ToRight,
    ToLeft,
    DeleteLeft,
    DeleteRight,
    /// Different, but nothing says which one is right. Never acted upon.
    Undecided,
    /// The user chose to leave it alone.
    Ignore,
}

#[derive(Debug, Clone)]
pub struct SyncItem {
    /// Path below the left directory.
    pub rel: Vec<OsString>,
    /// Directory of the item below the right one, where the names on the way
    /// may be spelled differently.
    right_dir: Vec<OsString>,
    pub left: Option<FileEntry>,
    pub right: Option<FileEntry>,
    pub action: Action,
    /// Result of the comparison, to undo a manual choice.
    pub suggested: Action,
}

impl SyncItem {
    fn left_dir(&self) -> &[OsString] {
        &self.rel[..self.rel.len() - 1]
    }

    pub fn name(&self) -> String {
        self.rel.iter().map(|n| n.to_string_lossy()).collect::<Vec<_>>().join("/")
    }

    /// Is this choice possible at all?
    pub fn allows(&self, a: Action) -> bool {
        match a {
            Action::ToRight => self.left.is_some(),
            Action::ToLeft => self.right.is_some(),
            Action::DeleteLeft => self.left.is_some() && self.right.is_none(),
            Action::DeleteRight => self.right.is_some() && self.left.is_none(),
            Action::Ignore => true,
            Action::Equal | Action::Undecided => self.suggested == a,
        }
    }
}

#[derive(Clone)]
pub struct Side {
    pub vfs: VfsRef,
    pub path: VfsPath,
}

/// One tree inside the other: a file would be its own copy, and deleting the
/// surplus on one side would delete the original.
fn refuse_overlap(left: &Side, right: &Side) -> VfsResult<()> {
    if left.vfs.id() != right.vfs.id() {
        return Ok(());
    }
    let real = |s: &Side| {
        let p = s.vfs.local_path(&s.path).and_then(|p| p.canonicalize().ok());
        p.map_or_else(|| s.path.clone(), VfsPath::Local)
    };
    let (l, r) = (real(left), real(right));
    if l.starts_with(&r) || r.starts_with(&l) { Err(overlap(left)) } else { Ok(()) }
}

fn overlap(s: &Side) -> VfsError {
    let m = "one of the directories contains the other";
    VfsError::new(VfsErrorKind::InvalidInput, m).at(&s.path)
}

pub fn compare(
    ctx: &JobCtx,
    left: &Side,
    right: &Side,
    o: &SyncOptions,
) -> VfsResult<Vec<SyncItem>> {
    refuse_overlap(left, right)?;
    // A bind mount gives a directory a second path, so the paths do not tell.
    let id = |s: &Side| s.vfs.metadata(&s.path).ok().and_then(|m| m.id);
    let same_fs = left.vfs.id() == right.vfs.id();
    let roots = if same_fs { [id(left), id(right)] } else { [None; 2] };
    if roots[0].is_some() && roots[0] == roots[1] {
        return Err(overlap(left));
    }
    // Directories seen on the left and on the right.
    let mut dirs = roots.map(|r| r.into_iter().collect::<HashSet<_>>());
    let mut out = Vec::new();
    let mut skip = false;
    let key_of = |n: &OsString| {
        let s = n.to_string_lossy();
        if o.ignore_case { text::fold(&s) } else { text::nfc(&s).into_owned() }
    };
    let only: Option<HashSet<_>> = o.only.as_ref().map(|l| l.iter().map(key_of).collect());
    // Names on the left, names on the right, and where the directory exists.
    let mut todo = vec![(Vec::new(), Vec::new(), true, true)];
    while let Some((rel, right_rel, on_left, on_right)) = todo.pop() {
        ctx.check()?;
        let mut names: BTreeMap<String, (Option<FileEntry>, Option<FileEntry>)> = BTreeMap::new();
        let mut unreadable = false;
        for (side, present, is_left) in [(left, on_left, true), (right, on_right, false)] {
            if !present {
                continue;
            }
            let dir = side.path.join_all(if is_left { &rel } else { &right_rel });
            ctx.set_current(dir.to_string());
            // Treating an unreadable directory as empty would delete or
            // overwrite the other side.
            let Some(list) = guarded(ctx, &mut skip, || side.vfs.read_dir(&dir))? else {
                unreadable = true;
                continue;
            };
            for e in list {
                let hidden = e.meta.hidden || e.name.to_string_lossy().starts_with('.');
                if (hidden && !o.hidden)
                    || e.name.to_string_lossy().starts_with(uc_io::copy::TEMP_PREFIX)
                {
                    continue;
                }
                let s = e.name.to_string_lossy();
                let key = key_of(&e.name);
                if rel.is_empty() && only.as_ref().is_some_and(|l| !l.contains(&key)) {
                    continue;
                }
                let mut slot = names.entry(key.clone()).or_default();
                // Two names on one side that count as equal: keep both, the
                // second one under its own exact name.
                let taken = if is_left { slot.0.is_some() } else { slot.1.is_some() };
                if taken {
                    slot = names.entry(format!("{key}\0{s}")).or_default();
                }
                if is_left { slot.0 = Some(e) } else { slot.1 = Some(e) }
            }
        }
        if unreadable {
            continue;
        }
        let mut below = Vec::new();
        for (l, r) in names.into_values() {
            let any = l.as_ref().or(r.as_ref()).expect("one side has it");
            let mut path = rel.clone();
            path.push(any.name.clone());
            let mut right_path: Vec<OsString> = right_rel.clone();
            right_path.push(r.as_ref().unwrap_or(any).name.clone());
            let is_dir = |e: &Option<FileEntry>| e.as_ref().map(|e| e.meta.is_dir());
            if o.subdirs && same_fs {
                let id = |e: &Option<FileEntry>| {
                    e.as_ref().filter(|e| e.meta.is_dir()).and_then(|e| e.meta.id)
                };
                let ids = [id(&l), id(&r)];
                // One directory in both trees. In the same place there is
                // nothing to do, elsewhere one would be deleted by the other.
                let twice = (0..2).any(|i| ids[i].is_some_and(|d| dirs[1 - i].contains(&d)));
                if twice {
                    return Err(overlap(left));
                }
                (0..2).for_each(|i| dirs[i].extend(ids[i]));
                if ids[0].is_some() && ids[0] == ids[1] {
                    continue;
                }
            }
            match (is_dir(&l), is_dir(&r)) {
                (Some(true), Some(true)) => {
                    if o.subdirs {
                        below.push((path, right_path, true, true));
                    }
                    continue;
                }
                (Some(true), None) | (None, Some(true)) => {
                    if !o.subdirs {
                        continue;
                    }
                    below.push((path.clone(), right_path, l.is_some(), r.is_some()));
                    if o.mask.is_some() {
                        // Only needed when a matching file is inside.
                        continue;
                    }
                }
                _ => {
                    let special = |e: &Option<FileEntry>| {
                        e.as_ref().is_some_and(|e| e.meta.kind.is_special())
                    };
                    if special(&l) || special(&r) {
                        continue;
                    }
                    if o.mask.as_ref().is_some_and(|m| !m.matches(&any.name.to_string_lossy())) {
                        continue;
                    }
                }
            }
            let action = guarded(ctx, &mut skip, || decide(ctx, left, right, &l, &r, o))?;
            let action = action.unwrap_or(Action::Undecided);
            out.push(SyncItem {
                rel: path,
                right_dir: right_rel.clone(),
                left: l,
                right: r,
                action,
                suggested: action,
            });
        }
        todo.extend(below.into_iter().rev());
    }
    Ok(out)
}

fn decide(
    ctx: &JobCtx,
    left: &Side,
    right: &Side,
    l: &Option<FileEntry>,
    r: &Option<FileEntry>,
    o: &SyncOptions,
) -> VfsResult<Action> {
    let (l, r) = match (l, r) {
        (Some(l), Some(r)) => (l, r),
        (Some(_), None) => return Ok(Action::ToRight),
        _ if o.asymmetric => return Ok(Action::DeleteRight),
        _ => return Ok(Action::ToLeft),
    };
    // A file and a directory, or a file and a link, share the name.
    let shape = |e: &FileEntry| (e.meta.is_dir(), e.meta.kind.is_symlink());
    if shape(l) != shape(r) {
        return Ok(Action::Undecided);
    }
    let different = if o.asymmetric { Action::ToRight } else { Action::Undecided };
    if l.meta.kind.is_symlink() {
        let same = left.vfs.read_link(&l.path)? == right.vfs.read_link(&r.path)?;
        return Ok(if same { Action::Equal } else { different });
    }
    let same_size = l.meta.size == r.meta.size;
    let gap = match (l.meta.modified, r.meta.modified) {
        (Some(a), Some(b)) if !o.ignore_time => match a.duration_since(b) {
            Ok(d) => (d > o.tolerance).then_some(Action::ToRight),
            Err(e) => (e.duration() > o.tolerance).then_some(Action::ToLeft),
        },
        _ => None,
    };
    let equal = if o.by_content {
        same_size && {
            ctx.set_current(l.path.to_string());
            same_content(ctx, (&*left.vfs, &l.path), (&*right.vfs, &r.path))?
        }
    } else {
        same_size && gap.is_none()
    };
    Ok(match gap {
        _ if equal => Action::Equal,
        Some(newer) if !o.asymmetric => newer,
        _ => different,
    })
}

/// No link has taken the place of a directory on the way: it would lead to
/// files that the user has not seen. What does not exist yet is fine.
fn way_is_real(side: &Side, dir: &[OsString], known: &mut HashSet<VfsPath>) -> VfsResult<bool> {
    for n in 1..=dir.len() {
        let p = side.path.join_all(&dir[..n]);
        // Asking a server again for every directory takes too long.
        if known.contains(&p) {
            continue;
        }
        match side.vfs.symlink_metadata(&p) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind == VfsErrorKind::NotFound => return Ok(true),
            Err(e) => return Err(e),
        }
        if side.vfs.capabilities().remote {
            known.insert(p);
        }
    }
    Ok(true)
}

fn left_alone(ctx: &JobCtx, name: impl std::fmt::Display) {
    ctx.warn(t!("warn-changed", path = name.to_string()));
}

/// The comparison may be old by now. Of the items to delete, those that are
/// still what the user saw. Copying looks at each target itself.
fn unchanged<'a>(
    ctx: &JobCtx,
    side: &Side,
    action: Action,
    items: &'a [SyncItem],
    known: &mut HashSet<VfsPath>,
) -> VfsResult<Vec<&'a FileEntry>> {
    let mut lists: HashMap<&[OsString], Vec<FileEntry>> = HashMap::new();
    let mut out = Vec::new();
    for i in items.iter().filter(|i| i.action == action && i.allows(action)) {
        let (seen, dir) = if action == Action::DeleteLeft {
            (&i.left, i.left_dir())
        } else {
            (&i.right, &i.right_dir[..])
        };
        let Some(seen) = seen else { continue };
        // Whole directories: on a server one request per file takes ages.
        let list = match lists.entry(dir) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                ctx.check()?;
                let list = if way_is_real(side, dir, known)? {
                    side.vfs.read_dir(&side.path.join_all(dir))
                } else {
                    Ok(Vec::new())
                };
                e.insert(match list {
                    Ok(mut l) => {
                        l.sort_by(|a, b| a.name.cmp(&b.name));
                        l
                    }
                    Err(e) if e.kind == VfsErrorKind::NotFound => Vec::new(),
                    Err(e) => return Err(e),
                })
            }
        };
        match list.binary_search_by(|e| e.name.cmp(&seen.name)) {
            Ok(n) if list[n].meta.is_same_version(&seen.meta) => out.push(seen),
            _ => left_alone(ctx, i.name()),
        }
    }
    Ok(out)
}

/// Carry out the chosen actions. `to_trash` applies where there is a trash.
pub fn execute(
    ctx: &JobCtx,
    left: &Side,
    right: &Side,
    items: &[SyncItem],
    to_trash: bool,
    options: &TransferOptions,
) -> VfsResult<()> {
    let pick = |a: Action| items.iter().filter(move |i| i.action == a && i.allows(a));
    let mut known = [HashSet::new(), HashSet::new()];
    // Deleting first makes room.
    for (side, action, known) in {
        let [l, r] = &mut known;
        [(left, Action::DeleteLeft, l), (right, Action::DeleteRight, r)]
    } {
        let (dirs, files): (Vec<_>, Vec<_>) = unchanged(ctx, side, action, items, known)?
            .into_iter()
            .cloned()
            .partition(|e| e.meta.is_dir());
        if !files.is_empty() {
            let trash = to_trash && has_trash(&*side.vfs, &files);
            delete(ctx, &*side.vfs, files, !trash)?;
        }
        // Children come after their parents. A directory stays when anything
        // in it was kept.
        for d in dirs.iter().rev() {
            ctx.check()?;
            match side.vfs.remove_dir(&d.path) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind,
                        VfsErrorKind::DirectoryNotEmpty | VfsErrorKind::NotFound
                    ) => {}
                Err(e) => ctx.warn(e.to_string()),
            }
        }
    }
    let [known_left, known_right] = &mut known;
    for (from, to, action, known) in
        [(left, right, Action::ToRight, known_right), (right, left, Action::ToLeft, known_left)]
    {
        let seen = pick(action).filter_map(|i| {
            if action == Action::ToRight { i.right.as_ref() } else { i.left.as_ref() }
        });
        let options = &TransferOptions {
            // The user has seen the list and agreed to it.
            conflict: ConflictPolicy::Overwrite,
            preserve: true,
            expected: Some(Arc::new(seen.map(|e| (e.path.clone(), e.meta.clone())).collect())),
            ..options.clone()
        };
        let mut dirs = Vec::new();
        let target_dir = |i: &SyncItem| {
            if action == Action::ToRight { &i.right_dir[..] } else { i.left_dir() }.to_vec()
        };
        let mut groups: BTreeMap<Vec<OsString>, Vec<FileEntry>> = BTreeMap::new();
        for i in pick(action) {
            let (Some(e), other) =
                (if action == Action::ToRight { (&i.left, &i.right) } else { (&i.right, &i.left) })
            else {
                continue;
            };
            if e.meta.is_dir() {
                dirs.push((target_dir(i), &e.name));
                continue;
            }
            // Replace a file under the name it has over there.
            if let Some(o) = other.as_ref().filter(|o| o.name != e.name) {
                if !way_is_real(to, &target_dir(i), known)? {
                    left_alone(ctx, i.name());
                    continue;
                }
                let dir = o.path.parent().unwrap_or_else(|| to.path.clone());
                run(
                    ctx,
                    from,
                    to,
                    dir,
                    vec![e.clone()],
                    Some(o.name.to_string_lossy().into()),
                    options,
                )?;
                continue;
            }
            groups.entry(target_dir(i)).or_default().push(e.clone());
        }
        for (dir, name) in dirs {
            ctx.check()?;
            let d = to.path.join_all(&dir).join(name);
            if !way_is_real(to, &dir, known)? {
                left_alone(ctx, d);
                continue;
            }
            // Contents are separate items, so only the directory is made.
            match to.vfs.mkdir(&d) {
                Err(e) if e.kind != VfsErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
        }
        for (rel, files) in groups {
            let dir = to.path.join_all(&rel);
            if !way_is_real(to, &rel, known)? {
                files.iter().for_each(|f| left_alone(ctx, &f.path));
                continue;
            }
            make_dirs(to, &rel)?;
            run(ctx, from, to, dir, files, None, options)?;
        }
    }
    Ok(())
}

fn make_dirs(to: &Side, rel: &[OsString]) -> VfsResult<()> {
    if to.vfs.metadata(&to.path.join_all(rel)).is_ok() {
        return Ok(());
    }
    for n in 1..=rel.len() {
        let d = to.path.join_all(&rel[..n]);
        if to.vfs.metadata(&d).is_err() {
            to.vfs.mkdir(&d)?;
        }
    }
    Ok(())
}

fn run(
    ctx: &JobCtx,
    from: &Side,
    to: &Side,
    dst_dir: VfsPath,
    items: Vec<FileEntry>,
    rename_to: Option<String>,
    options: &TransferOptions,
) -> VfsResult<()> {
    Transfer {
        src: from.vfs.clone(),
        items,
        dst: to.vfs.clone(),
        dst_dir,
        rename_to,
        keep_structure_from: None,
        remove_source: false,
        options: options.clone(),
    }
    .run(ctx)
}
