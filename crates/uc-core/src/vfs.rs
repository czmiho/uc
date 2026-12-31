use crate::{Accounts, VfsError, VfsPath, VfsResult};
use std::{
    ffi::OsString,
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::Arc,
    time::SystemTime,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    File,
    Dir,
    /// `to_dir`: the link resolves to a directory. Dangling links have it false.
    Symlink {
        to_dir: bool,
    },
    Fifo,
    Socket,
    BlockDevice,
    CharDevice,
    Other,
}

impl FileKind {
    /// Opening it for reading may block forever or have side effects.
    pub fn is_special(self) -> bool {
        matches!(
            self,
            Self::Fifo | Self::Socket | Self::BlockDevice | Self::CharDevice | Self::Other
        )
    }
    /// Can a panel enter it?
    pub fn is_dir_like(self) -> bool {
        matches!(self, Self::Dir | Self::Symlink { to_dir: true })
    }
    pub fn is_symlink(self) -> bool {
        matches!(self, Self::Symlink { .. })
    }
}

/// Identity of a file on this machine: (device, inode) or the Windows
/// (volume serial, file index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
    /// When it was created, in nanoseconds; 0 where that is not known. A new
    /// file often gets the number of one that was just deleted.
    pub born: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileMetadata {
    pub kind: FileKind,
    pub size: u64,
    /// Bytes really occupied; smaller than `size` for sparse files.
    pub allocated: Option<u64>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    /// Unix permission bits, including setuid/setgid/sticky.
    pub mode: Option<u32>,
    /// User and group, by number.
    pub owner: Option<(u32, u32)>,
    /// Attributes of Windows.
    pub attributes: Option<u32>,
    pub readonly: bool,
    pub hidden: bool,
    pub id: Option<FileId>,
    pub nlink: u64,
    /// Only the name is known, the system refused to tell anything else.
    pub unknown: bool,
}

impl FileMetadata {
    pub fn new(kind: FileKind, size: u64) -> Self {
        Self {
            kind,
            size,
            allocated: None,
            modified: None,
            accessed: None,
            mode: None,
            owner: None,
            attributes: None,
            readonly: false,
            hidden: false,
            id: None,
            nlink: 1,
            unknown: false,
        }
    }
    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Dir
    }
    /// As far as can be told, the same file with the same content.
    /// Directories have no version, only an identity.
    pub fn is_same_version(&self, o: &Self) -> bool {
        let id = self.id.is_none() || o.id.is_none() || self.id == o.id;
        let content = (self.size, self.modified) == (o.size, o.modified);
        self.kind == o.kind && id && (self.is_dir() || content)
    }
    /// As far as can be told, this is the same file or directory, whatever has
    /// happened to its content.
    pub fn is_same_file(&self, o: &Self) -> bool {
        let id = self.id.is_none() || o.id.is_none() || self.id == o.id;
        // Some network disks number the same file differently each time.
        let content = || self.size == o.size && self.modified == o.modified;
        (id || content()) && std::mem::discriminant(&self.kind) == std::mem::discriminant(&o.kind)
    }
    pub fn is_executable(&self) -> bool {
        self.kind == FileKind::File && self.mode.is_some_and(|m| m & 0o111 != 0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    pub name: OsString,
    pub path: VfsPath,
    pub meta: FileMetadata,
    /// Shown instead of the name in flat lists (search results, branch view).
    pub label: Option<String>,
}

impl FileEntry {
    pub fn new(path: VfsPath, meta: FileMetadata) -> Self {
        Self { name: path.file_name().unwrap_or_default(), path, meta, label: None }
    }
    pub fn display_name(&self) -> String {
        self.label.clone().unwrap_or_else(|| self.name.to_string_lossy().into_owned())
    }
    /// Name without extension, and the extension. Directories and dotfiles
    /// such as `.bashrc` have no extension.
    pub fn split_name(&self) -> (String, String) {
        let name = self.display_name();
        if self.meta.kind.is_dir_like() {
            return (name, String::new());
        }
        split_extension(&name)
    }
}

pub fn split_extension(name: &str) -> (String, String) {
    let base = name.rfind(['/', '\\']).map_or(0, |i| i + 1);
    match name[base..].rfind('.') {
        Some(i) if i > 0 => (name[..base + i].into(), name[base + i + 1..].into()),
        _ => (name.into(), String::new()),
    }
}

/// What a backend can do. The operation engine reads these instead of
/// special-casing protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsCapabilities {
    pub write: bool,
    pub rename: bool,
    /// `rename` copies the data on the server and deletes the original.
    pub rename_copies: bool,
    pub symlink: bool,
    pub chmod: bool,
    /// `set_owner` works, given the rights.
    pub chown: bool,
    pub set_times: bool,
    pub trash: bool,
    /// `open_read` can start in the middle without reading what is before.
    pub read_from: bool,
    /// `create` can go on at the end of a file.
    pub append: bool,
    /// What `create` writes appears only after `finish`; dropped before that,
    /// it leaves everything as it was.
    pub atomic_create: bool,
    pub random_access: bool,
    /// Data travels over a network or through one connection: use one queue.
    pub remote: bool,
    /// Entries belong to several directories (search results).
    pub virtual_list: bool,
}

