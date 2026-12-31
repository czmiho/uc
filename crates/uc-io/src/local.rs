use crate::platform;
use std::{
    borrow::Cow,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write as _},
    path::{Path, PathBuf},
    time::SystemTime,
};
use uc_core::{config::IoConfig, path::is_server, text::fold, *};

/// The file system of this machine.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalVfs;

fn local(p: &VfsPath) -> VfsResult<Cow<'_, Path>> {
    let none = || VfsError::new(VfsErrorKind::InvalidInput, "not a local path").at(p);
    p.as_local().map(platform::native).ok_or_else(none)
}

fn at<T>(p: &VfsPath, r: io::Result<T>) -> VfsResult<T> {
    r.map_err(|e| {
        let e = match p.as_local() {
            Some(l) => platform::explain(&platform::native(l), e),
            None => e,
        };
        VfsError::from(e).at(p)
    })
}

impl Vfs for LocalVfs {
    fn id(&self) -> String {
        "local".into()
    }

    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities {
            write: true,
            rename: true,
            rename_copies: false,
            symlink: true,
            chmod: cfg!(unix),
            chown: cfg!(unix),
            set_times: true,
            trash: true,
            read_from: true,
            append: true,
            atomic_create: false,
            random_access: true,
            remote: false,
            virtual_list: false,
        }
    }

    fn root(&self) -> VfsPath {
        VfsPath::local(if cfg!(windows) { "C:\\" } else { "/" })
    }

    fn read_dir(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        #[cfg(windows)]
        if let Some(p) = path.as_local().filter(|p| is_server(p)) {
            let one = |(name, hidden): (String, bool)| {
                let meta = FileMetadata { hidden, ..FileMetadata::new(FileKind::Dir, 0) };
                FileEntry::new(path.join(name), meta)
            };
            return Ok(at(path, platform::shares(p))?.into_iter().map(one).collect());
        }
        let mut out = Vec::new();
        let base = path.as_local().unwrap_or(Path::new(""));
        for d in at(path, fs::read_dir(local(path)?))? {
            let d = at(path, d)?;
            let p = base.join(d.file_name());
            let meta = match d.metadata() {
                Ok(m) => platform::convert_listed(&m, &p),
                // Deleted since it was listed.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                // Still show what cannot be examined.
                Err(_) => FileMetadata { unknown: true, ..FileMetadata::new(FileKind::Other, 0) },
            };
            out.push(FileEntry::new(VfsPath::Local(p), meta));
        }
        Ok(out)
    }

    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        if path.as_local().is_some_and(is_server) {
            return Ok(FileMetadata::new(FileKind::Dir, 0));
        }
        let p = local(path)?;
        Ok(platform::convert(&at(path, fs::symlink_metadata(&p))?, &p))
    }

    fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        if path.as_local().is_some_and(is_server) {
            return Ok(FileMetadata::new(FileKind::Dir, 0));
        }
        let p = local(path)?;
        Ok(platform::convert(&at(path, fs::metadata(&p))?, &p))
    }

    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        let mut f = open_regular(path)?;
        if offset > 0 {
            at(path, f.seek(SeekFrom::Start(offset)))?;
        }
        Ok(Box::new(f))
    }

    fn open_seek(&self, path: &VfsPath) -> VfsResult<Box<dyn ReadSeek>> {
        Ok(Box::new(open_regular(path)?))
    }

    fn create(&self, path: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        let p = &*local(path)?;
        let mut opt = OpenOptions::new();
        opt.write(true);
        if let Some(offset) = o.append_at {
            // The partial file has a predictable name; a link in its place
            // would lead the data into another file.
            if !at(path, fs::symlink_metadata(p))?.is_file() {
                return Err(VfsError::io("the partial file was replaced").at(path));
            }
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opt, platform::NO_FOLLOW);
            let mut f = at(path, opt.open(p))?;
            // Another name of the same file, which would change with it.
            if platform::convert(&at(path, f.metadata())?, p).nlink > 1 {
                return Err(VfsError::io("the partial file was replaced").at(path));
            }
            at(path, f.set_len(offset))?;
            at(path, f.seek(SeekFrom::End(0)))?;
            return Ok(Box::new(f));
        }
        if let Some(n) = o.size_hint.filter(|n| *n >= 1 << 20) {
            // Only a check, before anything is lost: the length must keep
            // telling how much has arrived, because resuming relies on it.
            let old = fs::symlink_metadata(p).ok().filter(|_| o.overwrite).map_or(0, |m| m.len());
            if let Ok(s) = platform::space(p.parent().unwrap_or(p))
                && s.free.saturating_add(old) < n
            {
                return Err(VfsError::new(VfsErrorKind::NoSpace, "not enough free space").at(path));
            }
        }
        if o.overwrite {
            // Replace a link itself instead of writing through it.
            if fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink()) {
                at(path, fs::remove_file(p))?;
            }
            opt.create(true).truncate(true);
        } else {
            opt.create_new(true);
        }
        let f = at(path, opt.open(p))?;
        #[cfg(unix)]
        if let Some(m) = o.mode {
            use std::os::unix::fs::PermissionsExt;
            at(path, f.set_permissions(fs::Permissions::from_mode(m & 0o1777)))?;
        }
        Ok(Box::new(f))
    }

    fn mkdir(&self, path: &VfsPath) -> VfsResult<()> {
        at(path, fs::create_dir(local(path)?))
    }

    fn remove_file(&self, path: &VfsPath) -> VfsResult<()> {
        let p = local(path)?;
        at(path, platform::remove_file(&p))
    }

    fn remove_dir(&self, path: &VfsPath) -> VfsResult<()> {
        at(path, platform::remove_dir(&local(path)?))
    }

    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        let (a, b) = (&*local(from)?, &*local(to)?);
        if overwrite {
            return at(to, platform::rename_replace(a, b));
        }
        match platform::rename_exclusive(a, b) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && only_case_differs(a, b) => {
                at(to, platform::rename_replace(a, b))
            }
            r => at(to, r),
        }
    }

    fn read_link(&self, path: &VfsPath) -> VfsResult<OsString> {
        Ok(at(path, fs::read_link(local(path)?))?.into_os_string())
    }

    fn symlink(&self, target: &OsString, link: &VfsPath) -> VfsResult<()> {
        at(link, platform::symlink(target, &local(link)?))
    }

    fn set_mode(&self, path: &VfsPath, mode: u32) -> VfsResult<()> {
        at(path, platform::set_mode(&local(path)?, mode))
    }

    fn set_owner(&self, path: &VfsPath, uid: Option<u32>, gid: Option<u32>) -> VfsResult<()> {
        at(path, platform::set_owner(&local(path)?, uid, gid))
    }

    fn accounts(&self) -> VfsResult<Accounts> {
        Ok(platform::accounts()?)
    }

    fn set_attributes(&self, path: &VfsPath, set: u32, clear: u32) -> VfsResult<()> {
        at(path, platform::set_attributes(&local(path)?, set, clear))
    }

    fn set_modified(&self, path: &VfsPath, time: SystemTime) -> VfsResult<()> {
        let t = fs::FileTimes::new().set_modified(time);
        at(path, fs::set_times_nofollow(local(path)?, t))
    }

    fn trash(&self, path: &VfsPath) -> VfsResult<()> {
        let p = &*local(path)?;
        at(path, fs::symlink_metadata(p))?;
        if Some(p) != path.as_local() {
            // The trash would take the file whose name lacks the last character.
            let e = VfsError::new(VfsErrorKind::InvalidName, "the trash cannot take this name");
            return Err(e.at(path));
        }
        platform::trash(p).map_err(|e| {
            let text = match e {
                trash::Error::Os { description, .. } | trash::Error::Unknown { description } => {
                    format!("the trash did not take it: {description}")
                }
                e => e.to_string(),
            };
            VfsError::io(text).at(path)
        })
    }

    fn has_trash(&self, path: &VfsPath) -> bool {
        local(path).is_ok_and(|p| platform::has_trash(&p))
    }

    fn space(&self, path: &VfsPath) -> VfsResult<Option<SpaceInfo>> {
        Ok(platform::space(&local(path)?).ok())
    }

    fn allocated(&self, path: &VfsPath) -> Option<u64> {
        platform::allocated(&local(path).ok()?).ok()
    }

    fn windows_names(&self, dir: &VfsPath) -> bool {
        local(dir).is_ok_and(|d| platform::windows_names(&d))
    }

    fn local_path(&self, path: &VfsPath) -> Option<PathBuf> {
        path.as_local().map(Into::into)
    }
}

