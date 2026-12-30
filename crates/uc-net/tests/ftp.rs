mod common;
#[cfg(unix)]
#[path = "common/ssh_server.rs"]
mod ssh_server;

use common::*;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::Duration,
};
use uc_core::{VfsErrorKind as K, *};
use uc_net::*;
use uc_vault::{Connection, Protocol, ProxyKind, Secret};

fn conn(port: u16, protocol: Protocol) -> Connection {
    Connection {
        protocol,
        host: "127.0.0.1".into(),
        port,
        user: "joe".into(),
        password: Secret::new("pw"),
        ..Default::default()
    }
}

/// The unftp server, which speaks MLSD.
fn unftp(root: PathBuf, tls: Option<(PathBuf, PathBuf)>) -> (u16, tokio::runtime::Runtime) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let port = {
        let _g = rt.enter();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let port = l.local_addr().unwrap().port();
        let mut b = libunftp::ServerBuilder::new(Box::new(move || {
            unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()
        }));
        if let Some((c, k)) = tls {
            b = b.ftps(c, k).ftps_required(
                libunftp::options::FtpsRequired::All,
                libunftp::options::FtpsRequired::All,
            );
        }
        let s = b.build().unwrap();
        let l = tokio::net::TcpListener::from_std(l).unwrap();
        rt.spawn(async move { s.listen_with_listener(l).await });
        port
    };
    (port, rt)
}

#[test]
fn unftp_plain() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (port, _rt) = unftp(d.path().into(), None);
    let c = conn(port, Protocol::Ftp);
    let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
    assert_eq!(home, VfsPath::posix("/"));
    conformance(&*v, &home);
}

#[test]
fn unftp_tls() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let k = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let (cert, key) = (o.path().join("c.pem"), o.path().join("k.pem"));
    fs::write(&cert, k.cert.pem()).unwrap();
    fs::write(&key, k.signing_key.serialize_pem()).unwrap();
    let (port, _rt) = unftp(d.path().into(), Some((cert, key)));
    let c = conn(port, Protocol::FtpsExplicit);
    let o = options(o.path());
    assert!(connect(&c, &o, Script::new(false, &[])).is_err());
    let p = Script::new(true, &[]);
    let (v, home) = connect(&c, &o, p.clone()).unwrap();
    conformance(&*v, &home);
    assert_eq!(p.hosts.lock().unwrap().len(), 1, "asked once for all connections");
    assert_eq!(p.hosts.lock().unwrap()[0].kind, HostKind::Certificate);
    // Remembered on disk.
    connect(&c, &o, Script::new(false, &[])).unwrap();
}

/// An old-fashioned server: `LIST` only, one behaviour at a time.
#[derive(Clone)]
struct Old {
    root: PathBuf,
    /// Cut data connections after so many bytes, so many times.
    cut: Arc<Mutex<(usize, u32)>>,
    log: Arc<Mutex<Vec<String>>>,
    logins: Arc<AtomicUsize>,
    /// Close the control connection after each listing.
    drop_idle: bool,
    /// Refuse to rename over a file, to replace this one at all, to know
    /// `REST`, and name months in Czech.
    strict: bool,
    broken: Option<&'static str>,
    czech: bool,
}

impl Old {
    fn new(root: &Path) -> Self {
        Self {
            root: root.into(),
            cut: Arc::default(),
            log: Arc::default(),
            logins: Arc::default(),
            drop_idle: false,
            strict: false,
            broken: None,
            czech: false,
        }
    }