impl VfsCapabilities {
    pub const READ_ONLY: Self = Self {
        write: false,
        rename: false,
        rename_copies: false,
        symlink: false,
        chmod: false,
        chown: false,
        set_times: false,
        trash: false,
        read_from: false,
        append: false,
        atomic_create: false,
        random_access: false,
        remote: false,
        virtual_list: false,
    };
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CreateOptions {
    /// Replace an existing file. When false, creation is exclusive and fails
    /// with `AlreadyExists`, so a file that appeared meanwhile is never lost.
    pub overwrite: bool,
    /// Continue an existing file at this offset.
    pub append_at: Option<u64>,
    pub size_hint: Option<u64>,
    pub mode: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceInfo {
    pub total: u64,
    pub free: u64,
}

pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// A file being written. Dropping it without `finish` leaves a partial file
/// that the caller must remove, unless the backend has `atomic_create`.
pub trait VfsWrite: Write + Send {
    /// Like `write_all`, for servers that take much at once: `check` is asked
    /// now and then whether to go on.
    fn write_while(&mut self, b: &[u8], _check: &dyn Fn(u64) -> VfsResult<()>) -> VfsResult<()> {
        Ok(self.write_all(b)?)
    }
    /// Flush and report errors that a drop would hide.
    fn finish(self: Box<Self>) -> VfsResult<()>;
    /// The same when it may take long: some servers get the file only now.
    /// `check` is told how many bytes are to be sent next.
    fn finish_while(self: Box<Self>, _check: &dyn Fn(u64) -> VfsResult<()>) -> VfsResult<()> {
        self.finish()
    }
}

impl VfsWrite for std::fs::File {
    fn finish(mut self: Box<Self>) -> VfsResult<()> {
        self.flush()?;
        Ok(())
    }
}

pub type VfsRef = Arc<dyn Vfs>;

/// One storage backend. Calls block; run them off the UI thread.
pub trait Vfs: Send + Sync {
    /// Stable identity; two handles with the same id see the same files.
    fn id(&self) -> String;
    /// Prefix shown before the path, e.g. `sftp://user@host`. Empty for local.
    fn label(&self) -> String {
        String::new()
    }
    fn capabilities(&self) -> VfsCapabilities;
    /// Which file of which server it is, for servers that can be reached in
    /// more than one way. The same for two different files only when their
    /// servers call themselves the same.
    fn address(&self, _path: &VfsPath) -> Option<String> {
        None
    }
    fn root(&self) -> VfsPath;

    fn read_dir(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>>;
    /// Metadata of the entry itself; symlinks are not followed.
    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata>;
    /// Metadata of the target of a symlink.
    fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        self.symlink_metadata(path)
    }

    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>>;
    fn open_seek(&self, path: &VfsPath) -> VfsResult<Box<dyn ReadSeek>> {
        Err(VfsError::unsupported("random access").at(path))
    }
    fn create(&self, path: &VfsPath, _opts: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        Err(VfsError::unsupported("writing").at(path))
    }
    fn mkdir(&self, path: &VfsPath) -> VfsResult<()> {
        Err(VfsError::unsupported("creating directories").at(path))
    }
    fn remove_file(&self, path: &VfsPath) -> VfsResult<()> {
        Err(VfsError::unsupported("deleting").at(path))
    }
    fn remove_dir(&self, path: &VfsPath) -> VfsResult<()> {
        Err(VfsError::unsupported("deleting").at(path))
    }
    /// Must fail with `AlreadyExists` when the target exists and `overwrite`
    /// is false, and with `CrossDevice` when a copy is needed instead.
    fn rename(&self, from: &VfsPath, _to: &VfsPath, _overwrite: bool) -> VfsResult<()> {
        Err(VfsError::unsupported("renaming").at(from))
    }
    /// Copy one file without its data travelling here and back. The same rules
    /// as for `rename`; `Unsupported` means to copy it in the usual way.
    fn copy_file(&self, from: &VfsPath, _to: &VfsPath, _overwrite: bool) -> VfsResult<()> {
        Err(VfsError::unsupported("copying on the server").at(from))
    }
    fn read_link(&self, path: &VfsPath) -> VfsResult<OsString> {
        Err(VfsError::unsupported("symbolic links").at(path))
    }
    fn symlink(&self, _target: &OsString, link: &VfsPath) -> VfsResult<()> {
        Err(VfsError::unsupported("symbolic links").at(link))
    }
    fn set_mode(&self, path: &VfsPath, _mode: u32) -> VfsResult<()> {
        Err(VfsError::unsupported("changing permissions").at(path))
    }
    /// `None` stays as it is. A link itself changes, not what it points to.
    fn set_owner(&self, path: &VfsPath, _uid: Option<u32>, _gid: Option<u32>) -> VfsResult<()> {
        Err(VfsError::unsupported("changing the owner").at(path))
    }
    fn accounts(&self) -> VfsResult<Accounts> {
        Err(VfsError::unsupported("listing users"))
    }
    /// Attributes of Windows to add and to take away.
    fn set_attributes(&self, path: &VfsPath, _set: u32, _clear: u32) -> VfsResult<()> {
        Err(VfsError::unsupported("changing attributes").at(path))
    }
    fn set_modified(&self, path: &VfsPath, _time: SystemTime) -> VfsResult<()> {
        Err(VfsError::unsupported("changing timestamps").at(path))
    }
    /// Has the server a language of its own that the user may speak?
    fn takes_commands(&self) -> bool {
        false
    }
    /// Its answer, whatever it is.
    fn command(&self, _dir: &VfsPath, _line: &str) -> VfsResult<String> {
        Err(VfsError::unsupported("sending commands"))
    }
    /// Not every disk has a trash.
    fn has_trash(&self, _path: &VfsPath) -> bool {
        self.capabilities().trash
    }

    fn trash(&self, path: &VfsPath) -> VfsResult<()> {
        Err(VfsError::unsupported("trash").at(path))
    }
    fn space(&self, _path: &VfsPath) -> VfsResult<Option<SpaceInfo>> {
        Ok(None)
    }
    /// Bytes that this entry itself takes on the disk.
    fn allocated(&self, _path: &VfsPath) -> Option<u64> {
        None
    }
    /// Do the naming rules of Windows apply in this directory (NTFS, FAT, SMB)?
    fn windows_names(&self, _dir: &VfsPath) -> bool {
        false
    }
    /// The real file behind `path`, when there is one on a local disk.
    fn local_path(&self, _path: &VfsPath) -> Option<PathBuf> {
        None
    }
    /// Does a transfer change the content, so that sizes do not match (FTP
    /// text mode)?
    fn converts(&self, _path: &VfsPath) -> bool {
        false
    }

    /// Where `..` leads from the root of a file system that lies inside another
    /// one: directory, and the name to put the cursor on.
    fn leave(&self) -> Option<(VfsRef, VfsPath, Option<OsString>)> {
        None
    }

    /// For virtual lists: the file system that really holds the entries.
    /// Operations always work on that one.
    fn underlying(&self) -> Option<VfsRef> {
        None
    }

    fn exists(&self, path: &VfsPath) -> VfsResult<bool> {
        match self.symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind == crate::VfsErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// Marks our temporary files so that leftovers of a crash are recognisable.
pub const TEMP_PREFIX: &str = ".uc-part-";

pub fn temp_name(dir: &std::path::Path) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    // Short on purpose: the target name may already be at the length limit.
    dir.join(format!(
        "{TEMP_PREFIX}{:x}-{:x}-{:x}",
        std::process::id(),
        t,
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

/// Write a file with `f`. After a failure nothing of it is left behind, and no
/// file that was there before is lost.
pub fn write_file<T>(
    vfs: &dyn Vfs,
    to: &VfsPath,
    options: CreateOptions,
    f: impl FnOnce(&mut dyn VfsWrite) -> VfsResult<T>,
) -> VfsResult<T> {
    let caps = vfs.capabilities();
    // Servers do not identify files. Under a name that nobody else knows it is
    // certain whose file goes away after a failure.
    let known = !options.overwrite && vfs.local_path(to).is_some();
    if !caps.atomic_create && caps.rename && !known {
        if !options.overwrite && vfs.exists(to)? {
            return Err(VfsError::new(crate::VfsErrorKind::AlreadyExists, "file exists").at(to));
        }
        let mut name = temp_name("".as_ref()).into_os_string();
        if vfs.converts(to) {
            // The backend decides by the extension.
            let to = to.file_name().unwrap_or_default();
            name.push(format!(".{}", split_extension(&to.to_string_lossy()).1));
        }
        let part = to.parent().unwrap_or_else(|| vfs.root()).join(name);
        let mut w = vfs.create(&part, CreateOptions { overwrite: false, ..options })?;
        let r = match f(&mut *w) {
            Ok(x) => w.finish().map(|()| x),
            Err(e) => {
                drop(w);
                Err(e)
            }
        };
        // Some servers take no mode when they create a file, or none at all.
        if let (Ok(_), Some(mode), true) = (&r, options.mode, caps.chmod) {
            let _ = vfs.set_mode(&part, mode);
        }
        let r = r.and_then(|x| vfs.rename(&part, to, options.overwrite).map(|()| x));
        return r.inspect_err(|_| drop(vfs.remove_file(&part)));
    }
    let mut w = vfs.create(to, options)?;
    // Somebody may put another file there meanwhile.
    let id = || vfs.local_path(to).and_then(|_| vfs.symlink_metadata(to).ok()?.id);
    let made = id();
    let r = f(&mut *w);
    let r = match r {
        Ok(x) => w.finish().map(|()| x),
        Err(e) => {
            drop(w);
            Err(e)
        }
    };
    if r.is_err() && !caps.atomic_create && id() == made {
        let _ = vfs.remove_file(to);
    }
    r
}

/// Skip `offset` bytes of a stream that cannot seek.
pub fn skip(reader: &mut dyn Read, offset: u64) -> VfsResult<()> {
    let n = std::io::copy(&mut reader.take(offset), &mut std::io::sink())?;
    if n < offset {
        return Err(VfsError::io("file is shorter than the requested offset"));
    }
    Ok(())
}

pub fn seek_to(mut f: Box<dyn ReadSeek>, offset: u64) -> VfsResult<Box<dyn ReadSeek>> {
    f.seek(SeekFrom::Start(offset))?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::split_extension;

    #[test]
    fn extensions() {
        let s = |n| split_extension(n);
        assert_eq!(s("a.tar.gz"), ("a.tar".into(), "gz".into()));
        assert_eq!(s(".bashrc"), (".bashrc".into(), "".into()));
        assert_eq!(s("Makefile"), ("Makefile".into(), "".into()));
        assert_eq!(s("dir.d/file"), ("dir.d/file".into(), "".into()));
        assert_eq!(s("a."), ("a".into(), "".into()));
    }
}
