//! Changing permissions, owners, times and attributes of files, also of whole
//! trees.

use crate::{
    delete::{ask_unreadable, current, guarded},
    job::JobCtx,
    walk::walk,
};
use std::time::SystemTime;
use uc_core::{FileEntry, Vfs, VfsError, VfsResult};
use uc_i18n::t;

/// Only what is set here changes; everything else stays as it is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Change {
    /// Permission bits to add and to take away.
    pub set: u32,
    pub clear: u32,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub modified: Option<SystemTime>,
    /// Attributes of Windows or macOS to add and to take away.
    pub attributes: (u32, u32),
    /// Only the access rights that come from the directory above, on Windows.
    pub reset_access: bool,
    /// Also what is inside of directories.
    pub deep: bool,
    pub skip: Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Skip {
    #[default]
    Nothing,
    Files,
    Directories,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        *self == Self { deep: self.deep, skip: self.skip, ..Self::default() }
    }

    /// Bits to add and to take away. In a whole tree a directory that can be
    /// read can also be entered: with one set of bits for files and
    /// directories nobody could get into them any more.
    pub fn bits(&self, dir: bool) -> (u32, u32) {
        let (mut set, mut clear) = (self.set, self.clear);
        if dir && self.deep && self.skip != Skip::Files {
            set |= (set & 0o444) >> 2;
            clear &= !(0o111 & !((clear & 0o444) >> 2));
        }
        (set, clear)
    }

    fn applies(&self, dir: bool) -> bool {
        match self.skip {
            Skip::Nothing => true,
            Skip::Files => dir,
            Skip::Directories => !dir,
        }
    }

    fn apply(&self, vfs: &dyn Vfs, e: &FileEntry) -> VfsResult<()> {
        let link = e.meta.kind.is_symlink();
        // Servers would change what the link points to.
        if link && vfs.capabilities().remote {
            return Ok(());
        }
        let mode = still_there(vfs, e)?;
        // Locks of macOS prevent all other changes.
        let (on, off) = if link { (0, 0) } else { self.attributes };
        if off != 0 {
            vfs.set_attributes(&e.path, 0, off)?;
        }
        // A new owner takes the setuid bits away, so they come later.
        if self.uid.is_some() || self.gid.is_some() {
            vfs.set_owner(&e.path, self.uid, self.gid)?;
        }
        let (set, clear) = self.bits(e.meta.is_dir());
        if (set | clear) != 0 && !link {
            let old = match mode {
                Some(m) => m,
                None => vfs.symlink_metadata(&e.path)?.mode.unwrap_or(0),
            };
            let new = old & !clear | set;
            if new != old || self.uid.is_some() || self.gid.is_some() {
                vfs.set_mode(&e.path, new)?;
            }
        }
        if self.reset_access
            && !link
            && let Some(p) = vfs.local_path(&e.path)
        {
            uc_io::security::reset_access(&p).map_err(|x| VfsError::from(x).at(&e.path))?;
        }
        if let Some(t) = self.modified {
            vfs.set_modified(&e.path, t)?;
        }
        if on != 0 {
            vfs.set_attributes(&e.path, on, 0)?;
        }
        Ok(())
    }

    pub fn run(&self, ctx: &JobCtx, vfs: &dyn Vfs, items: Vec<FileEntry>) -> VfsResult<()> {
        let mut dirs = Vec::new();
        let (mut skip, mut skip_dirs) = (false, false);
        // The list was made some time ago.
        let mut now = Vec::new();
        for e in items {
            if let Some(meta) = current(ctx, &mut skip, vfs, &e)? {
                now.push(FileEntry { meta, ..e });
            }
        }
        walk(
            vfs,
            now,
            &|| ctx.check(),
            &mut |e| ask_unreadable(ctx, &mut skip_dirs, e),
            &mut |e| {
                if !e.meta.is_dir() {
                    if self.applies(false) {
                        guarded(ctx, &mut skip, || self.apply(vfs, &e))?;
                    }
                    return Ok(false);
                }
                if self.deep && guarded(ctx, &mut skip, || still_there(vfs, &e))?.is_none() {
                    return Ok(false);
                }
                // Directories come last: they may become closed for us, and a
                // change inside gives them a new time. Only what opens them has to
                // be done first.
                let (set, _) = self.bits(true);
                if let Some(m) = e.meta.mode.filter(|m| m & 0o500 != 0o500)
                    && self.deep
                    && self.applies(true)
                    && (m | set) & 0o500 == 0o500
                {
                    guarded(ctx, &mut skip, || {
                        still_there(vfs, &e)?;
                        vfs.set_mode(&e.path, m | set & 0o700)
                    })?;
                }
                if self.applies(true) {
                    dirs.push(e);
                }
                Ok(self.deep)
            },
        )?;
        for e in dirs.iter().rev() {
            ctx.check()?;
            guarded(ctx, &mut skip, || self.apply(vfs, e))?;
        }
        Ok(())
    }
}

/// The mode as it is now. A question may have been open for long, and `set_mode`
/// would go through a link that has taken the place. Not asked on servers: it
/// would take twice as long there.
fn still_there(vfs: &dyn Vfs, e: &FileEntry) -> VfsResult<Option<u32>> {
    if vfs.capabilities().remote {
        return Ok(e.meta.mode);
    }
    let now = vfs.symlink_metadata(&e.path)?;
    if !now.is_same_file(&e.meta) {
        return Err(VfsError::io(t!("error-replaced")).at(&e.path));
    }
    Ok(now.mode)
}

/// `u+rw,g-w` as `chmod` writes it.
pub fn symbolic(set: u32, clear: u32) -> String {
    let mut out = Vec::new();
    for (i, who) in ["u", "g", "o"].iter().enumerate() {
        for (sign, bits) in [('+', set), ('-', clear)] {
            let mut s = String::new();
            for (bit, c) in [(0o400, 'r'), (0o200, 'w'), (0o100, 'x')] {
                if bits & (bit >> (3 * i)) != 0 {
                    s.push(c);
                }
            }
            if i < 2 && bits & (0o4000 >> i) != 0 {
                s.push('s');
            }
            if !s.is_empty() {
                out.push(format!("{who}{sign}{s}"));
            }
        }
    }
    for (sign, bits) in [('+', set), ('-', clear)] {
        if bits & 0o1000 != 0 {
            out.push(format!("{sign}t"));
        }
    }
    out.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_changes_like_chmod() {
        assert_eq!(symbolic(0o4600, 0o022), "u+rws,g-w,o-w");
        assert_eq!(symbolic(0o1000, 0o2010), "g-xs,+t");
        assert_eq!(symbolic(0, 0), "");
    }

    #[test]
    fn directories_of_a_tree_stay_open() {
        // 640 for everything: 750 for directories.
        let mut c = Change { set: 0o640, clear: 0o137, deep: true, ..Change::default() };
        assert_eq!(c.bits(false), (0o640, 0o137));
        assert_eq!(c.bits(true), (0o750, 0o027));
        c.deep = false;
        assert_eq!(c.bits(true), (0o640, 0o137));
    }
}
