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
pub use transfer::{ConflictPolicy, Transfer, TransferOptions, queue_name};

use uc_core::{Vfs, VfsError, VfsErrorKind, VfsPath, VfsResult};

/// F7: `a/b/c` creates the whole chain, `a|b` several directories. Returns the
/// first top-level name, which the panel then focuses.
pub fn make_dirs(vfs: &dyn Vfs, base: &VfsPath, spec: &str) -> VfsResult<String> {
    let mut first = None;
    for chain in spec.split('|').map(str::trim).filter(|s| !s.is_empty()) {
        let sep: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
        let mut path = base.clone();
        let names: Vec<_> = chain.split(sep).filter(|s| !s.is_empty()).collect();
        for (i, name) in names.iter().enumerate() {
            if matches!(*name, "." | "..") {
                return Err(VfsError::new(VfsErrorKind::InvalidName, "invalid name").at(name));
            }
            path = path.join(name);
            match vfs.mkdir(&path) {
                Err(e) if i + 1 < names.len() && vfs.metadata(&path).is_ok_and(|m| m.is_dir()) => {
                    let _ = e;
                }
                r => r?,
            }
        }
        first = first.or(names.first().map(|s| s.to_string()));
    }
    first.ok_or_else(|| VfsError::new(VfsErrorKind::InvalidName, "enter a directory name"))
}