/// Refuses pipes and devices, where reading could block forever.
pub(crate) fn open_regular(path: &VfsPath) -> VfsResult<File> {
    let (f, _) = at(path, platform::open_source(&local(path)?, false))?;
    if !at(path, f.metadata())?.is_file() {
        return Err(VfsError::new(VfsErrorKind::Unsupported, "not a regular file").at(path));
    }
    Ok(f)
}

/// `foo` -> `Foo` on a case-insensitive file system reports the target as
/// existing although it is the very same directory entry. A hard link would
/// look the same, therefore the link count must be 1.
fn only_case_differs(a: &Path, b: &Path) -> bool {
    let id = |p: &Path| {
        let m = platform::convert(&fs::symlink_metadata(p).ok()?, p);
        (m.nlink == 1 || m.is_dir()).then_some(m.id?)
    };
    let name = |p: &Path| p.file_name().map(|n| fold(&n.to_string_lossy()));
    a.parent() == b.parent() && name(a) == name(b) && id(a).is_some() && id(a) == id(b)
}

/// Directory attributes (mode, times, xattrs) after its content was copied.
/// Returns false when the source has data that could not be kept.
pub fn copy_dir_attributes(
    src: &Path,
    dst: &Path,
    io: &IoConfig,
    w: &mut Vec<String>,
    check_cancelled: &dyn Fn() -> VfsResult<()>,
) -> VfsResult<bool> {
    let (src, dst) = (&*platform::native(src), &*platform::native(dst));
    let security = io.copy_security;
    let whole = platform::copy_attributes(src, dst, io.copy_extended, w, check_cancelled)?;
    let meta = fs::metadata(src);
    match &meta {
        Ok(m) => {
            let r = crate::copy::set_times(dst, m);
            for e in [r, platform::copy_mode(m, dst)].into_iter().filter_map(Result::err) {
                w.push(format!("directory attributes not kept: {e}"));
            }
        }
        Err(e) => w.push(format!("directory attributes not read: {e}")),
    }
    // Last: it may take the right to change anything else.
    if security {
        platform::copy_security(src, dst, w);
    }
    if let Ok(m) = &meta {
        platform::finish(src, m, dst, security, w);
    }
    Ok(whole)
}