    fn start(&self) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let s = self.clone();
        thread::spawn(move || {
            for c in l.incoming().flatten() {
                let s = s.clone();
                thread::spawn(move || s.serve(c));
            }
        });
        port
    }

    fn serve(&self, c: TcpStream) -> Option<()> {
        let mut r = BufReader::new(c.try_clone().unwrap());
        let mut c = c;
        let mut say = move |s: &str| c.write_all(format!("{s}\r\n").as_bytes()).ok();
        say("220 ready")?;
        let (mut cwd, mut pasv, mut rest) = (String::from("/"), None::<TcpListener>, 0u64);
        let (mut from, mut ascii) = (PathBuf::new(), false);
        let mut line = Vec::new();
        loop {
            line.clear();
            if r.read_until(b'\n', &mut line).ok()? == 0 {
                return None;
            }
            let l = String::from_utf8_lossy(&line).trim_end().to_string();
            self.log.lock().unwrap().push(l.clone());
            let (cmd, arg) = l.split_once(' ').unwrap_or((&l, ""));
            let path = |a: &str| {
                let a = if a.starts_with('/') { a.into() } else { format!("{cwd}/{a}") };
                self.root.join(a.trim_start_matches('/'))
            };
            let done = |r: std::io::Result<()>| match r {
                Ok(()) => "250 done".to_string(),
                Err(e) => format!("550 {e}"),
            };
            match cmd {
                "USER" => say("331 password")?,
                "PASS" if arg == "pw" => {
                    self.logins.fetch_add(1, SeqCst);
                    say("230 in")?
                }
                "PASS" => say("530 Login incorrect.")?,
                "FEAT" => say("211-Features:\r\n REST STREAM\r\n211 End")?,
                "PWD" => say(&format!("257 \"{cwd}\""))?,
                "NOOP" | "OPTS" => say("200 ok")?,
                "TYPE" => {
                    ascii = arg.starts_with('A');
                    say("200 ok")?
                }
                "CWD" if path(arg).is_dir() => {
                    cwd = arg.into();
                    say("250 ok")?
                }
                "CWD" => say("550 No such directory")?,
                "MKD" => match fs::create_dir(path(arg)) {
                    Ok(()) => say(&format!("257 \"{arg}\""))?,
                    Err(e) => say(&format!("550 {e}"))?,
                },
                "RMD" => say(&done(fs::remove_dir(path(arg))))?,
                "DELE" => say(&done(fs::remove_file(path(arg))))?,
                "SIZE" if ascii => say("550 SIZE not allowed in ASCII mode")?,
                "SIZE" => match fs::metadata(path(arg)) {
                    Ok(m) => say(&format!("213 {}", m.len()))?,
                    Err(e) => say(&format!("550 {e}"))?,
                },
                "RNFR" => {
                    from = path(arg);
                    say("350 to?")?
                }
                "RNTO" if self.strict && path(arg).exists() => say("553 Target exists")?,
                "RNTO"
                    if self.broken.is_some_and(|b| arg.ends_with(b) && from.ends_with("new")) =>
                {
                    say("451 Disk error")?
                }
                "REST" if self.strict => say("502 what?")?,
                "RNTO" => say(&done(fs::rename(&from, path(arg))))?,
                "REST" => {
                    rest = arg.parse().unwrap();
                    say("350 ok")?
                }
                "PASV" => {
                    let l = TcpListener::bind("127.0.0.1:0").unwrap();
                    let p = l.local_addr().unwrap().port();
                    pasv = Some(l);
                    // The address is wrong, as behind NAT.
                    say(&format!("227 Entering Passive Mode (10,1,2,3,{},{})", p >> 8, p & 255))?
                }
                "LIST" | "RETR" | "STOR" | "APPE" => {
                    let Some(l) = pasv.take() else {
                        say("425 no data connection")?;
                        continue;
                    };
                    let at = std::mem::take(&mut rest);
                    let (mut d, _) = l.accept().unwrap();
                    let mut o = fs::OpenOptions::new();
                    let file = match cmd {
                        "LIST" => {
                            say("150 here")?;
                            for e in fs::read_dir(path(".")).unwrap().flatten() {
                                let m = fs::symlink_metadata(e.path()).unwrap();
                                let t = jiff::Timestamp::try_from(m.modified().unwrap()).unwrap();
                                let l = format!(
                                    "{}rw-r--r--   1 joe  users {:>10} {} {}\r\n",
                                    if m.is_dir() { 'd' } else { '-' },
                                    m.len(),
                                    if self.czech && e.file_name() != "english" {
                                        "24. pro 10:00".to_string()
                                    } else {
                                        t.strftime("%b %e %H:%M").to_string()
                                    },
                                    e.file_name().to_str().unwrap()
                                );
                                d.write_all(l.as_bytes()).ok()?;
                            }
                            drop(d);
                            say("226 done")?;
                            if self.drop_idle {
                                return None;
                            }
                            continue;
                        }
                        "RETR" => o.read(true).open(path(arg)),
                        "STOR" => o.write(true).create(true).truncate(true).open(path(arg)),
                        _ => o.append(true).create(true).open(path(arg)),
                    };
                    let mut file = match file {
                        Ok(f) => f,
                        Err(_) => {
                            say("550 Failed to open file.")?;
                            continue;
                        }
                    };
                    say("150 go")?;
                    let limit = {
                        let mut c = self.cut.lock().unwrap();
                        let limit = (c.1 > 0).then_some(c.0);
                        c.1 = c.1.saturating_sub(1);
                        limit
                    };
                    let mut data = Vec::new();
                    if cmd == "RETR" {
                        file.read_to_end(&mut data).unwrap();
                        if ascii {
                            let t = String::from_utf8(data).unwrap();
                            data = t.replace('\n', "\r\n").into_bytes();
                        }
                        let data = &data[at as usize..];
                        let n = limit.unwrap_or(data.len()).min(data.len());
                        let _ = d.write_all(&data[..n]);
                    } else {
                        let max = limit.unwrap_or(usize::MAX) as u64;
                        let _ = Read::by_ref(&mut d).take(max).read_to_end(&mut data);
                        if ascii {
                            let t = String::from_utf8(data).unwrap();
                            assert!(!t.replace("\r\n", "").contains('\n'), "bare LF on the wire");
                            data = t.replace("\r\n", "\n").into_bytes();
                        }
                        file.write_all(&data).unwrap();
                    }
                    drop((d, file));
                    say(if limit.is_some() { "426 Connection closed" } else { "226 done" })?;
                }
                "QUIT" => return None,
                _ => say("502 what?")?,
            }
        }
    }
}

