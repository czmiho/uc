use crate::{
    Ask, AskKind, Field, NetOptions, Prompter,
    listing::{self, Item},
    names, rename_over, tls,
    way::Way,
};
use jiff::Timestamp;
use parking_lot::Mutex;
use rustls::{
    client::{ClientSessionMemoryCache, ClientSessionStore},
    pki_types::ServerName,
};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime},
};
use suppaftp::{
    DataStream, FtpError, Mode, RustlsConnector, RustlsFtpStream, Status, TlsConnector, TlsStream,
    TransferStream,
    types::{FileType, FormatControl},
};
use uc_core::{
    CreateOptions, FileEntry, FileKind, FileMetadata, Vfs, VfsCapabilities, VfsError,
    VfsErrorKind as Kind, VfsPath, VfsResult, VfsWrite,
};
use uc_vault::{Connection, Protocol, Secret};

/// Names travel as they are; see [`names`].
#[derive(Debug)]
struct Names;
impl suppaftp::Encoding for Names {
    fn decode(&self, b: &[u8]) -> String {
        names::decode(b)
    }
    fn encode(&self, s: &str) -> io::Result<Vec<u8>> {
        Ok(names::encode(s))
    }
}

fn err(e: FtpError) -> VfsError {
    let conn = |m: String| VfsError::new(Kind::Connection, m);
    match e {
        FtpError::ConnectionError(e) => {
            // The text of the system is "resource temporarily unavailable".
            if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
                && e.get_ref().is_none()
            {
                return conn(TIMEOUT.into());
            }
            let mut v = VfsError::from(e);
            if !v.is_cancelled() {
                v.kind = Kind::Connection;
            }
            v
        }
        FtpError::UnexpectedResponse(r) => {
            let text = names::decode(&r.body);
            let low = text.to_lowercase();
            let has = |s: &str| low.contains(s);
            let kind = match r.status.code() {
                421 | 425 | 426 => Kind::Connection,
                430 | 530 | 532 => Kind::Auth,
                452 | 552 => Kind::NoSpace,
                500 | 502 | 504 => Kind::Unsupported,
                _ if has("not empty") => Kind::DirectoryNotEmpty,
                _ if has("denied") || has("permission") => Kind::PermissionDenied,
                _ if has("no such")
                    || has("not found")
                    || has("not exist")
                    || has("n't exist")
                    || has("cannot find") =>
                {
                    Kind::NotFound
                }
                _ if has("exist") => Kind::AlreadyExists,
                _ => Kind::Io,
            };
            VfsError::new(kind, text.trim())
        }
        e => conn(e.to_string()),
    }
}

const TIMEOUT: &str = "the server does not answer";

/// The control connection works, so say what is special about this one.
fn no_data(a: SocketAddr, e: io::Error) -> FtpError {
    let kind = e.kind();
    let e = if kind == io::ErrorKind::TimedOut { TIMEOUT.into() } else { e.to_string() };
    let m = format!("no connection for data to {a}, a firewall may block passive mode: {e}");
    FtpError::ConnectionError(io::Error::new(kind, m))
}

type Data = TransferStream<<RustlsConnector as TlsConnector>::Stream>;

struct Conn {
    ftp: RustlsFtpStream,
    text: bool,
    used: Instant,
    /// What opens further data connections over TLS.
    sessions: Option<Arc<dyn ClientSessionStore>>,
    tls12: bool,
}

/// The directory listed last, for servers that cannot be asked about one file.
/// A copy of many files into a full directory would list it for each of them.
struct Listed {
    dir: String,
    at: Instant,
    items: HashMap<String, FileMetadata>,
    /// Names we have changed since; they have to be looked up again.
    unsure: HashSet<String>,
    unknown: Vec<String>,
}

/// How long such a listing may answer whether a name is taken.
const FRESH: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Listing {
    items: Vec<Item>,
    /// Lines that must be files, but in a format we do not know.
    unknown: Vec<String>,
}

struct Shared {
    c: Connection,
    options: NetOptions,
    prompter: Arc<dyn Prompter>,
    tls: Option<tls::Tls>,
    way: Arc<Way>,
    /// The server gives too few tickets for TLS 1.3, see [`Shared::exhausted`].
    tls12: AtomicBool,
    tls13_only: AtomicBool,
    password: Mutex<Secret>,
    /// The password has been accepted once.
    proven: AtomicBool,
    listed: Mutex<Option<Listed>>,
    /// Counts our changes, so that a listing from before is not kept.
    changes: AtomicU64,
    /// Idle connections. A transfer occupies one, browsing then takes another.
    pool: Mutex<Vec<Conn>>,
    mlst: AtomicBool,
    rest: AtomicBool,
    mfmt: AtomicBool,
}

