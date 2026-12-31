use crate::{
    Answer, JobCtx, Question,
    walk::{Visited, walk},
};
use std::collections::HashSet;
use uc_core::{FileEntry, FileMetadata, Vfs, VfsError, VfsErrorKind, VfsPath, VfsResult};
use uc_i18n::t;

/// Ask about a failure until it succeeds, is skipped or cancels the job.
/// Returns `None` when skipped.
pub fn guarded<T>(
    ctx: &JobCtx,
    skip_all: &mut bool,
    mut f: impl FnMut() -> VfsResult<T>,
) -> VfsResult<Option<T>> {
    loop {
        let e = match f() {
            Ok(v) => return Ok(Some(v)),
            Err(e) if e.is_cancelled() => return Err(e),
            Err(e) => e,
        };
        if !*skip_all {
            match ctx.ask(Question::Error { error: e.clone() }) {
                Answer::Retry => continue,
                Answer::SkipAll => *skip_all = true,
                Answer::Skip => {}
                _ => return Err(VfsError::cancelled()),
            }
        }
        ctx.skip(t!("warn-skipped", error = e.to_string()));
        return Ok(None);
    }
}

/// The item as it is now. Asks when something else has got its name since it
/// was listed; trying again then goes on with that. `None` when skipped.
pub fn current(
    ctx: &JobCtx,
    skip_all: &mut bool,
    vfs: &dyn Vfs,
    e: &FileEntry,
) -> VfsResult<Option<FileMetadata>> {
    look(ctx, skip_all, vfs, e, false)
}

/// The same, but one that is gone may be fine.
fn look(
    ctx: &JobCtx,
    skip_all: &mut bool,
    vfs: &dyn Vfs,
    e: &FileEntry,
    gone: bool,
) -> VfsResult<Option<FileMetadata>> {
    let mut asked = false;
    let found = guarded(ctx, skip_all, || {
        let now = match vfs.symlink_metadata(&e.path) {
            Err(e) if gone && e.kind == VfsErrorKind::NotFound => return Ok(None),
            r => r?,
        };
        if !asked && !now.is_same_file(&e.meta) {
            asked = true;
            return Err(VfsError::io(t!("error-replaced")).at(&e.path));
        }
        Ok(Some(now))
    })?;
    Ok(found.flatten())
}

/// For [`walk`]: an unreadable directory may be tried again or left out.
pub fn ask_unreadable(ctx: &JobCtx, skip_all: &mut bool, e: VfsError) -> VfsResult<bool> {
    let mut first = Some(e);
    let again = guarded(ctx, skip_all, || first.take().map_or(Ok(()), Err))?;
    Ok(again.is_some())
}

/// Is there a trash for all of them?
pub fn has_trash(vfs: &dyn Vfs, items: &[FileEntry]) -> bool {
    let dirs: HashSet<_> = items.iter().filter_map(|e| e.path.parent()).collect();
    dirs.iter().all(|d| vfs.has_trash(d))
}

/// F8 moves to the trash, Shift+F8 deletes for good. Links are removed
/// themselves; what they point to is never touched.
pub fn delete(
    ctx: &JobCtx,
    vfs: &dyn Vfs,
    items: Vec<FileEntry>,
    permanent: bool,
) -> VfsResult<()> {
    if let Some(e) = items.iter().find(|e| e.path.parent().is_none()) {
        return Err(
            VfsError::new(VfsErrorKind::InvalidInput, "refusing to delete the root").at(&e.path)
        );
    }
    let mut skip = false;
    if !permanent {
        if !vfs.capabilities().trash {
            return Err(VfsError::unsupported("the trash"));
        }
        ctx.add_total(items.len() as u64, 0);
        for e in items {
            ctx.check()?;
            ctx.set_current(e.path.to_string());
            // One that is gone is not an error, as below.
            if look(ctx, &mut skip, vfs, &e, true)?.is_some() {
                guarded(ctx, &mut skip, || gone_is_fine(vfs.trash(&e.path)))?;
            }
            ctx.file_done();
        }
        return Ok(());
    }
    // The user had time to think since the list was made. What has become a
    // link meanwhile must not be entered.
    let mut visited = Visited::default();
    let mut roots = Vec::new();
    for mut e in items {
        // On a server this alone may take minutes.
        ctx.check()?;
        ctx.set_current(e.path.to_string());
        visited.note_parent(vfs, &e.path);
        if let Some(m) = look(ctx, &mut skip, vfs, &e, true)? {
            e.meta = m;
            roots.push(e);
        }
    }
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    // Other disks that stay, and with them the directories above.
    let mut kept: Vec<VfsPath> = Vec::new();
    walk(
        vfs,
        roots,
        &|| ctx.check(),
        &mut |e| {
            // Shows up again as "directory not empty", with a question.
            ctx.warn(e.to_string());
            Ok(false)
        },
        &mut |e| {
            visited.note(vfs, &e);
            if visited.is_other_disk(&e) {
                let mut asked = false;
                let all = guarded(ctx, &mut skip, || match std::mem::replace(&mut asked, true) {
                    true => Ok(()),
                    false => Err(VfsError::io(t!("error-other-disk")).at(&e.path)),
                })?;
                if all.is_none() {
                    kept.push(e.path);
                    return Ok(false);
                }
            }
            ctx.add_total(1, 0);
            if e.meta.is_dir() {
                dirs.push(e.path)
            } else {
                files.push(e.path)
            }
            Ok(true)
        },
    )?;
    for p in files {
        ctx.check()?;
        ctx.set_current(p.to_string());
        guarded(ctx, &mut skip, || {
            gone_is_fine(visited.check(vfs, &p).and_then(|()| vfs.remove_file(&p)))
        })?;
        ctx.file_done();
    }
    // Children come after their parents in the walk.
    for p in dirs.into_iter().rev() {
        ctx.check()?;
        if kept.iter().any(|k| k.starts_with(&p)) {
            ctx.file_done();
            continue;
        }
        ctx.set_current(p.to_string());
        guarded(ctx, &mut skip, || {
            gone_is_fine(visited.check(vfs, &p).and_then(|()| vfs.remove_dir(&p)))
        })?;
        ctx.file_done();
    }
    Ok(())
}

/// Someone else deleted it first: the goal is reached.
pub fn gone_is_fine(r: VfsResult<()>) -> VfsResult<()> {
    match r {
        Err(e) if e.kind == VfsErrorKind::NotFound => Ok(()),
        r => r,
    }
}