#[test]
fn old_server() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let s = Old::new(d.path());
    let c = conn(s.start(), Protocol::Ftp);
    let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
    assert!(!v.capabilities().set_times);
    conformance(&*v, &home);
    // One line must stay one command.
    let e = v.remove_file(&VfsPath::posix("/x\r\nDELE y")).unwrap_err();
    assert_eq!(e.kind, K::InvalidName);
}

#[test]
fn replacing_keeps_the_old_file_until_it_is_safe() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let s = Old { strict: true, broken: Some("two"), ..Old::new(d.path()) };
    let c = conn(s.start(), Protocol::Ftp);
    let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
    for n in ["new", "one", "two"] {
        fs::write(d.path().join(n), n).unwrap();
    }
    let names = || {
        let mut l: Vec<_> =
            fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        l.sort();
        l
    };
    assert_eq!(v.rename(&home.join("new"), &home.join("two"), true).unwrap_err().kind, K::Io);
    assert_eq!(fs::read(d.path().join("two")).unwrap(), b"two");
    assert_eq!(names(), ["new", "one", "two"]);
    v.rename(&home.join("new"), &home.join("one"), true).unwrap();
    assert_eq!(fs::read(d.path().join("one")).unwrap(), b"new");
    assert_eq!(names(), ["one", "two"]);
    // The source is missing: the target is left alone.
    assert!(v.rename(&home.join("new"), &home.join("one"), true).is_err());
    assert_eq!(names(), ["one", "two"]);
}

#[test]
fn unreadable_listing_is_not_an_empty_directory() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let s = Old { czech: true, ..Old::new(d.path()) };
    let c = conn(s.start(), Protocol::Ftp);
    let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
    assert!(v.read_dir(&home).unwrap().is_empty());
    fs::write(d.path().join("a"), "old").unwrap();
    thread::sleep(Duration::from_millis(10));
    assert!(v.read_dir(&home).is_err());
    assert!(v.exists(&home.join("a")).is_err());
    // One readable line does not make the list complete.
    fs::write(d.path().join("english"), "").unwrap();
    assert!(v.read_dir(&home).is_err());
    assert!(v.create(&home.join("a"), CreateOptions::default()).is_err());
    assert_eq!(fs::read(d.path().join("a")).unwrap(), b"old");
}