pub struct FtpVfs(Arc<Shared>);

impl Shared {
    fn tcp(&self) -> VfsResult<TcpStream> {
        let s = self.way.dial(&self.c.host, self.c.port())?;
        timeouts(&s, self.options.timeout)?;
        Ok(s)
    }

    fn connect(&self) -> VfsResult<Conn> {
        if !self.tls12.load(Relaxed) {
            return self.connect_with(false);
        }
        self.connect_with(true).or_else(|e| {
            let r = self.connect_with(false).map_err(|_| e)?;
            self.tls13_only.store(true, Relaxed);
            self.tls12.store(false, Relaxed);
            Ok(r)
        })
    }

    /// Many servers want each data connection to resume the TLS session of the
    /// control connection. A ticket of TLS 1.3 works only once, and some
    /// servers (ProFTPD) do not send another one. A session of TLS 1.2 may be
    /// resumed any number of times.
    fn exhausted(&self, c: &Conn) -> bool {
        let Some(s) = &c.sessions else { return false };
        if c.tls12 || self.tls13_only.load(Relaxed) {
            return false;
        }
        let Ok(name) = ServerName::try_from(self.c.host.clone()) else { return false };
        match s.take_tls13_ticket(&name) {
            Some(t) => {
                s.insert_tls13_ticket(name, t);
                false
            }
            None => s.tls12_session(&name).is_none(),
        }
    }

    fn connect_with(&self, tls12: bool) -> VfsResult<Conn> {
        let tcp = self.tcp()?;
        let direct = self.way.is_direct();
        let v6 = match direct {
            true => tcp.peer_addr().is_ok_and(|a| a.is_ipv6()),
            // The other end is not the server.
            false => self.c.host.contains(':'),
        };
        // Each control connection has its own sessions: the server knows them
        // apart.
        let sessions: Arc<dyn ClientSessionStore> = Arc::new(ClientSessionMemoryCache::new(8));
        let connector = || {
            let t = self.tls.as_ref().expect("prepared for FTPS");
            RustlsConnector::from(t.with(sessions.clone(), tls12))
        };
        let host = &self.c.host;
        let mut ftp = match self.c.protocol {
            Protocol::FtpsImplicit => {
                RustlsFtpStream::connect_secure_implicit_with_stream(tcp, connector(), host)
            }
            Protocol::FtpsExplicit => RustlsFtpStream::connect_with_stream(tcp)
                .and_then(|f| f.into_secure(connector(), host)),
            _ => RustlsFtpStream::connect_with_stream(tcp),
        }
        .map_err(|e| err(e).at(host))?;
        ftp.set_encoding(Names);
        // The server cannot call back the way we came.
        if self.c.passive || !direct {
            // Servers behind NAT announce an address nobody can reach.
            ftp.set_passive_nat_workaround(true);
            ftp.set_mode(if v6 { Mode::ExtendedPassive } else { Mode::Passive });
            let (limit, way, host) = (self.options.timeout, self.way.clone(), self.c.host.clone());
            ftp = ftp.passive_stream_builder(move |a| {
                let s = match way.is_direct() {
                    true => TcpStream::connect_timeout(&a, limit),
                    false => way.dial(&host, a.port()).map_err(io::Error::from),
                }
                .map_err(|e| no_data(a, e))?;
                timeouts(&s, limit).map_err(FtpError::ConnectionError)?;
                Ok(s)
            });
        } else {
            ftp = ftp.active_mode(self.options.timeout);
        }
        self.login(&mut ftp)?;
        if self.c.protocol == Protocol::FtpsImplicit {
            // The library does this only for explicit TLS.
            ftp.custom_command("PBSZ 0", &[Status::CommandOk]).map_err(err)?;
            ftp.custom_command("PROT P", &[Status::CommandOk]).map_err(err)?;
        }
        if let Ok(f) = ftp.feat() {
            let has = |n: &str| f.keys().any(|k| k.eq_ignore_ascii_case(n));
            self.mlst.store(has("MLST") || has("MLSD"), Relaxed);
            self.mfmt.store(has("MFMT"), Relaxed);
            self.rest.store(has("REST"), Relaxed);
            if has("UTF8") {
                let _ = ftp.opts("UTF8", Some("ON"));
            }
        }
        ftp.transfer_type(FileType::Binary).map_err(err)?;
        let sessions = self.tls.is_some().then_some(sessions);
        Ok(Conn { ftp, text: false, used: Instant::now(), sessions, tls12 })
    }

