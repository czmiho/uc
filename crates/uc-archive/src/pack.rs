//! Alt+F5: creating archives, and changing ZIP files.

use crate::parts::part_path;
use crate::{
    ArchiveKind, Codec,
    codec::Encoder,
    codec::is_empty_tar,
    source::{Source, copy_checked},
    tree::Tree,
    vfs::{ArchiveVfs, Version, sevenz_error, shown_name, zip_error},
};
use jiff::{Timestamp, tz::TimeZone};
use parking_lot::Mutex;
use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::File,
    io::{self, BufWriter, Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uc_core::{keymap::Os, panel::is_older, *};
use uc_i18n::t;
use uc_io::LocalVfs;
use uc_ops::{
    Answer, ConflictPolicy, JobCtx, Question,
    compare::same_content,
    delete::guarded,
    job::FileInfo,
    walk::{walk, walk_following},
};
use zip::write::{ExtendedFileOptions, FileOptions};

#[derive(Debug, Clone)]
pub struct PackOptions {
    /// 0 stores without compression (ZIP), 1 is fast, 9 is small.
    pub level: u32,
    /// Encrypts contents (AES-256); 7z also hides the names. Not possible for
    /// tar and single compressed files.
    pub password: Option<String>,
    pub overwrite: bool,
    /// Delete the originals once the archive is complete.
    pub move_files: bool,
    /// New names for the items put into a ZIP, such as `*.bak`.
    pub rename_mask: Option<String>,
    /// Items put into an archive keep the directories they are in below this
    /// one.
    pub keep_structure_from: Option<VfsPath>,
    /// Items put into an archive get another name where theirs is taken.
    pub beside: bool,
    /// What to do with files that are in the archive already.
    pub conflict: ConflictPolicy,
    /// A difference of an hour does not make a file older.
    pub ignore_hour: bool,
    /// Store what links point to instead of the links. Not used for a move.
    pub follow_links: bool,
    /// Read the archive again before it replaces an old one, and before the
    /// originals are deleted.
    pub verify: bool,
    /// Divided into files of this size at most, when it is larger.
    pub volume: Option<u64>,
    pub temp_dir: PathBuf,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            level: 6,
            password: None,
            overwrite: false,
            move_files: false,
            rename_mask: None,
            keep_structure_from: None,
            beside: false,
            conflict: ConflictPolicy::Ask,
            ignore_hour: false,
            follow_links: false,
            verify: false,
            volume: None,
            temp_dir: std::env::temp_dir(),
        }
    }
}

/// Counts what is read.
struct Metered(Source, Arc<AtomicU64>);
impl Read for Metered {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(b)?;
        self.1.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

/// Read-only, hidden and system, from what this system has instead.
fn dos_attributes(a: u32) -> u32 {
    const HIDDEN: u32 = 0x8000;
    const LOCKED: u32 = 2;
    match Os::CURRENT {
        Os::Windows => a & 7,
        Os::Mac => ((a & HIDDEN != 0) as u32) << 1 | (a & LOCKED != 0) as u32,
        Os::Linux => 0,
    }
}

/// Files up to this size are compressed together in a 7z.
const SOLID_FILE: u64 = 4 << 20;
const SOLID_BLOCK: usize = 32 << 20;

struct Item {
    name: Vec<OsString>,
    entry: FileEntry,
    /// Stays in an archive that is written anew: from there, and in a tar with
    /// what its header says.
    old: Option<(VfsRef, Option<tar::Header>)>,
    /// What this one replaces. It stays when this one cannot be read after all.
    instead: Option<Box<Item>>,
}

impl Item {
    fn new(name: Vec<OsString>, entry: FileEntry) -> Self {
        Self { name, entry, old: None, instead: None }
    }

    /// How the archive that it is put into calls it.
    fn key(&self) -> String {
        Tree::key(&self.text()).unwrap_or_else(|| format!("/{}", self.text()))
    }

    /// The same for a tar, which keeps names as they are.
    fn key_in_tar(&self) -> String {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let parts: Vec<_> = self.name.iter().map(|n| n.as_bytes()).collect();
            let name = crate::names::decode(&parts.join(&b'/'), Default::default());
            Tree::key(&name).unwrap_or_else(|| format!("/{name}"))
        }
        #[cfg(not(unix))]
        self.key()
    }

    fn text(&self) -> String {
        self.name.iter().map(|n| n.to_string_lossy()).collect::<Vec<_>>().join("/")
    }
}

/// The files that archives are made from. None of them may be replaced by one.
pub struct Originals {
    vfs: String,
    paths: HashSet<VfsPath>,
    ids: HashSet<FileId>,
}

impl Originals {
    pub fn new(ctx: &JobCtx, src: &VfsRef, items: &[FileEntry]) -> VfsResult<Self> {
        let mut ids = HashSet::new();
        // Servers do not identify files.
        if !src.capabilities().remote {
            for e in items {
                ctx.check()?;
                ids.extend(src.metadata(&e.path).ok().and_then(|m| m.id));
            }
        }
        let paths = items.iter().map(|e| e.path.clone()).collect();
        Ok(Self { vfs: src.id(), paths, ids })
    }

    pub fn contain(&self, dst: &VfsRef, archive: &VfsPath) -> bool {
        self.vfs == dst.id() && self.paths.contains(archive)
            || dst.metadata(archive).ok().and_then(|m| m.id).is_some_and(|i| self.ids.contains(&i))
    }
}

pub fn pack(
    ctx: &JobCtx,
    src: &VfsRef,
    items: Vec<FileEntry>,
    dst: &VfsRef,
    archive: &VfsPath,
    kind: ArchiveKind,
    opts: &PackOptions,
) -> VfsResult<()> {
    let first = opts.volume.and_then(|_| part_path(archive, 1));
    if !opts.overwrite
        && (dst.exists(archive)? || first.is_some_and(|p| dst.exists(&p).unwrap_or(true)))
    {
        return Err(
            VfsError::new(VfsErrorKind::AlreadyExists, "the archive already exists").at(archive)
        );
    }
    if opts.password.is_some() && !matches!(kind, ArchiveKind::Zip | ArchiveKind::SevenZ) {
        return Err(VfsError::unsupported("a password for this format"));
    }
    if Originals::new(ctx, src, &items)?.contain(dst, archive) {
        let m = "source and target are the same file or directory";
        return Err(VfsError::new(VfsErrorKind::InvalidInput, m).at(archive));
    }
    // Named relative to the directory they share.
    let mut base = items.first().and_then(|e| e.path.parent());
    for e in &items {
        while let Some(b) = base.as_ref().filter(|b| !e.path.starts_with(b)) {
            base = b.parent();
        }
    }
    let name = |e: &FileEntry| {
        let rel = base.as_ref().and_then(|b| e.path.relative_to(b));
        Ok(rel.unwrap_or_else(|| vec![e.name.clone()]))
    };
    let mut list = collect(ctx, src, &items, opts, &name)?;
    // Packing a directory into an archive inside of it.
    list.retain(|i| src.id() != dst.id() || i.entry.path != *archive);
    // A search may have found a directory and also what is in it.
    let mut seen = HashSet::new();
    list.retain(|i| seen.insert(i.entry.path.clone()));

    names_differ(kind, &list)?;

    let mut target = Target::new(dst, archive, &opts.temp_dir)?;
    target.verify = opts.verify;
    let file = target.parts(opts.volume.unwrap_or(u64::MAX));
    let mut run = Run::new(ctx, src);
    match kind {
        ArchiveKind::Zip => {
            let mut z = zip::ZipWriter::new(BufWriter::with_capacity(1 << 20, file));
            run.zip(&mut z, &list, opts)?;
            z.finish().map_err(zip_error)?.flush()?;
        }
        ArchiveKind::SevenZ => run.sevenz(file, &list, opts)?,
        ArchiveKind::Tar(None) => {
            run.tar(BufWriter::with_capacity(1 << 20, file), &list, opts)?.flush()?;
        }
        ArchiveKind::Tar(Some(c)) => {
            let e = c.encoder(BufWriter::with_capacity(1 << 20, file), opts.level)?;
            run.tar(e, &list, opts)?.finish()?.flush()?;
        }
        ArchiveKind::Single(c) => run.single(file, &list, c, opts)?,
        ArchiveKind::Plugin => return Err(VfsError::unsupported("packing with plugins")),
        ArchiveKind::Rar => return Err(VfsError::unsupported("creating RAR archives")),
    }
    match nth(&target.path, 2).exists() {
        true => {
            if opts.verify {
                let parts = (2..).map(|n| nth(&target.path, n)).take_while(|p| p.exists());
                for p in parts {
                    uc_io::copy::settle(&p).map_err(|e| VfsError::from(e).at(p.display()))?;
                }
                run.verify(kind, &nth(&target.path, 1), archive, &list, opts)?;
            }
            target.commit_parts(ctx, dst, archive, opts.overwrite)?
        }
        false => {
            std::fs::rename(nth(&target.path, 1), &target.path)?;
            if opts.verify {
                run.verify(kind, &target.path, archive, &list, opts)?;
            }
            target.commit(ctx, dst, archive, opts.overwrite)?
        }
    }
    run.finish_move(items, &list, opts)
}

