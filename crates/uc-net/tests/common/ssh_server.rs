//! SSH server inside the test process: SFTP on real files, commands through
//! `sh`, port forwarding for jump hosts.

use russh::{
    Channel, ChannelId, ChannelMsg, MethodKind, MethodSet,
    keys::{Algorithm, PrivateKey, PublicKey},
    server::{
        self, Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Response, Server as _, Session,
        VerifiedPublicKey,
    },
};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status,
    StatusCode, Version,
};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    net::SocketAddr,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Default)]
pub struct Rules {
    pub password: Option<&'static str>,
    pub key: Option<PublicKey>,
    /// Password, then one-time code, both through keyboard-interactive.
    pub code: Option<&'static str>,
    /// The key alone is not enough.
    pub key_and_password: bool,
    pub no_sftp: bool,
    /// Use this program instead of the built-in SFTP server.
    pub sftp_program: Option<&'static str>,
}

#[derive(Clone)]
pub struct Server {
    rules: Rules,
    pub logins: Arc<Mutex<Vec<String>>>,
}

pub struct Running {
    pub port: u16,
    pub logins: Arc<Mutex<Vec<String>>>,
    _rt: tokio::runtime::Runtime,
}

pub fn start(rules: Rules) -> Running {
    start_with(rules, new_key())
}

pub fn new_key() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
}

pub fn start_with(rules: Rules, key: PrivateKey) -> Running {
    let rt =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let socket = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = socket.local_addr().unwrap().port();
    let mut config = server::Config::default();
    config.auth_rejection_time = Duration::from_millis(1);
    config.keys = vec![key];
    let mut s = Server { rules, logins: Arc::default() };
    let logins = s.logins.clone();
    rt.spawn(async move { s.run_on_socket(Arc::new(config), &socket).await });
    Running { port, logins, _rt: rt }
}

impl server::Server for Server {
    type Handler = Client;
    fn new_client(&mut self, _: Option<SocketAddr>) -> Client {
        Client { s: self.clone(), key_ok: false, password_ok: false, channels: HashMap::new() }
    }
}

pub struct Client {
    s: Server,
    key_ok: bool,
    password_ok: bool,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl Client {
    fn reject(&self) -> Auth {
        let r = &self.s.rules;
        let mut m = MethodSet::empty();
        if r.key.is_some() && !self.key_ok {
            m.push(MethodKind::PublicKey);
        }
        if r.password.is_some() && r.code.is_none() && (!r.key_and_password || self.key_ok) {
            m.push(MethodKind::Password);
        }
        if r.code.is_some() {
            m.push(MethodKind::KeyboardInteractive);
        }
        Auth::Reject { proceed_with_methods: Some(m), partial_success: false }
    }
    fn ok(&self, how: &str) -> Auth {
        self.s.logins.lock().unwrap().push(how.into());
        Auth::Accept
    }
}

impl server::Handler for Client {
    type Error = russh::Error;

    async fn auth_none(&mut self, _: &str) -> Result<Auth, Self::Error> {
        Ok(self.reject())
    }

    async fn auth_password(&mut self, _: &str, p: &str) -> Result<Auth, Self::Error> {
        let r = &self.s.rules;
        let ok = r.password == Some(p) && r.code.is_none() && (!r.key_and_password || self.key_ok);
        Ok(if ok { self.ok("password") } else { self.reject() })
    }

    async fn auth_publickey_offered(
        &mut self,
        _: &str,
        k: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        let known =
            self.s.rules.key.as_ref().is_some_and(|m| m.key_data() == k.public_key.key_data());
        Ok(if known { Auth::Accept } else { self.reject() })
    }

    async fn auth_publickey(
        &mut self,
        _: &str,
        k: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if self.s.rules.key.as_ref().is_none_or(|m| m.key_data() != k.public_key.key_data()) {
            return Ok(self.reject());
        }
        self.key_ok = true;
        if !self.s.rules.key_and_password {
            return Ok(self.ok("key"));
        }
        let mut r = self.reject();
        if let Auth::Reject { partial_success, .. } = &mut r {
            *partial_success = true;
        }
        Ok(r)
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _: &str,
        _: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        let Some(code) = self.s.rules.code else { return Ok(self.reject()) };
        let ask = |p: &'static str| Auth::Partial {
            name: "Login".into(),
            instructions: "Two steps".into(),
            prompts: vec![(p.into(), false)].into(),
        };
        let Some(answer) = response.and_then(|mut r| r.next()) else {
            return Ok(ask("Password: "));
        };
        if !self.password_ok {
            if Some(std::str::from_utf8(&answer).unwrap()) != self.s.rules.password {
                return Ok(self.reject());
            }
            self.password_ok = true;
            return Ok(ask("Code: "));
        }
        self.password_ok = false;
        Ok(if answer == code.as_bytes() { self.ok("code") } else { self.reject() })
    }