    fn login(&self, ftp: &mut RustlsFtpStream) -> VfsResult<()> {
        let anonymous = self.c.user.is_empty() || self.c.user == "anonymous";
        let user = if anonymous { "anonymous" } else { &self.c.user };
        let target = format!("{user}@{}", self.c.host);
        // Kept locked, so that parallel connections ask only once.
        let mut password = self.password.lock();
        for attempt in 0..3 {
            if password.is_empty() && !anonymous {
                let ask = Ask {
                    kind: AskKind::Password,
                    target: target.clone(),
                    fields: vec![Field { label: "Password".into(), echo: false }],
                    retry: attempt > 0,
                };
                let a = self.prompter.ask(&ask).ok_or_else(VfsError::cancelled)?;
                *password = a.into_iter().next().unwrap_or_default();
            }
            let p = if password.is_empty() { "anonymous@" } else { password.expose() };
            match ftp.login(user, p).map_err(err) {
                Ok(()) => {
                    self.proven.store(true, Relaxed);
                    return Ok(());
                }
                // Refused later, it is not the password but the number of
                // connections.
                Err(e)
                    if e.kind == Kind::Auth
                        && !anonymous
                        && attempt < 2
                        && !self.proven.load(Relaxed) =>
                {
                    *password = Secret::default();
                }
                Err(e) => return Err(e.at(&target)),
            }
        }
        unreachable!("the last attempt returns")
    }

    fn take(&self) -> VfsResult<Conn> {
        loop {
            let Some(mut c) = self.pool.lock().pop() else { return self.connect() };
            // Servers close idle connections without telling.
            if c.used.elapsed() < Duration::from_secs(10) || c.ftp.noop().is_ok() {
                return Ok(c);
            }
            // The other ones are most likely dead as well, and each of them would
            // be waited for.
            self.pool.lock().clear();
        }
    }

    fn put(&self, mut c: Conn) {
        if self.exhausted(&c) {
            self.tls12.store(true, Relaxed);
            return;
        }
        c.used = Instant::now();
        let mut p = self.pool.lock();
        if p.len() < 4 {
            p.push(c);
        }
    }

    /// One command. A dead connection is replaced and, if `again`, the
    /// command repeated. Returns the connection that was used.
    fn attempt<T>(
        &self,
        again: bool,
        mut f: impl FnMut(&mut Conn) -> Result<T, FtpError>,
    ) -> VfsResult<(Conn, T)> {
        let mut attempt = 0;
        loop {
            let mut c = self.take()?;
            match f(&mut c).map_err(err) {
                Err(e) if e.kind == Kind::Connection => {
                    drop(c);
                    // The other idle ones are most likely dead as well.
                    self.pool.lock().clear();
                    attempt += 1;
                    if !again || attempt > 1 {
                        return Err(e);
                    }
                }
                Ok(r) => return Ok((c, r)),
                Err(e) => {
                    self.put(c);
                    return Err(e);
                }
            }
        }
    }

    fn run<T>(&self, again: bool, f: impl FnMut(&mut Conn) -> Result<T, FtpError>) -> VfsResult<T> {
        let (c, r) = self.attempt(again, f)?;
        self.put(c);
        Ok(r)
    }

    fn list(&self, dir: &str) -> VfsResult<Listing> {
        let mlst = self.mlst.load(Relaxed);
        let changes = self.changes.load(Relaxed);
        let lines = self.run(true, |c| {
            // Paths with spaces or a leading dash confuse LIST.
            c.ftp.cwd(dir)?;
            if mlst {
                match c.ftp.mlsd(None) {
                    // Not when it is only this directory that cannot be read.
                    Err(FtpError::UnexpectedResponse(r))
                        if matches!(r.status.code(), 500..=504) =>
                    {
                        self.mlst.store(false, Relaxed)
                    }
                    r => return r.map(|l| (true, l)),
                }
            }
            match c.ftp.list(Some("-a")) {
                // Not everybody knows the option.
                Ok(l) if !l.is_empty() => Ok((false, l)),
                Ok(_) | Err(FtpError::UnexpectedResponse(_)) => {
                    c.ftp.list(None).map(|l| (false, l))
                }
                Err(e) => Err(e),
            }
        })?;
        let now = Timestamp::now();
        let mut out = Listing::default();
        for l in lines.1 {
            let (item, noise) = match lines.0 {
                true => (listing::facts(&l), listing::is_noise_of_facts(&l)),
                false => (listing::any(&l, now), listing::is_noise(&l)),
            };
            match item {
                Some(i) => out.items.push(i),
                // Shorter ones are messages such as "No files found".
                None if noise => {}
                None if l.split_whitespace().count() < 4 && !listing::is_entry(&l) => {}
                None => out.unknown.push(l),
            }
        }
        if !lines.0 {
            let mut kept = self.listed.lock();
            *kept = (self.changes.load(Relaxed) == changes).then(|| Listed {
                dir: dir.into(),
                at: Instant::now(),
                items: out.items.iter().map(|i| (i.name.clone(), i.meta.clone())).collect(),
                unsure: HashSet::new(),
                unknown: out.unknown.clone(),
            });
        }
        Ok(out)
    }

