use crate::{
    ArchiveKind, Codec,
    codec::{BoxRead, is_empty_tar, is_tar},
    names::{self, OemCodepage},
    parts,
    plugins::{self, Plugged},
    source::{Borrowed, Check, Lent, Source, copy_checked},
    spool::{Pump, Spool},
    tree::{Data, Node, Tree},
};
use jiff::{civil, tz::TimeZone};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    ffi::OsString,
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use uc_core::{vfs::skip, *};
use uc_ops::JobCtx;
use zip::read::{ZipFile, ZipReadOptions};

#[derive(Debug, Clone)]
pub struct ArchiveOptions {
    pub password: Option<String>,
    pub oem: OemCodepage,
    /// For decompressed data. `/tmp` often lives in memory, so the
    /// application passes its cache directory.
    pub temp_dir: PathBuf,
}

impl Default for ArchiveOptions {
    fn default() -> Self {
        Self { password: None, oem: OemCodepage::default(), temp_dir: std::env::temp_dir() }
    }
}

enum Backend {
    Zip(Mutex<zip::ZipArchive<Source>>),
    /// Uncompressed tar. Sparse files are not one range and are read through
    /// the tar reader.
    Tar(Source),
    Single(Source, Codec),
    SevenZ {
        source: Source,
        archive: Arc<sevenz_rust2::Archive>,
        /// Number of files in each block.
        files: Vec<usize>,
        blocks: Mutex<HashMap<usize, Arc<Spool>>>,
    },
    Plugin(Plugged),
    Rar {
        volumes: Arc<Vec<rars::Archive>>,
        names: Arc<HashMap<Vec<u8>, usize>>,
        solid: Option<Mutex<Option<Arc<Spool>>>>,
        /// What the volumes read from.
        files: Vec<Lent>,
    },
}

/// One file as it lies in a tar.
pub(crate) struct TarEntry {
    pub key: Option<String>,
    /// Of a hard link.
    pub target: Option<String>,
    /// With all that belongs to it.
    pub place: std::ops::Range<u64>,
    pub header: tar::Header,
}

/// Read-only view of one archive.
pub struct ArchiveVfs {
    id: String,
    label: String,
    /// The archive file.
    file: (VfsRef, VfsPath),
    kind: ArchiveKind,
    tree: Tree,
    backend: Backend,
    options: ArchiveOptions,
    encrypted: bool,
    /// Size of a single compressed file that is only an estimate.
    size_unknown: bool,
    /// Some file in a tar has holes, which only the reader knows about.
    sparse: bool,
    damage: Vec<String>,
    /// Neither several files nor, but for ZIP, a program that unpacks it.
    whole: bool,
    /// Names that are in a ZIP more than once.
    repeated: HashMap<String, Vec<Version>>,
    /// Of the file when it was listed, unless that was a copy.
    version: Option<FileMetadata>,
}

fn damaged(e: impl std::fmt::Display) -> VfsError {
    VfsError::io(e.to_string())
}

fn need_password(wrong: bool) -> VfsError {
    let m = if wrong { "wrong password" } else { "the archive is encrypted" };
    VfsError::new(VfsErrorKind::Auth, m)
}

pub(crate) fn zip_error(e: zip::result::ZipError) -> VfsError {
    use zip::result::ZipError as E;
    match e {
        E::Io(e) => e.into(),
        E::InvalidPassword => need_password(true),
        E::UnsupportedArchive(m) if m == E::PASSWORD_REQUIRED => need_password(false),
        E::UnsupportedArchive(m) => VfsError::new(VfsErrorKind::Unsupported, m),
        e => damaged(e),
    }
}

pub(crate) fn sevenz_error(e: sevenz_rust2::Error, had_password: bool) -> VfsError {
    use sevenz_rust2::Error as E;
    match e {
        E::Io(e, _) | E::FileOpen(e, _) => e.into(),
        E::PasswordRequired => need_password(false),
        E::MaybeBadPassword(_) => need_password(had_password),
        E::UnsupportedCompressionMethod(m) => {
            VfsError::new(VfsErrorKind::Unsupported, format!("unsupported compression: {m}"))
        }
        e => damaged(e),
    }
}

fn rar_error(e: rars::Error) -> VfsError {
    use rars::ErrorKind as K;
    match e.kind() {
        K::PasswordRequired => need_password(false),
        K::BadPassword => need_password(true),
        K::Cancelled => VfsError::cancelled(),
        K::UnsupportedFeature | K::UnsupportedFormat => {
            VfsError::new(VfsErrorKind::Unsupported, e.to_string())
        }
        _ => damaged(e),
    }
}

fn unix_time(secs: i64, nanos: u32) -> Option<SystemTime> {
    let d = Duration::from_secs(secs.unsigned_abs());
    let t = if secs >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(d)
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(d)
    };
    t?.checked_add(Duration::from_nanos(nanos as u64))
}

/// Metadata from Unix `st_mode`, when the archive has it.
fn file_meta(
    is_dir: bool,
    size: u64,
    mode: Option<u32>,
    modified: Option<SystemTime>,
) -> FileMetadata {
    let mode = mode.filter(|m| m & 0o7777 != 0 || m & 0o170000 != 0);
    let kind = match mode.map(|m| m & 0o170000) {
        _ if is_dir => FileKind::Dir,
        Some(0o120000) => FileKind::Symlink { to_dir: false },
        Some(0o010000) => FileKind::Fifo,
        Some(0o020000) => FileKind::CharDevice,
        Some(0o060000) => FileKind::BlockDevice,
        Some(0o140000) => FileKind::Socket,
        _ => FileKind::File,
    };
    let mut m = FileMetadata::new(kind, if is_dir { 0 } else { size });
    m.mode = mode.map(|m| m & 0o7777);
    m.modified = modified;
    m
}

