//! One side of a synchronization is an archive: all changes of it at once.

use crate::{ArchiveVfs, Changes, PackOptions, change};
use std::{collections::HashSet, sync::Arc};
use uc_core::*;
use uc_ops::{
    JobCtx, TransferOptions,
    sync::{Action, Side, SyncItem, execute},
};

/// The archive behind each side, when it can be changed.
pub type Archives = [Option<Arc<ArchiveVfs>>; 2];

/// Carry out the chosen actions, also where they change an archive. `changed`
/// tells which ones have to be opened again, also after an error.
#[allow(clippy::too_many_arguments)]
pub fn sync(
    ctx: &JobCtx,
    [left, right]: [&Side; 2],
    archives: &Archives,
    items: &[SyncItem],
    to_trash: bool,
    options: &TransferOptions,
    pack: &PackOptions,
    changed: &mut [bool; 2],
) -> VfsResult<()> {
    let side = |a: Action| match a {
        Action::ToLeft | Action::DeleteLeft => Some(0),
        Action::ToRight | Action::DeleteRight => Some(1),
        _ => None,
    };
    let of =
        |n: usize| items.iter().filter(move |i| side(i.action) == Some(n) && i.allows(i.action));
    let plain: Vec<_> =
        items.iter().filter(|i| side(i.action).is_some_and(|n| archives[n].is_none())).collect();
    if !plain.is_empty() {
        let plain: Vec<_> = plain.into_iter().cloned().collect();
        execute(ctx, left, right, &plain, to_trash, options)?;
    }
    // Two archives: both are read as they were when they were compared, so the
    // first one is opened again for the second one.
    let mut sources = [right.vfs.clone(), left.vfs.clone()];
    for n in [1, 0] {
        let Some(ar) = &archives[n] else { continue };
        let to = ar.stored_dir(&[left, right][n].path);
        let (mut remove, mut replace, mut put) = (Vec::new(), Vec::new(), Vec::new());
        for i in of(n) {
            let (mine, theirs) = if n == 0 { (&i.left, &i.right) } else { (&i.right, &i.left) };
            // What is replaced must be what the user has seen, too.
            let new =
                theirs.as_ref().filter(|_| matches!(i.action, Action::ToLeft | Action::ToRight));
            let is_dir = |e: &FileEntry| e.meta.is_dir();
            match (mine, new) {
                // Only when the new one can really be read.
                (Some(old), Some(_)) => {
                    replace.push((old.clone(), ar.stored(&old.path)));
                }
                _ => remove.extend(mine.iter().map(|e| (e.path.clone(), is_dir(e)))),
            }
            if let Some(e) = new {
                let mut name = to.relative_to(&VfsPath::posix("/")).unwrap_or_default();
                name.extend(i.target(n == 0));
                put.push((e.clone(), name));
            }
        }
        // The user may have decided to keep something in a directory.
        let gone: HashSet<VfsPath> = remove.iter().map(|r| r.0.clone()).collect();
        let mut paths = Vec::new();
        for (p, dir) in remove {
            if !dir || all_gone(ctx, ar, &p, &gone)? {
                paths.push(p);
            }
        }
        if paths.is_empty() && put.is_empty() {
            continue;
        }
        let (vfs, file) = ar.file();
        let changes = Changes {
            remove: (!paths.is_empty()).then_some((&**ar, &paths[..])),
            replace: &replace,
            put: (!put.is_empty()).then_some((&sources[n], put)),
            ..Default::default()
        };
        let pack = PackOptions { password: ar.password(), ..pack.clone() };
        let r = change(ctx, vfs, file, changes, ar.oem(), &pack);
        // Whether an error came before it was replaced or after is not known.
        changed[n] = !r.as_ref().is_err_and(VfsError::is_cancelled);
        r?;
        let read = || of(0).any(|i| i.action == Action::ToLeft);
        if n == 1 && archives[0].is_some() && read() {
            sources[0] = Arc::new(ar.again(&|| ctx.check())?);
        }
    }
    Ok(())
}

fn all_gone(
    ctx: &JobCtx,
    ar: &ArchiveVfs,
    dir: &VfsPath,
    gone: &HashSet<VfsPath>,
) -> VfsResult<bool> {
    ctx.check()?;
    for e in ar.read_dir(dir)? {
        if !gone.contains(&e.path) || e.meta.is_dir() && !all_gone(ctx, ar, &e.path, gone)? {
            return Ok(false);
        }
    }
    Ok(true)
}