/// What to do with a ZIP. Paths were chosen in an archive that was opened some
/// time ago.
#[derive(Default)]
pub struct Changes<'a> {
    pub remove: Option<(&'a ArchiveVfs, &'a [VfsPath])>,
    /// Files that `put` replaces, as the user has seen them. They stay when the
    /// new ones cannot be read. Others must not be there.
    pub replace: &'a [(FileEntry, VfsPath)],
    /// Put items into this directory. They take the place of the removed ones.
    pub add: Option<(&'a VfsRef, Vec<FileEntry>, &'a VfsPath)>,
    /// Files and empty directories with their names in the archive, in the
    /// version that the user has seen.
    pub put: Option<(&'a VfsRef, Vec<(FileEntry, Vec<OsString>)>)>,
    /// A file or a directory and its new name.
    pub rename: Option<(&'a ArchiveVfs, &'a VfsPath, &'a str)>,
    /// New directories.
    pub make: &'a [VfsPath],
}

/// F5 into a ZIP, F8 inside one.
pub fn update_zip(
    ctx: &JobCtx,
    vfs: &VfsRef,
    archive: &VfsPath,
    remove: Option<(&ArchiveVfs, &[VfsPath])>,
    add: Option<(&VfsRef, Vec<FileEntry>, &VfsPath)>,
    oem: crate::OemCodepage,
    opts: &PackOptions,
) -> VfsResult<usize> {
    change(ctx, vfs, archive, Changes { remove, add, ..Default::default() }, oem, opts)
}

/// The directory of a path in an archive.
fn up<'a>(k: &&'a str) -> Option<&'a str> {
    k.rfind('/').filter(|i| *i > 0).map(|i| &k[..i])
}

type Add<'a> = Option<(&'a VfsRef, Vec<FileEntry>, &'a VfsPath)>;
type Put<'a> = Option<(&'a VfsRef, Vec<(FileEntry, Vec<OsString>)>)>;

fn source_of<'a>(add: &Add<'a>, put: &Put<'a>, vfs: &'a VfsRef) -> &'a VfsRef {
    put.as_ref().map(|p| p.0).or(add.as_ref().map(|a| a.0)).unwrap_or(vfs)
}

/// What gets into an archive.
struct Incoming {
    new: Vec<Item>,
    /// As they were chosen, to be deleted when they are moved.
    items: Vec<FileEntry>,
    /// Replaces what is there without asking.
    all: bool,
}

fn incoming(
    ctx: &JobCtx,
    kind: ArchiveKind,
    add: Add,
    put: Put,
    names: &Names,
    opts: &PackOptions,
) -> VfsResult<Incoming> {
    let (mut new, mut items) = (Vec::new(), Vec::new());
    if let Some((src, entries, inner)) = add {
        let prefix = inner.relative_to(&VfsPath::posix("/")).unwrap_or_default();
        // As in a transfer to any other place.
        let given = RefCell::new(HashSet::new());
        let name = |e: &FileEntry| {
            let mut name = prefix.clone();
            let below = opts.keep_structure_from.as_ref().and_then(|b| e.path.relative_to(b));
            if let Some(mut dirs) = below {
                dirs.pop();
                name.append(&mut dirs);
            }
            name.push(match &opts.rename_mask {
                Some(m) => {
                    let to = uc_core::mask::renamed(m, &e.name.to_string_lossy());
                    uc_ops::transfer::check_name(&to)?;
                    to.into()
                }
                None => e.name.clone(),
            });
            if opts.beside {
                names.make_free(&mut name, &mut given.borrow_mut());
            }
            Ok(name)
        };
        new = collect(ctx, src, &entries, opts, &name)?;
        // A search may have found a directory and also what is in it.
        let mut seen = HashSet::new();
        new.retain(|i| seen.insert((i.entry.path.clone(), i.name.clone())));
        items = entries;
    }
    let all = put.is_some();
    for (entry, name) in put.into_iter().flat_map(|p| p.1) {
        ctx.add_total(1, if entry.meta.kind == FileKind::File { entry.meta.size } else { 0 });
        new.push(Item::new(name, entry));
    }
    names_differ(kind, &new)?;
    Ok(Incoming { new, items, all })
}

/// A path in the archive, whether it is a directory, and what to say about it.
type Key = (String, bool, FileInfo);

/// The files and directories that stay in an archive.
struct Names<'a> {
    files: HashMap<&'a str, &'a FileInfo>,
    dirs: HashSet<&'a str>,
}

fn both(key: &str) -> VfsError {
    let m = "a file and a directory of the same name cannot be in one place";
    VfsError::new(VfsErrorKind::AlreadyExists, m).at(key)
}

/// The user has compared both sides some time ago. What `put` replaces must
/// still be the same, and nothing may be where nothing was.
fn as_seen(
    keys: &[Key],
    replace: &[(FileEntry, VfsPath)],
    new: &[Item],
    is_removed: &dyn Fn(&str) -> bool,
) -> bool {
    let seen: HashMap<String, &FileMetadata> =
        replace.iter().map(|(e, p)| (p.to_string(), &e.meta)).collect();
    let there: HashMap<&str, &FileInfo> =
        keys.iter().filter(|k| !k.1 && !is_removed(&k.0)).map(|k| (&k.0[..], &k.2)).collect();
    seen.iter().all(|(k, m)| {
        there.get(&k[..]).is_some_and(|i| (i.size, i.modified) == (m.size, m.modified))
    }) && new.iter().map(Item::key).all(|k| seen.contains_key(&k) || !there.contains_key(&k[..]))
}

impl<'a> Names<'a> {
    fn new(keys: &'a [Key], is_removed: &dyn Fn(&str) -> bool) -> Self {
        let files = keys.iter().filter(|k| !k.1 && !is_removed(&k.0));
        let files = files.map(|k| (k.0.as_str(), &k.2)).collect();
        // Directories are often not stored themselves, only the files in them.
        let stay = || keys.iter().filter(|k| !is_removed(&k.0));
        let mut dirs: HashSet<&str> = stay().filter(|k| k.1).map(|k| k.0.as_str()).collect();
        for k in stay() {
            let mut d = k.0.as_str();
            while let Some(i) = d.rfind('/').filter(|i| *i > 0) {
                d = &d[..i];
                if !dirs.insert(d) {
                    break;
                }
            }
        }
        Self { files, dirs }
    }

    /// `x (2)` when there is an `x`, as in a transfer.
    fn make_free(&self, name: &mut Vec<OsString>, given: &mut HashSet<String>) {
        let Some(last) = name.pop() else { return };
        let (stem, ext) = uc_core::vfs::split_extension(&last.to_string_lossy());
        let ext = if ext.is_empty() { ext } else { format!(".{ext}") };
        let others = (2..).map(|n| format!("{stem} ({n}){ext}").into());
        for n in std::iter::once(last).chain(others) {
            name.push(n);
            let key = VfsPath::posix("/").join_all(&name[..]).to_string();
            let used = self.files.contains_key(&key[..]) || self.dirs.contains(&key[..]);
            if !used && given.insert(key) {
                return;
            }
            name.pop();
        }
    }

    fn taken(&self, p: &VfsPath) -> VfsResult<()> {
        let key = p.to_string();
        if self.is_in_file(&key) {
            return Err(both(&key));
        }
        if self.files.contains_key(&key[..]) || self.dirs.contains(&key[..]) {
            let m = "a file or a directory of this name is in the archive already";
            return Err(VfsError::new(VfsErrorKind::AlreadyExists, m).at(p));
        }
        Ok(())
    }

    /// Whether something above it is a file, or a link.
    fn is_in_file(&self, key: &str) -> bool {
        std::iter::successors(up(&key), up).any(|k| self.files.contains_key(k))
    }

