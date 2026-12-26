//! Alt+F5: creating archives, and changing ZIP files.

use crate::{
    ArchiveKind, Codec,
    codec::Encoder,
    source::{Source, copy_checked},
    tree::Tree,
    vfs::{ArchiveVfs, Version, sevenz_error, shown_name, zip_error},
};
use jiff::{Timestamp, tz::TimeZone};
use parking_lot::Mutex;
use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::File,
    io::{self, BufWriter, Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uc_core::*;
use uc_i18n::t;
use uc_ops::{Answer, JobCtx, Question, delete::guarded, job::FileInfo, walk::walk};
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
    pub temp_dir: PathBuf,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            level: 6,
            password: None,
            overwrite: false,
            move_files: false,
            temp_dir: std::env::temp_dir(),
        }
    }
}

/// Files up to this size are compressed together in a 7z.
const SOLID_FILE: u64 = 4 << 20;
const SOLID_BLOCK: usize = 32 << 20;

struct Item {
    name: Vec<OsString>,
    entry: FileEntry,
}

impl Item {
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
    if !opts.overwrite && dst.exists(archive)? {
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
    let mut list = collect(ctx, src, &items, &[])?;
    // Packing a directory into an archive inside of it.
    list.retain(|i| src.id() != dst.id() || i.entry.path != *archive);

    names_differ(kind, &list)?;

    let target = Target::new(dst, archive, &opts.temp_dir)?;
    let file = target.file()?;
    let mut run = Run { ctx, src, skip: false, skipped: 0, missed: HashSet::new() };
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
        ArchiveKind::Rar => return Err(VfsError::unsupported("creating RAR archives")),
    }
    target.commit(ctx, dst, archive, opts.overwrite)?;
    run.finish_move(items, &list, opts)
}

