use crate::{
    NetOptions, Prompter, block, names, rename_over,
    ssh::{Live, Reconnect, Service, Session, ssh_err},
};
use russh_sftp::{
    client::{Config, SftpSession, error::Error, fs::File},
    protocol::{FileAttributes, OpenFlags, SftpString, StatusCode},
};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use uc_core::{
    Accounts, CreateOptions, FileEntry, FileKind, FileMetadata, SpaceInfo, Vfs, VfsCapabilities,
    VfsError, VfsErrorKind as Kind, VfsPath, VfsResult, VfsWrite, accounts,
};
use uc_vault::Connection;

struct Sftp {
    s: SftpSession,
    live: Live,
}

impl Service for Sftp {
    async fn start(session: &Session) -> VfsResult<Self> {
        let live = session.connect().await?;
        let ch = live.handle.channel_open_session().await.map_err(ssh_err)?;
        ch.request_subsystem(true, "sftp").await.map_err(ssh_err)?;
        let cfg = Config {
            // A lost connection is noticed earlier by the keepalive of SSH.
            // Requests wait in line, on a slow line for long: these are 4 MB.
            request_timeout_secs: session.timeout().as_secs().max(1) * 3,
            max_concurrent_reads: 16,
            max_concurrent_writes: 32,
            ..Default::default()
        };
        let s = SftpSession::new_with_config(ch.into_stream(), cfg).await.map_err(|e| {
            VfsError::new(
                Kind::Unsupported,
                format!("the server does not offer SFTP, try SCP ({e})"),
            )
        })?;
        Ok(Self { s, live })
    }
    fn is_alive(&self) -> bool {
        !self.live.handle.is_closed()
    }
}

pub struct SftpVfs {
    net: Arc<Reconnect<Sftp>>,
    id: String,
    url: String,
    /// What the user has called the server.
    c: Connection,
}

fn raw(p: &VfsPath) -> SftpString {
    names::encode(p.as_posix().unwrap_or("/")).into()
}

fn err(e: Error) -> VfsError {
    let kind = match &e {
        Error::Status(s) => {
            let kind = match s.status_code {
                StatusCode::NoSuchFile => Kind::NotFound,
                StatusCode::PermissionDenied => Kind::PermissionDenied,
                StatusCode::OpUnsupported => Kind::Unsupported,
                StatusCode::NoConnection | StatusCode::ConnectionLost => Kind::Connection,
                _ => Kind::Io,
            };
            let m =
                if s.error_message.is_empty() { e.to_string() } else { s.error_message.clone() };
            return VfsError::new(kind, m);
        }
        Error::Limited(_) => Kind::Io,
        Error::Timeout | Error::IO(_) | Error::UnexpectedPacket | Error::UnexpectedBehavior(_) => {
            Kind::Connection
        }
    };
    VfsError::new(kind, e.to_string())
}

/// Errors of a running transfer.
fn io_err(e: io::Error) -> VfsError {
    if let Some(e) = e.get_ref().and_then(|e| e.downcast_ref::<Error>()) {
        return err(e.clone());
    }
    let mut v = VfsError::from(e);
    if v.message.to_lowercase().contains("no space") {
        v.kind = Kind::NoSpace;
    }
    v
}

fn meta(a: &FileAttributes, name: &[u8]) -> FileMetadata {
    let bits = a.permissions.unwrap_or(0);
    let kind = match bits & 0o170_000 {
        0o040_000 => FileKind::Dir,
        0o120_000 => FileKind::Symlink { to_dir: false },
        0o010_000 => FileKind::Fifo,
        0o140_000 => FileKind::Socket,
        0o060_000 => FileKind::BlockDevice,
        0o020_000 => FileKind::CharDevice,
        _ => FileKind::File,
    };
    let time = |t: Option<u32>| t.map(|t| UNIX_EPOCH + Duration::from_secs(t as u64));
    let mut m =
        FileMetadata::new(kind, if kind == FileKind::Dir { 0 } else { a.size.unwrap_or(0) });
    m.modified = time(a.mtime);
    m.accessed = time(a.atime);
    m.mode = a.permissions.map(|p| p & 0o7777);
    m.owner = a.uid.zip(a.gid);
    m.hidden = name.starts_with(b".");
    m
}

fn attrs() -> FileAttributes {
    FileAttributes::empty()
}

impl SftpVfs {
    pub fn connect(
        c: &Connection,
        o: &NetOptions,
        prompter: Arc<dyn Prompter>,
    ) -> VfsResult<(Self, String)> {
        let session = Session::new(c, o, prompter)?;
        let id = session.id(c.protocol);
        let net = Arc::new(Reconnect::<Sftp>::new(session));
        let home = net.run(false, |s| async move { s.s.canonicalize(".").await.map_err(err) })?;
        Ok((Self { net, id, url: c.url(), c: c.without_secrets() }, names::decode(&home)))
    }

    fn exists_error(&self, p: &VfsPath, e: VfsError) -> VfsError {
        // SFTP version 3 has no code for this; servers say just "Failure".
        match self.symlink_metadata(p) {
            Ok(_) if e.kind == Kind::Io => VfsError::new(Kind::AlreadyExists, "file exists").at(p),
            _ => e.at(p),
        }
    }
}