    /// Remember that we have changed something about this name.
    fn changed(&self, path: &VfsPath) {
        self.changes.fetch_add(1, Relaxed);
        if let (Some(l), Some(n)) = (&mut *self.listed.lock(), path.file_name())
            && path.parent().is_some_and(|d| p(&d) == l.dir)
        {
            let n = n.to_string_lossy().into_owned();
            l.items.remove(&n);
            l.unsure.insert(n);
        }
    }

    /// The same for a file that is certainly gone.
    fn removed(&self, path: &VfsPath) {
        self.changed(path);
        if let (Some(l), Some(n)) = (&mut *self.listed.lock(), path.file_name())
            && path.parent().is_some_and(|d| p(&d) == l.dir)
        {
            l.unsure.remove(&*n.to_string_lossy());
        }
    }

    /// What the last listing says about a name, `None` when it is too old.
    fn known(&self, dir: &VfsPath, name: &str) -> Option<VfsResult<Option<FileMetadata>>> {
        let l = self.listed.lock();
        let l = l.as_ref().filter(|l| l.dir == p(dir) && l.at.elapsed() < FRESH)?;
        (!l.unsure.contains(name)).then(|| found(l.items.get(name).cloned(), &l.unknown, name))
    }

    /// Whether the directory can be entered, `None` when it was not possible
    /// to ask.
    fn is_dir(&self, p: &str) -> Option<bool> {
        match self.run(true, |c| c.ftp.cwd(p)) {
            Ok(()) => Some(true),
            Err(e) if matches!(e.kind, Kind::Connection | Kind::Auth) => None,
            Err(_) => Some(false),
        }
    }

    /// Find out which links lead to directories. A request for each takes
    /// long, so more connections do it.
    fn resolve(&self, entries: &mut [FileEntry]) {
        let links: Vec<_> = entries
            .iter_mut()
            .filter(|e| e.meta.kind == FileKind::Symlink { to_dir: false })
            .map(|e| (e, OnceLock::new()))
            .collect();
        let next = AtomicUsize::new(0);
        let work = || {
            while let Some((e, to_dir)) = links.get(next.fetch_add(1, Relaxed)) {
                match self.is_dir(p(&e.path)) {
                    Some(d) => _ = to_dir.set(d),
                    // Probably too many connections; the rest is for others.
                    None => return,
                }
            }
        };
        std::thread::scope(|s| {
            for _ in 1..(links.len() / 8).clamp(1, 4) {
                s.spawn(work);
            }
            work();
        });
        // Once this one fails as well, the server is gone.
        let mut answers = true;
        for (e, to_dir) in links {
            let mut to_dir = to_dir.into_inner();
            if to_dir.is_none() && answers {
                to_dir = self.is_dir(p(&e.path));
                answers = to_dir.is_some();
            }
            e.meta.kind = FileKind::Symlink { to_dir: to_dir.unwrap_or(false) };
        }
    }

    fn size(&self, path: &VfsPath) -> VfsResult<u64> {
        let r = self.run(true, |c| {
            // In text mode servers refuse it or count differently.
            self.set_type(c, false)?;
            c.ftp.size(p(path))
        });
        r.map(|n| n as u64).map_err(|e| e.at(path))
    }

    fn set_type(&self, c: &mut Conn, text: bool) -> Result<(), FtpError> {
        if c.text != text {
            c.ftp.transfer_type(if text {
                FileType::Ascii(FormatControl::Default)
            } else {
                FileType::Binary
            })?;
            c.text = text;
        }
        Ok(())
    }

    fn is_text(&self, p: &VfsPath) -> bool {
        const TEXT: &[&str] = &[
            "txt", "md", "htm", "html", "css", "js", "ts", "json", "xml", "csv", "ini", "conf",
            "cfg", "log", "php", "pl", "py", "rb", "sh", "c", "h", "cpp", "hpp", "rs", "java",
            "sql", "yml", "yaml", "toml", "bat", "cmd", "ps1", "tex", "svg",
        ];
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        self.c.ascii && TEXT.contains(&uc_core::vfs::split_extension(&name).1.as_str())
    }
}

