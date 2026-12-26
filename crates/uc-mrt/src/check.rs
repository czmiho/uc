use std::collections::{HashMap, HashSet};
use uc_core::{
    FileEntry, Vfs, VfsPath, VfsResult, keymap::Os, path::windows_name_problem, text::fold,
    text::nfc,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ok,
    Unchanged,
    /// Two files would get this name.
    Duplicate,
    /// A file that is not being renamed already has this name.
    Exists,
    Invalid(&'static str),
}

impl Status {
    pub fn is_error(&self) -> bool {
        !matches!(self, Self::Ok | Self::Unchanged)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub path: VfsPath,
    pub old: String,
    pub new: String,
    pub status: Status,
}

/// Does this directory treat `a` and `A` as one name? Asks the file system
/// through an entry that exists, so it is right for APFS, NTFS, ext4 with
/// casefold and network shares alike.
pub fn is_case_insensitive(vfs: &dyn Vfs, sample: &FileEntry) -> bool {
    let Some(name) = sample.name.to_str() else { return false };
    let swapped: String =
        name.chars()
            .map(|c| {
                if c.is_ascii_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }
            })
            .collect();
    let Some(dir) = sample.path.parent() else { return false };
    if swapped == name {
        return Os::CURRENT != Os::Linux && sample.path.as_local().is_some();
    }
    match (vfs.symlink_metadata(&dir.join(&swapped)), vfs.symlink_metadata(&sample.path)) {
        // Both names exist: the same file, or really two?
        (Ok(a), Ok(b)) => {
            a.id == b.id
                && (a.id.is_some() || a.size == b.size && a.modified == b.modified)
                // A hard link called exactly like that would fool us.
                && (a.nlink == 1 || a.is_dir())
        }
        _ => false,
    }
}

/// Compare new names with each other and with what is on the disk.
pub fn preview(
    vfs: &dyn Vfs,
    entries: &[FileEntry],
    names: Vec<String>,
    case_insensitive: bool,
) -> VfsResult<Vec<Preview>> {
    let key = |n: &str| if case_insensitive { fold(n) } else { n.to_string() };
    let dir_of = |e: &FileEntry| e.path.parent().unwrap_or_else(|| vfs.root());
    let mut out: Vec<Preview> = entries
        .iter()
        .zip(names)
        .map(|(e, new)| {
            let old = e.name.to_string_lossy().into_owned();
            // An untouched name keeps its exact bytes and Unicode form.
            let status = if nfc(&old) == nfc(&new) {
                Status::Unchanged
            } else {
                invalid(&new).map_or(Status::Ok, Status::Invalid)
            };
            Preview { path: e.path.clone(), old, new, status }
        })
        .collect();

    // Names on disk, per directory, without the files that move away.
    let leaving: HashSet<&VfsPath> =
        out.iter().filter(|p| p.status == Status::Ok).map(|p| &p.path).collect();
    let mut taken: HashMap<VfsPath, HashSet<String>> = HashMap::new();
    for e in entries {
        let dir = dir_of(e);
        if let std::collections::hash_map::Entry::Vacant(slot) = taken.entry(dir) {
            let on_disk = vfs
                .read_dir(slot.key())?
                .into_iter()
                .filter(|x| !leaving.contains(&x.path))
                .map(|x| key(&x.name.to_string_lossy()))
                .collect();
            slot.insert(on_disk);
        }
    }
    let mut wanted: HashMap<(VfsPath, String), u32> = HashMap::new();
    for (e, p) in entries.iter().zip(&out) {
        if p.status == Status::Ok {
            *wanted.entry((dir_of(e), key(&p.new))).or_default() += 1;
        }
    }
    for (e, p) in entries.iter().zip(&mut out) {
        if p.status == Status::Ok {
            let dir = dir_of(e);
            if taken[&dir].contains(&key(&p.new)) {
                p.status = Status::Exists;
            } else if wanted[&(dir, key(&p.new))] > 1 {
                p.status = Status::Duplicate;
            }
        }
    }
    Ok(out)
}

fn invalid(n: &str) -> Option<&'static str> {
    if n.is_empty() {
        return Some("empty name");
    }
    if n == "." || n == ".." {
        return Some("reserved name");
    }
    if n.contains(['/', '\0']) {
        return Some("character not allowed");
    }
    if cfg!(windows)
        && let Some(why) = windows_name_problem(n.as_ref())
    {
        return Some(why);
    }
    let too_long = if cfg!(windows) { n.encode_utf16().count() > 255 } else { n.len() > 255 };
    too_long.then_some("name too long")
}