    /// Decide about files that are in the archive already.
    fn settle(
        &self,
        run: &mut Run,
        new: Vec<Item>,
        all: bool,
        opts: &PackOptions,
    ) -> VfsResult<Vec<Item>> {
        let ctx = run.ctx;
        let mut policy = if all { ConflictPolicy::Overwrite } else { opts.conflict };
        let mut given = HashSet::new();
        if policy == ConflictPolicy::AutoRename {
            given.extend(new.iter().map(Item::key));
        }
        let mut kept = Vec::new();
        let mut refused: Vec<VfsPath> = Vec::new();
        for mut i in new {
            let key = i.key();
            let path = VfsPath::Posix(key.clone());
            if refused.iter().any(|r| path.starts_with(r)) {
                run.skipped += 1;
                continue;
            }
            let dir = i.entry.meta.is_dir();
            // Replacing one by the other is never meant by "overwrite".
            let other = if dir {
                self.files.contains_key(key.as_str())
            } else {
                self.dirs.contains(key.as_str())
            };
            if other || self.is_in_file(&key) {
                let e = both(&key);
                guarded(ctx, &mut run.skip, || Err::<(), _>(e.clone()))?;
                run.skipped += 1;
                refused.push(path);
                continue;
            }
            let clash = self.files.get(key.as_str()).filter(|_| !dir);
            if let Some(t) = clash {
                let ours = &i.entry.meta;
                let write = match policy {
                    ConflictPolicy::Ask => {
                        let a = ctx.ask(Question::Conflict {
                            source: FileInfo {
                                place: None,
                                path: i.entry.path.clone(),
                                size: ours.size,
                                modified: ours.modified,
                            },
                            target: (*t).clone(),
                            suggested_name: String::new(),
                            can_append: false,
                            changed: false,
                        });
                        match a {
                            Answer::OverwriteAll => policy = ConflictPolicy::Overwrite,
                            Answer::SkipAll => policy = ConflictPolicy::Skip,
                            Answer::Cancel => return Err(VfsError::cancelled()),
                            _ => {}
                        }
                        matches!(a, Answer::Overwrite | Answer::OverwriteAll)
                    }
                    ConflictPolicy::AutoRename => {
                        self.make_free(&mut i.name, &mut given);
                        true
                    }
                    ConflictPolicy::Overwrite => true,
                    ConflictPolicy::OverwriteOlder => {
                        is_older((t.modified, t.size), (ours.modified, ours.size), opts.ignore_hour)
                    }
                    ConflictPolicy::OverwriteSmaller => t.size < ours.size,
                    ConflictPolicy::OverwriteLarger => t.size > ours.size,
                    ConflictPolicy::Skip => false,
                };
                if !write {
                    run.skipped += 1;
                    continue;
                }
            }
            kept.push(i);
        }
        Ok(kept)
    }
}

/// Change an archive of any kind that can be written. The old one is replaced
/// only when the new one is done. Tells how many files did not get into it.
pub fn change(
    ctx: &JobCtx,
    vfs: &VfsRef,
    archive: &VfsPath,
    changes: Changes,
    oem: crate::OemCodepage,
    opts: &PackOptions,
) -> VfsResult<usize> {
    let mut head = Vec::new();
    vfs.open_read(archive, 0)?.take(1024).read_to_end(&mut head)?;
    let name = archive.file_name().unwrap_or_default();
    if crate::parts::whole_name(&name.to_string_lossy()).is_some() {
        return Err(VfsError::unsupported("changing an archive in several parts").at(archive));
    }
    match ArchiveKind::from_magic(&head) {
        Some(ArchiveKind::Zip) | None if !is_empty_tar(&head) => {
            change_zip(ctx, vfs, archive, changes, oem, opts)
        }
        _ => change_other(ctx, vfs, archive, changes, oem, opts),
    }
}

/// A tar keeps what is not touched as it is, with everything that this program
/// does not know about. A 7z is compressed again as a whole.
fn change_other(
    ctx: &JobCtx,
    vfs: &VfsRef,
    archive: &VfsPath,
    Changes { remove, replace, add, put, rename, make }: Changes,
    oem: crate::OemCodepage,
    opts: &PackOptions,
) -> VfsResult<usize> {
    let archive = &uc_core::path::behind_links(&**vfs, archive)?;
    let _turn = Turn::wait(ctx, vfs, archive)?;
    let version = vfs.metadata(archive)?;
    let options = crate::ArchiveOptions {
        password: opts.password.clone(),
        oem,
        temp_dir: opts.temp_dir.clone(),
    };
    let old = Arc::new(ArchiveVfs::open(vfs, archive, options, &|| ctx.check())?);
    let kind = old.kind();
    if !matches!(kind, ArchiveKind::Tar(_) | ArchiveKind::SevenZ) {
        return Err(VfsError::unsupported("changing this kind of archive").at(archive));
    }
    // What cannot be read would be gone for good.
    if let Some(d) = old.damage().first() {
        return Err(VfsError::io(d.clone()).at(archive));
    }
    old.check_password(&|| ctx.check())?;
    let keys: Vec<Key> = old
        .entries()
        .map(|e| {
            let info = FileInfo {
                place: None,
                path: e.path.clone(),
                size: e.meta.size,
                modified: e.meta.modified,
            };
            (e.path.to_string(), e.meta.is_dir(), info)
        })
        .collect();

    let stored = |seen: &ArchiveVfs, p: &[VfsPath]| -> HashSet<String> {
        p.iter().map(|p| seen.stored(p).to_string()).collect()
    };
    let within = |set: &HashSet<String>, key: &str| {
        !set.is_empty() && std::iter::successors(Some(key), up).any(|k| set.contains(k))
    };
    // Somebody may have put other files there, which the user has not seen.
    let same = |seen: &ArchiveVfs, chosen: &HashSet<String>| {
        let files = |a: &ArchiveVfs| {
            let mut l: Vec<_> = a
                .entries()
                .filter(|e| within(chosen, &e.path.to_string()))
                .map(|e| (e.path.to_string(), e.meta.kind, e.meta.size, e.meta.modified))
                .collect();
            l.sort_by(|a, b| a.0.cmp(&b.0));
            l
        };
        let now = files(&old);
        let there = |c: &String| now.binary_search_by(|n| n.0.cmp(c)).is_ok();
        let there = chosen.iter().all(there);
        match there && now == files(seen) {
            true => Ok(()),
            false => Err(VfsError::io(t!("error-archive-changed")).at(archive)),
        }
    };
    let mut removed = HashSet::new();
    if let Some((seen, paths)) = remove {
        removed = stored(seen, paths);
        same(seen, &removed)?;
    }
    let mut renamed = None;
    if let Some((seen, path, name)) = rename {
        uc_ops::transfer::check_name(name)?;
        let from = seen.stored(path);
        same(seen, &HashSet::from([from.to_string()]))?;
        let to = from.parent().unwrap_or_else(|| VfsPath::posix("/")).join(name);
        if from == to {
            return Ok(0);
        }
        renamed = Some((HashSet::from([from.to_string()]), from, to));
    }

    let src = source_of(&add, &put, vfs).clone();
    let is_removed = |key: &str| within(&removed, key);
    let names = Names::new(&keys, &is_removed);
    let Incoming { new, items, all } = incoming(ctx, kind, add, put, &names, opts)?;
    if all && !as_seen(&keys, replace, &new, &is_removed) {
        return Err(VfsError::io(t!("error-archive-changed")).at(archive));
    }
    let mut run = Run::new(ctx, &src);
    run.as_listed = all;
    if let Some((.., to)) = &renamed {
        names.taken(to)?;
    }
    make.iter().try_for_each(|p| names.taken(p))?;
    let mut new = names.settle(&mut run, new, all, opts)?;
    // A file that cannot be read must not take the place of the old one.
    let mut readable = Vec::new();
    for i in new {
        let replaces = names.files.contains_key(i.key().as_str());
        if replaces && i.entry.meta.kind == FileKind::File && run.open(&i)?.is_none() {
            continue;
        }
        readable.push(i);
    }
    new = readable;

    let replaced: HashSet<String> =
        new.iter().filter(|i| !i.entry.meta.is_dir()).map(Item::key).collect();
    let gone = |key: &str| replaced.contains(key) || is_removed(key);
    let new_name = |key: &str| -> Option<Vec<OsString>> {
        let (from, was, to) = renamed.as_ref().filter(|r| within(&r.0, key))?;
        debug_assert!(from.len() == 1);
        let below = VfsPath::posix(key).relative_to(was)?;
        let mut name = to.relative_to(&VfsPath::posix("/"))?;
        name.extend(below);
        Some(name)
    };
    run.attributes = old.attributes_7z();
    let from: VfsRef = old.clone();
    let item = |e: FileEntry, header: Option<tar::Header>| {
        let name = new_name(&e.path.to_string())
            .or_else(|| e.path.relative_to(&VfsPath::posix("/")))
            .unwrap_or_default();
        ctx.add_total(1, if e.meta.kind == FileKind::File { e.meta.size } else { 0 });
        Item { name, entry: e, old: Some((from.clone(), header)), instead: None }
    };
    let made = make.iter().map(|p| {
        let mut e = FileEntry::new(p.clone(), FileMetadata::new(FileKind::Dir, 0));
        e.meta.modified = Some(SystemTime::now());
        Item::new(p.relative_to(&VfsPath::posix("/")).unwrap_or_default(), e)
    });
    for i in new.iter_mut().filter(|i| replaced.contains(&i.key())) {
        let path = VfsPath::Posix(i.key());
        if names.files.contains_key(i.key().as_str()) {
            let meta = old.symlink_metadata(&path)?;
            let mut old = Item::new(i.name.clone(), FileEntry::new(path, meta));
            old.old = Some((from.clone(), None));
            i.instead = Some(Box::new(old));
        }
    }

    let mut target = Target::new(vfs, archive, &opts.temp_dir)?;
    target.like = vfs.local_path(archive);
    let file = target.private_file()?;
    match kind {
        ArchiveKind::SevenZ => {
            let mut list: Vec<Item> = old
                .entries()
                .filter(|e| !gone(&e.path.to_string()))
                .map(|e| item(e, None))
                .chain(made)
                .collect();
            let first = list.len();
            list.extend(new);
            run.sevenz(file, &list, opts)?;
            new = list.split_off(first);
        }
        ArchiveKind::Tar(codec) => {
            let mut w: Box<dyn FinishWrite> = match codec {
                Some(c) => {
                    Box::new(c.encoder(BufWriter::with_capacity(1 << 20, file), opts.level)?)
                }
                None => Box::new(BufWriter::with_capacity(1 << 20, file)),
            };
            let mut list = Vec::new();
            let mut source = old.tar().expect("a tar");
            let mut done = HashSet::new();
            for e in old.tar_entries(&|| ctx.check())? {
                let key = e.key.as_deref();
                if key.is_some_and(gone) {
                    continue;
                }
                let moves = |k: &str| within(renamed.as_ref().map_or(&removed, |r| &r.0), k);
                let lost = e.target.as_deref().is_some_and(|t| gone(t) || moves(t));
                if let Some(k) = key.filter(|k| lost || renamed.is_some() && moves(k)) {
                    // Later ones of the same name have replaced the earlier.
                    if done.insert(k.to_string()) {
                        let path = VfsPath::posix(k);
                        let meta = old.symlink_metadata(&path)?;
                        list.push(item(FileEntry::new(path, meta), Some(e.header)));
                    }
                    continue;
                }
                source.seek(io::SeekFrom::Start(e.place.start))?;
                let mut part = (&mut source).take(e.place.end - e.place.start);
                copy_checked(&mut part, &mut w, &|| ctx.check())?;
            }
            list.extend(made);
            let stays = list.len();
            list.extend(new);
            run.tar(w, &list, opts)?.finish_all()?;
            new = list.split_off(stays);
        }
        _ => unreachable!("checked above"),
    }
    if opts.verify {
        run.verify(old.kind(), &target.path, archive, &new, opts)?;
    }
    if !vfs.metadata(archive)?.is_same_version(&version) {
        return Err(VfsError::io(t!("error-archive-changed")).at(archive));
    }
    target.verify = opts.verify;
    target.commit(ctx, vfs, archive, true)?;
    if !vfs.capabilities().atomic_create
        && vfs.local_path(archive).is_none()
        && let Some(mode) = version.mode
    {
        let _ = vfs.set_mode(archive, mode & 0o777);
    }
    run.finish_move(items, &new, opts)?;
    Ok(run.skipped)
}