fn timeouts(s: &TcpStream, t: Duration) -> io::Result<()> {
    s.set_read_timeout(Some(t))?;
    s.set_write_timeout(Some(t))?;
    s.set_nodelay(true)
}

/// A file that is not in a listing exists all the same if the listing has a
/// line for it that we could not read.
fn found(
    m: Option<FileMetadata>,
    unknown: &[String],
    name: &str,
) -> VfsResult<Option<FileMetadata>> {
    match unknown.iter().find(|l| m.is_none() && l.contains(name)) {
        Some(l) => Err(VfsError::io(format!("unknown format of the directory listing: {l}"))),
        None => Ok(m),
    }
}

fn p(path: &VfsPath) -> &str {
    path.as_posix().unwrap_or("/")
}

/// A command must stay one command.
fn check(path: &VfsPath) -> VfsResult<()> {
    if p(path).contains(['\r', '\n', '\0']) {
        return Err(VfsError::new(Kind::InvalidName, "FTP cannot transfer this name").at(path));
    }
    Ok(())
}

impl FtpVfs {
    pub fn connect(
        c: &Connection,
        o: &NetOptions,
        prompter: Arc<dyn Prompter>,
    ) -> VfsResult<(Self, String)> {
        let tls = match c.protocol {
            Protocol::Ftp => None,
            _ => Some(tls::config(c, o, prompter.clone())?),
        };
        let s = Shared {
            password: Mutex::new(c.password.clone()),
            proven: AtomicBool::new(false),
            listed: Mutex::default(),
            changes: AtomicU64::new(0),
            c: c.clone(),
            options: o.clone(),
            way: Arc::new(Way::new(c, o, prompter.clone())?),
            prompter,
            tls,
            tls12: AtomicBool::new(false),
            tls13_only: AtomicBool::new(false),
            pool: Mutex::default(),
            mlst: AtomicBool::new(false),
            rest: AtomicBool::new(false),
            mfmt: AtomicBool::new(false),
        };
        let home = s.run(false, |c| c.ftp.pwd())?;
        Ok((Self(Arc::new(s)), home))
    }

    fn free(&self, path: &VfsPath) -> VfsResult<()> {
        let mut taken = self.exists(path)?;
        if !taken && !self.0.mlst.load(Relaxed) {
            // The listing may be some seconds old.
            taken = match self.0.size(path) {
                Ok(_) => true,
                Err(e) if e.kind == Kind::Connection => return Err(e),
                Err(e) if e.kind == Kind::NotFound => false,
                Err(_) => self.find(path)?.is_some(),
            };
        }
        if taken {
            return Err(VfsError::new(Kind::AlreadyExists, "file exists").at(path));
        }
        Ok(())
    }

    /// vsftpd says only that something failed. Look what the reason may be.
    fn explain(&self, mut e: VfsError, path: &VfsPath) -> VfsError {
        let low = e.message.to_lowercase();
        if e.kind == Kind::Io && ["failed", "could not"].iter().any(|s| low.contains(s)) {
            match self.exists(path) {
                Ok(true) => e.kind = Kind::PermissionDenied,
                Ok(false) => e.kind = Kind::NotFound,
                Err(_) => {}
            }
        }
        e.at(path)
    }

    /// The same for a name that was to be created.
    fn explain_new(&self, e: VfsError, path: &VfsPath) -> VfsError {
        let kind = path.parent().map(|d| self.explain(e.clone(), &d).kind);
        VfsError { kind: kind.unwrap_or(e.kind), ..e }.at(path)
    }

    /// Without MLST only the directory listing tells.
    fn find(&self, path: &VfsPath) -> VfsResult<Option<FileMetadata>> {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(Some(FileMetadata::new(FileKind::Dir, 0)));
        };
        let l = self.0.list(p(&dir)).map_err(|e| self.explain(e, &dir))?;
        let name = name.to_string_lossy();
        let m = l.items.into_iter().find(|i| i.name == name).map(|i| i.meta);
        found(m, &l.unknown, &name).map_err(|e| e.at(path))
    }

    fn rename_plain(&self, from: &VfsPath, to: &VfsPath) -> VfsResult<()> {
        let r = self.0.run(false, |c| c.ftp.rename(p(from), p(to)));
        self.0.changed(to);
        if r.is_ok() {
            self.0.removed(from)
        } else {
            self.0.changed(from)
        }
        r
    }
}

struct Transfer {
    shared: Arc<Shared>,
    /// Declared before `conn`: it needs the control connection while closing.
    stream: Option<Data>,
    conn: Option<Conn>,
}