#[test]
fn many_uploads_share_a_listing() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let s = Old::new(d.path());
    let c = conn(s.start(), Protocol::Ftp);
    let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
    for i in 0..30 {
        let (part, to) = (home.join(format!("{i}.part")), home.join(format!("{i}")));
        assert!(!v.exists(&to).unwrap());
        let mut w = v.create(&part, CreateOptions::default()).unwrap();
        w.write_all(b"x").unwrap();
        w.finish().unwrap();
        v.rename(&part, &to, false).unwrap();
    }
    let lists = || s.log.lock().unwrap().iter().filter(|l| l.starts_with("LIST")).count();
    assert!(lists() < 6, "{}", lists());
    // Somebody else's file is noticed although the listing is still fresh.
    assert!(!v.exists(&home.join("theirs")).unwrap());
    fs::write(d.path().join("theirs"), "t").unwrap();
    assert!(v.rename(&home.join("1"), &home.join("theirs"), false).is_err());
    assert_eq!(fs::read(d.path().join("theirs")).unwrap(), b"t");
    // Our own changes are never forgotten.
    assert!(v.exists(&home.join("3")).unwrap());
    v.remove_file(&home.join("3")).unwrap();
    assert!(!v.exists(&home.join("3")).unwrap());
}

#[test]
fn jump_host_is_refused() {
    let o = tempfile::tempdir().unwrap();
    // Also an incomplete one: the user counts on a tunnel.
    for host in ["gate", ""] {
        for protocol in Protocol::ALL.into_iter().filter(|p| !p.is_ssh()) {
            if protocol.is_ftp() && !host.is_empty() {
                continue;
            }
            let jump = uc_vault::Jump { host: host.into(), ..Default::default() };
            let c = Connection { jump: Some(jump), ..conn(1, protocol) };
            let e = connect(&c, &options(o.path()), Script::new(true, &[])).err().unwrap();
            let kind = if protocol.is_ftp() { K::InvalidInput } else { K::Unsupported };
            assert_eq!(e.kind, kind, "{protocol:?}");
        }
    }
}

#[test]
fn through_a_proxy() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (port, _rt) = unftp(d.path().into(), None);
    let (at, log) = proxy();
    for kind in [ProxyKind::Socks5, ProxyKind::Http] {
        // An active connection is not possible there.
        let mut c = Connection { passive: false, ..conn(port, Protocol::Ftp) };
        c.proxy = Some(through_proxy(at, kind, "no"));
        let e = connect(&c, &options(o.path()), Script::new(true, &[])).err().unwrap();
        assert!(e.message.contains("wrong name or password"), "{e}");
        log.lock().unwrap().clear();
        c.proxy = Some(through_proxy(at, kind, "pw"));
        let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
        conformance(&*v, &home);
        let log = log.lock().unwrap();
        assert_eq!(log[0], format!("127.0.0.1:{port}"));
        assert!(log.len() > 5, "data connections as well");
    }
}

/// Protocols over HTTP as well.
#[test]
fn web_through_a_proxy() {
    let o = tempfile::tempdir().unwrap();
    let (at, log) = proxy();
    let ways = [(Protocol::WebDavHttp, ProxyKind::Socks5), (Protocol::WebDav, ProxyKind::Http)];
    for (protocol, kind) in ways {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let _ = c.write_all(b"HTTP/1.1 403 No\r\nContent-Length: 0\r\n\r\n");
            }
        });
        let c = Connection {
            proxy: Some(through_proxy(at, kind, "pw")),
            host: "localhost".into(),
            ..conn(port, protocol)
        };
        assert!(connect(&c, &options(o.path()), Script::new(true, &[])).is_err());
        assert_eq!(log.lock().unwrap().pop().unwrap(), format!("localhost:{port}"));
    }
}

#[cfg(unix)]
#[test]
fn through_a_tunnel() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (port, _rt) = unftp(d.path().into(), None);
    let gate =
        ssh_server::start(ssh_server::Rules { password: Some("gate"), ..Default::default() });
    let jump = uc_vault::Jump {
        host: "127.0.0.1".into(),
        port: gate.port,
        user: "g".into(),
        ..Default::default()
    };
    let c = Connection { jump: Some(jump), ..conn(port, Protocol::Ftp) };
    let p = Script::new(true, &["gate"]);
    let (v, home) = connect(&c, &options(o.path()), p.clone()).unwrap();
    assert!(v.id().contains("g@127.0.0.1"), "{}", v.id());
    conformance(&*v, &home);
    let logins = gate.logins.lock().unwrap();
    assert_eq!(logins[..2], ["password", "forward 127.0.0.1"]);
    assert_eq!(logins.iter().filter(|l| *l == "password").count(), 1);
    assert_eq!(p.asked.lock().unwrap().len(), 1);
}

