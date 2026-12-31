use super::unix::{create_plain, open_plain};
use crate::volumes::{Volume, VolumeKind};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{
    NSFileManager, NSNumber, NSSearchPathDirectory, NSSearchPathDomainMask, NSString, NSURL,
    NSURLVolumeIsEjectableKey, NSURLVolumeIsInternalKey, NSURLVolumeLocalizedFormatDescriptionKey,
    NSURLVolumeLocalizedNameKey,
};
use rustix::{
    fs::{self as rfs, CloneFlags, FallocateFlags},
    io::Errno,
};
use std::{
    borrow::Cow,
    ffi::{CString, OsStr, OsString},
    fs::{File, Metadata},
    io,
    os::{
        macos::fs::MetadataExt,
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uc_core::Account;

/// Every name means itself. Paths over 1024 bytes are refused by the kernel,
/// even in parts.
pub fn native(p: &Path) -> Cow<'_, Path> {
    Cow::Borrowed(p)
}

/// `EPERM` has reasons that nobody would guess from "operation not permitted".
pub fn explain(path: &Path, e: io::Error) -> io::Error {
    if e.raw_os_error() != Some(libc::EPERM) {
        return e;
    }
    let marked = |p: &Path, f: u32| p.symlink_metadata().is_ok_and(|m| m.st_flags() & f != 0);
    // Ordinary permissions answer with `EACCES`.
    let private = |p: &Path| open_plain(p).is_err_and(|e| e.raw_os_error() == Some(libc::EPERM));
    let dir = path.parent().unwrap_or(path);
    let why = if marked(path, LOCKS) {
        "the file is locked"
    } else if marked(dir, LOCKS) {
        "the directory is locked"
    } else if marked(path, RESTRICTED) || marked(dir, RESTRICTED) {
        "a part of macOS"
    } else if private(path) || private(dir) {
        "allow it in System Settings > Privacy & Security > Full Disk Access"
    } else {
        return e;
    };
    io::Error::new(e.kind(), format!("{e} [{why}]"))
}

/// `SF_RESTRICTED`: not even the administrator may change it.
const RESTRICTED: u32 = 0x0008_0000;
/// Programs started from the Finder may open 256 files at once. That is little
/// for several copies, connections and archives.
pub fn allow_more_files() {
    use rustix::process::{Resource, getrlimit, setrlimit};
    let mut l = getrlimit(Resource::Nofile);
    let wanted = 10_240.min(l.maximum.unwrap_or(u64::MAX));
    if l.current.is_some_and(|n| n < wanted) {
        l.current = Some(wanted);
        let _ = setrlimit(Resource::Nofile, l);
    }
}

/// What the Finder calls "locked".
const LOCKS: u32 = libc::UF_IMMUTABLE | libc::UF_APPEND;
const HIDDEN: u32 = libc::UF_HIDDEN;
/// The others tell how the system stores the file.
const COPIED: u32 = HIDDEN | libc::UF_NODUMP;

pub fn is_hidden(m: &Metadata) -> bool {
    m.st_flags() & HIDDEN != 0
}
pub fn flags(m: &Metadata) -> Option<u32> {
    Some(m.st_flags())
}

fn change_flags(path: &Path, set: u32, clear: u32) -> io::Result<()> {
    let old = path.symlink_metadata()?.st_flags();
    let new = old & !clear | set;
    if new == old {
        return Ok(());
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path ends with a zero.
    match unsafe { libc::lchflags(path.as_ptr(), new) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Without the locks: a locked file cannot be given its final name.
pub fn copy_flags(src: &Metadata, dst: &Path) -> io::Result<()> {
    change_flags(dst, src.st_flags() & COPIED, COPIED)
}

pub fn set_attributes(path: &Path, set: u32, clear: u32) -> io::Result<()> {
    change_flags(path, set, clear)
}

/// What would stand in the way before the file has its final name.
pub fn finish(src: &Path, m: &Metadata, dst: &Path, access: bool, warnings: &mut Vec<String>) {
    if access {
        copy_access(src, dst, warnings);
    }
    if let Err(e) = change_flags(dst, m.st_flags() & LOCKS, 0) {
        warnings.push(format!("not locked: {e}"));
    }
}

fn copyfile(src: &Path, dst: &Path, what: libc::copyfile_flags_t) -> io::Result<()> {
    let (a, b) =
        (CString::new(src.as_os_str().as_bytes())?, CString::new(dst.as_os_str().as_bytes())?);
    let what = what | libc::COPYFILE_NOFOLLOW;
    // SAFETY: both paths end with a zero, and no state is needed.
    match unsafe { libc::copyfile(a.as_ptr(), b.as_ptr(), std::ptr::null_mut(), what) } {
        0.. => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Finder tags, comments, resource forks of any size, the quarantine of
/// downloaded files.
/// Unless `all`, only the mark that makes macOS check a file from the internet,
/// and the second half of old files. Clones have everything already.
pub fn copy_extended(src: &Path, dst: &Path, all: bool, warnings: &mut Vec<String>) {
    const KEPT: [&[u8]; 2] = [b"com.apple.quarantine", b"com.apple.ResourceFork"];
    if let Err(e) = copyfile(src, dst, libc::COPYFILE_XATTR) {
        warnings.push(format!("extended attributes not copied: {e}"));
    }
    if all {
        return;
    }
    let mut names = vec![0u8; 64 * 1024];
    let n = rfs::llistxattr(dst, &mut names[..]).unwrap_or(0);
    for name in names[..n].split(|b| *b == 0).filter(|n| !n.is_empty() && !KEPT.contains(n)) {
        // Some belong to the system and stay.
        let _ = rfs::lremovexattr(dst, OsStr::from_bytes(name));
    }
}

fn copy_access(src: &Path, dst: &Path, warnings: &mut Vec<String>) {
    if let Err(e) = copyfile(src, dst, libc::COPYFILE_ACL) {
        warnings.push(format!("access list not copied: {e}"));
    }
}

/// The list of a file that is about to be replaced.
pub fn keep_security(old: &Path, new: &Path, warnings: &mut Vec<String>) {
    if old.symlink_metadata().is_ok_and(|m| m.is_file()) {
        copy_access(old, new, warnings);
    }
}

/// `clonefile` on APFS.
pub fn try_clone(src: &File, dst: &Path) -> io::Result<(bool, Option<File>)> {
    match rfs::fclonefileat(src, rfs::CWD, dst, CloneFlags::NOFOLLOW) {
        Ok(()) => {
            // The clone inherits mode and locks of the source. Until it is
            // complete, it has to be ours alone and open to changes.
            change_flags(dst, 0, LOCKS)?;
            super::set_mode(dst, 0o600)?;
            Ok((true, Some(open_plain(dst)?)))
        }
        Err(Errno::EXIST) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(_) => Ok((false, None)),
    }
}

/// macOS has no ranged in-kernel copy that can be paused or cancelled.
pub fn kernel_copy(_: &File, _: &File, _: u64, _: usize) -> io::Result<Option<usize>> {
    Ok(None)
}

pub fn open_source(path: &Path, direct: bool) -> io::Result<(File, bool)> {
    let f = open_plain(path)?;
    let direct = direct && rfs::fcntl_nocache(&f, true).is_ok();
    if direct {
        let _ = rfs::fcntl_rdadvise(&f, 0, 8 << 20);
    }
    Ok((f, direct))
}

pub fn create_dest(path: &Path, direct: bool) -> io::Result<(File, bool)> {
    let f = create_plain(path)?;
    let direct = direct && rfs::fcntl_nocache(&f, true).is_ok();
    Ok((f, direct))
}

/// `F_NOCACHE` has no alignment rules.
pub fn leave_direct(f: File, _path: &Path) -> io::Result<File> {
    Ok(f)
}

/// `F_PREALLOCATE`
pub fn preallocate(f: &File, size: u64) -> io::Result<()> {
    match rfs::fallocate(f, FallocateFlags::empty(), 0, size) {
        Err(e @ (Errno::NOSPC | Errno::DQUOT | Errno::FBIG)) => Err(e.into()),
        _ => Ok(()),
    }
}

pub fn drop_cache(f: &File) {
    let _ = rfs::fcntl_nocache(f, true);
}

pub fn make_fifo(path: &Path, mode: u32) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path ends with a zero.
    match unsafe { libc::mkfifo(path.as_ptr(), (mode & 0o777) as libc::mode_t) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The Finder would need a permission of its own, and makes a sound for every
/// file.
pub fn trash(path: &Path) -> Result<(), trash::Error> {
    use trash::macos::{DeleteMethod, TrashContextExtMacos};
    let mut c = trash::TrashContext::new();
    c.set_delete_method(DeleteMethod::NsFileManager);
    c.delete(path)
}

/// Everything that the Finder would show. Asks no disk, so a dead server does
/// not hold it up.
fn mounted() -> Vec<libc::statfs> {
    // SAFETY: a null pointer asks for the number; then there is room for all
    // that were counted, and only those that were filled in are kept.
    let mut all = unsafe {
        let n = libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT);
        let mut all: Vec<libc::statfs> = Vec::with_capacity(n.max(0) as usize + 4);
        let size = all.capacity() * size_of::<libc::statfs>();
        let n = libc::getfsstat(all.as_mut_ptr(), size as i32, libc::MNT_NOWAIT);
        all.set_len(n.max(0) as usize);
        all
    };
    all.retain(|s| s.f_flags & libc::MNT_DONTBROWSE as u32 == 0);
    all
}

fn text(field: &[libc::c_char]) -> OsString {
    OsString::from_vec(field.iter().map(|c| *c as u8).take_while(|c| *c != 0).collect())
}

pub fn list_volumes() -> Vec<Volume> {
    let mut out = vec![Volume::new("/", "/")];
    if let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        out.push(Volume { kind: VolumeKind::Home, ..Volume::new("~", h) });
    }
    for s in mounted() {
        let path = PathBuf::from(text(&s.f_mntonname));
        let Some(label) = path.file_name() else { continue };
        let mut v = Volume::new(label.to_string_lossy(), &path);
        if s.f_flags & libc::MNT_LOCAL as u32 == 0 {
            v.kind = VolumeKind::Network;
            // `//user@server/share`
            v.device = text(&s.f_mntfromname).to_string_lossy().into_owned();
        }
        out.push(v);
    }
    out
}

pub fn describe(v: &mut Volume) {
    v.space = super::space(&v.path).ok();
    v.file_system = file_system(&v.path).unwrap_or_default();
    if matches!(&*v.file_system, "cd9660" | "udf" | "cddafs") {
        v.kind = VolumeKind::Optical;
    }
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&v.path.to_string_lossy()));
        let get = |key: &NSString| {
            let mut out = None;
            // SAFETY: the type of the value is checked below.
            unsafe { url.getResourceValue_forKey_error(&mut out, key) }.ok()?;
            out
        };
        let is = |key| get(key).and_then(|o| Some(o.downcast_ref::<NSNumber>()?.as_bool()));
        let string = |key| get(key).and_then(|o| Some(o.downcast_ref::<NSString>()?.to_string()));
        // SAFETY: constants of the system.
        unsafe {
            if let Some(s) = string(NSURLVolumeLocalizedFormatDescriptionKey) {
                v.file_system = s;
            }
            // The name of a disk is its label already.
            if v.path == Path::new("/") {
                v.name = string(NSURLVolumeLocalizedNameKey).unwrap_or_default();
            }
            let may_go = is(NSURLVolumeIsEjectableKey) == Some(true)
                || is(NSURLVolumeIsInternalKey) == Some(false);
            if v.kind == VolumeKind::Fixed && may_go && v.path != Path::new("/") {
                v.kind = VolumeKind::Removable;
            }
        }
    });
}

pub fn eject(v: &Volume) -> io::Result<()> {
    let how = if v.kind == VolumeKind::Network { "unmount" } else { "eject" };
    crate::volumes::run("diskutil", &[how.as_ref(), v.path.as_os_str()])
}

/// Disks get one with the first file, servers may have none.
pub fn has_trash(path: &Path) -> bool {
    if rfs::statfs(path).is_ok_and(|s| s.f_flags & libc::MNT_LOCAL as u32 != 0) {
        return true;
    }
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        NSFileManager::defaultManager()
            .URLForDirectory_inDomain_appropriateForURL_create_error(
                NSSearchPathDirectory::TrashDirectory,
                NSSearchPathDomainMask::UserDomainMask,
                Some(&url),
                false,
            )
            .is_ok()
    })
}