    async fn channel_open_session(
        &mut self,
        c: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(c.id(), c);
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        c: Channel<Msg>,
        host: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.s.logins.lock().unwrap().push(format!("forward {host}"));
        let mut to = tokio::net::TcpStream::connect(("127.0.0.1", port as u16)).await?;
        reply.accept().await;
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut c.into_stream(), &mut to).await;
        });
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" || self.s.rules.no_sftp {
            return session.channel_failure(id);
        }
        session.channel_success(id)?;
        let c = self.channels.remove(&id).unwrap();
        match self.s.rules.sftp_program {
            Some(p) => drop(tokio::spawn(command(c, p.into()))),
            None => {
                russh_sftp::server::run(c.into_stream(), Sftp::default()).await;
            }
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        cmd: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(id)?;
        let c = self.channels.remove(&id).unwrap();
        tokio::spawn(command(c, std::ffi::OsStr::from_bytes(cmd).into()));
        Ok(())
    }
}

async fn command(c: Channel<Msg>, cmd: std::ffi::OsString) {
    let mut p = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (mut stdin, mut out, mut err) =
        (p.stdin.take(), p.stdout.take().unwrap(), p.stderr.take().unwrap());
    let (mut rx, tx) = c.split();
    let input = tokio::spawn(async move {
        while let Some(m) = rx.wait().await {
            match m {
                ChannelMsg::Data { data } => {
                    if let Some(s) = &mut stdin
                        && s.write_all(&data).await.is_err()
                    {
                        stdin = None;
                    }
                }
                ChannelMsg::Eof => stdin = None,
                _ => {}
            }
        }
    });
    let mut buf = vec![0; 32768];
    while let Ok(n @ 1..) = out.read(&mut buf).await {
        if tx.data_bytes(buf[..n].to_vec()).await.is_err() {
            input.abort();
            return;
        }
    }
    let mut e = Vec::new();
    let _ = err.read_to_end(&mut e).await;
    let _ = tx.extended_data_bytes(1, e).await;
    let code = p.wait().await.ok().and_then(|s| s.code()).unwrap_or(255);
    let _ = tx.exit_status(code as u32).await;
    let _ = tx.eof().await;
    let _ = tx.close().await;
}

/// SFTP version 3 without any extension.
#[derive(Default)]
struct Sftp {
    next: u32,
    files: HashMap<Vec<u8>, (fs::File, PathBuf)>,
    dirs: HashMap<Vec<u8>, Vec<File>>,
}

fn path(s: &SftpString) -> PathBuf {
    Path::new(std::ffi::OsStr::from_bytes(s.as_bytes())).into()
}

