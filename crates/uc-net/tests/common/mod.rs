#![allow(dead_code)]
use std::{
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uc_core::{VfsErrorKind as K, *};
use uc_net::*;
use uc_ops::{Answer, JobCtx, Question, Transfer, TransferOptions};
use uc_vault::Secret;

/// Answers from a list; records what was asked.
#[derive(Default)]
pub struct Script {
    pub trust: bool,
    pub answers: Mutex<Vec<&'static str>>,
    pub asked: Mutex<Vec<Ask>>,
    pub hosts: Mutex<Vec<HostCheck>>,
    /// Plays the browser, which gets the address to open.
    pub browser: Option<fn(String)>,
    pub kept: Mutex<Vec<(String, String)>>,
}

impl Script {
    pub fn new(trust: bool, answers: &[&'static str]) -> Arc<Self> {
        let mut a = answers.to_vec();
        a.reverse();
        Arc::new(Self { trust, answers: Mutex::new(a), ..Default::default() })
    }
}

impl Prompter for Script {
    fn trust(&self, h: &HostCheck) -> bool {
        self.hosts.lock().unwrap().push(h.clone());
        self.trust
    }
    fn ask(&self, a: &Ask) -> Option<Vec<Secret>> {
        self.asked.lock().unwrap().push(a.clone());
        a.fields.iter().map(|_| self.answers.lock().unwrap().pop().map(Secret::new)).collect()
    }
    fn browse(&self, b: Browse) {
        let Some(open) = self.browser else { return };
        std::thread::spawn(move || {
            open(b.url);
            // The dialog stays until signing in is over.
            let _ = b.done.blocking_recv();
            drop(b.cancel);
        });
    }
    fn keep(&self, _: &[Secret], token: &Secret, account: &str) {
        self.kept.lock().unwrap().push((token.expose().into(), account.into()));
    }
}

pub fn options(dir: &Path) -> NetOptions {
    NetOptions {
        known_hosts: Some(dir.join("known_hosts")),
        ssh_config: Some(dir.join("ssh_config")),
        trusted_certificates: Some(dir.join("certificates")),
        timeout: Duration::from_secs(5),
        keepalive: Duration::from_secs(5),
        ..Default::default()
    }
}

pub fn read(v: &dyn Vfs, p: &VfsPath, at: u64) -> VfsResult<Vec<u8>> {
    let mut b = Vec::new();
    v.open_read(p, at)?.read_to_end(&mut b)?;
    Ok(b)
}

pub fn write(v: &dyn Vfs, p: &VfsPath, o: CreateOptions, data: &[u8]) -> VfsResult<()> {
    let mut w = v.create(p, o)?;
    w.write_all(data)?;
    w.finish()
}

fn names(v: &dyn Vfs, p: &VfsPath) -> Vec<String> {
    let mut l: Vec<String> = v.read_dir(p).unwrap().iter().map(|e| e.display_name()).collect();
    l.sort();
    l
}

/// What the operation engine and the panels expect from every backend.
pub fn conformance(v: &dyn Vfs, home: &VfsPath) {
    let caps = v.capabilities();
    let dir = home.join("work dir");
    let kind = |r: VfsResult<()>| r.unwrap_err().kind;
    v.mkdir(&dir).unwrap();
    assert_eq!(kind(v.mkdir(&dir)), K::AlreadyExists);
    assert!(v.read_dir(&dir).unwrap().is_empty());
    assert_eq!(v.read_dir(&home.join("missing")).unwrap_err().kind, K::NotFound);
    assert_eq!(v.symlink_metadata(&home.join("missing")).unwrap_err().kind, K::NotFound);
    assert!(!v.exists(&dir.join("missing")).unwrap());

    // Empty, small, and larger than all buffers.
    let big: Vec<u8> = (0..3_000_000u32).map(|i| ((i * 7) >> 3) as u8).collect();
    let new = CreateOptions::default();
    let over = CreateOptions { overwrite: true, ..new };
    for (n, d) in [("empty", &b""[..]), ("small", b"hello world"), ("big", &big)] {
        let p = dir.join(n);
        write(v, &p, new, d).unwrap();
        assert_eq!(read(v, &p, 0).unwrap(), d, "{n}");
        let m = v.symlink_metadata(&p).unwrap();
        assert_eq!((m.kind, m.size), (FileKind::File, d.len() as u64));
    }
    let (big_file, small) = (dir.join("big"), dir.join("small"));
    // Never replaces without permission.
    assert_eq!(kind(write(v, &small, new, b"x")), K::AlreadyExists);
    assert_eq!(read(v, &small, 0).unwrap(), b"hello world");
    let before = SystemTime::now();
    write(v, &small, over, b"short").unwrap();
    let mut after = SystemTime::now();
    assert_eq!(read(v, &small, 0).unwrap(), b"short");
    assert_eq!(read(v, &dir.join("missing"), 0).unwrap_err().kind, K::NotFound);
    if caps.read_from {
        assert_eq!(read(v, &big_file, 2_999_990).unwrap(), &big[2_999_990..]);
        assert!(read(v, &big_file, 3_000_000).unwrap().is_empty());
    }
    if caps.append {
        let app = CreateOptions { append_at: Some(5), ..new };
        write(v, &small, app, b"-tail").unwrap();
        after = SystemTime::now();
        assert_eq!(read(v, &small, 0).unwrap(), b"short-tail");
    }
    if caps.atomic_create {
        for (p, o) in [(&small, over), (&dir.join("dropped"), new)] {
            let mut w = v.create(p, o).unwrap();
            w.write_all(b"never finished").unwrap();
        }
        assert_eq!(read(v, &small, 0).unwrap(), b"short");
        assert!(!v.exists(&dir.join("dropped")).unwrap());
    }
    // An unfinished read leaves the connection usable.
    let mut r = v.open_read(&big_file, 0).unwrap();
    r.read_exact(&mut [0; 1000]).unwrap();
    // Browsing works during a transfer.
    assert_eq!(names(v, &dir), ["big", "empty", "small"]);
    drop(r);
    assert_eq!(names(v, &dir), ["big", "empty", "small"]);

    // Rename.
    // The test servers store files here, and Windows refuses some characters.
    let (first, second) = match cfg!(windows) {
        true => ("a b'c$x", "žluťoučký 🦀;"),
        false => ("a b'c\"$x", "žluťoučký 🦀;*"),
    };
    let (a, b) = (dir.join(first), dir.join(second));
    write(v, &a, new, b"A").unwrap();
    write(v, &b, new, b"B").unwrap();
    assert_eq!(kind(v.rename(&a, &b, false)), K::AlreadyExists);
    v.rename(&a, &b, true).unwrap();
    assert_eq!(read(v, &b, 0).unwrap(), b"A");
    assert!(!v.exists(&a).unwrap());
    assert_eq!(names(v, &dir), ["big", "empty", "small", second]);

    if caps.set_times {
        let t = UNIX_EPOCH + Duration::from_secs(1_234_567_890);
        v.set_modified(&b, t).unwrap();
        assert_eq!(v.symlink_metadata(&b).unwrap().modified, Some(t));
        let e = v.read_dir(&dir).unwrap().into_iter().find(|e| e.path == b).unwrap();
        assert_eq!(e.meta.modified, Some(t));
    }
    // Some protocols tell only the minute, and clocks differ.
    let near = Duration::from_secs(120);
    let written = v.symlink_metadata(&small).unwrap().modified.unwrap();
    assert!((before - near..after + near).contains(&written), "{before:?} {written:?} {after:?}");

    if caps.symlink {
        v.symlink(&"small".into(), &dir.join("link")).unwrap();
        v.symlink(&"/".into(), &dir.join("dirlink")).unwrap();
        v.symlink(&"nowhere".into(), &dir.join("broken")).unwrap();
        assert_eq!(kind(v.symlink(&"x".into(), &small)), K::AlreadyExists);
        // A link to a directory is replaced, not entered.
        let (target, l, f) = (dir.join("target"), dir.join("to target"), dir.join("f"));
        v.mkdir(&target).unwrap();
        v.symlink(&"target".into(), &l).unwrap();
        write(v, &f, new, b"F").unwrap();
        v.rename(&f, &l, true).unwrap();
        assert_eq!(read(v, &l, 0).unwrap(), b"F");
        assert!(v.read_dir(&target).unwrap().is_empty());
        v.remove_file(&l).unwrap();
        v.remove_dir(&target).unwrap();
        assert_eq!(v.read_link(&dir.join("link")).unwrap(), "small");
        let l = v.read_dir(&dir).unwrap();
        for (n, to_dir) in [("link", false), ("dirlink", true), ("broken", false)] {
            let want = FileKind::Symlink { to_dir };
            assert_eq!(l.iter().find(|e| e.name == n).unwrap().meta.kind, want, "{n}");
            assert_eq!(v.symlink_metadata(&dir.join(n)).unwrap().kind, want, "{n}");
        }
        assert_eq!(v.metadata(&dir.join("link")).unwrap().size, 10);
        assert_eq!(v.metadata(&dir.join("broken")).unwrap_err().kind, K::NotFound);
        for n in ["link", "dirlink", "broken"] {
            v.remove_file(&dir.join(n)).unwrap();
        }
    }
    assert_eq!(kind(v.remove_dir(&dir)), K::DirectoryNotEmpty);
    for n in names(v, &dir) {
        v.remove_file(&dir.join(n)).unwrap();
    }
    assert!(kind(v.remove_file(&small)) != K::Connection);
    v.remove_dir(&dir).unwrap();
    assert!(!v.exists(&dir).unwrap());
}

pub fn copy(src: VfsRef, file: VfsPath, dst: VfsRef, dir: VfsPath) -> VfsResult<JobCtx> {
    let meta = src.symlink_metadata(&file)?;
    let t = Transfer {
        items: vec![FileEntry::new(file, meta)],
        src,
        dst,
        dst_dir: dir,
        rename_to: None,
        keep_structure_from: None,
        remove_source: false,
        options: TransferOptions { retry_delay: Duration::from_millis(20), ..Default::default() },
    };
    let c = JobCtx::detached(|q: &Question| -> Answer { panic!("{q:?}") });
    t.run(&c)?;
    Ok(c)
}

/// Forwards one TCP port and cuts the wire after a number of bytes.
pub mod wire {
    use std::{
        io::{Read, Write},
        net::{Shutdown, TcpListener, TcpStream},
        sync::{
            Arc,
            atomic::{AtomicI64, AtomicUsize, Ordering::SeqCst},
        },
        thread,
    };

    pub struct Wire {
        pub port: u16,
        /// Bytes until the next cut; negative values never cut.
        pub budget: Arc<AtomicI64>,
        pub connections: Arc<AtomicUsize>,
    }

    pub fn start(target: u16) -> Wire {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let w = Wire {
            port: l.local_addr().unwrap().port(),
            budget: Arc::new(AtomicI64::new(-1)),
            connections: Arc::default(),
        };
        let (budget, count) = (w.budget.clone(), w.connections.clone());
        thread::spawn(move || {
            for c in l.incoming().flatten() {
                count.fetch_add(1, SeqCst);
                let s = TcpStream::connect(("127.0.0.1", target)).unwrap();
                for (mut a, mut b) in [(c.try_clone().unwrap(), s.try_clone().unwrap()), (s, c)] {
                    let budget = budget.clone();
                    thread::spawn(move || {
                        let mut buf = [0; 16384];
                        while let Ok(n @ 1..) = a.read(&mut buf) {
                            let left = budget.load(SeqCst);
                            if left > 0 && budget.fetch_sub(n as i64, SeqCst) <= n as i64 {
                                budget.store(-1, SeqCst);
                                break;
                            }
                            if b.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                        let _ = a.shutdown(Shutdown::Both);
                        let _ = b.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        w
    }
}

/// A proxy for SOCKS5 and `CONNECT` that wants the name `me` and password
/// `pw`. Tells where it was asked to go.
pub fn proxy() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::{
        io::{Read, Write},
        net::{Shutdown, TcpListener, TcpStream},
        thread::spawn,
    };
    fn serve(mut c: TcpStream, log: &std::sync::Mutex<Vec<String>>) -> std::io::Result<()> {
        fn some(c: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
            let mut b = vec![0; n];
            c.read_exact(&mut b).map(|()| b)
        }
        let first = some(&mut c, 1)?;
        let (to, http) = if first == [5] {
            let n = some(&mut c, 1)?[0];
            some(&mut c, n as usize)?;
            c.write_all(&[5, 2])?;
            let n = some(&mut c, 2)?[1];
            let user = some(&mut c, n as usize)?;
            let n = some(&mut c, 1)?[0];
            let ok = (user, some(&mut c, n as usize)?) == (b"me".to_vec(), b"pw".to_vec());
            c.write_all(&[1, !ok as u8])?;
            let host = match some(&mut c, 4)?[3] {
                1 => some(&mut c, 4)?.iter().map(u8::to_string).collect::<Vec<_>>().join("."),
                _ => {
                    let n = some(&mut c, 1)?[0];
                    String::from_utf8(some(&mut c, n as usize)?).unwrap()
                }
            };
            let port = some(&mut c, 2)?;
            (format!("{host}:{}", u16::from_be_bytes([port[0], port[1]])), false)
        } else {
            let mut head = first;
            while !head.ends_with(b"\r\n\r\n") {
                head.extend(some(&mut c, 1)?);
            }
            let head = String::from_utf8(head).unwrap();
            if !head.to_lowercase().contains("proxy-authorization: basic bwu6chc=") {
                return c.write_all(b"HTTP/1.1 407 No\r\nContent-Length: 0\r\n\r\n");
            }
            (head.split(' ').nth(1).unwrap().to_string(), true)
        };
        log.lock().unwrap().push(to.clone());
        let mut s = TcpStream::connect(to)?;
        c.write_all(if http {
            b"HTTP/1.1 200 OK\r\n\r\n"
        } else {
            &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]
        })?;
        let (mut a, mut b) = (c.try_clone()?, s.try_clone()?);
        spawn(move || {
            let _ = std::io::copy(&mut a, &mut b);
            b.shutdown(Shutdown::Write)
        });
        let _ = std::io::copy(&mut s, &mut c);
        c.shutdown(Shutdown::Write)
    }
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let log = std::sync::Arc::<std::sync::Mutex<Vec<String>>>::default();
    let seen = log.clone();
    spawn(move || {
        for c in l.incoming().flatten() {
            let log = log.clone();
            spawn(move || serve(c, &log));
        }
    });
    (port, seen)
}

pub fn through_proxy(port: u16, kind: uc_vault::ProxyKind, password: &str) -> uc_vault::Proxy {
    uc_vault::Proxy {
        kind,
        host: "127.0.0.1".into(),
        port,
        user: "me".into(),
        password: Secret::new(password),
    }
}