/// F5 into a ZIP, F8 inside one. Unchanged entries are copied without
/// recompression; the old archive is replaced only when the new one is done.
/// `add` puts items into the directory `inner`. What to `remove` was chosen in
/// an archive that was opened some time ago.
pub fn update_zip(
    ctx: &JobCtx,
    vfs: &VfsRef,
    archive: &VfsPath,
    remove: Option<(&ArchiveVfs, &[VfsPath])>,
    add: Option<(&VfsRef, Vec<FileEntry>, &VfsPath)>,
    oem: crate::OemCodepage,
    opts: &PackOptions,
) -> VfsResult<()> {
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
    fn up<'a>(k: &&'a str) -> Option<&'a str> {
        k.rfind('/').filter(|i| *i > 0).map(|i| &k[..i])
    }
    let is_removed = |key: &str| {
        !removed.is_empty() && std::iter::successors(Some(key), up).any(|k| removed.contains(k))
    };
    // Somebody may have put other files there, which the user has not seen.
    if let Some((seen, _)) = remove {
        let mut now: HashMap<&str, Vec<Version>> = HashMap::new();
        let mut found: HashSet<&str> = HashSet::new();
        for ((key, dir, _), version) in keys.iter().zip(&versions) {
            found
                .extend(std::iter::successors(Some(&key[..]), up).filter(|k| removed.contains(*k)));
            if !dir && is_removed(key) {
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
        if found.len() < removed.len() || !now.iter().all(same) {
            return Err(VfsError::io(t!("error-archive-changed")).at(archive));
        }
    }

    let mut items = Vec::new();
    let mut new = Vec::new();
    if let Some((src, entries, inner)) = &add {
        let prefix = inner.relative_to(&VfsPath::posix("/")).unwrap_or_default();
        new = collect(ctx, src, entries, &prefix)?;
        names_differ(ArchiveKind::Zip, &new)?;
        items = entries.clone();
    }
    let src = add.as_ref().map_or(vfs, |a| a.0);
    let mut run = Run { ctx, src, skip: false, skipped: 0, missed: HashSet::new() };

    // Decide about files that are in the archive already.
    let existing: HashMap<&str, &FileInfo> =
        keys.iter().filter(|k| !k.1).map(|k| (k.0.as_str(), &k.2)).collect();
    // Directories are often not stored themselves, only the files in them.
    let mut dirs: HashSet<&str> = keys.iter().filter(|k| k.1).map(|k| k.0.as_str()).collect();
    for k in &keys {
        let mut d = k.0.as_str();
        while let Some(i) = d.rfind('/').filter(|i| *i > 0) {
            d = &d[..i];
            if !dirs.insert(d) {
                break;
            }
        }
    }
    let (mut all, mut none) = (false, false);
    let mut kept = Vec::new();
    let mut refused: Vec<VfsPath> = Vec::new();
    for i in new {
        let key = format!("/{}", i.text());
        let path = VfsPath::Posix(key.clone());
        if refused.iter().any(|r| path.starts_with(r)) {
            run.skipped += 1;
            continue;
        }
        let dir = i.entry.meta.is_dir();
        // Replacing one by the other is never meant by "overwrite".
        if if dir { existing.contains_key(key.as_str()) } else { dirs.contains(key.as_str()) } {
            let m = "a file and a directory of the same name cannot be in one place";
            let e = VfsError::new(VfsErrorKind::AlreadyExists, m).at(&key);
            guarded(ctx, &mut run.skip, || Err::<(), _>(e.clone()))?;
            run.skipped += 1;
            refused.push(path);
            continue;
        }
        let clash = existing.get(key.as_str()).filter(|_| !dir);
        if let Some(t) = clash.filter(|_| !all) {
            let a = if none {
                Answer::Skip
            } else {
                ctx.ask(Question::Conflict {
                    source: FileInfo {
                        place: None,
                        path: i.entry.path.clone(),
                        size: i.entry.meta.size,
                        modified: i.entry.meta.modified,
                    },
                    target: (*t).clone(),
                    suggested_name: String::new(),
                    can_append: false,
                    changed: false,
                })
            };
            match a {
                Answer::Overwrite => {}
                Answer::OverwriteAll => all = true,
                Answer::Cancel => return Err(VfsError::cancelled()),
                a => {
                    none |= a == Answer::SkipAll;
                    run.skipped += 1;
                    continue;
                }
            }
        }
        kept.push(i);
    }
    let new = kept;

    let replaced: HashSet<String> = new.iter().map(|i| format!("/{}", i.text())).collect();
    let gone = |key: &str| replaced.contains(key) || is_removed(key);
    let mut target = Target::new(vfs, archive, &opts.temp_dir)?;
    target.like = vfs.local_path(archive);
    let mut z = zip::ZipWriter::new(BufWriter::with_capacity(1 << 20, target.private_file()?));
    if !old.comment().is_empty() {
        z.set_raw_comment(old.comment().into()).map_err(zip_error)?;
    }
    for (i, (key, _, _)) in keys.iter().enumerate() {
        ctx.check()?;
        if gone(key) {
            continue;
        }
        ctx.set_current(key.as_str());
        z.raw_copy_file(old.by_index_raw(i).map_err(zip_error)?).map_err(zip_error)?;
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
    if !vfs.metadata(archive)?.is_same_version(&seen) {
        return Err(VfsError::io(t!("error-archive-changed")).at(archive));
    }
    target.commit(ctx, vfs, archive, true)?;
    if !vfs.capabilities().atomic_create
        && vfs.local_path(archive).is_none()
        && let Some(mode) = seen.mode
    {
        let _ = vfs.set_mode(archive, mode & 0o777);
    }
    run.finish_move(items, &new, opts)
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

/// Everything below the items, named relative to the directory they share.
fn collect(
    ctx: &JobCtx,
    src: &VfsRef,
    items: &[FileEntry],
    prefix: &[OsString],
) -> VfsResult<Vec<Item>> {
    let mut base = items.first().and_then(|e| e.path.parent());
    for e in items {
        while let Some(b) = &base {
            if e.path.starts_with(b) {
                break;
            }
            base = b.parent();
        }
    }
    let mut out = Vec::new();
    walk(
        &**src,
        items.to_vec(),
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
            let rel = base.as_ref().and_then(|b| e.path.relative_to(b));
            let rel = rel.unwrap_or_else(|| vec![e.name.clone()]);
            ctx.add_total(1, if e.meta.kind == FileKind::File { e.meta.size } else { 0 });
            out.push(Item { name: prefix.iter().cloned().chain(rel).collect(), entry: e });
            Ok(true)
        },
    )?;
    Ok(out)
}

/// Names that differ on the disk may be one in the archive, such as `a\b` and
/// `b` in `a`, or two that are not UTF-8. One of the files would be lost.
fn names_differ(kind: ArchiveKind, list: &[Item]) -> VfsResult<()> {
    // Others keep every name as it is.
    if !matches!(kind, ArchiveKind::Zip | ArchiveKind::SevenZ) {
        return Ok(());
    }
    let key = |i: &Item| Tree::key(&shown_name(kind, &i.text())).unwrap_or_default();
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
        let up = k.match_indices('/').skip(1).map(|(n, _)| &k[..n]);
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
}

impl Target {
    fn new(dst: &VfsRef, archive: &VfsPath, temp: &Path) -> VfsResult<Self> {
        let local = dst.local_path(archive);
        let dir = local.as_deref().and_then(Path::parent).unwrap_or(temp);
        Ok(Self { path: uc_io::copy::temp_name(dir), local: local.is_some(), like: None })
    }

    fn file(&self) -> VfsResult<File> {
        self.create(&mut File::options())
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
        })
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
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
    /// Names in a ZIP that the user skipped after an error.
    missed: HashSet<String>,
}

type Input<'a> = Counted<'a, Box<dyn Read + Send>>;

impl<'a> Run<'a> {
    fn open(&mut self, e: &FileEntry) -> VfsResult<Option<Input<'a>>> {
        self.ctx.check()?;
        self.ctx.set_current(e.path.to_string());
        let r = guarded(self.ctx, &mut self.skip, || self.src.open_read(&e.path, 0))?;
        self.skipped += r.is_none() as usize;
        Ok(r.map(|inner| Counted { inner, ctx: self.ctx }))
    }

    fn link(&mut self, e: &FileEntry) -> VfsResult<Option<OsString>> {
        let r = guarded(self.ctx, &mut self.skip, || self.src.read_link(&e.path))?;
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
                .large_file(m.size >= 0xF000_0000 || self.src.converts(&i.entry.path));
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
                    let Some(t) = self.link(&i.entry)? else {
                        self.missed.insert(format!("/{name}"));
                        continue;
                    };
                    z.add_symlink(name, t.to_string_lossy(), o).map_err(zip_error)?;
                }
                _ => {
                    let Some(mut r) = self.open(&i.entry)? else {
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
        for i in list {
            let m = &i.entry.meta;
            let name: PathBuf = i.name.iter().collect();
            let mut h = tar::Header::new_gnu();
            h.set_mode(m.mode.unwrap_or(if m.is_dir() { 0o755 } else { 0o644 }));
            h.set_mtime(seconds(m.modified));
            h.set_size(0);
            match m.kind {
                FileKind::Dir => {
                    h.set_entry_type(tar::EntryType::Directory);
                    t.append_data(&mut h, &name, io::empty())?;
                }
                FileKind::Symlink { .. } => {
                    let Some(to) = self.link(&i.entry)? else { continue };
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
                    let Some(mut r) = self.open(&i.entry)? else {
                        links.retain(|_, p| *p != name);
                        continue;
                    };
                    let (mut size, mut whole) = (m.size, None);
                    // The size in the list is only an estimate then.
                    if self.src.converts(&i.entry.path) {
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

    fn sevenz(&mut self, file: File, list: &[Item], opts: &PackOptions) -> VfsResult<()> {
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
        type Writer = sevenz_rust2::ArchiveWriter<File>;
        let flush = |z: &mut Writer, batch: &mut Vec<(sevenz_rust2::ArchiveEntry, Vec<u8>)>| {
            if batch.is_empty() {
                return Ok(());
            }
            let (e, d): (Vec<_>, Vec<_>) = batch.drain(..).unzip();
            z.push_archive_entries(e, d.into_iter().map(|d| Cursor::new(d).into()).collect())
                .map(drop)
                .map_err(err)
        };
        for i in list {
            let m = &i.entry.meta;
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
            e.windows_attributes = if m.is_dir() { 0x10 } else { 0x20 } | m.readonly as u32;
            if m.mode.is_some() || m.kind.is_symlink() {
                e.windows_attributes |= 0x8000 | (kind | m.mode.unwrap_or(0o777)) << 16;
            }
            match m.kind {
                FileKind::Dir => {
                    z.push_archive_entry::<&[u8]>(e, None).map_err(err)?;
                }
                FileKind::Symlink { .. } => {
                    let Some(t) = self.link(&i.entry)? else { continue };
                    batch.push((e, t.to_string_lossy().into_owned().into_bytes()));
                }
                _ => {
                    let Some(mut r) = self.open(&i.entry)? else { continue };
                    // The size may be only an estimate.
                    let exact = !self.src.converts(&i.entry.path);
                    if m.size == 0 && exact {
                        z.push_archive_entry::<&[u8]>(e, None).map_err(err)?;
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
    fn single(&mut self, file: File, list: &[Item], c: Codec, opts: &PackOptions) -> VfsResult<()> {
        let [i] = list else {
            return Err(VfsError::unsupported("packing more than one file without tar"));
        };
        if i.entry.meta.kind != FileKind::File {
            return Err(VfsError::unsupported("packing anything but a file without tar"));
        }
        let Some(mut r) = self.open(&i.entry)? else { return Err(VfsError::cancelled()) };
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