/// A tar on its way to the disk, compressed or not.
trait FinishWrite: Write {
    fn finish_all(self: Box<Self>) -> VfsResult<()>;
}

impl FinishWrite for BufWriter<File> {
    fn finish_all(mut self: Box<Self>) -> VfsResult<()> {
        Ok(self.flush()?)
    }
}

impl FinishWrite for Encoder<'_, BufWriter<File>> {
    fn finish_all(self: Box<Self>) -> VfsResult<()> {
        Ok(self.finish()?.flush()?)
    }
}

/// Unchanged entries are copied without recompression; the old archive is
/// replaced only when the new one is done.
fn change_zip(
    ctx: &JobCtx,
    vfs: &VfsRef,
    archive: &VfsPath,
    Changes { remove, replace, add, put, rename, make }: Changes,
    oem: crate::OemCodepage,
    opts: &PackOptions,
) -> VfsResult<usize> {
    // The link stays, and what it leads to is changed.
    let archive = &uc_core::path::behind_links(&**vfs, archive)?;
    let _turn = Turn::wait(ctx, vfs, archive)?;
    let seen = vfs.metadata(archive)?;
    let source = Source::open(vfs, archive, &opts.temp_dir, &|| ctx.check())?;
    let mut old = zip::ZipArchive::new(source).map_err(zip_error)?;
    let mut keys = Vec::with_capacity(old.len());
    let mut versions = Vec::with_capacity(old.len());
    for i in 0..old.len() {
        let f = old.by_index_raw(i).map_err(zip_error)?;
        let n = crate::vfs::zip_name(&f, oem);
        let dir = n.ends_with('/');
        versions.push(crate::vfs::version_of(&f));
        keys.push((
            Tree::key(&n).unwrap_or_default(),
            dir,
            FileInfo {
                place: None,
                path: VfsPath::posix(&n),
                size: f.size(),
                modified: crate::vfs::zip_modified(&f),
            },
        ));
    }
    // The user may have come there through a linked directory.
    let removed: HashSet<String> = remove
        .iter()
        .flat_map(|(seen, paths)| paths.iter().map(|p| seen.stored(p).to_string()))
        .collect();
    let is_removed = |key: &str| {
        !removed.is_empty() && std::iter::successors(Some(key), up).any(|k| removed.contains(k))
    };
    // The old key and the new one.
    let renamed = match rename {
        Some((seen, path, name)) => {
            uc_ops::transfer::check_name(name)?;
            let from = seen.stored(path);
            let to = from.parent().unwrap_or_else(|| VfsPath::posix("/")).join(name);
            Some((seen, HashSet::from([from.to_string()]), to))
        }
        None => None,
    };
    // Somebody may have put other files there, which the user has not seen.
    let chosen = remove.map(|(seen, _)| (seen, &removed));
    for (seen, chosen) in chosen.into_iter().chain(renamed.iter().map(|r| (r.0, &r.1))) {
        let touched = |key: &str| std::iter::successors(Some(key), up).any(|k| chosen.contains(k));
        let mut now: HashMap<&str, Vec<Version>> = HashMap::new();
        let mut found: HashSet<&str> = HashSet::new();
        for ((key, dir, _), version) in keys.iter().zip(&versions) {
            found.extend(std::iter::successors(Some(&key[..]), up).filter(|k| chosen.contains(*k)));
            if !dir && touched(key) {
                now.entry(key).or_default().push(*version);
            }
        }
        let same = |(key, now): (&&str, &Vec<Version>)| match seen.copies(key) {
            // One name may be there several times; only the last one is shown.
            Some(old) => old == &now[..],
            None => {
                let old = seen.symlink_metadata(&VfsPath::posix(key));
                now.len() == 1 && old.is_ok_and(|m| (m.size, m.modified) == (now[0].0, now[0].1))
            }
        };
        // Nothing may look deleted that is still there under another name.
        if found.len() < chosen.len() || !now.iter().all(same) {
            return Err(VfsError::io(t!("error-archive-changed")).at(archive));
        }
    }

    let src = source_of(&add, &put, vfs).clone();
    let names = Names::new(&keys, &is_removed);
    let Incoming { new, items, all } = incoming(ctx, ArchiveKind::Zip, add, put, &names, opts)?;
    if all && !as_seen(&keys, replace, &new, &is_removed) {
        return Err(VfsError::io(t!("error-archive-changed")).at(archive));
    }
    let mut run = Run::new(ctx, &src);
    run.as_listed = all;
    if let Some((_, from, to)) = &renamed {
        if from.contains(&to.to_string()) {
            return Ok(0);
        }
        names.taken(to)?;
    }
    make.iter().try_for_each(|p| names.taken(p))?;
    let new = names.settle(&mut run, new, all, opts)?;

    let replaced: HashSet<String> = new.iter().map(|i| format!("/{}", i.text())).collect();
    let gone = |key: &str| replaced.contains(key) || is_removed(key);
    let mut target = Target::new(vfs, archive, &opts.temp_dir)?;
    target.like = vfs.local_path(archive);
    let mut out = BufWriter::with_capacity(1 << 20, target.private_file()?);
    if old.offset() > 0 {
        // The program of an archive that unpacks itself.
        let mut program = Source::open(vfs, archive, &opts.temp_dir, &|| ctx.check())?;
        copy_checked(&mut (&mut program).take(old.offset()), &mut out, &|| ctx.check())?;
    }
    let mut z = zip::ZipWriter::new(out);
    if !old.comment().is_empty() {
        z.set_raw_comment(old.comment().into()).map_err(zip_error)?;
    }
    for (i, (key, dir, _)) in keys.iter().enumerate() {
        ctx.check()?;
        if gone(key) {
            continue;
        }
        ctx.set_current(key.as_str());
        let file = old.by_index_raw(i).map_err(zip_error)?;
        let new = renamed.as_ref().and_then(|(_, from, to)| {
            let from = std::iter::successors(Some(&key[..]), up).find(|k| from.contains(*k))?;
            let slash = if *dir { "/" } else { "" };
            Some(format!("{}{}{slash}", &to.to_string()[1..], &key[from.len()..]))
        });
        match new {
            Some(name) => z.raw_copy_file_rename(file, name),
            None => z.raw_copy_file(file),
        }
        .map_err(zip_error)?;
    }
    for p in make {
        let o = with_time(FileOptions::default().unix_permissions(0o755), SystemTime::now())?;
        z.add_directory(&p.to_string()[1..], o).map_err(zip_error)?;
    }
    run.zip(&mut z, &new, opts)?;
    // What could not be replaced after all stays.
    for (i, (key, dir, _)) in keys.iter().enumerate() {
        if !dir && run.missed.contains(key) {
            z.raw_copy_file(old.by_index_raw(i).map_err(zip_error)?).map_err(zip_error)?;
        }
    }
    z.finish().map_err(zip_error)?.flush()?;
    drop(old);
    if opts.verify {
        run.verify(ArchiveKind::Zip, &target.path, archive, &new, opts)?;
    }
    if !vfs.metadata(archive)?.is_same_version(&seen) {
        return Err(VfsError::io(t!("error-archive-changed")).at(archive));
    }
    target.verify = opts.verify;
    target.commit(ctx, vfs, archive, true)?;
    if !vfs.capabilities().atomic_create
        && vfs.local_path(archive).is_none()
        && let Some(mode) = seen.mode
    {
        let _ = vfs.set_mode(archive, mode & 0o777);
    }
    run.finish_move(items, &new, opts)?;
    Ok(run.skipped)
}