/// A directory that the Finder shows as one file: applications, documents of
/// some programs.
pub fn is_package(dir: &Path) -> bool {
    dir.extension().is_some()
        && objc2::rc::autoreleasepool(|_| {
            NSWorkspace::sharedWorkspace()
                .isFilePackageAtPath(&NSString::from_str(&dir.to_string_lossy()))
        })
}

pub struct VolumeWatcher(Vec<OsString>);

impl VolumeWatcher {
    fn now() -> Vec<OsString> {
        mounted().iter().map(|s| text(&s.f_mntonname)).collect()
    }

    pub fn new() -> Self {
        Self(Self::now())
    }

    pub fn wait(&mut self) {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let now = Self::now();
            if std::mem::replace(&mut self.0, now.clone()) != now {
                return;
            }
        }
    }
}

fn file_system(dir: &Path) -> Option<String> {
    let s = rfs::statfs(dir).ok()?;
    text(&s.f_fstypename).into_string().ok()
}

pub fn windows_names(dir: &Path) -> bool {
    let fs = file_system(dir);
    matches!(fs.as_deref(), Some("msdos" | "exfat" | "ntfs" | "smbfs"))
}

pub fn is_network(file: &Path) -> bool {
    matches!(file_system(file).as_deref(), Some("smbfs" | "afpfs" | "nfs" | "webdav" | "macfuse"))
}

/// Users and groups from the directory service.
pub fn account_lists() -> io::Result<(Vec<Account>, Vec<Account>)> {
    let list = |path: &str, key: &str| {
        let out =
            Command::new("dscl").args([".", "-list", path, key]).stdin(Stdio::null()).output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let line = |l: &str| {
            let (name, id) = l.rsplit_once(char::is_whitespace)?;
            Some(Account { id: id.parse().ok()?, name: name.trim().into() })
        };
        Ok::<_, io::Error>(text.lines().filter_map(line).collect::<Vec<_>>())
    };
    Ok((list("/Users", "UniqueID")?, list("/Groups", "PrimaryGroupID")?))
}
