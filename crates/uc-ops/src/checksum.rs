//! Create and verify checksum files.

use crate::JobCtx;
use uc_core::{FileEntry, Vfs, VfsPath, VfsResult};
use uc_io::hash::{Algorithm, hash_reader, parse_list, write_list};

/// Hash files (directories recursively). Names are relative to `base`.
pub fn create(
    ctx: &JobCtx,
    vfs: &dyn Vfs,
    base: &VfsPath,
    items: Vec<FileEntry>,
    algorithm: Algorithm,
) -> VfsResult<String> {
    let mut files = Vec::new();
    crate::walk::walk(vfs, items, &|| ctx.check(), &mut Err, &mut |e| {
        if e.meta.kind == uc_core::FileKind::File {
            ctx.add_total(1, e.meta.size);
            files.push(e);
        }
        Ok(true)
    })?;
    let mut out = Vec::new();
    for e in files {
        ctx.set_current(e.path.to_string());
        let r = vfs.open_read(&e.path, 0)?;
        let h = hash_reader(r, algorithm, &|n| ctx.advance(n)).map_err(|x| x.at(&e.path))?;
        let rel = e.path.relative_to(base).unwrap_or_else(|| vec![e.name.clone()]);
        let rel: Vec<_> = rel.iter().map(|n| n.to_string_lossy()).collect();
        out.push((rel.join("/"), h));
        ctx.file_done();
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
    ctx.add_total(list.len() as u64, 0);
    let mut out = Vec::new();
    for (name, expected) in list {
        ctx.set_current(name.clone());
        let path = name.split(['/', '\\']).fold(base.clone(), |p, part| match part {
            "" | "." => p,
            ".." => p.parent().unwrap_or(p),
            part => p.join(part),
        });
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