impl Transfer {
    fn start(
        shared: &Arc<Shared>,
        again: bool,
        text: bool,
        mut open: impl FnMut(&mut RustlsFtpStream) -> Result<Data, FtpError>,
    ) -> VfsResult<Self> {
        let (c, s) = shared.attempt(again, |c| {
            shared.set_type(c, text)?;
            open(&mut c.ftp)
        })?;
        Ok(Self { shared: shared.clone(), stream: Some(s), conn: Some(c) })
    }

    /// End an upload politely and read what the server has sent meanwhile: with
    /// TLS 1.3 also the ticket that opens the next data connection. Without it
    /// a server that insists on them lets only two or three files through.
    fn collect_tickets(&mut self) -> io::Result<()> {
        let limit = self.shared.options.timeout.min(Duration::from_secs(5));
        let Some(DataStream::Ssl(s)) = self.stream.as_mut().map(|s| s.get_mut()) else {
            return Ok(());
        };
        let s = s.mut_ref();
        s.flush()?;
        s.conn.send_close_notify();
        s.flush()?;
        s.sock.shutdown(Shutdown::Write)?;
        s.sock.set_read_timeout(Some(limit))?;
        while s.conn.read_tls(&mut s.sock)? > 0 {
            s.conn.process_new_packets().map_err(io::Error::other)?;
        }
        Ok(())
    }

    /// Read the server's verdict and return the connection to the pool.
    fn end(&mut self) -> VfsResult<()> {
        let Some(s) = self.stream.take() else { return Ok(()) };
        let r = s.finish().map_err(err);
        if let Some(c) = self.conn.take()
            && r.is_ok()
        {
            self.shared.put(c);
        }
        r.map_err(|mut e| {
            // 451, 550… after the data: what arrived is not the whole file.
            if e.kind == Kind::Io {
                e.message = format!("the transfer failed: {}", e.message);
            }
            e
        })
    }
}

fn lost(e: io::Error) -> io::Error {
    err(FtpError::ConnectionError(e)).into()
}

struct Reader {
    t: Transfer,
    /// Text mode: a CR waiting for the next byte.
    text: bool,
    cr: bool,
    /// Read, but there was no room for it.
    ahead: Option<u8>,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if let Some(b) = self.ahead.take() {
            buf[0] = b;
            return Ok(1);
        }
        loop {
            if self.cr && buf.len() == 1 {
                let mut two = [0; 2];
                let n = self.read(&mut two)?;
                self.ahead = (n == 2).then_some(two[1]);
                buf[0] = two[0];
                return Ok(n.min(1));
            }
            let Some(s) = &mut self.t.stream else { return Ok(0) };
            // Room for a CR put back.
            let from = self.cr as usize;
            let n = s.read(&mut buf[from..]).map_err(lost)?;
            if n == 0 {
                self.t.end().map_err(io::Error::from)?;
                if std::mem::take(&mut self.cr) {
                    buf[0] = b'\r';
                    return Ok(1);
                }
                return Ok(0);
            }
            if !self.text || cfg!(windows) {
                return Ok(n);
            }
            if from == 1 {
                buf[0] = b'\r';
            }
            self.cr = false;
            let (mut w, end) = (0, from + n);
            for r in 0..end {
                if buf[r] == b'\r' {
                    if r + 1 == end {
                        self.cr = true;
                        continue;
                    }
                    if buf[r + 1] == b'\n' {
                        continue;
                    }
                }
                buf[w] = buf[r];
                w += 1;
            }
            if w > 0 {
                return Ok(w);
            }
        }
    }
}

struct Writer {
    t: Transfer,
    text: bool,
    last: u8,
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let s = self.t.stream.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        let r = if self.text {
            let mut out = Vec::with_capacity(buf.len() + buf.len() / 16);
            for &b in buf {
                if b == b'\n' && self.last != b'\r' {
                    out.push(b'\r');
                }
                out.push(b);
                self.last = b;
            }
            s.write_all(&out).map(|()| buf.len())
        } else {
            s.write(buf)
        };
        r.map_err(|e| {
            // The server's reply (disk full…) says more than a broken pipe.
            match self.t.end() {
                Err(v) if v.kind != Kind::Connection => v.into(),
                _ => lost(e),
            }
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        self.t.stream.as_mut().map_or(Ok(()), |s| s.flush())
    }
}

impl VfsWrite for Writer {
    fn finish(mut self: Box<Self>) -> VfsResult<()> {
        self.flush()?;
        // Whether the file is complete is what the server says next.
        let _ = self.t.collect_tickets();
        self.t.end()
    }
}

impl Vfs for FtpVfs {
    fn id(&self) -> String {
        self.0.way.id() + &crate::way::owner(&self.0.c) + &self.0.c.url()
    }
    fn label(&self) -> String {
        self.0.c.url()
    }
    fn address(&self, path: &VfsPath) -> Option<String> {
        crate::way::address(&self.0.c, path)
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities {
            write: true,
            rename: true,
            chmod: true,
            set_times: self.0.mfmt.load(Relaxed),
            read_from: self.0.rest.load(Relaxed),
            append: self.0.rest.load(Relaxed),
            atomic_create: false,
            remote: true,
            ..VfsCapabilities::READ_ONLY
        }
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }
    fn converts(&self, path: &VfsPath) -> bool {
        self.0.is_text(path)
    }
    fn takes_commands(&self) -> bool {
        true
    }