/// Files up to this size are unpacked at once.
const SMALL: u64 = 64 << 10;

impl ArchiveVfs {
    /// Open `entry` as an archive, by content and not by name. Fails with
    /// `Unsupported` when it is none, and with `Auth` when even the list of
    /// files is encrypted.
    pub fn open(
        vfs: &VfsRef,
        path: &VfsPath,
        options: ArchiveOptions,
        check: Check,
    ) -> VfsResult<Self> {
        // Damaged files may trip a decoder in ways it does not expect.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let mut fetched = None;
            // The user has chosen the plugin for such names. The formats known
            // here do not leave their names to plugins.
            if ArchiveKind::from_name(&name) == Some(ArchiveKind::Plugin)
                && let Some(p) = plugins::by_name(&name)
            {
                match Self::open_plugin(&p, true, vfs, path, &options, &mut fetched, check) {
                    Err(e) if e.kind == VfsErrorKind::Unsupported => {}
                    r => return r,
                }
            }
            let e = match Self::open_inner(vfs, path, options.clone(), check) {
                Err(e) if e.kind == VfsErrorKind::Unsupported => e,
                r => return r,
            };
            for p in plugins::all() {
                // One that does not work must not hide what the file is.
                let a = Self::open_plugin(&p, false, vfs, path, &options, &mut fetched, check);
                if a.is_ok() {
                    return a;
                }
                check()?;
            }
            Err(e)
        }))
        .unwrap_or_else(|_| Err(damaged("the archive is damaged")))
        .map_err(|e| e.at(path))
    }

    fn open_plugin(
        plugin: &config::PluginConfig,
        by_name: bool,
        vfs: &VfsRef,
        path: &VfsPath,
        options: &ArchiveOptions,
        fetched: &mut plugins::Fetched,
        check: Check,
    ) -> VfsResult<Self> {
        let version = Self::version(vfs, path);
        let temp = &options.temp_dir;
        let (p, entries) = Plugged::open(plugin, by_name, vfs, path, temp, fetched, check)?;
        let mut tree = Tree::new();
        for e in entries {
            let is_dir = plugins::is_dir(&e);
            let time = zip::DateTime::try_from_msdos((e.time >> 16) as u16, e.time as u16);
            let mut meta = file_meta(is_dir, e.size, None, time.ok().and_then(dos_time));
            meta.hidden = e.attributes & 2 != 0;
            let data = if is_dir { Data::None } else { Data::Entry(e.index as usize) };
            tree.insert(&e.name.replace('\\', "/"), Node { meta, data, link: None });
        }
        Ok(Self {
            id: Self::id_of(vfs, path),
            label: format!("{}{path}", vfs.label()),
            file: (vfs.clone(), path.clone()),
            kind: ArchiveKind::Plugin,
            tree,
            backend: Backend::Plugin(p),
            options: options.clone(),
            encrypted: false,
            // Some plugins only guess.
            size_unknown: true,
            sparse: false,
            damage: Vec::new(),
            repeated: HashMap::new(),
            version,
            whole: false,
        })
    }

    fn open_inner(
        vfs: &VfsRef,
        path: &VfsPath,
        options: ArchiveOptions,
        check: Check,
    ) -> VfsResult<Self> {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // Look before copying a large remote file for nothing.
        let mut head = Vec::new();
        vfs.open_read(path, 0)?.take(1024).read_to_end(&mut head)?;
        let named = ArchiveKind::from_name(&name);
        let mut kind = ArchiveKind::from_magic(&head)
            .or(named.filter(|k| *k == ArchiveKind::Tar(None) && is_empty_tar(&head)))
            // Self-extracting archives start with a program.
            .or((head.starts_with(b"MZ") || head.starts_with(b"\x7fELF"))
                .then_some(ArchiveKind::Zip))
            // The last part of a divided one starts anywhere.
            .or(name.to_lowercase().ends_with(".zip").then_some(ArchiveKind::Zip))
            .ok_or_else(|| VfsError::new(VfsErrorKind::Unsupported, "not an archive"))?;
        let version = Self::version(vfs, path);
        let (mut source, mut files) = parts::numbered(vfs, path, &options.temp_dir, check)?;
        if kind == ArchiveKind::Zip
            && let Some((all, n)) =
                parts::cut_zip(vfs, path, &mut source, &options.temp_dir, check)?
        {
            (source, files) = (all, n);
        }
        let modified = vfs.symlink_metadata(path).ok().and_then(|m| m.modified);

        let mut a = Self {
            // Exact also for names that are not UTF-8: two archives must not
            // be taken for one. No name contains the zero.
            id: Self::id_of(vfs, path),
            label: format!("{}{path}", vfs.label()),
            file: (vfs.clone(), path.clone()),
            kind,
            tree: Tree::new(),
            backend: Backend::Tar(source.clone()),
            options,
            encrypted: false,
            size_unknown: false,
            sparse: false,
            damage: Vec::new(),
            repeated: HashMap::new(),
            version,
            whole: files == 1,
        };
        if kind == ArchiveKind::Zip
            && ArchiveKind::from_magic(&head).is_none()
            && zip::ZipArchive::new(source.clone()).is_err()
        {
            // Other kinds of archives behind a program.
            let is_open = |s: &Source| {
                let mut h = Vec::new();
                s.clone().take(1024).read_to_end(&mut h).ok()?;
                let k = ArchiveKind::from_magic(&h)?;
                let good = match k {
                    ArchiveKind::SevenZ => {
                        // Also when it needs a password.
                        !matches!(a.load_7z(s.clone()), Err(e) if e.kind != VfsErrorKind::Auth)
                    }
                    _ => true,
                };
                good.then_some(k)
            };
            let mut is_open = is_open;
            let found = parts::behind_program(&source)?;
            let found = found.into_iter().find_map(|s| Some((is_open(&s)?, s)));
            let Some((k, s)) = found else {
                return Err(VfsError::new(VfsErrorKind::Unsupported, "not an archive"));
            };
            (kind, source) = (k, s);
            (a.kind, a.tree, a.whole) = (kind, Tree::new(), false);
        }
        match kind {
            ArchiveKind::Zip => a.load_zip(source)?,
            ArchiveKind::SevenZ => a.load_7z(source)?,
            ArchiveKind::Rar => a.load_rar(vfs, path, source, check)?,
            ArchiveKind::Tar(_) => a.load_tar(source, check)?,
            ArchiveKind::Single(c) => a.load_compressed(source, c, &name, modified, check)?,
            ArchiveKind::Plugin => unreachable!("never found by content here"),
        }
        a.tree.resolve_links();
        Ok(a)
    }

    fn version(vfs: &VfsRef, path: &VfsPath) -> Option<FileMetadata> {
        let c = vfs.capabilities();
        (c.random_access && !c.remote).then(|| vfs.metadata(path).ok()).flatten()
    }
    /// False when the file on the disk is another version by now.
    pub fn is_current(&self) -> bool {
        let now = Self::version(&self.file.0, &self.file.1);
        self.version.as_ref().zip(now).is_none_or(|(a, b)| a.is_same_version(&b))
    }
    /// The one that [`uc_core::Vfs::id`] of the opened archive will tell.
    pub fn id_of(vfs: &VfsRef, path: &VfsPath) -> String {
        format!("archive:{}\0{}", vfs.id(), path.encode())
    }
    /// This program can write such an archive again.
    pub fn can_change(&self) -> bool {
        let kind =
            matches!(self.kind, ArchiveKind::Zip | ArchiveKind::SevenZ | ArchiveKind::Tar(_));
        kind && self.whole && self.file.0.capabilities().write
    }
    pub fn oem(&self) -> OemCodepage {
        self.options.oem
    }
    pub fn file(&self) -> &(VfsRef, VfsPath) {
        &self.file
    }
    pub fn password(&self) -> Option<String> {
        self.options.password.clone()
    }
    /// The file as it is now.
    pub fn again(&self, check: Check) -> VfsResult<Self> {
        Self::open(&self.file.0, &self.file.1, self.options.clone(), check)
    }

    /// All files and directories in it.
    pub(crate) fn entries(&self) -> impl Iterator<Item = FileEntry> {
        let all = self.tree.files().filter(|(k, _)| *k != "/");
        all.map(|(k, n)| FileEntry::new(VfsPath::Posix(k.clone()), n.meta.clone()))
    }

    /// The tar, without its compression.
    pub(crate) fn tar(&self) -> Option<Source> {
        match &self.backend {
            Backend::Tar(s) => Some(s.clone()),
            _ => None,
        }
    }

    pub(crate) fn tar_entries(&self, check: Check) -> VfsResult<Vec<TarEntry>> {
        let Some(source) = self.tar() else { return Ok(Vec::new()) };
        let (mut a, mut raw) = (tar::Archive::new(source.clone()), source);
        let mut out = Vec::new();
        let mut start = 0;
        for e in a.entries_with_seek()? {
            check()?;
            let e = e?;
            let (kind, header) = (e.header().entry_type(), e.header().clone());
            let sparse = kind.is_gnu_sparse();
            let mut data = e.raw_header_position() + 512;
            // More places with data than fit into the header.
            let mut more = sparse && header.as_gnu().is_some_and(|h| h.is_extended());
            while more {
                let mut b = [0; 512];
                raw.seek(SeekFrom::Start(data))?;
                raw.read_exact(&mut b)?;
                data += 512;
                more = b[504] != 0;
            }
            // The other one may be too large for the header.
            let size = if sparse { header.entry_size()? } else { e.size() };
            let link = kind.is_hard_link() || kind.is_symlink();
            let end = data + if link { 0 } else { size.next_multiple_of(512) };
            let key = |b: &[u8]| Tree::key(&names::decode(b, self.options.oem));
            // Global headers and the like carry no file.
            let known = link
                || sparse
                || kind.is_dir()
                || kind.is_file()
                || kind.is_contiguous()
                || kind.is_fifo()
                || kind.is_character_special()
                || kind.is_block_special();
            out.push(TarEntry {
                key: known.then(|| key(&e.path_bytes())).flatten(),
                target: e.link_name_bytes().filter(|_| kind.is_hard_link()).and_then(|l| key(&l)),
                place: start..end,
                header,
            });
            start = end;
        }
        Ok(out)
    }
    pub fn kind(&self) -> ArchiveKind {
        self.kind
    }
    /// Reading some file needs a password.
    pub fn is_encrypted(&self) -> bool {
        self.encrypted
    }
    /// Problems found while opening, such as names leading out of the archive.
    pub fn warnings(&self) -> &[String] {
        &self.tree.warnings
    }

    /// Why the list of files, or their data, is not complete.
    pub fn damage(&self) -> &[String] {
        &self.damage
    }
    fn found_damage(&mut self, why: String) {
        self.tree.warnings.push(why.clone());
        self.damage.push(why);
    }
    /// All files of this name, if there are several. Only the last one is seen.
    /// Known issue: of files with exactly the same name the ZIP library tells
    /// only about the last one, so the others are missing here.
    pub(crate) fn copies(&self, key: &str) -> Option<&[Version]> {
        self.repeated.get(key).map(|v| &v[..])
    }

    /// The place in the archive that a path through linked directories means.
    pub fn stored(&self, path: &VfsPath) -> VfsPath {
        let real = path
            .parent()
            .zip(path.file_name())
            .and_then(|(d, n)| Some(VfsPath::Posix(self.tree.real_path(d.as_posix()?)?).join(n)));
        real.unwrap_or_else(|| path.clone())
    }

    /// The same for a directory that something is put into.
    pub fn stored_dir(&self, path: &VfsPath) -> VfsPath {
        let real = path.as_posix().and_then(|p| self.tree.real_path(p));
        real.map_or_else(|| path.clone(), VfsPath::Posix)
    }

    /// Check the password on the smallest encrypted file, so that a typo shows
    /// up at once and not in the middle of unpacking.
    pub fn check_password(&self, check: Check) -> VfsResult<()> {
        if !self.encrypted {
            return Ok(());
        }
        // In a ZIP each file has a password of its own, or none.
        let mut zip = match &self.backend {
            Backend::Zip(z) => Some(z.lock().clone()),
            _ => None,
        };
        let mut locked = |n: &Node| match (&mut zip, &n.data) {
            (Some(z), Data::Entry(i)) => z.by_index_raw(*i).is_ok_and(|f| f.encrypted()),
            _ => true,
        };
        let smallest = self
            .tree
            .files()
            .filter(|(_, n)| n.meta.kind == FileKind::File && n.meta.size > 0 && locked(n))
            .min_by_key(|(_, n)| n.meta.size);
        if let Some((p, n)) = smallest {
            copy_checked(&mut *self.reader(n)?, &mut io::sink(), check).map_err(|e| {
                // Without a checksum in the header a wrong password shows up
                // as nonsense in the decoder.
                if e.kind == VfsErrorKind::Io { need_password(true) } else { e }.at(p)
            })?;
        }
        Ok(())
    }

    fn load_zip(&mut self, source: Source) -> VfsResult<()> {
        let mut z = zip::ZipArchive::new(source).map_err(|e| match e {
            zip::result::ZipError::InvalidArchive(_) => {
                VfsError::new(VfsErrorKind::Unsupported, format!("not a readable ZIP archive: {e}"))
            }
            e => zip_error(e),
        })?;
        let password = self.options.password.clone();
        let mut copies: HashMap<String, Vec<Version>> = HashMap::new();
        for i in 0..z.len() {
            let f = z.by_index_raw(i).map_err(zip_error)?;
            let name = zip_name(&f, self.options.oem);
            let is_dir = f.is_dir() || name.ends_with('/');
            let modified = zip_modified(&f);
            self.encrypted |= f.encrypted();
            let mode = f.unix_mode();
            let meta = file_meta(is_dir, f.size(), mode, modified);
            let link = (meta.kind.is_symlink() && f.size() <= 4096).then_some(());
            let version = version_of(&f);
            drop(f);
            let link = link.and_then(|()| {
                let mut s = String::new();
                let o = ZipReadOptions::new().password(password.as_ref().map(|p| p.as_bytes()));
                z.by_index_with_options(i, o).ok()?.take(4096).read_to_string(&mut s).ok()?;
                Some(s)
            });
            if let Some(key) = Tree::key(&name).filter(|_| !is_dir) {
                copies.entry(key).or_default().push(version);
            }
            self.tree.insert(&name, Node { meta, data: Data::Entry(i), link });
        }
        copies.retain(|_, v| v.len() > 1);
        self.repeated = copies;
        // Clones are closed until somebody reads from them.
        self.backend = Backend::Zip(Mutex::new(z.clone()));
        Ok(())
    }

    fn load_tar(&mut self, source: Source, check: Check) -> VfsResult<()> {
        let mut a = tar::Archive::new(source.clone());
        for (i, e) in a.entries_with_seek()?.enumerate() {
            check()?;
            let mut e = match e {
                Ok(e) => e,
                // A cut-off archive still shows what is there.
                Err(e) if i > 0 => {
                    self.found_damage(format!("the archive is damaged: {e}"));
                    break;
                }
                Err(e) => return Err(e.into()),
            };
            let h = e.header();
            let kind = h.entry_type();
            let mode = h.mode().ok().map(|m| m & 0o7777);
            let mut mtime = h.mtime().ok().and_then(|t| unix_time(t as i64, 0));
            let name = names::decode(&e.path_bytes(), self.options.oem);
            let target = e.link_name_bytes().map(|l| names::decode(&l, self.options.oem));
            if let Ok(Some(x)) = e.pax_extensions() {
                for x in x.flatten() {
                    if let (Ok("mtime"), Ok(v)) = (x.key(), x.value()) {
                        mtime = pax_time(v).or(mtime);
                    }
                }
            }
            // The oldest format knows directories only by the slash at the end.
            let is_dir = kind.is_dir() || kind.is_file() && name.ends_with('/');
            let type_bits = match kind {
                tar::EntryType::Symlink => 0o120000,
                tar::EntryType::Fifo => 0o010000,
                tar::EntryType::Char => 0o020000,
                tar::EntryType::Block => 0o060000,
                tar::EntryType::Link => {
                    self.tree.insert_hard_link(&name, target.as_deref().unwrap_or(""));
                    continue;
                }
                k if k.is_dir() || k.is_file() || k.is_contiguous() || k.is_gnu_sparse() => {
                    0o100000
                }
                // Global headers and the like carry no file.
                _ => continue,
            };
            let data = match kind {
                k if k.is_gnu_sparse() => Data::Entry(i),
                k if (k.is_file() || k.is_contiguous()) && !is_dir => {
                    Data::Range(e.raw_file_position(), e.size())
                }
                _ => Data::None,
            };
            self.sparse |= kind.is_gnu_sparse();
            let mut meta =
                file_meta(is_dir, e.size(), Some(mode.unwrap_or(0o644) | type_bits), mtime);
            if kind.is_symlink() {
                meta.size = 0;
            }
            self.tree
                .insert(&name, Node { meta, data, link: target.filter(|_| kind.is_symlink()) });
        }
        self.backend = Backend::Tar(source.clone());
        Ok(())
    }

    /// A compressed tar is unpacked once as a whole: listing it needs all of
    /// the data anyway, and the files are then available at once.
    fn load_compressed(
        &mut self,
        source: Source,
        codec: Codec,
        name: &str,
        modified: Option<SystemTime>,
        check: Check,
    ) -> VfsResult<()> {
        let mut r = codec.decoder(source.clone())?;
        let mut head = Vec::new();
        (&mut r).take(512).read_to_end(&mut head)?;
        let named = matches!(ArchiveKind::from_name(name), Some(ArchiveKind::Tar(_)));
        if is_tar(&head) || named && is_empty_tar(&head) {
            self.kind = ArchiveKind::Tar(Some(codec));
            let mut t = tempfile::NamedTempFile::new_in(&self.options.temp_dir)?;
            t.write_all(&head)?;
            if let Err(e) = copy_checked(&mut *r, &mut t, check) {
                if matches!(e.kind, VfsErrorKind::Cancelled | VfsErrorKind::NoSpace) {
                    return Err(e);
                }
                self.found_damage(format!("the archive is damaged: {e}"));
            }
            return self.load_tar(Source::from_temp(t)?, check);
        }
        // The formats do not say how large the content is. Small files are
        // decoded to find out, others get an estimate.
        let size = if source.len <= 16 << 20 {
            match copy_checked(&mut *r, &mut io::sink(), check) {
                Ok(n) => Some(n + head.len() as u64),
                Err(e) if e.is_cancelled() => return Err(e),
                Err(e) => {
                    self.found_damage(format!("the archive is damaged: {e}"));
                    None
                }
            }
        } else {
            None
        };
        self.size_unknown = size.is_none();
        let ext = format!(".{}", codec.extension());
        let inner = match name.to_ascii_lowercase().strip_suffix(&ext) {
            Some(n) if !n.is_empty() => name[..n.len()].to_string(),
            _ => format!("{name}.out"),
        };
        let meta = file_meta(false, size.unwrap_or(source.len), None, modified);
        self.tree.insert(&inner, Node { meta, data: Data::Entry(0), link: None });
        self.backend = Backend::Single(source.clone(), codec);
        Ok(())
    }

    /// By the path of the file; only a 7z has them.
    pub(crate) fn attributes_7z(&self) -> HashMap<String, u32> {
        let Backend::SevenZ { archive, .. } = &self.backend else { return HashMap::new() };
        let files = archive.files.iter().filter(|f| f.has_windows_attributes);
        files
            .filter_map(|f| {
                let key = Tree::key(&shown_name(ArchiveKind::SevenZ, &f.name))?;
                Some((key, f.windows_attributes))
            })
            .collect()
    }

    fn password_7z(&self) -> sevenz_rust2::Password {
        sevenz_rust2::Password::new(self.options.password.as_deref().unwrap_or(""))
    }

    fn load_7z(&mut self, mut source: Source) -> VfsResult<()> {
        let had = self.options.password.is_some();
        let a = sevenz_rust2::Archive::read(&mut source, &self.password_7z())
            .map_err(|e| sevenz_error(e, had))?;
        for (i, f) in a.files.iter().enumerate() {
            if f.is_anti_item {
                continue;
            }
            // p7zip keeps the Unix mode in the upper half of the attributes.
            let mode = (f.has_windows_attributes && f.windows_attributes & 0x8000 != 0)
                .then_some(f.windows_attributes >> 16);
            let modified = f.has_last_modified_date.then(|| f.last_modified_date.into());
            let mut meta = file_meta(f.is_directory, f.size, mode, modified);
            meta.hidden = f.has_windows_attributes && f.windows_attributes & 2 != 0;
            meta.readonly = f.has_windows_attributes && f.windows_attributes & 1 != 0;
            self.encrypted |= f.has_stream && a.is_file_encrypted(i);
            let data = if f.has_stream { Data::Entry(i) } else { Data::None };
            self.tree
                .insert(&shown_name(ArchiveKind::SevenZ, &f.name), Node { meta, data, link: None });
        }
        let mut files = vec![0; a.blocks.len()];
        a.stream_map.file_block_index.iter().flatten().for_each(|b| files[*b] += 1);
        let (source, archive) = (source.clone(), Arc::new(a));
        self.backend = Backend::SevenZ { source, archive, files, blocks: Mutex::default() };
        Ok(())
    }

    fn load_rar(
        &mut self,
        vfs: &VfsRef,
        path: &VfsPath,
        source: Source,
        check: Check,
    ) -> VfsResult<()> {
        let pw = self.options.password.clone().map(String::into_bytes);
        let options = || rars::ArchiveReadOptions::with_optional_password(pw.as_deref());
        let mut files = Borrowed(Vec::new());
        let mut read = |s| {
            let s = Lent::new(s);
            files.0.push(s.clone());
            rars::ArchiveReader::read_reader_with_options(s, options()).map_err(rar_error)
        };
        let mut volumes = vec![read(source)?];
        if volumes[0].is_volume() {
            if volumes[0].is_first_volume() == Some(false) {
                return Err(VfsError::io(
                    "this is a later part of the archive, open the first one",
                ));
            }
            let dir = path.parent().unwrap_or_else(|| vfs.root());
            let first = PathBuf::from(path.file_name().unwrap_or_default());
            while volumes.last().and_then(|v| v.has_next_volume()) != Some(false) {
                let next = volumes[0]
                    .volume_path(&first, volumes.len())
                    .and_then(|p| p.file_name().map(|n| dir.join(n)));
                let Some(p) = next.filter(|p| vfs.exists(p).unwrap_or(false)) else {
                    self.found_damage(format!(
                        "part {} of the archive is missing",
                        volumes.len() + 1
                    ));
                    break;
                };
                volumes.push(read(Source::open(vfs, &p, &self.options.temp_dir, check)?)?);
            }
        }
        let members: Vec<rars::ArchiveMember> = if volumes.len() == 1 {
            volumes[0].members().collect()
        } else {
            rars::volume_members(&volumes).map_err(rar_error)?
        };
        let encoding = volumes[0].detect_legacy_name_encoding();
        let mut names = HashMap::new();
        for (i, m) in members.iter().enumerate() {
            let name = match m.decoded_name(encoding) {
                Ok(n) => String::from_utf8_lossy(&n).into_owned(),
                Err(_) => names::decode(&m.meta.name, self.options.oem),
            };
            // RAR 5 always uses `/`; there a backslash belongs to the name.
            let name = if matches!(volumes[0], rars::Archive::Rar50Plus(_)) {
                name
            } else {
                name.replace('\\', "/")
            };
            names.insert(m.meta.name.clone(), i);
            self.encrypted |= m.meta.is_encrypted;
            let modified = m.times().ok().and_then(|t| t.modified);
            let modified = modified.and_then(|t| unix_time(t.unix_seconds(), t.nanoseconds()));
            let unix = m.meta.attr_source() == rars::AttrSource::Unix;
            let mode = unix.then_some(m.meta.file_attr as u32);
            let mut meta = file_meta(m.meta.is_directory, m.meta.unpacked_size, mode, modified);
            let mut link = None;
            if let Some(r) = m.readable_redirection() {
                let target = String::from_utf8_lossy(&r.target_name).into_owned();
                if r.redirection_type >= 4 {
                    // Hard links and references to an identical file.
                    self.tree.insert_hard_link(&name, &target);
                    continue;
                }
                meta.kind = FileKind::Symlink { to_dir: false };
                meta.size = 0;
                link = Some(target.replace('\\', "/"));
            }
            let data = if m.meta.has_payload() { Data::Entry(i) } else { Data::None };
            self.tree.insert(&name, Node { meta, data, link });
        }
        let solid = volumes.len() > 1
            || volumes[0].has_solid_flag()
            || members.iter().any(|m| m.is_solid());
        self.backend = Backend::Rar {
            volumes: Arc::new(volumes),
            names: Arc::new(names),
            solid: solid.then(Mutex::default),
            files: files.0.clone(),
        };
        Ok(())
    }

    /// The entry itself; the way to it may lead through linked directories.
    fn node(&self, path: &VfsPath) -> VfsResult<&Node> {
        self.tree.get(path).or_else(|_| self.tree.get(&self.stored(path)))
    }

    fn reader(&self, node: &Node) -> VfsResult<BoxRead> {
        let password = self.options.password.clone();
        let index = match node.data {
            Data::None => return Ok(Box::new(io::empty())),
            Data::Entry(i) => i,
            Data::Range(start, len) => {
                let Backend::Tar(s) = &self.backend else { return Err(damaged("no such data")) };
                let mut s = s.clone();
                s.seek(SeekFrom::Start(start))?;
                return Ok(Box::new(Exactly { inner: s, left: len }));
            }
        };
        match &self.backend {
            Backend::Zip(z) => {
                let mut z = z.lock().clone();
                let mut unpack = move |w: &mut dyn io::Write, most: u64| {
                    let pw = password.as_ref().map(|p| p.as_bytes());
                    let o = ZipReadOptions::new().password(pw);
                    let f = z.by_index_with_options(index, o).map_err(zip_error)?;
                    copy_checked(&mut f.take(most), w, &|| Ok(()))
                };
                // A thread for each of many small files would take longer than
                // the files. The size may be a lie.
                if node.meta.size <= SMALL {
                    let mut b = Vec::with_capacity(node.meta.size as usize);
                    if unpack(&mut b, SMALL + 1)? <= SMALL {
                        return Ok(Box::new(io::Cursor::new(b)));
                    }
                }
                Ok(Box::new(Pump::start(move |w| unpack(w, u64::MAX).map(drop))?))
            }
            Backend::Tar(s) => {
                let s = s.clone();
                Ok(Box::new(Pump::start(move |w| {
                    let mut a = tar::Archive::new(s);
                    let e = a.entries_with_seek()?.nth(index);
                    copy_checked(
                        &mut e.ok_or_else(|| damaged("entry not found"))??,
                        w,
                        &|| Ok(()),
                    )?;
                    Ok(())
                })?))
            }
            Backend::Single(s, c) => Ok(c.decoder(s.clone())?),
            Backend::Plugin(p) => Ok(Box::new(p.read(index as u32)?)),
            Backend::SevenZ { source, archive, files, blocks } => {
                let block = archive.stream_map.file_block_index[index]
                    .ok_or_else(|| damaged("the file has no data"))?;
                let first = archive.stream_map.block_first_file_index[block];
                let source = Lent::new(source.clone());
                let (lent, archive, pw) =
                    (vec![source.clone()], archive.clone(), self.password_7z());
                let mut source = source;
                let had = password.is_some();
                let mut decode =
                    move |each: &mut dyn FnMut(usize, &mut dyn Read) -> VfsResult<()>| {
                        let threads = std::thread::available_parallelism()
                            .map_or(1, |n| n.get())
                            .min(16) as u32;
                        let d = sevenz_rust2::BlockDecoder::new(
                            threads,
                            block,
                            &archive,
                            &pw,
                            &mut source,
                        );
                        let mut i = first;
                        let mut own = None;
                        let r = d.for_each_entries(&mut |e, r| {
                            if e.has_stream
                                && let Err(e) = each(i, r)
                            {
                                own = Some(e);
                                return Ok(false);
                            }
                            i += 1;
                            Ok(true)
                        });
                        match own {
                            Some(e) => Err(e),
                            None => r.map(drop).map_err(|e| sevenz_error(e, had)),
                        }
                    };
                if files[block] == 1 {
                    return Ok(Box::new(Pump::start(move |w| {
                        decode(&mut |i, r| {
                            if i == index {
                                copy_checked(r, w, &|| Ok(()))?;
                            }
                            Ok(())
                        })
                    })?));
                }
                let spool = {
                    let mut b = blocks.lock();
                    match b.get(&block) {
                        Some(s) => s.clone(),
                        None => {
                            let s = Spool::start(&self.options.temp_dir, lent, move |w| {
                                decode(&mut |i, r| w.entry(i, r))
                            })?;
                            b.entry(block).or_insert(Arc::new(s)).clone()
                        }
                    }
                };
                Ok(Box::new(spool.read(index)))
            }
            Backend::Rar { volumes, names, solid, files } => {
                let pw = password.map(String::into_bytes);
                let Some(solid) = solid else {
                    let o = rars::ArchiveReadOptions::with_optional_password(pw.as_deref());
                    let files = Borrowed(files.clone());
                    let member = volumes[0].open_member(index, o).map_err(rar_error)?;
                    return Ok(Box::new(RarReader(member, files)));
                };
                let mut s = solid.lock();
                let spool = match &*s {
                    Some(s) => s.clone(),
                    None => {
                        let (volumes, names) = (volumes.clone(), names.clone());
                        let files = files.clone();
                        let new = Spool::start(&self.options.temp_dir, files, move |w| {
                            let o = rars::ArchiveReadOptions::with_optional_password(pw.as_deref());
                            // A file is complete once the next one starts.
                            let mut open: Option<(usize, u64)> = None;
                            rars::extract_volumes_to_with_options(&volumes, o, |m| {
                                w.check().map_err(io::Error::from)?;
                                let at = w.position()?;
                                if let Some((i, start)) = open.take() {
                                    w.ready(i, start, at - start);
                                }
                                open = names.get(&m.name).map(|i| (*i, at));
                                Ok(Box::new(w.clone()))
                            })
                            .map_err(rar_error)?;
                            if let Some((i, start)) = open {
                                w.ready(i, start, w.position()? - start);
                            }
                            Ok(())
                        })?;
                        s.insert(Arc::new(new)).clone()
                    }
                };
                drop(s);
                Ok(Box::new(spool.read(index)))
            }
        }
    }
}