pub fn hard_link(original: &Path, link: &Path) -> io::Result<()> {
    fs::hard_link(platform::native(original), platform::native(link))
}

/// A link of the same kind to the same target.
pub fn copy_link(link: &Path, to: &Path) -> io::Result<()> {
    platform::copy_link(&platform::native(link), &platform::native(to))
}

/// Add everything from `from` at the end of a file. When that fails, the file
/// is as long as before.
pub fn append(
    path: &Path,
    from: &mut dyn Read,
    step: &dyn Fn(u64) -> VfsResult<()>,
) -> VfsResult<()> {
    let path = platform::native(path);
    // On Windows, a file opened for appending cannot be shortened.
    let mut f = OpenOptions::new().write(true).append(cfg!(unix)).open(&path)?;
    let before = f.seek(SeekFrom::End(0))?;
    let mut added = 0;
    let mut buf = vec![0; 256 << 10];
    let mut run = || -> VfsResult<()> {
        loop {
            let n = match from.read(&mut buf) {
                Ok(0) => return Ok(f.sync_all()?),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    step(0)?;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            // Counted first: a part of it may be there when this fails.
            added += n as u64;
            f.write_all(&buf[..n])?;
            step(n as u64)?;
        }
    };
    let r = run();
    // Longer than that, and somebody else has added something as well.
    if r.is_err() && f.metadata().is_ok_and(|m| m.len() <= before + added) {
        let _ = f.set_len(before);
    }
    r
}

pub fn make_fifo(path: &Path, mode: u32) -> VfsResult<()> {
    platform::make_fifo(&platform::native(path), mode)
        .map_err(|e| VfsError::from(e).at(path.display()))
}