struct Reader(File);
impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        block(self.0.read(buf)).map_err(|e| io_err(e).into())
    }
}

struct Writer(File);
impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        block(self.0.write(buf)).map_err(|e| io_err(e).into())
    }
    fn flush(&mut self) -> io::Result<()> {
        block(self.0.flush()).map_err(|e| io_err(e).into())
    }
}
impl VfsWrite for Writer {
    fn finish(self: Box<Self>) -> VfsResult<()> {
        block(self.0.close()).map_err(io_err)
    }
}

impl Vfs for SftpVfs {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn label(&self) -> String {
        self.url.clone()
    }
    fn address(&self, path: &VfsPath) -> Option<String> {
        crate::way::address(&self.c, path)
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities {
            write: true,
            rename: true,
            symlink: true,
            chmod: true,
            chown: true,
            set_times: true,
            read_from: true,
            append: true,
            atomic_create: false,
            remote: true,
            ..VfsCapabilities::READ_ONLY
        }
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }

    fn read_dir(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        let dir = raw(path);
        self.net
            .run(true, |s| {
                let dir = dir.clone();
                async move {
                    let mut out = Vec::new();
                    let mut links = Vec::new();
                    for e in s.s.read_dir(dir.clone()).await.map_err(err)? {
                        let name = e.file_name();
                        // A slash from a hostile server could point anywhere.
                        if matches!(name.as_bytes(), b"." | b".." | b"") || name.contains(&b'/') {
                            continue;
                        }
                        let m = meta(&e.metadata(), &name);
                        if m.kind.is_symlink() {
                            links.push((out.len(), dir.join(&name)));
                        }
                        out.push(FileEntry::new(path.join(names::decode(&name)), m));
                    }
                    // Requests are pipelined, so this costs a few round trips.
                    for part in links.chunks(64) {
                        let mut set = tokio::task::JoinSet::new();
                        for (i, p) in part.iter().cloned() {
                            let s = s.clone();
                            set.spawn(async move { (i, s.s.metadata(p).await) });
                        }
                        while let Some(r) = set.join_next().await {
                            if let Ok((i, Ok(a))) = r
                                && meta(&a, b"").is_dir()
                            {
                                out[i].meta.kind = FileKind::Symlink { to_dir: true };
                            }
                        }
                    }
                    Ok(out)
                }
            })
            .map_err(|e| e.at(path))
    }

    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        let p = raw(path);
        let mut m = self
            .net
            .run(true, |s| {
                let p = p.clone();
                async move { s.s.symlink_metadata(p).await.map_err(err) }
            })
            .map(|a| meta(&a, p.rsplit(|b| *b == b'/').next().unwrap_or_default()))
            .map_err(|e| e.at(path))?;
        if m.kind.is_symlink() {
            m.kind = FileKind::Symlink { to_dir: self.metadata(path).is_ok_and(|m| m.is_dir()) };
        }
        Ok(m)
    }

    fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        let p = raw(path);
        self.net
            .run(true, |s| {
                let p = p.clone();
                async move { s.s.metadata(p).await.map_err(err) }
            })
            .map(|a| meta(&a, p.rsplit(|b| *b == b'/').next().unwrap_or_default()))
            .map_err(|e| e.at(path))
    }

    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        let p = raw(path);
        self.net
            .run(true, |s| {
                let p = p.clone();
                async move {
                    let mut f = s.s.open(p).await.map_err(err)?;
                    if offset > 0 {
                        f.seek(io::SeekFrom::Start(offset)).await.map_err(io_err)?;
                    }
                    Ok(Box::new(Reader(f)) as Box<dyn Read + Send>)
                }
            })
            .map_err(|e| e.at(path))
    }

    fn create(&self, path: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        let p = raw(path);
        let flags = OpenFlags::WRITE
            | match (o.append_at, o.overwrite) {
                (Some(_), _) => OpenFlags::empty(),
                (None, true) => OpenFlags::CREATE | OpenFlags::TRUNCATE,
                (None, false) => OpenFlags::CREATE | OpenFlags::EXCLUDE,
            };
        self.net
            .run(false, |s| {
                let p = p.clone();
                async move {
                    let mut a = attrs();
                    a.permissions = o.mode.map(|m| m & 0o777 | 0o200);
                    let mut f =
                        s.s.open_with_flags_and_attributes(p, flags, a).await.map_err(err)?;
                    if let Some(at) = o.append_at {
                        if f.metadata().await.map_err(err)?.size != Some(at) {
                            return Err(VfsError::io("the partial file has changed"));
                        }
                        f.seek(io::SeekFrom::Start(at)).await.map_err(io_err)?;
                    }
                    Ok(Box::new(Writer(f)) as Box<dyn VfsWrite>)
                }
            })
            .map_err(|e| {
                if o.overwrite || o.append_at.is_some() {
                    e.at(path)
                } else {
                    self.exists_error(path, e)
                }
            })
    }

    fn mkdir(&self, path: &VfsPath) -> VfsResult<()> {
        let p = raw(path);
        self.net
            .run(false, |s| {
                let p = p.clone();
                async move { s.s.create_dir(p).await.map_err(err) }
            })
            .map_err(|e| self.exists_error(path, e))
    }

    fn remove_file(&self, path: &VfsPath) -> VfsResult<()> {
        let p = raw(path);
        self.net
            .run(false, |s| {
                let p = p.clone();
                async move { s.s.remove_file(p).await.map_err(err) }
            })
            .map_err(|e| e.at(path))
    }

    fn remove_dir(&self, path: &VfsPath) -> VfsResult<()> {
        let p = raw(path);
        self.net
            .run(false, |s| {
                let p = p.clone();
                async move { s.s.remove_dir(p).await.map_err(err) }
            })
            .map_err(|mut e| {
                if e.kind == Kind::Io && self.read_dir(path).is_ok_and(|l| !l.is_empty()) {
                    e = VfsError::new(Kind::DirectoryNotEmpty, "directory is not empty");
                }
                e.at(path)
            })
    }

    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        // OpenSSH refuses to replace a file, other servers may not.
        if !overwrite && self.exists(to)? {
            return Err(VfsError::new(Kind::AlreadyExists, "file exists").at(to));
        }
        let plain = |a: &VfsPath, b: &VfsPath| {
            let (a, b) = (raw(a), raw(b));
            self.net.run(false, |s| {
                let (a, b) = (a.clone(), b.clone());
                async move { s.s.rename(a, b).await.map_err(err) }
            })
        };
        if !overwrite {
            return plain(from, to).map_err(|e| e.at(from));
        }
        // Atomic where the server knows the extension.
        let (a, b) = (raw(from), raw(to));
        let done = self.net.run(false, |s| {
            let (a, b) = (a.clone(), b.clone());
            async move { s.s.posix_rename(a, b).await.map_err(err) }
        });
        match done {
            Ok(true) => Ok(()),
            Ok(false) => rename_over(self, from, to, &plain),
            Err(e) => Err(e),
        }
        .map_err(|e| e.at(from))
    }

    fn read_link(&self, path: &VfsPath) -> VfsResult<OsString> {
        let p = raw(path);
        self.net
            .run(true, |s| {
                let p = p.clone();
                async move { s.s.read_link(p).await.map_err(err) }
            })
            .map(|t| names::decode(&t).into())
            .map_err(|e| e.at(path))
    }

    fn symlink(&self, target: &OsString, link: &VfsPath) -> VfsResult<()> {
        let (t, l) = (names::encode(&target.to_string_lossy()), raw(link));
        self.net
            .run(false, |s| {
                let (t, l) = (SftpString::from(t.clone()), l.clone());
                // OpenSSH swapped the two arguments in version 3 and everybody
                // followed: the target goes first.
                async move { s.s.symlink(t, l).await.map_err(err) }
            })
            .map_err(|e| self.exists_error(link, e))
    }

    fn set_mode(&self, path: &VfsPath, mode: u32) -> VfsResult<()> {
        let mut a = attrs();
        a.permissions = Some(mode & 0o7777);
        self.set(path, a)
    }

    fn set_owner(&self, path: &VfsPath, uid: Option<u32>, gid: Option<u32>) -> VfsResult<()> {
        // The protocol has only both together.
        let old = match (uid, gid) {
            (Some(_), Some(_)) => None,
            _ => self.metadata(path)?.owner,
        };
        let mut a = attrs();
        a.uid = uid.or(old.map(|o| o.0));
        a.gid = gid.or(old.map(|o| o.1));
        self.set(path, a)
    }

    fn accounts(&self) -> VfsResult<Accounts> {
        accounts::from_files(self)
    }

    fn set_modified(&self, path: &VfsPath, time: SystemTime) -> VfsResult<()> {
        let secs = |t: SystemTime| {
            t.duration_since(UNIX_EPOCH).ok().and_then(|d| u32::try_from(d.as_secs()).ok())
        };
        let mut a = attrs();
        a.mtime = secs(time);
        if a.mtime.is_none() {
            return Err(VfsError::unsupported("this date").at(path));
        }
        a.atime = secs(SystemTime::now());
        self.set(path, a)
    }

    fn space(&self, path: &VfsPath) -> VfsResult<Option<SpaceInfo>> {
        let p = raw(path);
        self.net
            .run(true, |s| {
                let p = p.clone();
                async move { s.s.fs_info(p).await.map_err(err) }
            })
            .map(|i| {
                i.map(|i| SpaceInfo {
                    total: i.blocks.saturating_mul(i.fragment_size),
                    free: i.blocks_avail.saturating_mul(i.fragment_size),
                })
            })
            .map_err(|e| e.at(path))
    }
}

impl SftpVfs {
    fn set(&self, path: &VfsPath, a: FileAttributes) -> VfsResult<()> {
        let p = raw(path);
        self.net
            .run(true, |s| {
                let (p, a) = (p.clone(), a.clone());
                async move { s.s.set_metadata(p, a).await.map_err(err) }
            })
            .map_err(|e| e.at(path))
    }
}
