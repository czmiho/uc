//! Create and verify checksum files.

use crate::{
    JobCtx,
    delete::{ask_unreadable, guarded},
};
use std::cell::Cell;
use uc_core::{FileEntry, FileKind, Vfs, VfsError, VfsErrorKind, VfsPath, VfsResult};
use uc_io::hash::{Algorithm, hash_reader, parse_list, write_list};

/// The file that a line is about. Lists from Windows have `\`, which is part of
/// the name elsewhere.
fn locate(vfs: &dyn Vfs, base: &VfsPath, name: &str) -> VfsPath {
    let at = |separators: &[char]| {
        name.split(separators).fold(base.clone(), |p, part| match part {
            "" | "." => p,
            ".." => p.parent().unwrap_or(p),
            part => p.join(part),
        })
    };
    let plain = at(&['/']);
    if cfg!(windows) || name.contains('\\') && !vfs.exists(&plain).unwrap_or(false) {
        return at(&['/', '\\']);
    }
    plain
}

/// Hash files (directories recursively). Names are relative to `base`.
pub fn create(
    ctx: &JobCtx,
    vfs: &dyn Vfs,
    base: &VfsPath,
    items: Vec<FileEntry>,
    algorithm: Algorithm,
) -> VfsResult<String> {
    let name = |e: &FileEntry| {
        let rel = e.path.relative_to(base).unwrap_or_else(|| vec![e.name.clone()]);
        let rel: Vec<_> = rel.iter().map(|n| n.to_string_lossy()).collect();
        // Would be a comment.
        let dot = if rel[0].starts_with(';') { "./" } else { "" };
        format!("{dot}{}", rel.join("/"))
    };
    // A list that leaves a file out without a word is worse than none.
    let found_again = |e: &FileEntry| {
        let one = vec![(name(e), "00".to_string())];
        parse_list(algorithm, &write_list(algorithm, &one)).is_ok_and(|l| l == one)
            && (e.path.relative_to(base).is_none() || locate(vfs, base, &one[0].0) == e.path)
    };
    // Both ways to ask share the answer.
    let skip = Cell::new(false);
    let mut files = Vec::new();
    let mut unreadable = |e| {
        let mut all = skip.get();
        let again = ask_unreadable(ctx, &mut all, e);
        skip.set(all);
        again
    };
    crate::walk::walk(vfs, items, &|| ctx.check(), &mut unreadable, &mut |mut e| {
        let mut all = skip.get();
        if e.meta.kind == (FileKind::Symlink { to_dir: false }) {
            // Reading it gives what it leads to.
            let m = guarded(ctx, &mut all, || vfs.metadata(&e.path))?;
            skip.set(all);
            let Some(m) = m else { return Ok(false) };
            e.meta = m;
        }
        if e.meta.kind == FileKind::File {
            if !found_again(&e) {
                let m = "this name cannot be written to a list of checksums";
                let e = VfsError::new(VfsErrorKind::InvalidName, m).at(&e.path);
                guarded(ctx, &mut all, || Err::<(), _>(e.clone()))?;
                skip.set(all);
                return Ok(false);
            }
            ctx.add_total(1, e.meta.size);
            files.push(e);
        }
        Ok(true)
    })?;
    let (mut out, mut skip) = (Vec::new(), skip.get());
    for e in files {
        ctx.set_current(e.path.to_string());
        let read = || {
            let before = ctx.job.progress().bytes_done;
            let r = vfs.open_read(&e.path, 0)?;
            hash_reader(r, algorithm, &|n| ctx.advance(n)).map_err(|x| {
                ctx.retract(ctx.job.progress().bytes_done.saturating_sub(before));
                x.at(&e.path)
            })
        };
        // Hours of reading are not thrown away for one file.
        match guarded(ctx, &mut skip, read)? {
            Some(h) => out.push((name(&e), h)),
            None => ctx.credit(e.meta.size),
        }
        ctx.file_done();
    }
    if out.is_empty() {
        return Err(VfsError::new(VfsErrorKind::InvalidInput, "there is no file to be read"));
    }
    Ok(write_list(algorithm, &out))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    Mismatch,
    Unreadable(String),
}

pub fn verify(
    ctx: &JobCtx,
    vfs: &dyn Vfs,
    base: &VfsPath,
    list: &str,
    algorithm: Algorithm,
) -> VfsResult<Vec<(String, Verdict)>> {
    let list = parse_list(algorithm, list)?;
    if list.is_empty() {
        let m = "there are no checksums in this file";
        return Err(VfsError::new(VfsErrorKind::InvalidInput, m));
    }
    ctx.add_total(list.len() as u64, 0);
    let mut out = Vec::new();
    for (name, expected) in list {
        ctx.set_current(name.clone());
        let path = locate(vfs, base, &name);
        let r =
            vfs.open_read(&path, 0).and_then(|r| hash_reader(r, algorithm, &|n| ctx.advance(n)));
        out.push((
            name,
            match r {
                Ok(h) if h.eq_ignore_ascii_case(&expected) => Verdict::Ok,
                Ok(_) => Verdict::Mismatch,
                Err(e) if e.is_cancelled() => return Err(e),
                Err(e) => Verdict::Unreadable(e.message),
            },
        ));
        ctx.file_done();
    }
    Ok(out)
}