/// Changes of one archive wait for each other. Two at the same time would both
/// start from the old one, and the first change would be lost.
struct Turn(String);

static BUSY: Mutex<Vec<String>> = Mutex::new(Vec::new());

impl Turn {
    fn wait(ctx: &JobCtx, vfs: &VfsRef, archive: &VfsPath) -> VfsResult<Self> {
        let id = format!("{}\0{}", vfs.id(), archive.encode());
        loop {
            {
                let mut busy = BUSY.lock();
                if !busy.contains(&id) {
                    busy.push(id.clone());
                    return Ok(Self(id));
                }
            }
            // Shows what the job waits for.
            ctx.set_current(archive.to_string());
            ctx.check()?;
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        BUSY.lock().retain(|b| *b != self.0);
    }
}

/// The same items as they are now.
fn fresh(vfs: &dyn Vfs, items: &[FileEntry]) -> VfsResult<Vec<FileEntry>> {
    items
        .iter()
        .map(|e| Ok(FileEntry { meta: vfs.symlink_metadata(&e.path)?, ..e.clone() }))
        .collect()
}

/// Everything below the items; `name` tells how each of them is called in the
/// archive.
fn collect(
    ctx: &JobCtx,
    src: &VfsRef,
    items: &[FileEntry],
    opts: &PackOptions,
    name: &dyn Fn(&FileEntry) -> VfsResult<Vec<OsString>>,
) -> VfsResult<Vec<Item>> {
    let mut out = Vec::new();
    for root in items {
        let start = name(root)?;
        let mut first = root.clone();
        // It may have waited in a queue since it was listed.
        if !src.capabilities().remote
            && let Ok(m) = src.symlink_metadata(&root.path)
        {
            first.meta = m;
        }
        // A move would have to delete what the links lead to.
        let follow = opts.follow_links && !opts.move_files;
        let walk = if follow { walk_following } else { walk };
        walk(
            &**src,
            vec![first],
            &|| ctx.check(),
            &mut |e| {
                ctx.warn(t!("warn-skipped", error = e.to_string()));
                Ok(false)
            },
            &mut |e| {
                if e.meta.kind.is_special() {
                    ctx.warn(t!("warn-special", path = e.path.to_string()));
                    return Ok(false);
                }
                let below = e.path.relative_to(&root.path).unwrap_or_default();
                ctx.add_total(1, if e.meta.kind == FileKind::File { e.meta.size } else { 0 });
                out.push(Item::new(start.iter().cloned().chain(below).collect(), e));
                Ok(true)
            },
        )?;
    }
    Ok(out)
}

/// Names that differ on the disk may be one in the archive, such as `a\b` and
/// `b` in `a`, or two that are not UTF-8. One of the files would be lost.
fn names_differ(kind: ArchiveKind, list: &[Item]) -> VfsResult<()> {
    let key = |i: &Item| match kind {
        ArchiveKind::Zip | ArchiveKind::SevenZ => {
            Tree::key(&shown_name(kind, &i.text())).unwrap_or_default().into_bytes()
        }
        // Others keep every name as it is.
        _ => i.name.iter().flat_map(|n| [b"/", n.as_encoded_bytes()].concat()).collect(),
    };
    let keys: Vec<_> = list.iter().map(|i| (key(i), i)).collect();
    let mut files = HashSet::new();
    let clash = |i: &Item| {
        let m = "two files would have the same name in the archive";
        Err(VfsError::new(VfsErrorKind::InvalidName, m).at(&i.entry.path))
    };
    for (k, i) in keys.iter().filter(|(_, i)| !i.entry.meta.is_dir()) {
        if !files.insert(&k[..]) {
            return clash(i);
        }
    }
    // Nor can a file be a directory at the same time.
    for (k, i) in &keys {
        let dir = i.entry.meta.is_dir().then_some(&k[..]);
        let up = (1..k.len()).filter(|n| k[*n] == b'/').map(|n| &k[..n]);
        if up.chain(dir).any(|k| files.contains(k)) {
            return clash(i);
        }
    }
    Ok(())
}

/// The archive under construction: next to its final place when that is a
/// local disk, otherwise in the temporary directory and uploaded at the end.
struct Target {
    path: PathBuf,
    local: bool,
    /// The archive whose permissions the new one takes over.
    like: Option<PathBuf>,
    /// Read it back from a server.
    verify: bool,
}

impl Target {
    fn new(dst: &VfsRef, archive: &VfsPath, temp: &Path) -> VfsResult<Self> {
        let local = dst.local_path(archive);
        let dir = local.as_deref().and_then(Path::parent).unwrap_or(temp);
        Ok(Self {
            path: uc_io::copy::temp_name(dir),
            local: local.is_some(),
            like: None,
            verify: false,
        })
    }

    /// For an archive that may be cut into parts of this size. They are made
    /// at once: the whole would need twice the space, and some disks do not
    /// take such a large file.
    fn parts(&self, size: u64) -> Parts {
        Parts { base: self.path.clone(), size: size.max(1), pos: 0, len: 0, count: 0, open: None }
    }

    /// The old archive may be one that only its owner can read.
    fn private_file(&self) -> VfsResult<File> {
        let mut o = File::options();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        self.create(&mut o)
    }

    fn create(&self, o: &mut std::fs::OpenOptions) -> VfsResult<File> {
        o.read(true)
            .write(true)
            .create_new(true)
            .open(&self.path)
            .map_err(|e| VfsError::from(e).at(self.path.display()))
    }

