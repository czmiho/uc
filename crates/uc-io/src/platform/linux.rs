use super::unix::{create_plain, open_plain};
use crate::volumes::{Volume, VolumeKind};
use rustix::{
    fs::{self as rfs, Advice, FallocateFlags, OFlags, XattrFlags},
    io::Errno,
};
use std::{
    borrow::Cow,
    ffi::OsStr,
    fs::{File, Metadata},
    io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uc_core::Account;

/// Only macOS and Windows keep "hidden" and the like with the file.
pub fn is_hidden(_: &Metadata) -> bool {
    false
}
pub fn flags(_: &Metadata) -> Option<u32> {
    None
}
pub fn copy_flags(_: &Metadata, _: &Path) -> io::Result<()> {
    Ok(())
}
pub fn set_attributes(_: &Path, _: u32, _: u32) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Access lists are extended attributes here.
pub fn keep_security(_: &Path, _: &Path, _: &mut Vec<String>) {}
pub fn finish(_: &Path, _: &Metadata, _: &Path, _: bool, _: &mut Vec<String>) {}

/// Every name means itself, and the message of an error says it all.
pub fn native(p: &Path) -> Cow<'_, Path> {
    Cow::Borrowed(p)
}
pub fn explain(_: &Path, e: io::Error) -> io::Error {
    e
}

/// Unless `all`, only what says who may do what with the file. Without its
/// access list a file would be open to its whole group.
pub fn copy_extended(src: &Path, dst: &Path, all: bool, warnings: &mut Vec<String>) {
    // Most files have none.
    if rfs::llistxattr(src, &mut [0u8; 256][..]).is_ok_and(|n| n == 0) {
        return;
    }
    let mut names = vec![0u8; 64 * 1024];
    let n = match rfs::llistxattr(src, &mut names[..]) {
        Ok(n) => n,
        Err(rustix::io::Errno::NOTSUP) => return,
        Err(e) => {
            warnings.push(format!("extended attributes not read: {}", io::Error::from(e)));
            return;
        }
    };
    let mut value = vec![0u8; 64 * 1024];
    for name in names[..n].split(|b| *b == 0).filter(|n| !n.is_empty()) {
        if !all && !name.starts_with(b"system.") && !name.starts_with(b"security.") {
            continue;
        }
        let name = OsStr::from_bytes(name);
        let r = rfs::lgetxattr(src, name, &mut value[..])
            .and_then(|n| rfs::lsetxattr(dst, name, &value[..n], XattrFlags::empty()));
        if let Err(e) = r {
            // Labels owned by the system are assigned by the target itself.
            if !name.as_bytes().starts_with(b"security.") {
                warnings.push(format!(
                    "attribute {} not copied: {}",
                    name.to_string_lossy(),
                    io::Error::from(e)
                ));
            }
        }
    }
}

/// `FICLONE`: Btrfs, XFS, bcachefs. Whether it was done, and the file, which is
/// empty otherwise.
pub fn try_clone(src: &File, dst: &Path) -> io::Result<(bool, Option<File>)> {
    let f = create_plain(dst)?;
    Ok((rfs::ioctl_ficlone(&f, src).is_ok(), Some(f)))
}

