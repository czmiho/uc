//! What lies in the trash of the system, and the way back. On macOS only the
//! Finder may look into it.

use std::{path::PathBuf, time::SystemTime};
use uc_core::VfsResult;

#[derive(Debug, Clone)]
pub struct Trashed {
    pub name: String,
    /// The directory where it was.
    pub from: PathBuf,
    pub deleted: Option<SystemTime>,
    /// `None` for a directory.
    pub size: Option<u64>,
    /// What the system calls it.
    pub id: std::ffi::OsString,
}

pub trait Trashcan: Send + Sync {
    /// The last deleted first.
    fn list(&self) -> VfsResult<Vec<Trashed>>;
    /// Never over something that is there now.
    fn restore(&self, t: &Trashed) -> VfsResult<()>;
    fn purge(&self, t: &Trashed) -> VfsResult<()>;
}

pub struct System;

#[cfg(target_os = "macos")]
impl Trashcan for System {
    fn list(&self) -> VfsResult<Vec<Trashed>> {
        Err(uc_core::VfsError::unsupported("looking into the trash"))
    }
    fn restore(&self, _: &Trashed) -> VfsResult<()> {
        Err(uc_core::VfsError::unsupported("restoring"))
    }
    fn purge(&self, _: &Trashed) -> VfsResult<()> {
        Err(uc_core::VfsError::unsupported("emptying the trash"))
    }
}

#[cfg(not(target_os = "macos"))]
mod known {
    use super::*;
    use std::time::Duration;
    use trash::{Error, TrashItem, os_limited};
    use uc_core::{VfsError, VfsErrorKind as Kind};

    fn error(e: Error) -> VfsError {
        match e {
            #[cfg(target_os = "linux")]
            Error::FileSystem { path, source } => VfsError::from(source).at(path.display()),
            Error::RestoreCollision { path, .. } => {
                VfsError::new(Kind::AlreadyExists, "file exists").at(path.display())
            }
            Error::Os { description, .. } | Error::Unknown { description } => {
                VfsError::io(description)
            }
            e => VfsError::io(e.to_string()),
        }
    }

    fn item(t: &Trashed) -> TrashItem {
        let seconds = t.deleted.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
        TrashItem {
            id: t.id.clone(),
            name: t.name.clone().into(),
            original_parent: t.from.clone(),
            time_deleted: seconds.map_or(-1, |d| d.as_secs() as i64),
        }
    }

    impl Trashcan for System {
        fn list(&self) -> VfsResult<Vec<Trashed>> {
            let all = os_limited::list().map_err(error)?;
            let mut all: Vec<_> = all
                .into_iter()
                .filter_map(|i| {
                    // Only a note may be left of it.
                    let size = os_limited::metadata(&i).ok()?.size.size();
                    let deleted = u64::try_from(i.time_deleted).ok();
                    Some(Trashed {
                        // The names of the trash are not always whole, so what
                        // cannot be told exactly is not offered.
                        name: i.name.to_str()?.to_string(),
                        from: i.original_parent,
                        deleted: deleted.map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
                        size,
                        id: i.id,
                    })
                })
                .collect();
            all.sort_by_key(|t| std::cmp::Reverse(t.deleted));
            Ok(all)
        }
        fn restore(&self, t: &Trashed) -> VfsResult<()> {
            let to = t.from.join(&t.name);
            // Also a link that leads nowhere.
            if to.symlink_metadata().is_ok() {
                return Err(VfsError::new(Kind::AlreadyExists, "file exists").at(to.display()));
            }
            os_limited::restore_all([item(t)]).map_err(error)
        }
        fn purge(&self, t: &Trashed) -> VfsResult<()> {
            os_limited::purge_all([item(t)]).map_err(error)
        }
    }
}