    fn commit(
        self,
        ctx: &JobCtx,
        dst: &VfsRef,
        archive: &VfsPath,
        overwrite: bool,
    ) -> VfsResult<()> {
        ctx.set_current(archive.to_string());
        ctx.check()?;
        if self.local {
            // On the disk before the old archive disappears.
            File::options().write(true).open(&self.path)?.sync_all()?;
            if let Some(old) = &self.like {
                uc_io::copy::keep_access(old, &self.path);
            }
            return dst.rename(&VfsPath::local(&self.path), archive, overwrite);
        }
        let mut f = File::open(&self.path)?;
        let size = f.metadata()?.len();
        ctx.add_total(0, size);
        let o = CreateOptions { size_hint: Some(size), overwrite, ..Default::default() };
        write_file(&**dst, archive, o, |mut w| {
            copy_checked(&mut Counted { inner: &mut f, ctx }, &mut w, &|| Ok(())).map(drop)
        })?;
        let here = VfsPath::local(&self.path);
        if self.verify && !same_content(ctx, (&LocalVfs, &here), (&**dst, archive))? {
            return Err(differs(archive));
        }
        Ok(())
    }
}

fn differs(p: &VfsPath) -> VfsError {
    VfsError::io("verification failed: the copy differs from the source").at(p)
}

impl Target {
    /// As `x.zip.001`, `x.zip.002`… The parts of an older archive are put aside
    /// until all new ones are in their places.
    fn commit_parts(
        self,
        ctx: &JobCtx,
        dst: &VfsRef,
        archive: &VfsPath,
        overwrite: bool,
    ) -> VfsResult<()> {
        let count = (1..).take_while(|n| nth(&self.path, *n).exists()).count();
        let to = |n: usize| part_path(archive, n).ok_or_else(|| VfsError::from(too_many()));
        let dir = archive.parent().unwrap_or_else(|| dst.root());
        let aside = || dir.join(uc_io::copy::temp_name("".as_ref()).into_os_string());
        // Whatever happens, those on the disk of the archive must not stay.
        let here = if self.local { count } else { 0 };
        let mut new: Vec<_> = (1..=here).map(|n| VfsPath::local(nth(&self.path, n))).collect();
        let made = (1..=count).try_for_each(|n| {
            let path = nth(&self.path, n);
            ctx.check()?;
            if self.local {
                return Ok(File::options().write(true).open(&path)?.sync_all()?);
            }
            let mut f = File::open(&path)?;
            let size = f.metadata()?.len();
            ctx.add_total(0, size);
            ctx.set_current(to(n)?.to_string());
            let part = aside();
            let o = CreateOptions { size_hint: Some(size), ..Default::default() };
            write_file(&**dst, &part, o, |mut w| {
                copy_checked(&mut Counted { inner: &mut f, ctx }, &mut w, &|| Ok(())).map(drop)
            })?;
            new.push(part);
            Ok(())
        });
        let mut old: Vec<(VfsPath, VfsPath)> = Vec::new();
        let mut placed = Vec::new();
        let r = made.and_then(|()| {
            // More parts of the one that is replaced would be read as well.
            for n in 1..=999 {
                let p = to(n)?;
                if !dst.exists(&p)? {
                    if n > count {
                        break;
                    }
                    continue;
                }
                if !overwrite {
                    let m = "the archive already exists";
                    return Err(VfsError::new(VfsErrorKind::AlreadyExists, m).at(p));
                }
                let q = aside();
                dst.rename(&p, &q, false)?;
                old.push((p, q));
            }
            for (n, part) in new.iter().enumerate() {
                let p = to(n + 1)?;
                dst.rename(part, &p, false)?;
                placed.push(p);
            }
            Ok(())
        });
        if let Err(e) = r {
            for p in new.iter().skip(placed.len()).chain(&placed) {
                let _ = dst.remove_file(p);
            }
            for (p, q) in &old {
                if let Err(e) = dst.rename(q, p, false) {
                    ctx.warn(format!("{q}: {e}"));
                }
            }
            return Err(e);
        }
        for (_, q) in &old {
            if let Err(e) = dst.remove_file(q) {
                ctx.warn(e.to_string());
            }
        }
        Ok(())
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let mut parts = (1..).map(|n| nth(&self.path, n));
        while parts.next().is_some_and(|p| std::fs::remove_file(p).is_ok()) {}
    }
}

fn too_many() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "more than 999 parts")
}

/// The file with one part of what is being made.
fn nth(base: &Path, n: usize) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(format!(".{n:03}"));
    name.into()
}

/// One long file made of several of the same size.
struct Parts {
    base: PathBuf,
    size: u64,
    pos: u64,
    len: u64,
    count: usize,
    /// Which one it is, and the place in it.
    open: Option<(usize, u64, File)>,
}

impl Write for Parts {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let (n, at) = ((self.pos / self.size) as usize + 1, self.pos % self.size);
        let max = usize::try_from(self.size - at).unwrap_or(usize::MAX).min(b.len());
        if max == 0 {
            return Ok(0);
        }
        if self.open.as_ref().is_none_or(|o| (o.0, o.1) != (n, at)) {
            if n > 999 {
                return Err(too_many());
            }
            let mut o = File::options();
            o.write(true).create_new(n > self.count);
            let mut f = o.open(nth(&self.base, n))?;
            self.count = self.count.max(n);
            f.seek(io::SeekFrom::Start(at))?;
            self.open = Some((n, at, f));
        }
        let (_, at, f) = self.open.as_mut().expect("opened above");
        let done = f.write(&b[..max])?;
        *at += done as u64;
        self.pos += done as u64;
        self.len = self.len.max(self.pos);
        Ok(done)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Parts {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let to = match to {
            io::SeekFrom::Start(n) => Some(n),
            io::SeekFrom::End(n) => self.len.checked_add_signed(n),
            io::SeekFrom::Current(n) => self.pos.checked_add_signed(n),
        };
        self.pos = to.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

struct Counted<'a, R> {
    inner: R,
    ctx: &'a JobCtx,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.inner.read(b) {
                // Not every encoder goes on by itself.
                Err(e) if e.kind() == io::ErrorKind::Interrupted => self.ctx.check()?,
                n => {
                    let n = n?;
                    self.ctx.advance(n as u64)?;
                    return Ok(n);
                }
            }
        }
    }
}

/// tar stores the size before the data. A file that changes while it is read
/// is cut or filled with zeros, otherwise the rest of the archive would be
/// unreadable.
struct Sized<R> {
    inner: R,
    left: u64,
    changed: bool,
}

impl<R: Read> Read for Sized<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let max = self.left.min(b.len() as u64) as usize;
        if max == 0 {
            return Ok(0);
        }
        let mut n = if self.changed { 0 } else { self.inner.read(&mut b[..max])? };
        if n == 0 {
            self.changed = true;
            b[..max].fill(0);
            n = max;
        }
        self.left -= n as u64;
        Ok(n)
    }
}

struct Run<'a> {
    ctx: &'a JobCtx,
    src: &'a VfsRef,
    skip: bool,
    skipped: usize,
    /// Only the versions of the files that are in the list.
    as_listed: bool,
    /// Names in the archive that the user skipped after an error.
    missed: HashSet<String>,
    /// Those of the files in an old 7z.
    attributes: HashMap<String, u32>,
}

type Input<'a> = Counted<'a, Box<dyn Read + Send>>;

impl<'a> Run<'a> {
    fn new(ctx: &'a JobCtx, src: &'a VfsRef) -> Self {
        Self {
            ctx,
            src,
            skip: false,
            skipped: 0,
            as_listed: false,
            missed: HashSet::new(),
            attributes: HashMap::new(),
        }
    }

    /// Is everything in the finished archive that can be read out of it again?
    fn verify(
        &self,
        kind: ArchiveKind,
        file: &Path,
        archive: &VfsPath,
        new: &[Item],
        opts: &PackOptions,
    ) -> VfsResult<()> {
        uc_io::copy::settle(file).map_err(|e| VfsError::from(e).at(file.display()))?;
        let options = crate::ArchiveOptions {
            password: opts.password.clone(),
            temp_dir: opts.temp_dir.clone(),
            ..Default::default()
        };
        let (local, file): (VfsRef, _) = (Arc::new(LocalVfs), VfsPath::local(file));
        if let ArchiveKind::Tar(Some(codec)) = kind {
            let check = || self.ctx.check();
            let source = crate::parts::numbered(&local, &file, &opts.temp_dir, &check)?.0;
            return self.read_through(source, codec).map_err(|e| e.at(archive));
        }
        let a = ArchiveVfs::open(&local, &file, options, &|| self.ctx.check())?;
        // The rest of a ZIP is as it was, even when it is damaged or has another
        // password.
        let keys: HashSet<String> = new.iter().map(Item::key).collect();
        let which = |p: &str| a.kind() != ArchiveKind::Zip || keys.contains(p);
        if let Some(e) = crate::vfs::test_some(self.ctx, &a, &which)?.pop() {
            return Err(e);
        }
        // All others have checksums.
        if a.kind() != ArchiveKind::Tar(None) {
            return Ok(());
        }
        let read =
            |i: &&Item| i.entry.meta.kind == FileKind::File && !self.missed.contains(&i.key());
        for i in new.iter().filter(read) {
            let (src, path) = (self.src(i), &i.entry.path);
            // What has changed since then is not deleted anyway.
            let same = src.metadata(path).is_ok_and(|m| m.is_same_version(&i.entry.meta));
            if same
                && !src.converts(path)
                && !same_content(self.ctx, (&**src, path), (&a, &VfsPath::Posix(i.key_in_tar())))?
            {
                return Err(differs(archive));
            }
        }
        Ok(())
    }