/// Keeps the kind of an archive error (wrong password, cancelled).
struct RarReader(rars::MemberReader, #[allow(dead_code)] Borrowed);

impl Read for RarReader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b).map_err(|e| {
            let inner = e.get_ref().and_then(|i| i.downcast_ref::<rars::Error>());
            match inner {
                Some(r) => rar_error(r.clone()).into(),
                None => e,
            }
        })
    }
}

/// A file that lies in the archive as it is.
struct Window {
    inner: Source,
    start: u64,
    len: u64,
    pos: u64,
}

impl Read for Window {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let max = self.len.saturating_sub(self.pos).min(b.len() as u64) as usize;
        if max == 0 {
            return Ok(0);
        }
        let n = self.inner.read(&mut b[..max])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Window {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        let to = match p {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
        };
        self.pos = to.ok_or(io::ErrorKind::InvalidInput)?;
        // Further than the end is allowed; reading finds nothing there.
        self.inner.seek(SeekFrom::Start(self.start + self.pos.min(self.len)))?;
        Ok(self.pos)
    }
}

/// Reports a cut-off archive instead of a shorter file.
struct Exactly {
    inner: Source,
    left: u64,
}

impl Read for Exactly {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let max = self.left.min(b.len() as u64) as usize;
        if max == 0 {
            return Ok(0);
        }
        let n = self.inner.read(&mut b[..max])?;
        if n == 0 {
            return Err(io::Error::other("the archive ends in the middle of this file"));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// ZIP and old RAR keep local time without a zone.
fn dos_time(t: zip::DateTime) -> Option<SystemTime> {
    let (month, day) = (t.month() as i8, t.day() as i8);
    let (h, m, s) = (t.hour() as i8, t.minute() as i8, t.second() as i8);
    let t = civil::DateTime::new(t.year() as i16, month, day, h, m, s, 0).ok()?;
    TimeZone::system().to_timestamp(t).ok()?.try_into().ok()
}

fn pax_time(v: &str) -> Option<SystemTime> {
    let (s, frac) = v.split_once('.').unwrap_or((v, ""));
    let nanos: u32 = format!("{frac:0<9}").get(..9)?.parse().ok()?;
    let secs: i64 = s.parse().ok()?;
    // -1.5 is written as "-1.5" but the fraction counts forward from -2.
    if secs < 0 && nanos > 0 {
        unix_time(secs - 1, 1_000_000_000 - nanos)
    } else {
        unix_time(secs, nanos)
    }
}

impl Vfs for ArchiveVfs {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn label(&self) -> String {
        self.label.clone()
    }
    fn capabilities(&self) -> VfsCapabilities {
        // Files in a plain tar are there as they are.
        let plain = matches!(self.backend, Backend::Tar(_)) && !self.sparse;
        VfsCapabilities { random_access: plain, ..VfsCapabilities::READ_ONLY }
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }
    fn read_dir(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        self.tree.list(path)
    }
    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        Ok(self.node(path)?.meta.clone())
    }
    fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        match path.as_posix().and_then(|p| self.tree.follow(p)) {
            Some(n) => Ok(n.meta.clone()),
            None => Err(VfsError::new(VfsErrorKind::NotFound, "not in the archive").at(path)),
        }
    }
    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        let n = path.as_posix().and_then(|p| self.tree.follow(p));
        let n =
            n.ok_or_else(|| VfsError::new(VfsErrorKind::NotFound, "not in the archive").at(path))?;
        if n.meta.is_dir() {
            return Err(VfsError::new(VfsErrorKind::IsADirectory, "is a directory").at(path));
        }
        let mut r = self.reader(n).map_err(|e| e.at(path))?;
        skip(&mut *r, offset)?;
        Ok(r)
    }
    /// For the viewer; unpacks the file first, unless it is stored as it is.
    fn open_seek(&self, path: &VfsPath) -> VfsResult<Box<dyn ReadSeek>> {
        if let Some(n) = path.as_posix().and_then(|p| self.tree.follow(p))
            && let (Data::Range(start, len), Backend::Tar(s)) = (&n.data, &self.backend)
        {
            let mut w = Window { inner: s.clone(), start: *start, len: *len, pos: 0 };
            w.rewind()?;
            return Ok(Box::new(w));
        }
        let mut t = tempfile::tempfile_in(&self.options.temp_dir)?;
        copy_checked(&mut *self.open_read(path, 0)?, &mut t, &|| Ok(()))?;
        t.rewind()?;
        Ok(Box::new(t))
    }
    fn read_link(&self, path: &VfsPath) -> VfsResult<OsString> {
        let n = self.node(path)?;
        if !n.meta.kind.is_symlink() {
            return Err(VfsError::new(VfsErrorKind::InvalidInput, "not a symbolic link").at(path));
        }
        if let Some(l) = &n.link {
            return Ok(l.into());
        }
        let mut s = Vec::new();
        self.reader(n)?.take(4096).read_to_end(&mut s)?;
        Ok(names::decode(&s, self.options.oem).into())
    }
    fn converts(&self, _path: &VfsPath) -> bool {
        self.size_unknown
    }
    fn leave(&self) -> Option<(VfsRef, VfsPath, Option<OsString>)> {
        Some((self.file.0.clone(), self.file.1.parent()?, self.file.1.file_name()))
    }
}