    fn command(&self, dir: &VfsPath, line: &str) -> VfsResult<String> {
        check(dir)?;
        let line = line.trim();
        let word = line.split(' ').next().unwrap_or_default().to_ascii_uppercase();
        // These need a second connection, or end the one that is used.
        const NOT: &[&str] = &[
            "ABOR", "ACCT", "APPE", "AUTH", "CCC", "EPRT", "EPSV", "LIST", "MLSD", "NLST", "PASS",
            "PASV", "PORT", "PROT", "QUIT", "REIN", "REST", "RETR", "STOR", "STOU", "USER",
        ];
        if line.is_empty() || line.contains(['\r', '\n', '\0']) || NOT.contains(&&word[..]) {
            return Err(VfsError::new(Kind::InvalidInput, "this command cannot be sent").at(line));
        }
        let (c, r) = self
            .0
            .attempt(false, |c| {
                c.ftp.cwd(p(dir))?;
                match c.ftp.custom_command(line, &[]) {
                    Err(FtpError::UnexpectedResponse(r)) => Ok(r),
                    r => r,
                }
            })
            .map_err(|e| e.at(line))?;
        // It may have changed something that we count on.
        if matches!(&word[..], "SITE" | "STAT" | "HELP" | "FEAT" | "NOOP" | "SYST") {
            self.0.put(c);
        }
        self.0.changes.fetch_add(1, Relaxed);
        *self.0.listed.lock() = None;
        Ok(names::decode(&r.body).trim_end().to_string())
    }

    fn read_dir(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        check(path)?;
        let l = self.0.list(p(path)).map_err(|e| self.explain(e, path))?;
        // Synchronizing with an incomplete listing would delete files.
        if let Some(l) = l.unknown.iter().find(|u| l.items.is_empty() || listing::is_entry(u)) {
            let m = format!("unknown format of the directory listing: {l}");
            return Err(VfsError::io(m).at(path));
        }
        let mut out: Vec<_> =
            l.items.into_iter().map(|i| FileEntry::new(path.join(i.name), i.meta)).collect();
        self.0.resolve(&mut out);
        Ok(out)
    }

    fn exists(&self, path: &VfsPath) -> VfsResult<bool> {
        check(path)?;
        if !self.0.mlst.load(Relaxed)
            && let (Some(dir), Some(name)) = (path.parent(), path.file_name())
        {
            if let Some(r) = self.0.known(&dir, &name.to_string_lossy()) {
                return r.map(|m| m.is_some()).map_err(|e| e.at(path));
            }
            return match self.find(path) {
                Err(e) if e.kind == Kind::NotFound => Ok(false),
                r => r.map(|m| m.is_some()),
            };
        }
        match self.symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind == Kind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        check(path)?;
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(FileMetadata::new(FileKind::Dir, 0));
        };
        if self.0.mlst.load(Relaxed) {
            match self.0.run(true, |c| c.ftp.mlst(Some(p(path)))) {
                Ok(l) => {
                    if let Some(mut i) = l.lines().find_map(listing::facts) {
                        i.meta.hidden = name.to_string_lossy().starts_with('.');
                        if i.meta.kind.is_symlink() {
                            i.meta.kind = FileKind::Symlink {
                                to_dir: self.0.is_dir(p(path)).unwrap_or(false),
                            };
                        }
                        return Ok(i.meta);
                    }
                }
                Err(e) if matches!(e.kind, Kind::NotFound | Kind::Connection) => {
                    return Err(e.at(path));
                }
                Err(_) => {}
            }
        }
        // For a file seen a moment ago its size is enough.
        if let Some(Ok(Some(mut m))) = self.0.known(&dir, &name.to_string_lossy())
            && m.kind == FileKind::File
            && let Ok(n) = self.0.size(path)
        {
            m.size = n;
            return Ok(m);
        }
        let mut m = self
            .find(path)?
            .ok_or_else(|| VfsError::new(Kind::NotFound, "no such file").at(path))?;
        if m.kind == (FileKind::Symlink { to_dir: false }) {
            m.kind = FileKind::Symlink { to_dir: self.0.is_dir(p(path)).unwrap_or(false) };
        }
        Ok(m)
    }

    fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        let mut m = self.symlink_metadata(path)?;
        if let FileKind::Symlink { to_dir } = m.kind {
            m.kind = if to_dir { FileKind::Dir } else { FileKind::File };
            if !to_dir {
                m.size = self.0.size(path)?;
            }
        }
        Ok(m)
    }

    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        check(path)?;
        let text = self.0.is_text(path);
        let at = usize::try_from(offset)
            .map_err(|_| VfsError::unsupported("a file of this size").at(path))?;
        let t = Transfer::start(&self.0, true, text, |f| {
            // Some servers do not know the command at all.
            if at > 0 {
                f.resume_transfer(at)?;
            }
            f.retr_as_stream(p(path))
        })
        .map_err(|e| self.explain(e, path))?;
        Ok(Box::new(Reader { t, text, cr: false, ahead: None }))
    }

    fn create(&self, path: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        check(path)?;
        // FTP has no exclusive creation; this check is the best there is.
        if !o.overwrite && o.append_at.is_none() {
            self.free(path)?;
        }
        if let Some(n) = o.append_at
            && self.symlink_metadata(path)?.size != n
        {
            return Err(VfsError::io("the partial file has changed").at(path));
        }
        let text = self.0.is_text(path);
        self.0.changed(path);
        let t = Transfer::start(&self.0, false, text, |f| match o.append_at {
            Some(_) => f.append_with_stream(p(path)),
            None => f.put_with_stream(p(path)),
        })
        .map_err(|e| self.explain_new(e, path))?;
        Ok(Box::new(Writer { t, text, last: 0 }))
    }

    fn mkdir(&self, path: &VfsPath) -> VfsResult<()> {
        check(path)?;
        let r = self.0.run(false, |c| c.ftp.mkdir(p(path)));
        self.0.changed(path);
        r.map_err(|e| match self.free(path) {
            Err(x) if x.kind == Kind::AlreadyExists && e.kind != Kind::Connection => x,
            _ => self.explain_new(e, path),
        })
    }

    fn remove_file(&self, path: &VfsPath) -> VfsResult<()> {
        check(path)?;
        let r = self.0.run(false, |c| c.ftp.rm(p(path)));
        if r.is_ok() {
            self.0.removed(path)
        } else {
            self.0.changed(path)
        }
        r.map_err(|e| self.explain(e, path))
    }

    fn remove_dir(&self, path: &VfsPath) -> VfsResult<()> {
        check(path)?;
        let r = self
            .0
            .run(false, |c| {
                // Some servers refuse to remove the current directory.
                c.ftp.cwd("/")?;
                c.ftp.rmdir(p(path))
            })
            .map_err(|mut e| {
                if e.kind != Kind::Connection
                    && self.0.list(p(path)).is_ok_and(|l| !l.items.is_empty())
                {
                    e = VfsError::new(Kind::DirectoryNotEmpty, "directory is not empty");
                }
                self.explain(e, path)
            });
        if r.is_ok() {
            self.0.removed(path)
        } else {
            self.0.changed(path)
        }
        r
    }

    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        check(from)?;
        check(to)?;
        // Most servers replace the target without a word.
        if !overwrite {
            self.free(to)?;
        }
        if overwrite {
            rename_over(self, from, to, &|a, b| self.rename_plain(a, b))
        } else {
            self.rename_plain(from, to)
        }
        .map_err(|e| self.explain(e, from))
    }

    fn set_mode(&self, path: &VfsPath, mode: u32) -> VfsResult<()> {
        check(path)?;
        let cmd = format!("CHMOD {:o} {}", mode & 0o7777, p(path));
        self.0.run(true, |c| c.ftp.site(&cmd)).map(drop).map_err(|e| self.explain(e, path))
    }

    fn set_modified(&self, path: &VfsPath, time: SystemTime) -> VfsResult<()> {
        check(path)?;
        let t = Timestamp::try_from(time).map_err(|e| VfsError::io(e.to_string()).at(path))?;
        let cmd = format!("MFMT {} {}", t.strftime("%Y%m%d%H%M%S"), p(path));
        self.0
            .run(true, |c| c.ftp.custom_command(&cmd, &[Status::File]))
            .map(drop)
            .map_err(|e| e.at(path))
    }
}