fn code(e: std::io::Error) -> StatusCode {
    match e.kind() {
        ErrorKind::NotFound => StatusCode::NoSuchFile,
        ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn attributes(m: &fs::Metadata) -> FileAttributes {
    let mut a = FileAttributes::empty();
    a.size = Some(m.len());
    a.permissions = Some(m.mode());
    a.mtime = Some(m.mtime() as u32);
    a.atime = Some(m.atime() as u32);
    a
}

fn done(id: u32, r: std::io::Result<()>) -> Result<Status, StatusCode> {
    r.map_err(code)?;
    Ok(Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en".into(),
    })
}

impl Sftp {
    fn handle(&mut self) -> Vec<u8> {
        self.next += 1;
        self.next.to_string().into_bytes()
    }
}

impl russh_sftp::server::Handler for Sftp {
    type Error = StatusCode;
    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }
    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, StatusCode> {
        Ok(Version::new())
    }
    async fn realpath(&mut self, id: u32, p: SftpString) -> Result<Name, StatusCode> {
        let p = fs::canonicalize(path(&p)).map_err(code)?;
        Ok(Name { id, files: vec![File::dummy(p.as_os_str().as_bytes().to_vec())] })
    }
    async fn open(
        &mut self,
        id: u32,
        p: SftpString,
        f: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        let file = fs::OpenOptions::new()
            .read(f.contains(OpenFlags::READ))
            .write(f.contains(OpenFlags::WRITE))
            .create(f.contains(OpenFlags::CREATE))
            .create_new(f.contains(OpenFlags::EXCLUDE))
            .truncate(f.contains(OpenFlags::TRUNCATE))
            .open(path(&p))
            .map_err(code)?;
        let h = self.handle();
        self.files.insert(h.clone(), (file, path(&p)));
        Ok(Handle { id, handle: h.into() })
    }
    async fn close(&mut self, id: u32, h: SftpHandle) -> Result<Status, StatusCode> {
        self.files.remove(h.as_bytes());
        self.dirs.remove(h.as_bytes());
        done(id, Ok(()))
    }
    async fn read(
        &mut self,
        id: u32,
        h: SftpHandle,
        at: u64,
        len: u32,
    ) -> Result<Data, StatusCode> {
        let (f, _) = self.files.get(h.as_bytes()).ok_or(StatusCode::Failure)?;
        // Short replies are legal and must be handled.
        let mut data = vec![0; (len as usize).min(20_000)];
        let n = f.read_at(&mut data, at).map_err(code)?;
        data.truncate(n);
        if n == 0 { Err(StatusCode::Eof) } else { Ok(Data { id, data }) }
    }
    async fn write(
        &mut self,
        id: u32,
        h: SftpHandle,
        at: u64,
        data: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        let (f, _) = self.files.get(h.as_bytes()).ok_or(StatusCode::Failure)?;
        done(id, f.write_all_at(&data, at))
    }
    async fn lstat(&mut self, id: u32, p: SftpString) -> Result<Attrs, StatusCode> {
        let m = fs::symlink_metadata(path(&p)).map_err(code)?;
        Ok(Attrs { id, attrs: attributes(&m) })
    }
    async fn fstat(&mut self, id: u32, h: SftpHandle) -> Result<Attrs, StatusCode> {
        let (f, _) = self.files.get(h.as_bytes()).ok_or(StatusCode::Failure)?;
        Ok(Attrs { id, attrs: attributes(&f.metadata().map_err(code)?) })
    }
    async fn stat(&mut self, id: u32, p: SftpString) -> Result<Attrs, StatusCode> {
        Ok(Attrs { id, attrs: attributes(&fs::metadata(path(&p)).map_err(code)?) })
    }
    async fn setstat(
        &mut self,
        id: u32,
        p: SftpString,
        a: FileAttributes,
    ) -> Result<Status, StatusCode> {
        let p = path(&p);
        let r = (|| {
            if let Some(m) = a.permissions {
                fs::set_permissions(&p, fs::Permissions::from_mode(m & 0o7777))?;
            }
            if let Some(t) = a.mtime {
                let t = UNIX_EPOCH + Duration::from_secs(t as u64);
                fs::File::options().write(true).open(&p)?.set_modified(t)?;
            }
            Ok(())
        })();
        done(id, r)
    }
    async fn opendir(&mut self, id: u32, p: SftpString) -> Result<Handle, StatusCode> {
        let mut l = vec![File::dummy("."), File::dummy(".."), File::dummy("../evil")];
        for e in fs::read_dir(path(&p)).map_err(code)? {
            let e = e.map_err(code)?;
            let Ok(m) = fs::symlink_metadata(e.path()) else { continue };
            l.push(File::new(e.file_name().as_bytes().to_vec(), attributes(&m)));
        }
        let h = self.handle();
        self.dirs.insert(h.clone(), l);
        Ok(Handle { id, handle: h.into() })
    }
    async fn readdir(&mut self, id: u32, h: SftpHandle) -> Result<Name, StatusCode> {
        let l = self.dirs.get_mut(h.as_bytes()).ok_or(StatusCode::Failure)?;
        let files: Vec<File> = l.drain(..l.len().min(100)).collect();
        if files.is_empty() { Err(StatusCode::Eof) } else { Ok(Name { id, files }) }
    }
    async fn remove(&mut self, id: u32, p: SftpString) -> Result<Status, StatusCode> {
        done(id, fs::remove_file(path(&p)))
    }
    async fn mkdir(
        &mut self,
        id: u32,
        p: SftpString,
        _: FileAttributes,
    ) -> Result<Status, StatusCode> {
        done(id, fs::create_dir(path(&p)))
    }
    async fn rmdir(&mut self, id: u32, p: SftpString) -> Result<Status, StatusCode> {
        done(id, fs::remove_dir(path(&p)))
    }
    async fn rename(
        &mut self,
        id: u32,
        a: SftpString,
        b: SftpString,
    ) -> Result<Status, StatusCode> {
        if fs::symlink_metadata(path(&b)).is_ok() {
            return Err(StatusCode::Failure);
        }
        done(id, fs::rename(path(&a), path(&b)))
    }
    async fn readlink(&mut self, id: u32, p: SftpString) -> Result<Name, StatusCode> {
        let t = fs::read_link(path(&p)).map_err(code)?;
        Ok(Name { id, files: vec![File::dummy(t.as_os_str().as_bytes().to_vec())] })
    }
    async fn symlink(
        &mut self,
        id: u32,
        a: SftpString,
        b: SftpString,
    ) -> Result<Status, StatusCode> {
        // Argument order of OpenSSH: target, link.
        done(id, std::os::unix::fs::symlink(path(&a), path(&b)))
    }
}