/// What tells two files of one name in a ZIP apart: size, time and checksum.
pub(crate) type Version = (u64, Option<SystemTime>, u32);

pub(crate) fn version_of<R: Read>(f: &ZipFile<'_, R>) -> Version {
    (f.size(), zip_modified(f), f.crc32())
}

pub(crate) fn zip_modified<R: Read>(f: &ZipFile<'_, R>) -> Option<SystemTime> {
    let exact = f.extra_data_fields().find_map(|x| match x {
        zip::ExtraField::ExtendedTimestamp(t) => t.mod_time(),
        _ => None,
    });
    exact.and_then(|t| unix_time(t as i64, 0)).or_else(|| f.last_modified().and_then(dos_time))
}

pub(crate) fn zip_name<R: Read>(f: &ZipFile<'_, R>, oem: crate::OemCodepage) -> String {
    let unicode = f.extra_data_fields().any(|x| matches!(x, zip::ExtraField::UnicodePath(_)));
    let name = match f.name() {
        Ok(n) if unicode => n.into_owned(),
        _ => names::decode(f.name_raw(), oem),
    };
    shown_name(ArchiveKind::Zip, &name)
}

/// The path that a stored name is read as. Some Windows programs store `\` in a
/// ZIP, against the specification.
pub(crate) fn shown_name(kind: ArchiveKind, name: &str) -> String {
    match kind {
        ArchiveKind::SevenZ => name.replace('\\', "/"),
        ArchiveKind::Zip if !name.contains('/') => name.replace('\\', "/"),
        _ => name.into(),
    }
}

