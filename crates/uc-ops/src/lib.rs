//! File operations on any [`uc_core::Vfs`] and the background job manager.

pub mod attributes;
pub mod checksum;
pub mod compare;
pub mod delete;
pub mod job;
pub mod split;
pub mod sync;
pub mod transfer;
pub mod walk;

pub use job::{Answer, Job, JobCtx, JobId, JobManager, JobState, Question, Start};
pub use transfer::{ConflictPolicy, Transfer, TransferOptions, flush, queue_name};

use uc_core::{Vfs, VfsError, VfsErrorKind, VfsPath, VfsResult};

/// F7: `a/b/c` creates the whole chain, `a|b` several directories. Returns the
/// first top-level name, which the panel then focuses.
pub fn make_dirs(vfs: &dyn Vfs, base: &VfsPath, spec: &str) -> VfsResult<String> {
    let chains = dir_chains(spec)?;
    for names in &chains {
        let mut path = base.clone();
        for (i, name) in names.iter().enumerate() {
            path = path.join(name);
            match vfs.mkdir(&path) {
                Err(e) if i + 1 < names.len() && vfs.metadata(&path).is_ok_and(|m| m.is_dir()) => {
                    let _ = e;
                }
                r => r?,
            }
        }
    }
    Ok(chains[0][0].into())
}

/// The names in what was typed for F7, at least one.
pub fn dir_chains(spec: &str) -> VfsResult<Vec<Vec<&str>>> {
    let sep: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let chains = spec.split('|').map(str::trim);
    let chains: Vec<Vec<_>> = chains
        .map(|c| c.split(sep).filter(|s| !s.is_empty()).collect())
        .filter(|c: &Vec<_>| !c.is_empty())
        .collect();
    let invalid = |m: &str| VfsError::new(VfsErrorKind::InvalidName, m);
    if let Some(n) = chains.iter().flatten().find(|n| matches!(**n, "." | "..")) {
        return Err(invalid("invalid name").at(n));
    }
    match chains.is_empty() {
        true => Err(invalid("enter a directory name")),
        false => Ok(chains),
    }
}