#[test]
fn commands_of_the_user() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (port, _rt) = unftp(d.path().into(), None);
    let c = conn(port, Protocol::Ftp);
    let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
    assert!(v.takes_commands());
    assert!(v.command(&home, " syst ").unwrap().starts_with("215 "));
    let e = v.command(&home, "nonsense").unwrap();
    assert!(e.starts_with('5'), "{e}");
    assert!(v.command(&home, "MKD made").unwrap().starts_with("257"));
    assert!(d.path().join("made").is_dir());
    for bad in ["", "LIST", "quit", "NOOP\r\nDELE x"] {
        assert_eq!(v.command(&home, bad).err().unwrap().kind, K::InvalidInput, "{bad}");
    }
    assert!(v.exists(&home.join("made")).unwrap());
}

/// The server learns who we are from a certificate.
#[test]
fn certificate_of_the_user() {
    let o = tempfile::tempdir().unwrap();
    let k = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let mine = rcgen::generate_simple_self_signed(vec!["joe".into()]).unwrap();
    #[allow(deprecated)]
    let ring = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(mine.cert.der().clone()).unwrap();
    let judge =
        rustls::server::WebPkiClientVerifier::builder_with_provider(roots.into(), ring.clone());
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(k.signing_key.serialize_der());
    let config = rustls::ServerConfig::builder_with_provider(ring)
        .with_protocol_versions(rustls::ALL_VERSIONS)
        .unwrap()
        .with_client_cert_verifier(judge.build().unwrap())
        .with_single_cert(vec![k.cert.der().clone()], key.into())
        .unwrap();
    let config = Arc::new(config);
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let c = conn(l.local_addr().unwrap().port(), Protocol::FtpsImplicit);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let mut t = rustls::ServerConnection::new(config.clone()).unwrap();
            let ok = t.complete_io(&mut s).is_ok() && !t.is_handshaking();
            log.lock().unwrap().push(ok && t.peer_certificates().is_some());
        }
    });
    let plain = o.path().join("me.pem");
    fs::write(&plain, mine.cert.pem() + &mine.signing_key.serialize_pem()).unwrap();
    let try_with = |file: &Path, answers: &[&'static str]| {
        let c = Connection { certificate: file.to_string_lossy().into(), ..c.clone() };
        let p = Script::new(true, answers);
        let e = connect(&c, &options(o.path()), p).err().unwrap();
        let wait = std::time::Instant::now();
        while seen.lock().unwrap().is_empty() && wait.elapsed() < Duration::from_millis(500) {
            thread::sleep(Duration::from_millis(5));
        }
        (e.kind, seen.lock().unwrap().pop())
    };
    assert_eq!(try_with(Path::new(""), &[]).1, Some(false));
    assert_eq!(try_with(&plain, &[]).1, Some(true));
    assert_eq!(try_with(&o.path().join("none"), &[]), (K::NotFound, None));
    let empty = o.path().join("empty.pem");
    fs::write(&empty, mine.cert.pem()).unwrap();
    assert_eq!(try_with(&empty, &[]), (K::InvalidInput, None));
    // As openssl writes it, newer and older ones.
    let locked = |how: &[&str]| {
        let mut c = std::process::Command::new("openssl");
        c.args(["pkcs8", "-topk8", "-passout", "pass:secret", "-in"]).arg(&plain).args(how);
        let text = c.output().ok().and_then(|o| String::from_utf8(o.stdout).ok())?;
        let file = o.path().join("locked.pem");
        fs::write(&file, mine.cert.pem() + &text).unwrap();
        text.contains("ENCRYPTED").then_some(file)
    };
    for how in ["aes256", "des3"] {
        let Some(file) = locked(&["-v2", how]) else { continue };
        assert_eq!(try_with(&file, &["bad", "secret"]).1, Some(true), "{how}");
        assert_eq!(try_with(&file, &[]).1, None);
    }
    if let Some(file) = locked(&["-v1", "PBE-MD5-DES"]) {
        assert_eq!(try_with(&file, &["secret"]), (K::InvalidInput, None));
    }
}