/// Alt+Shift+F9: decode everything and compare checksums. Returns the damaged
/// files.
pub fn test(ctx: &JobCtx, a: &ArchiveVfs) -> VfsResult<Vec<VfsError>> {
    test_some(ctx, a, &|_| true)
}

pub(crate) fn test_some(
    ctx: &JobCtx,
    a: &ArchiveVfs,
    which: &dyn Fn(&str) -> bool,
) -> VfsResult<Vec<VfsError>> {
    let mut files: Vec<_> = a
        .tree
        .files()
        .filter(|(p, n)| n.meta.kind == FileKind::File && which(p))
        .map(|(p, n)| {
            let order = match n.data {
                Data::Entry(i) => i as u64,
                Data::Range(p, _) => p,
                Data::None => 0,
            };
            (order, p, n)
        })
        .collect();
    // In archive order, so that solid archives are read once.
    files.sort_by_key(|f| (f.0, f.1));
    ctx.add_total(files.len() as u64, files.iter().map(|f| f.2.meta.size).sum());
    let mut bad: Vec<_> = a.damage.iter().map(|d| VfsError::io(d.clone())).collect();
    let mut buf = vec![0; 256 << 10];
    for (_, p, n) in files {
        ctx.set_current(p);
        let r = (|| {
            let mut r = a.reader(n)?;
            let mut total = 0;
            loop {
                let k = match r.read(&mut buf) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                        ctx.check()?;
                        continue;
                    }
                    k => k?,
                };
                if k == 0 {
                    break;
                }
                total += k as u64;
                ctx.advance(k as u64)?;
            }
            if total != n.meta.size && !a.size_unknown {
                return Err(damaged("wrong size"));
            }
            Ok(())
        })();
        match r {
            Ok(()) => ctx.file_done(),
            Err(e) if matches!(e.kind, VfsErrorKind::Cancelled | VfsErrorKind::Auth) => {
                return Err(e);
            }
            Err(e) => bad.push(e.at(p)),
        }
    }
    Ok(bad)
}