    /// Opening a compressed tar would unpack all of it to the disk. What was
    /// written has a checksum, so reading is enough.
    fn read_through(&self, source: Source, codec: Codec) -> VfsResult<()> {
        self.ctx.add_total(0, source.len);
        let done = Arc::new(AtomicU64::new(0));
        let step = || self.ctx.advance(done.swap(0, Relaxed));
        let mut a = tar::Archive::new(codec.decoder(Metered(source, done.clone()))?);
        for e in a.entries()? {
            copy_checked(&mut e?, &mut io::sink(), &step)?;
        }
        // The checksum comes at the very end.
        copy_checked(&mut a.into_inner(), &mut io::sink(), &step)?;
        step()
    }

    fn src<'b>(&'b self, i: &'b Item) -> &'b VfsRef {
        i.old.as_ref().map_or(self.src, |o| &o.0)
    }

    fn open(&mut self, i: &Item) -> VfsResult<Option<Input<'a>>> {
        let path = &i.entry.path;
        self.ctx.check()?;
        self.ctx.set_current(path.to_string());
        if let Some((old, _)) = &i.old {
            // Without it the file would be gone from the archive.
            let inner = old.open_read(path, 0)?;
            return Ok(Some(Counted { inner, ctx: self.ctx }));
        }
        let r = guarded(self.ctx, &mut self.skip, || {
            if self.as_listed && !self.src.symlink_metadata(path)?.is_same_version(&i.entry.meta) {
                return Err(VfsError::io("the source has changed").at(path));
            }
            self.src.open_read(path, 0)
        })?;
        self.skipped += r.is_none() as usize;
        Ok(r.map(|inner| Counted { inner, ctx: self.ctx }))
    }

    fn link(&mut self, i: &Item) -> VfsResult<Option<OsString>> {
        let path = &i.entry.path;
        if let Some((old, _)) = &i.old {
            return old.read_link(path).map(Some);
        }
        let r = guarded(self.ctx, &mut self.skip, || self.src.read_link(path))?;
        self.skipped += r.is_none() as usize;
        Ok(r)
    }

    fn finish_move(
        &self,
        items: Vec<FileEntry>,
        packed: &[Item],
        opts: &PackOptions,
    ) -> VfsResult<()> {
        if !opts.move_files || items.is_empty() {
            return Ok(());
        }
        // Also set when a directory could not be read completely.
        if self.skipped > 0 || !self.ctx.job.log().is_empty() {
            self.ctx.warn(t!("warn-originals-missed"));
            return Ok(());
        }
        // Packing takes a while; whatever was added or written since the list
        // was made is not in the archive.
        let known: HashMap<_, _> = packed.iter().map(|i| (&i.entry.path, &i.entry.meta)).collect();
        let same = Cell::new(true);
        walk(
            &**self.src,
            fresh(&**self.src, &items)?,
            &|| self.ctx.check(),
            &mut |_| {
                same.set(false);
                Ok(false)
            },
            &mut |e| {
                if known.get(&e.path).is_none_or(|k| !k.is_same_version(&e.meta)) {
                    same.set(false);
                }
                Ok(same.get())
            },
        )?;
        if !same.get() {
            self.ctx.warn(t!("warn-originals-changed"));
            return Ok(());
        }
        // Exactly what was packed: a file that appears now keeps its place,
        // and so do the directories above it.
        let (dirs, files): (Vec<_>, Vec<_>) =
            packed.iter().map(|i| &i.entry).partition(|e| e.meta.is_dir());
        let mut skip = false;
        for e in files {
            self.ctx.check()?;
            self.ctx.set_current(e.path.to_string());
            // Again for each: a question may have waited for long.
            let remove = || {
                if !self.src.symlink_metadata(&e.path)?.is_same_version(&e.meta) {
                    self.ctx.warn(t!("warn-original-changed", path = e.path.to_string()));
                    return Ok(());
                }
                self.src.remove_file(&e.path)
            };
            guarded(self.ctx, &mut skip, || match remove() {
                Err(e) if e.kind == VfsErrorKind::NotFound => Ok(()),
                r => r,
            })?;
        }
        for e in dirs.into_iter().rev() {
            match self.src.remove_dir(&e.path) {
                Err(x) if x.kind != VfsErrorKind::NotFound => self.ctx.warn(x.to_string()),
                _ => {}
            }
        }
        Ok(())
    }

    fn zip<W: Write + Seek>(
        &mut self,
        z: &mut zip::ZipWriter<W>,
        list: &[Item],
        opts: &PackOptions,
    ) -> VfsResult<()> {
        for i in list {
            let m = &i.entry.meta;
            let name = i.text();
            let mut o: FileOptions<'_, '_, ExtendedFileOptions> = FileOptions::default()
                // The limit counts the compressed size too, which may be larger.
                .large_file(m.size >= 0xF000_0000 || self.src(i).converts(&i.entry.path));
            o = if opts.level == 0 {
                o.compression_method(zip::CompressionMethod::Stored)
            } else {
                o.compression_method(zip::CompressionMethod::Deflated)
                    .compression_level(Some(opts.level.clamp(1, 9) as i64))
            };
            if let Some(mode) = m.mode {
                o = o.unix_permissions(mode);
            }
            if let Some(t) = m.modified {
                o = with_time(o, t)?;
            }
            if let Some(p) = opts.password.as_deref().filter(|_| !m.is_dir()) {
                o = o.with_aes_encryption(zip::AesMode::Aes256, p);
            }
            match m.kind {
                FileKind::Dir => z.add_directory(name, o).map_err(zip_error)?,
                FileKind::Symlink { .. } => {
                    let Some(t) = self.link(i)? else {
                        self.missed.insert(format!("/{name}"));
                        continue;
                    };
                    z.add_symlink(name, t.to_string_lossy(), o).map_err(zip_error)?;
                }
                _ => {
                    let Some(mut r) = self.open(i)? else {
                        self.missed.insert(format!("/{name}"));
                        continue;
                    };
                    z.start_file(name, o).map_err(zip_error)?;
                    copy_checked(&mut r, z, &|| Ok(())).map_err(|e| e.at(&i.entry.path))?;
                }
            }
            self.ctx.file_done();
        }
        Ok(())
    }

    fn tar<W: Write>(&mut self, w: W, list: &[Item], opts: &PackOptions) -> VfsResult<W> {
        let mut t = tar::Builder::new(w);
        let mut links: HashMap<FileId, PathBuf> = HashMap::new();
        let mut todo: Vec<&Item> = list.iter().rev().collect();
        while let Some(i) = todo.pop() {
            let m = &i.entry.meta;
            let name: PathBuf = i.name.iter().collect();
            let old = i.old.as_ref().and_then(|o| o.1.clone());
            let mut h = old.unwrap_or_else(tar::Header::new_gnu);
            h.set_mode(m.mode.unwrap_or(if m.is_dir() { 0o755 } else { 0o644 }));
            h.set_mtime(seconds(m.modified));
            h.set_size(0);
            match m.kind {
                FileKind::Dir => {
                    h.set_entry_type(tar::EntryType::Directory);
                    t.append_data(&mut h, &name, io::empty())?;
                }
                FileKind::Symlink { .. } => {
                    let Some(to) = self.link(i)? else {
                        self.missed.insert(i.key());
                        todo.extend(i.instead.as_deref());
                        continue;
                    };
                    h.set_entry_type(tar::EntryType::Symlink);
                    t.append_link(&mut h, &name, PathBuf::from(to))?;
                }
                _ => {
                    if let Some(id) = m.id.filter(|_| m.nlink > 1) {
                        if let Some(first) = links.get(&id) {
                            h.set_entry_type(tar::EntryType::Link);
                            t.append_link(&mut h, &name, first)?;
                            self.ctx.credit(m.size);
                            self.ctx.file_done();
                            continue;
                        }
                        links.insert(id, name.clone());
                    }
                    let Some(mut r) = self.open(i)? else {
                        links.retain(|_, p| *p != name);
                        self.missed.insert(i.key());
                        todo.extend(i.instead.as_deref());
                        continue;
                    };
                    let (mut size, mut whole) = (m.size, None);
                    // The size in the list is only an estimate then.
                    if self.src(i).converts(&i.entry.path) {
                        let mut t = tempfile::tempfile_in(&opts.temp_dir)?;
                        size = copy_checked(&mut r, &mut t, &|| Ok(()))
                            .map_err(|e| e.at(&i.entry.path))?;
                        t.rewind()?;
                        whole = Some(t);
                    }
                    let r: Box<dyn Read + '_> = match whole {
                        Some(t) => Box::new(t),
                        None => Box::new(r),
                    };
                    h.set_entry_type(tar::EntryType::Regular);
                    h.set_size(size);
                    let mut r = Sized { inner: r, left: size, changed: false };
                    t.append_data(&mut h, &name, &mut r)
                        .map_err(|e| VfsError::from(e).at(&i.entry.path))?;
                    if r.changed && i.instead.is_some() {
                        let m = "the source has changed";
                        return Err(VfsError::io(m).at(&i.entry.path));
                    }
                    // A log that grows meanwhile must not stop everything.
                    let more = !r.changed && r.inner.read(&mut [0])? > 0;
                    if r.changed || more {
                        self.skipped += 1;
                        self.ctx.warn(t!("warn-source", path = i.entry.path.to_string()));
                    }
                }
            }
            self.ctx.file_done();
        }
        Ok(t.into_inner()?)
    }

    fn sevenz<W: Write + Seek>(
        &mut self,
        file: W,
        list: &[Item],
        opts: &PackOptions,
    ) -> VfsResult<()> {
        let err = |e| sevenz_error(e, false);
        let mut z = sevenz_rust2::ArchiveWriter::new(file).map_err(err)?;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16) as u32;
        let mut methods = Vec::new();
        if let Some(p) = &opts.password {
            methods.push(AesEncoderOptions::new(sevenz_rust2::Password::new(p)).into());
            z.set_encrypt_header(true);
        }
        methods.push(Lzma2Options::from_level_mt(opts.level.min(9), threads, 16 << 20).into());
        z.set_content_methods(methods);

        // Small files share a block: it compresses far better, and reading one
        // of them later costs little.
        let mut batch: Vec<(sevenz_rust2::ArchiveEntry, Vec<u8>)> = Vec::new();
        let mut size = 0;
        type Writer<W> = sevenz_rust2::ArchiveWriter<W>;
        let flush = |z: &mut Writer<W>, batch: &mut Vec<(sevenz_rust2::ArchiveEntry, Vec<u8>)>| {
            if batch.is_empty() {
                return Ok(());
            }
            let (e, d): (Vec<_>, Vec<_>) = batch.drain(..).unzip();
            z.push_archive_entries(e, d.into_iter().map(|d| Cursor::new(d).into()).collect())
                .map(drop)
                .map_err(err)
        };
        // Some may be in the archive already.
        let mut dirs = HashSet::new();
        let mut todo: Vec<&Item> = list.iter().rev().collect();
        while let Some(i) = todo.pop() {
            let m = &i.entry.meta;
            if m.is_dir() && !dirs.insert(i.key()) {
                self.ctx.file_done();
                continue;
            }
            let mut e = if m.is_dir() {
                sevenz_rust2::ArchiveEntry::new_directory(&i.text())
            } else {
                sevenz_rust2::ArchiveEntry::new_file(&i.text())
            };
            if let Some(t) = m.modified.and_then(|t| sevenz_rust2::NtTime::try_from(t).ok()) {
                e.has_last_modified_date = true;
                e.last_modified_date = t;
            }
            let kind = match m.kind {
                FileKind::Dir => 0o040000,
                FileKind::Symlink { .. } => 0o120000,
                _ => 0o100000,
            };
            e.has_windows_attributes = true;
            // Read-only, hidden, and of the system.
            let own = dos_attributes(m.attributes.unwrap_or(0)) | m.readonly as u32;
            e.windows_attributes = if m.is_dir() { 0x10 } else { 0x20 } | own;
            if m.mode.is_some() || m.kind.is_symlink() {
                e.windows_attributes |= 0x8000 | (kind | m.mode.unwrap_or(0o777)) << 16;
            }
            if i.old.is_some()
                && let Some(a) = self.attributes.get(&i.entry.path.to_string())
            {
                e.windows_attributes = *a;
            }
            match m.kind {
                FileKind::Dir => {
                    z.push_archive_entry::<&[u8]>(e, None).map_err(err)?;
                }
                FileKind::Symlink { .. } => {
                    let Some(t) = self.link(i)? else {
                        todo.extend(i.instead.as_deref());
                        continue;
                    };
                    batch.push((e, t.to_string_lossy().into_owned().into_bytes()));
                }
                _ => {
                    let Some(mut r) = self.open(i)? else {
                        todo.extend(i.instead.as_deref());
                        continue;
                    };
                    // The size may be only an estimate.
                    let exact = !self.src(i).converts(&i.entry.path);
                    if m.size == 0 && exact {
                        // It may have got something while a question was open.
                        let mut start = Vec::new();
                        r.by_ref().take(1).read_to_end(&mut start)?;
                        if start.is_empty() {
                            z.push_archive_entry::<&[u8]>(e, None).map_err(err)?;
                        } else {
                            let r = Cursor::new(start).chain(r);
                            z.push_archive_entry(e, Some(r))
                                .map_err(|e| err(e).at(&i.entry.path))?;
                        }
                    } else if m.size <= SOLID_FILE && exact {
                        let mut d = Vec::with_capacity(m.size as usize);
                        r.read_to_end(&mut d).map_err(|e| VfsError::from(e).at(&i.entry.path))?;
                        size += d.len();
                        batch.push((e, d));
                        if size >= SOLID_BLOCK {
                            flush(&mut z, &mut batch)?;
                            size = 0;
                        }
                    } else {
                        z.push_archive_entry(e, Some(r)).map_err(|e| err(e).at(&i.entry.path))?;
                    }
                }
            }
            self.ctx.file_done();
        }
        flush(&mut z, &mut batch)?;
        z.finish()?.flush()?;
        Ok(())
    }

    /// `notes.txt` to `notes.txt.gz`.
    fn single(
        &mut self,
        file: Parts,
        list: &[Item],
        c: Codec,
        opts: &PackOptions,
    ) -> VfsResult<()> {
        let [i] = list else {
            return Err(VfsError::unsupported("packing more than one file without tar"));
        };
        if i.entry.meta.kind != FileKind::File {
            return Err(VfsError::unsupported("packing anything but a file without tar"));
        }
        let Some(mut r) = self.open(i)? else { return Err(VfsError::cancelled()) };
        let mut e: Encoder<_> = c.encoder(BufWriter::new(file), opts.level)?;
        copy_checked(&mut r, &mut e, &|| Ok(()))?;
        e.finish()?.flush()?;
        self.ctx.file_done();
        Ok(())
    }
}

fn seconds(t: Option<SystemTime>) -> u64 {
    t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// DOS time for everyone, and the exact Unix time for those who read it.
fn with_time<'k, 'n>(
    mut o: FileOptions<'k, 'n, ExtendedFileOptions>,
    t: SystemTime,
) -> VfsResult<FileOptions<'k, 'n, ExtendedFileOptions>> {
    // Without a date in the calendar the time stays out.
    let Ok(l) = Timestamp::try_from(t).map(|t| t.to_zoned_datetime(TimeZone::system())) else {
        return Ok(o);
    };
    let dos = zip::DateTime::from_date_and_time(
        l.year().clamp(1980, 2107) as u16,
        l.month() as u8,
        l.day() as u8,
        l.hour() as u8,
        l.minute() as u8,
        l.second().min(59) as u8,
    );
    if let Ok(d) = dos {
        o = o.last_modified_time(d);
    }
    if let Ok(s) = i32::try_from(l.timestamp().as_second()) {
        let mut x = vec![1];
        x.extend(s.to_le_bytes());
        o.add_extra_field(0x5455, x, false).map_err(zip_error)?;
    }
    Ok(o)
}