#[test]
fn wrong_password_is_asked_again() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let port = Old::new(d.path()).start();
    let c = Connection { password: Secret::new("no"), ..conn(port, Protocol::Ftp) };
    let p = Script::new(true, &["pw"]);
    connect(&c, &options(o.path()), p.clone()).unwrap();
    assert_eq!(p.asked.lock().unwrap().len(), 1);
    let e = connect(&c, &options(o.path()), Script::new(true, &["x", "y"])).err().unwrap();
    assert_eq!(e.kind, K::Auth);
}

#[test]
fn broken_transfers_resume() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let s = Old::new(d.path());
    let c = conn(s.start(), Protocol::Ftp);
    let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
    let data: Vec<u8> = (0..4_000_000u32).map(|i| ((i * 13) >> 4) as u8).collect();
    let local: VfsRef = Arc::new(uc_io::LocalVfs);
    let (a, b) = (o.path().join("f"), o.path().join("back"));
    fs::write(&a, &data).unwrap();
    fs::create_dir(&b).unwrap();
    *s.cut.lock().unwrap() = (1_500_000, 2);
    copy(local.clone(), VfsPath::local(&a), v.clone(), home.clone()).unwrap();
    assert!(fs::read(d.path().join("f")).unwrap() == data);
    *s.cut.lock().unwrap() = (1_500_000, 2);
    copy(v, home.join("f"), local, VfsPath::local(&b)).unwrap();
    assert!(fs::read(b.join("f")).unwrap() == data);
    let log = s.log.lock().unwrap();
    assert!(log.iter().any(|l| l.starts_with("APPE")));
    assert!(log.iter().any(|l| l.starts_with("REST 1434464")), "{log:?}");
}

#[test]
fn closed_idle_connections_are_replaced() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::write(d.path().join("x"), "1").unwrap();
    let s = Old { drop_idle: true, ..Old::new(d.path()) };
    let c = conn(s.start(), Protocol::Ftp);
    let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
    for _ in 0..4 {
        assert_eq!(v.read_dir(&home).unwrap().len(), 1);
    }
    assert!(s.logins.load(SeqCst) >= 4);
}

#[test]
fn text_mode() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let s = Old::new(d.path());
    let c = Connection { ascii: true, ..conn(s.start(), Protocol::Ftp) };
    let (v, home) = connect(&c, &options(o.path()), Script::new(true, &[])).unwrap();
    let local: VfsRef = Arc::new(uc_io::LocalVfs);
    let text = "řádek\ndruhý\r\n\nend\r";
    fs::write(o.path().join("t.txt"), text).unwrap();
    copy(local.clone(), VfsPath::local(o.path().join("t.txt")), v.clone(), home.clone()).unwrap();
    let on_server = fs::read_to_string(d.path().join("t.txt")).unwrap();
    assert_eq!(on_server, "řádek\ndruhý\n\nend\r");
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    let back = o.path().join("back");
    fs::create_dir(&back).unwrap();
    copy(v.clone(), home.join("t.txt"), local.clone(), VfsPath::local(&back)).unwrap();
    let want = if cfg!(windows) { on_server.replace('\n', "\r\n") } else { on_server };
    assert_eq!(fs::read_to_string(back.join("t.txt")).unwrap(), want);
    // Byte by byte it is the same.
    fs::write(d.path().join("cr.txt"), "a\r\rb\nc\r").unwrap();
    let mut out = Vec::new();
    let mut r = v.open_read(&home.join("cr.txt"), 0).unwrap();
    let mut b = [0];
    while r.read(&mut b).unwrap() == 1 {
        out.push(b[0]);
    }
    if !cfg!(windows) {
        assert_eq!(out, b"a\r\rb\nc\r");
    }
    // Binary files stay untouched in the same session.
    fs::write(o.path().join("b.bin"), "a\nb\r\n").unwrap();
    copy(local, VfsPath::local(o.path().join("b.bin")), v, home).unwrap();
    assert_eq!(fs::read(d.path().join("b.bin")).unwrap(), b"a\nb\r\n");
}