pub fn kernel_copy(src: &File, dst: &File, offset: u64, len: usize) -> io::Result<Option<usize>> {
    let (mut a, mut b) = (offset, offset);
    match rfs::copy_file_range(src, Some(&mut a), dst, Some(&mut b), len) {
        Ok(n) => Ok(Some(n)),
        Err(Errno::XDEV | Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP | Errno::PERM) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn set_direct(f: &File, on: bool) -> bool {
    rfs::fcntl_getfl(f)
        .and_then(|mut fl| {
            fl.set(OFlags::DIRECT, on);
            rfs::fcntl_setfl(f, fl)
        })
        .is_ok()
}

pub fn open_source(path: &Path, direct: bool) -> io::Result<(File, bool)> {
    let f = open_plain(path)?;
    let direct = direct && set_direct(&f, true);
    let _ = rfs::fadvise(&f, 0, None, Advice::Sequential);
    Ok((f, direct))
}

pub fn create_dest(path: &Path, direct: bool) -> io::Result<(File, bool)> {
    let f = create_plain(path)?;
    let direct = direct && set_direct(&f, true);
    Ok((f, direct))
}

pub fn leave_direct(f: File, _path: &Path) -> io::Result<File> {
    set_direct(&f, false);
    Ok(f)
}

pub fn preallocate(f: &File, size: u64) -> io::Result<()> {
    match rfs::fallocate(f, FallocateFlags::empty(), 0, size) {
        Err(e @ (Errno::NOSPC | Errno::DQUOT | Errno::FBIG)) => Err(e.into()),
        _ => Ok(()),
    }
}

/// Only clean pages can be dropped, so written data must be synced first.
pub fn drop_cache(f: &File) {
    let _ = rfs::fadvise(f, 0, None, Advice::DontNeed);
}

pub fn make_fifo(path: &Path, mode: u32) -> io::Result<()> {
    Ok(rfs::mkfifoat(rfs::CWD, path, rfs::Mode::from_raw_mode(mode & 0o777))?)
}

const NETWORK: [&str; 9] = [
    "cifs",
    "smb3",
    "smbfs",
    "nfs",
    "nfs4",
    "fuse.sshfs",
    "fuse.rclone",
    "fuse.gvfsd-fuse",
    "davfs",
];

pub fn list_volumes() -> Vec<Volume> {
    let mut out = vec![Volume::new("/", "/")];
    if let Some(d) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        out.push(Volume { kind: VolumeKind::Home, ..Volume::new("~", d) });
    }
    let info = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
    for m in mounts(&info) {
        let removable = ["/media/", "/run/media/"].iter().any(|d| m.path.starts_with(d));
        if (removable || m.path.starts_with("/mnt/")) && !out.iter().any(|v| v.path == m.path) {
            let kind = match m.file_system.as_str() {
                "iso9660" | "udf" => VolumeKind::Optical,
                f if NETWORK.contains(&f) => VolumeKind::Network,
                "tmpfs" => VolumeKind::Memory,
                _ if removable => VolumeKind::Removable,
                _ => VolumeKind::Fixed,
            };
            let label = m.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            out.push(Volume {
                device: m.source,
                file_system: m.file_system,
                kind,
                ..Volume::new(label, m.path)
            });
        }
    }
    out
}

/// Writes everything that waits in memory for a disk that may be pulled out.
/// Other disks return at once.
pub fn flush_removable(path: &Path) -> io::Result<()> {
    let all = list_volumes();
    match crate::volumes::find(&all, path) {
        Some(v) if v.kind == VolumeKind::Removable => Ok(rfs::syncfs(File::open(path)?)?),
        _ => Ok(()),
    }
}

pub fn describe(v: &mut Volume) {
    v.space = super::space(&v.path).ok();
}

pub fn eject(v: &Volume) -> io::Result<()> {
    if v.kind == VolumeKind::Network {
        return crate::volumes::run("umount", &[v.path.as_os_str()]);
    }
    let device = OsStr::new(&v.device);
    let udisks =
        |what: &str| crate::volumes::run("udisksctl", &[what.as_ref(), "-b".as_ref(), device]);
    udisks("unmount")?;
    // Card readers and discs have no power to turn off.
    let _ = udisks("power-off");
    Ok(())
}

/// The kernel wakes up whoever waits for a change of this file.
pub struct VolumeWatcher(Option<File>);

impl VolumeWatcher {
    pub fn new() -> Self {
        Self(File::open("/proc/self/mountinfo").ok())
    }

    pub fn wait(&mut self) {
        use rustix::event::{PollFd, PollFlags, poll};
        let Some(f) = &self.0 else {
            loop {
                std::thread::park();
            }
        };
        let mut fds = [PollFd::new(f, PollFlags::PRI)];
        while !matches!(poll(&mut fds, None), Ok(n) if n > 0) {
            // Interrupted, or something that will not get better by hurrying.
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

struct Mount {
    path: PathBuf,
    file_system: String,
    source: String,
}

/// `36 35 98:0 /root /mount options… - type source options`
fn mounts(info: &[u8]) -> impl Iterator<Item = Mount> {
    info.split(|b| *b == b'\n').filter_map(|l| {
        let mut fields = l.split(|b| *b == b' ');
        let path = unescape(fields.nth(4)?);
        let mut rest = fields.skip_while(|f| *f != b"-").skip(1);
        let mut text = || {
            let f = unescape(rest.next().unwrap_or_default());
            String::from_utf8_lossy(&f).into_owned()
        };
        Some(Mount {
            path: std::ffi::OsString::from_vec(path).into(),
            file_system: text(),
            source: text(),
        })
    })
}

/// Spaces and the like are written as `\040`.
fn unescape(f: &[u8]) -> Vec<u8> {
    let (mut out, mut i) = (Vec::new(), 0);
    while i < f.len() {
        let oct = f.get(i + 1..i + 4).filter(|_| f[i] == b'\\');
        match oct.and_then(|o| u8::from_str_radix(std::str::from_utf8(o).ok()?, 8).ok()) {
            Some(b) => {
                out.push(b);
                i += 4;
            }
            None => {
                out.push(f[i]);
                i += 1;
            }
        }
    }
    out
}

const FUSE: u32 = 0x6573_5546;

/// FAT, exFAT, NTFS (all drivers) and SMB, by the number in `statfs`.
pub fn windows_names(dir: &Path) -> bool {
    const TYPES: [u32; 7] =
        [0x4d44, 0x2011_bab0, 0x5346_544e, 0x7366_746e, 0x517b, 0xfe53_4d42, 0xff53_4d42];
    rfs::statfs(dir).is_ok_and(|s| match s.f_type as u32 {
        FUSE => {
            let info = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
            dir.canonicalize().is_ok_and(|d| fuse_of_windows(&info, &d))
        }
        t => TYPES.contains(&t),
    })
}

/// Is it on a disk of the drivers ntfs-3g and exfat-fuse?
fn fuse_of_windows(info: &[u8], dir: &Path) -> bool {
    let above = mounts(info).filter(|m| dir.starts_with(&m.path));
    // The last one of those in the same place is seen.
    let mount = above.max_by_key(|m| m.path.components().count());
    mount.is_some_and(|m| {
        ["fuseblk", "fuse.ntfs-3g", "fuse.ntfs", "fuse.exfat"].contains(&m.file_system.as_str())
    })
}

/// NFS, SMB, Ceph, AFS, 9P, and FUSE without a disk behind it (sshfs, rclone).
pub fn is_network(file: &Path) -> bool {
    const TYPES: [u32; 7] =
        [0x6969, 0x517b, 0xfe53_4d42, 0xff53_4d42, 0x00c3_6400, 0x5346_414f, 0x0102_1997];
    let no_disk = || {
        use std::os::unix::fs::MetadataExt;
        file.symlink_metadata().is_ok_and(|m| rfs::major(m.dev()) == 0)
    };
    rfs::statfs(file).is_ok_and(|s| {
        let t = s.f_type as u32;
        TYPES.contains(&t) || t == FUSE && no_disk()
    })
}

/// Users and groups. `getent` also knows those from the network.
pub fn account_lists() -> io::Result<(Vec<Account>, Vec<Account>)> {
    let list = |name: &str| {
        let out = Command::new("getent").arg(name).stdin(Stdio::null()).output();
        let text = match out {
            Ok(o) if o.status.success() && !o.stdout.is_empty() => o.stdout,
            _ => std::fs::read(format!("/etc/{name}"))?,
        };
        Ok::<_, io::Error>(uc_core::accounts::parse(&String::from_utf8_lossy(&text)))
    };
    Ok((list("passwd")?, list("group")?))
}

/// Those without one get it when the first file goes there.
pub fn has_trash(_: &Path) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mountinfo_lines() {
        let l = b"36 35 98:0 /mnt1 /media/me/My\\040Disk rw shared:1 - vfat /dev/sdb1 rw\n";
        let m = mounts(l).next().unwrap();
        assert_eq!(m.path, Path::new("/media/me/My Disk"));
        assert_eq!((&m.file_system[..], &m.source[..]), ("vfat", "/dev/sdb1"));
        assert_eq!(list_volumes()[0].path, Path::new("/"));
    }

    #[test]
    fn names_on_disks_of_windows() {
        let l = b"1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
            2 1 8:2 / /mnt/win rw - fuseblk /dev/sda2 rw\n\
            3 2 0:9 / /mnt/win/web rw - fuse.sshfs web: rw\n";
        for (dir, want) in [("/mnt/win/a", true), ("/mnt/win/web/a", false), ("/mnt", false)] {
            assert_eq!(fuse_of_windows(l, Path::new(dir)), want, "{dir}");
        }
    }
}
