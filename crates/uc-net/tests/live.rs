//! Against real servers, see `servers/README.md`. Without `UC_LIVE` (the
//! address where they listen) nothing happens here.

mod common;

use common::*;
use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Write},
    net::TcpStream,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use uc_core::{VfsErrorKind as K, *};
use uc_net::*;
use uc_ops::{Answer, JobCtx, Question, Transfer, TransferOptions};
use uc_vault::{Connection, Jump, Protocol, Secret};

fn host() -> Option<String> {
    let h = std::env::var("UC_LIVE").ok().filter(|h| !h.is_empty());
    if h.is_none() {
        eprintln!("skipped: UC_LIVE is not set");
    }
    h
}

/// Tell `servers/control.py` to break something. It is whole again afterwards.
struct Fault(String, &'static str);
impl Fault {
    fn now(server: &'static str, what: &str) -> Self {
        Self::say(server, what);
        Self(what.into(), server)
    }
    fn say(server: &str, what: &str) {
        assert_eq!(Self::ask(server, what), "ok", "{server} {what}");
    }
    fn ask(server: &str, what: &str) -> String {
        let mut s = TcpStream::connect((host().unwrap(), 2900)).expect("control.py is not running");
        writeln!(s, "{server} {what}").unwrap();
        let mut answer = String::new();
        BufReader::new(s).read_line(&mut answer).unwrap();
        answer.trim().to_string()
    }
}
impl Drop for Fault {
    fn drop(&mut self) {
        match self.0.as_str() {
            "pause" => Self::say(self.1, "unpause"),
            "stop" => Self::say(self.1, "start"),
            _ => Self::say(self.1, "ok"),
        }
    }
}

struct Live {
    c: Connection,
    dir: tempfile::TempDir,
}

fn live(port: u16, protocol: Protocol) -> Option<Live> {
    let (user, password, location) = match port {
        SEAWEEDFS | GARAGE => ("GK0123456789abcdef01234567", "0123456789abcdef".repeat(4), "data"),
        NEXTCLOUD => ("joe", "Zkusebni-Heslo-123".into(), "remote.php/dav/files/joe"),
        APACHE | APACHE_TLS => ("joe", "heslo".into(), "dav"),
        _ => ("joe", "heslo".into(), ""),
    };
    let c = Connection {
        protocol,
        host: host()?,
        port,
        user: user.into(),
        password: Secret::new(password),
        use_agent: false,
        location: location.into(),
        region: if port == GARAGE { "garage" } else { "" }.into(),
        ..Default::default()
    };
    Some(Live { c, dir: tempfile::tempdir().unwrap() })
}

impl Live {
    fn options(&self) -> NetOptions {
        NetOptions { timeout: Duration::from_secs(4), ..options(self.dir.path()) }
    }
    fn connect(&self) -> VfsResult<(VfsRef, VfsPath)> {
        connect(&self.c, &self.options(), Script::new(true, &[]))
    }
    /// A directory of its own, so that tests may run side by side.
    fn place(&self, name: &str) -> (VfsRef, VfsPath) {
        // Dropbear still counts the connections a test before has broken.
        let mut tries = (0..10).map(|_| {
            std::thread::sleep(Duration::from_millis(500));
            self.connect()
        });
        let (v, home) = tries.find_map(Result::ok).expect("the server is not running");
        let d = home.join(format!("{name}-{}", std::process::id()));
        let _ = v.mkdir(&d);
        (v, d)
    }
}

const VSFTPD: u16 = 2121;
const PROFTPD: u16 = 2122;
const PUREFTPD: u16 = 2123;
const IMPLICIT: u16 = 2990;
const SSHD: u16 = 2022;
const NO_SFTP: u16 = 2023;
const DROPBEAR: u16 = 2024;
const SEAWEEDFS: u16 = 2833;
const GARAGE: u16 = 2390;
const APACHE: u16 = 2080;
const APACHE_TLS: u16 = 2443;
const NEXTCLOUD: u16 = 2081;

fn everything(name: &str, port: u16, protocol: Protocol) {
    let Some(l) = live(port, protocol) else { return };
    let _one = alone(port);
    let (v, d) = l.place(name);
    conformance(&*v, &d);
    trees(&v, &d);
    v.remove_dir(&d).unwrap();
}

/// Faults hit the whole server, so its tests come one after the other.
fn alone(port: u16) -> std::sync::MutexGuard<'static, ()> {
    static LOCKS: [Mutex<()>; 11] = [const { Mutex::new(()) }; 11];
    let server = match port {
        NO_SFTP => SSHD,
        APACHE_TLS => APACHE,
        p => p,
    };
    let all =
        [VSFTPD, PROFTPD, PUREFTPD, IMPLICIT, SSHD, DROPBEAR, SEAWEEDFS, GARAGE, APACHE, NEXTCLOUD];
    let i = all.iter().position(|p| *p == server).unwrap_or(all.len());
    LOCKS[i].lock().unwrap_or_else(|e| e.into_inner())
}

/// Many small files with difficult names, there and back.
fn trees(v: &VfsRef, d: &VfsPath) {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("strom");
    for i in 0..60 {
        let dir = src.join(format!("složka {}", i % 4));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("soubor číslo {i} [x] #1 %20 'a'.dat")),
            vec![i as u8; i * 700],
        )
        .unwrap();
    }
    std::fs::create_dir(src.join("prázdná")).unwrap();
    std::fs::write(src.join("-rf"), "minus").unwrap();
    std::fs::write(src.join(" mezera vpředu"), "space").unwrap();
    let local: VfsRef = Arc::new(uc_io::LocalVfs);
    copy(local.clone(), VfsPath::local(&src), v.clone(), d.clone()).unwrap();
    let back = t.path().join("zpět");
    std::fs::create_dir(&back).unwrap();
    copy(v.clone(), d.join("strom"), local.clone(), VfsPath::local(&back)).unwrap();
    let list = |root: PathBuf| {
        let mut out = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                let n = p.strip_prefix(&root).unwrap().to_path_buf();
                if p.is_dir() {
                    out.push((n, None));
                    stack.push(p);
                } else {
                    out.push((n, Some(std::fs::read(&p).unwrap())));
                }
            }
        }
        out.sort();
        out
    };
    assert!(list(src) == list(back.join("strom")));
    let tree = d.join("strom");
    let e = FileEntry::new(tree.clone(), v.symlink_metadata(&tree).unwrap());
    let ctx = JobCtx::detached(|q: &Question| -> Answer { panic!("{q:?}") });
    uc_ops::delete::delete(&ctx, &**v, vec![e], true).unwrap();
    assert!(!v.exists(&tree).unwrap());
}

macro_rules! servers {
    ($($name:ident $port:ident $protocol:ident;)*) => {
        $(#[test] fn $name() { everything(stringify!($name), $port, Protocol::$protocol) })*
    };
}
servers! {
    vsftpd_plain VSFTPD Ftp;
    vsftpd_explicit VSFTPD FtpsExplicit;
    vsftpd_implicit IMPLICIT FtpsImplicit;
    proftpd_plain PROFTPD Ftp;
    proftpd_explicit PROFTPD FtpsExplicit;
    pureftpd_plain PUREFTPD Ftp;
    pureftpd_explicit PUREFTPD FtpsExplicit;
    openssh_sftp SSHD Sftp;
    openssh_scp SSHD Scp;
    openssh_without_sftp NO_SFTP Scp;
    dropbear_scp DROPBEAR Scp;
    seaweedfs_s3 SEAWEEDFS S3Http;
    garage_s3 GARAGE S3Http;
    apache_webdav APACHE WebDavHttp;
    apache_webdavs APACHE_TLS WebDav;
    nextcloud_webdav NEXTCLOUD WebDavHttp;
}

/// Nothing is read from a connection that sends, so a session ticket that
/// comes there may be missed; some servers want one for each connection.
#[test]
fn many_uploads_over_tls() {
    for (port, protocol) in [
        (PROFTPD, Protocol::FtpsExplicit),
        (VSFTPD, Protocol::FtpsExplicit),
        (IMPLICIT, Protocol::FtpsImplicit),
        (PUREFTPD, Protocol::FtpsExplicit),
    ] {
        let Some(l) = live(port, protocol) else { return };
        let _one = alone(port);
        let (v, d) = l.place("mnoho");
        for i in 0..25 {
            let r = write(
                &*v,
                &d.join("a"),
                CreateOptions { overwrite: true, ..Default::default() },
                &[i; 5000],
            );
            r.unwrap_or_else(|e| panic!("{port}: file {i}: {e}"));
        }
        v.remove_file(&d.join("a")).unwrap();
        v.remove_dir(&d).unwrap();
    }
}

fn data(n: usize) -> Vec<u8> {
    (0..n as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
}

/// A copy with patience, and who watches it.
fn patient(src: VfsRef, file: VfsPath, dst: VfsRef, dir: VfsPath) -> VfsResult<(Transfer, JobCtx)> {
    let meta = src.symlink_metadata(&file)?;
    let t = Transfer {
        items: vec![FileEntry::new(file, meta)],
        src,
        dst,
        dst_dir: dir,
        rename_to: None,
        keep_structure_from: None,
        remove_source: false,
        options: TransferOptions {
            retries: 6,
            retry_delay: Duration::from_millis(1500),
            ..Default::default()
        },
    };
    let c = JobCtx::detached(|q: &Question| -> Answer {
        eprintln!("asked: {q:?}");
        Answer::Cancel
    });
    Ok((t, c))
}

/// `fault` breaks something as soon as `after` bytes are over, and that has to
/// happen before the end.
fn broken_copy(
    (t, c): (Transfer, JobCtx),
    after: u64,
    fault: impl FnOnce() + Send,
    repair: impl FnOnce() + Send,
) -> VfsResult<()> {
    let over = AtomicBool::new(false);
    std::thread::scope(|s| {
        let breaker = s.spawn(|| {
            // SeaweedFS reads a whole part before it sends anything.
            let end = Instant::now() + Duration::from_secs(90);
            while c.job.progress().bytes_done < after && !over.load(SeqCst) {
                assert!(Instant::now() < end, "nothing is moving");
                std::thread::sleep(Duration::from_millis(20));
            }
            fault();
            let early = over.load(SeqCst);
            repair();
            assert!(!early, "over before anything broke");
        });
        let r = t.run(&c);
        over.store(true, SeqCst);
        eprintln!("{r:?} {:?}", c.job.log());
        breaker.join().unwrap();
        r
    })
}

/// Transfers that Nextcloud keeps in parts at the moment. Only one run of these
/// tests at a time may use the servers.
fn parts() -> HashSet<String> {
    let answer = Fault::ask("nextcloud", "parts");
    let list = answer.strip_prefix("parts:").unwrap_or_else(|| panic!("{answer}"));
    list.split_whitespace().map(String::from).collect()
}

/// Nothing of these stays, at most a moment later.
fn vanish(what: &str, left: impl Fn() -> bool) {
    let start = Instant::now();
    while left() {
        assert!(start.elapsed() < Duration::from_secs(40), "{what}: parts are left");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Something breaks in the middle of a transfer, comes back, and the file is
/// whole.
fn survives(server: &'static str, port: u16, protocol: Protocol, what: &'static str) {
    let Some(l) = live(port, protocol) else { return };
    let _one = alone(port);
    let (v, d) = l.place(&format!("vypadek-{what}-{protocol:?}"));
    let local: VfsRef = Arc::new(uc_io::LocalVfs);
    let here = tempfile::tempdir().unwrap();
    // These collect a whole part before they send anything.
    let part = match port {
        SEAWEEDFS | GARAGE => 8 << 20,
        NEXTCLOUD => 16 << 20,
        _ => 0,
    };
    let bytes = data(part * 2 + 7_000_000);
    std::fs::write(here.path().join("up.bin"), &bytes).unwrap();
    let before = if port == NEXTCLOUD { parts() } else { HashSet::new() };
    std::fs::create_dir(here.path().join("down")).unwrap();
    for up in [true, false] {
        if !up && part > 0 {
            // No need to wait for all of it again.
            let over = CreateOptions { overwrite: true, ..Default::default() };
            write(&*v, &d.join("up.bin"), over, &bytes[..7_000_000]).unwrap();
        }
        // About a megabyte per second.
        Fault::say(server, "slow");
        let _whole = Fault("slow".into(), server);
        let fault = || Fault::say(server, what);
        let repair = || {
            std::thread::sleep(Duration::from_millis(5000));
            match what {
                "stop" => Fault::say(server, "start"),
                "pause" => Fault::say(server, "unpause"),
                _ => {}
            }
            Fault::say(server, "ok");
        };
        let start = Instant::now();
        let down = VfsPath::local(here.path().join("down"));
        let copy = if up {
            let from = VfsPath::local(here.path().join("up.bin"));
            patient(local.clone(), from, v.clone(), d.clone())
        } else {
            patient(v.clone(), d.join("up.bin"), local.clone(), down)
        };
        let after = if up { part as u64 + 1_000_000 } else { 1_000_000 };
        let r = broken_copy(copy.unwrap(), after, fault, repair);
        let took = start.elapsed();
        r.unwrap_or_else(|e| panic!("{what} {}: {e}", if up { "up" } else { "down" }));
        eprintln!("{server} {what} up={up}: {took:?}");
        if up {
            assert!(read(&*v, &d.join("up.bin"), 0).unwrap() == bytes, "{what} up");
        } else {
            assert!(std::fs::read(here.path().join("down/up.bin")).unwrap() == bytes[..7_000_000]);
        }
    }
    let left: Vec<_> = v.read_dir(&d).unwrap().iter().map(|e| e.display_name()).collect();
    assert_eq!(left, ["up.bin"]);
    if port == NEXTCLOUD {
        vanish("nextcloud", || parts().difference(&before).next().is_some());
    }
    v.remove_file(&d.join("up.bin")).unwrap();
    v.remove_dir(&d).unwrap();
}

macro_rules! each {
    ($f:ident: $($name:ident $server:literal $port:ident $protocol:ident $($what:literal)?;)*) => {
        $(#[test] fn $name() { $f($server, $port, Protocol::$protocol $(, $what)?) })*
    };
}
each! { survives:
    ftp_silence "vsftpd" VSFTPD Ftp "silent";
    ftp_killed "proftpd" PROFTPD Ftp "kill";
    ftps_killed "vsftpd" VSFTPD FtpsExplicit "kill";
    ftps_silence "proftpd" PROFTPD FtpsExplicit "silent";
    ftp_no_new_data "pureftpd" PUREFTPD Ftp "no-data-drop";
    implicit_paused "implicit" IMPLICIT FtpsImplicit "pause";
    sftp_silence "sshd" SSHD Sftp "silent";
    sftp_killed "sshd" SSHD Sftp "kill";
    scp_silence "dropbear" DROPBEAR Scp "silent";
    scp_killed "sshd" SSHD Scp "kill";
    s3_silence "garage" GARAGE S3Http "silent";
    s3_cut "seaweedfs" SEAWEEDFS S3Http "cut";
    webdav_silence "apache" APACHE WebDavHttp "silent";
    nextcloud_cut "nextcloud" NEXTCLOUD WebDavHttp "cut";
    webdav_cut "apache" APACHE_TLS WebDav "cut";
}
each! { noticed:
    dead_implicit "implicit" IMPLICIT FtpsImplicit;
    dead_dropbear "dropbear" DROPBEAR Scp;
    dead_sshd "sshd" SSHD Sftp;
    dead_proftpd "proftpd" PROFTPD Ftp;
    dead_garage "garage" GARAGE S3Http;
    dead_apache "apache" APACHE WebDavHttp;
}
each! { no_room:
    full_vsftpd "vsftpd" VSFTPD Ftp;
    full_proftpd "proftpd" PROFTPD FtpsExplicit;
    full_pureftpd "pureftpd" PUREFTPD Ftp;
    full_sshd "sshd" SSHD Sftp;
    full_dropbear "dropbear" DROPBEAR Scp;
}
each! { odd_files:
    odd_vsftpd "vsftpd" VSFTPD Ftp;
    odd_proftpd "proftpd" PROFTPD Ftp;
    odd_pureftpd "pureftpd" PUREFTPD FtpsExplicit;
    odd_sftp "sshd" SSHD Sftp;
    odd_scp "sshd" SSHD Scp;
    odd_dropbear "dropbear" DROPBEAR Scp;
}
each! { bad_line:
    bad_line_ftps "vsftpd" VSFTPD FtpsExplicit;
    bad_line_sftp "sshd" SSHD Sftp;
    bad_line_scp "dropbear" DROPBEAR Scp;
    bad_line_s3 "garage" GARAGE S3Http;
    bad_line_webdav "apache" APACHE_TLS WebDav;
}
each! { passwords:
    passwords_vsftpd "vsftpd" VSFTPD Ftp;
    passwords_proftpd "proftpd" PROFTPD FtpsExplicit;
    passwords_pureftpd "pureftpd" PUREFTPD Ftp;
    passwords_implicit "implicit" IMPLICIT FtpsImplicit;
    passwords_sshd "sshd" SSHD Sftp;
    passwords_dropbear "dropbear" DROPBEAR Scp;
}

/// Fails, but soon and with the right kind.
fn quickly<T>(limit: u64, f: impl FnOnce() -> VfsResult<T>) -> VfsError {
    let start = Instant::now();
    let e = f().err().expect("this cannot work");
    eprintln!("after {:?}: {:?} {e}", start.elapsed(), e.kind);
    assert!(start.elapsed() < Duration::from_secs(limit), "{:?}", start.elapsed());
    e
}

#[test]
fn passive_ports_are_blocked() {
    let Some(l) = live(PUREFTPD, Protocol::Ftp) else { return };
    let _one = alone(PUREFTPD);
    let (v, d) = l.place("pasiv");
    write(&*v, &d.join("a"), CreateOptions::default(), b"abc").unwrap();
    for what in ["no-data-reject", "no-data-drop"] {
        let f = Fault::now("pureftpd", what);
        assert_eq!(quickly(10, || v.read_dir(&d)).kind, K::Connection);
        assert_eq!(quickly(10, || read(&*v, &d.join("a"), 0)).kind, K::Connection);
        let new = d.join("b");
        let e = quickly(10, || write(&*v, &new, CreateOptions::default(), b"x"));
        assert_eq!(e.kind, K::Connection);
        // Docker accepts connections to this computer whether the server does
        // or not; only the container itself shows what a firewall does.
        if let Some(ip) = container("uc-pureftpd") {
            let c = Connection { host: ip, port: 21, ..l.c.clone() };
            let (v, home) = connect(&c, &l.options(), Script::new(true, &[])).unwrap();
            let e = quickly(10, || v.read_dir(&home));
            assert!(e.message.contains("passive mode"), "{e}");
        }
        drop(f);
        // The server waits for the lost connections and lets nobody else in.
        Fault::say("pureftpd", "kill");
        // Without connecting again by hand.
        assert_eq!(read(&*v, &d.join("a"), 0).unwrap(), b"abc");
        let _ = v.remove_file(&new);
    }
    v.remove_file(&d.join("a")).unwrap();
    v.remove_dir(&d).unwrap();
}

fn noticed(server: &'static str, port: u16, protocol: Protocol) {
    let Some(l) = live(port, protocol) else { return };
    let _one = alone(port);
    let (v, home) = l.connect().unwrap();
    for what in ["stop", "silent", "pause"] {
        let f = Fault::now(server, what);
        assert_eq!(quickly(30, || v.read_dir(&home)).kind, K::Connection, "{server} {what}");
        assert_eq!(quickly(30, || l.connect()).kind, K::Connection, "{server} {what}");
        drop(f);
        std::thread::sleep(Duration::from_millis(1500));
        v.read_dir(&home).unwrap_or_else(|e| panic!("{server} after {what}: {e}"));
    }
    // While nobody was using it.
    Fault::say(server, "kill");
    v.read_dir(&home).unwrap_or_else(|e| panic!("{server} after kill: {e}"));
}

fn no_room(server: &'static str, port: u16, protocol: Protocol) {
    let Some(l) = live(port, protocol) else { return };
    let _one = alone(port);
    let (v, home) = l.connect().unwrap();
    Fault::say(server, "fill");
    let here = tempfile::tempdir().unwrap();
    std::fs::write(here.path().join("velky"), data(3_000_000)).unwrap();
    let local: VfsRef = Arc::new(uc_io::LocalVfs);
    let file = VfsPath::local(here.path().join("velky"));
    let full = home.join("full");
    let e = quickly(20, || {
        let (t, c) = patient(local.clone(), file.clone(), v.clone(), full.clone())?;
        t.run(&c)
    });
    assert!(e.is_cancelled(), "{server}: {e}");
    let e = quickly(20, || write(&*v, &full.join("x"), Default::default(), &data(3_000_000)));
    assert!(matches!(e.kind, K::NoSpace | K::Io), "{server}: {:?} {e}", e.kind);
    let left: Vec<_> = v.read_dir(&full).unwrap().iter().map(|e| e.display_name()).collect();
    assert!(!left.iter().any(|n| n == "velky"), "{server}: {left:?}");
    for n in left.iter().filter(|n| *n != "filler") {
        v.remove_file(&full.join(n)).unwrap();
    }
    let etc = VfsPath::posix("/etc/uc-test");
    let e = quickly(10, || write(&*v, &etc, CreateOptions::default(), b"x"));
    assert_eq!(e.kind, K::PermissionDenied, "{server}: {e}");
    let e = quickly(10, || v.mkdir(&etc));
    assert_eq!(e.kind, K::PermissionDenied, "{server}: {e}");
    // Everything still works.
    v.read_dir(&home).unwrap();
}

fn odd_files(server: &'static str, port: u16, protocol: Protocol) {
    let Some(l) = live(port, protocol) else { return };
    let _one = alone(port);
    let (v, home) = l.connect().unwrap();
    Fault::say(server, "links");
    let odd = home.join("odd");
    let list = v.read_dir(&odd).unwrap();
    let get = |n: &str| {
        let e = list.iter().find(|e| e.name == n);
        e.unwrap_or_else(|| panic!("{server}: {n} is missing in {list:?}")).meta.clone()
    };
    assert_eq!(get("big").size, 5 << 30, "{server}");
    for (n, to_dir) in [("todir", true), ("tofile", false), ("broken", false), ("abs", true)] {
        // Some servers show what the link leads to, and hide broken ones.
        let Some(e) = list.iter().find(|e| e.name == n) else {
            assert_eq!(n, "broken", "{server}");
            continue;
        };
        assert_eq!(e.meta.kind.is_dir_like(), to_dir, "{server} {n}: {:?}", e.meta.kind);
    }
    let old = get("old").modified.unwrap();
    let old = old.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    // Lists of Unix tell only the day.
    assert!(old.abs_diff(981_173_106) < 86_400, "{server}: {old}");
    assert_eq!(read(&*v, &odd.join("todir").join("inside"), 0).unwrap(), b"x\n", "{server}");
    assert_eq!(read(&*v, &odd.join("tofile"), 0).unwrap(), b"file\n", "{server}");
    // Sizes over 4 GiB survive the protocol.
    if v.capabilities().read_from {
        let end = read(&*v, &odd.join("big"), (5 << 30) - 10).unwrap();
        assert_eq!(end, [0; 10], "{server}");
    }
    let e = quickly(10, || v.read_dir(&odd.join("locked")));
    assert_eq!(e.kind, K::PermissionDenied, "{server} {protocol:?}: {e}");
}

fn bad_line(server: &'static str, port: u16, protocol: Protocol) {
    let Some(l) = live(port, protocol) else { return };
    let _one = alone(port);
    // Patience as in the application, the line is really slow.
    let o = NetOptions { timeout: NetOptions::default().timeout, ..l.options() };
    let (v, home) = connect(&l.c, &o, Script::new(true, &[])).unwrap();
    let d = home.join(format!("linka-{}", std::process::id()));
    v.mkdir(&d).unwrap();
    let _f = Fault::now(server, "bad-line");
    let start = Instant::now();
    let bytes = data(1_500_000);
    write(&*v, &d.join("a"), CreateOptions::default(), &bytes).unwrap();
    assert!(read(&*v, &d.join("a"), 0).unwrap() == bytes);
    eprintln!("{server}: {:?}", start.elapsed());
    v.remove_file(&d.join("a")).unwrap();
    v.remove_dir(&d).unwrap();
}

fn passwords(server: &'static str, port: u16, protocol: Protocol) {
    let Some(mut l) = live(port, protocol) else { return };
    let _one = alone(port);
    // Servers let a guesser wait.
    let o = NetOptions { timeout: NetOptions::default().timeout, ..l.options() };
    l.c.password = Secret::new("spatne");
    let p = Script::new(true, &["taky spatne", "heslo"]);
    connect(&l.c, &o, p.clone()).unwrap_or_else(|e| panic!("{server}: {e}"));
    assert_eq!(p.asked.lock().unwrap().len(), 2, "{server}");
    let p = Script::new(true, &["a", "b", "c", "d"]);
    let e = quickly(40, || connect(&l.c, &o, p));
    assert_eq!(e.kind, K::Auth, "{server}: {e}");
    // Not trusted: no password leaves this computer.
    if protocol != Protocol::Ftp {
        let fresh = live(port, protocol).unwrap();
        let p = Script::new(false, &["heslo"]);
        quickly(10, || connect(&fresh.c, &fresh.options(), p.clone()));
        assert!(p.asked.lock().unwrap().is_empty(), "{server}");
    }
}

#[test]
fn missing_subsystem() {
    let Some(l) = live(NO_SFTP, Protocol::Sftp) else { return };
    let _one = alone(NO_SFTP);
    let e = quickly(15, || l.connect());
    eprintln!("no SFTP: {:?} {e}", e.kind);
}

/// OpenSSH in front of Dropbear, which has another name behind it.
#[test]
fn through_a_jump_host() {
    let Some(mut l) = live(SSHD, Protocol::Scp) else { return };
    let _one = (alone(SSHD), alone(DROPBEAR));
    l.c.jump = Some(Jump {
        host: l.c.host.clone(),
        port: SSHD,
        user: "joe".into(),
        password: Secret::new("heslo"),
        ..Default::default()
    });
    (l.c.host, l.c.port) = ("uc-dropbear".into(), 22);
    let (v, d) = l.place("skok");
    conformance(&*v, &d);
    trees(&v, &d);
    // The server in front dies and comes back.
    Fault::say("sshd", "kill");
    assert!(v.read_dir(&d).unwrap().is_empty());
    v.remove_dir(&d).unwrap();
}

/// The server connects to us, which only works without a translation of
/// addresses in between.
#[test]
fn active_mode() {
    let Some(mut l) = live(VSFTPD, Protocol::Ftp) else { return };
    let _one = alone(VSFTPD);
    l.c.passive = false;
    if let Some(ip) = container("uc-vsftpd") {
        for protocol in [Protocol::Ftp, Protocol::FtpsExplicit] {
            (l.c.host, l.c.port, l.c.protocol) = (ip.clone(), 21, protocol);
            let (v, d) = l.place("aktivni");
            conformance(&*v, &d);
            v.remove_dir(&d).unwrap();
        }
    }
    let l =
        Live { c: Connection { passive: false, ..live(VSFTPD, Protocol::Ftp).unwrap().c }, ..l };
    let (v, home) = l.connect().unwrap();
    assert_eq!(quickly(15, || v.read_dir(&home)).kind, K::Connection);
}

fn container(name: &str) -> Option<String> {
    let f = "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}";
    let o = std::process::Command::new("docker").args(["inspect", "-f", f, name]).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// A share of Samba that the system has connected, in `UC_LIVE_SHARE`:
/// `\\\\10.0.2.2\\data` on Windows, a mounted directory elsewhere.
#[test]
fn copies_from_a_share_survive_its_server() {
    let Some(share) = std::env::var_os("UC_LIVE_SHARE").map(PathBuf::from) else { return };
    let here = tempfile::tempdir().unwrap();
    let local: VfsRef = Arc::new(uc_io::LocalVfs);
    let mut bytes = Vec::new();
    for i in 1.. {
        if bytes.len() >= 9_000_000 {
            break;
        }
        writeln!(bytes, "{i}").unwrap();
    }
    bytes.truncate(9_000_000);
    for (what, make) in
        [("silent", "numbers-silent"), ("pause", "numbers-pause"), ("kill", "numbers-kill")]
    {
        // The server makes the file: what has been written from here, the
        // system would not ask it for.
        Fault::say("samba", make);
        let name = make;
        Fault::say("samba", "slow");
        let fault = || Fault::say("samba", what);
        let repair = || {
            std::thread::sleep(Duration::from_millis(4000));
            if what == "pause" {
                Fault::say("samba", "unpause");
            }
            Fault::say("samba", "ok");
        };
        let start = Instant::now();
        let from = VfsPath::local(share.join(name));
        let to = VfsPath::local(here.path());
        let copy = patient(local.clone(), from, local.clone(), to).unwrap();
        let r = broken_copy(copy, 1_000_000, fault, repair);
        eprintln!("{what}: {:?} {r:?}", start.elapsed());
        r.unwrap();
        assert!(std::fs::read(here.path().join(name)).unwrap() == bytes, "{what}");
        assert_eq!(std::fs::read_dir(here.path()).unwrap().count(), 1, "nothing is left behind");
        std::fs::remove_file(here.path().join(name)).unwrap();
        std::fs::remove_file(share.join(name)).unwrap();
    }
}

fn curl(args: &[&str]) -> Option<String> {
    let o = std::process::Command::new("curl").args(["-sS", "-f"]).args(args).output().ok()?;
    assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    Some(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// What S3 has and the others do not: parts, copies on the server, names that
/// are no paths, and directories that are only a way of looking at it.
fn s3_only(server: &'static str, port: u16, protocol: Protocol) {
    let Some(l) = live(port, protocol) else { return };
    let _one = alone(port);
    let (v, d) = l.place("s3");
    let raw = |method: &str, key: &str, more: &[&str]| {
        let c = &l.c;
        let user = format!("{}:{}", c.user, c.password.expose());
        let region = if c.region.is_empty() { "us-east-1" } else { &c.region };
        let sign = format!("aws:amz:{region}:s3");
        let url = format!("http://{}:{port}/data{key}", c.host);
        let mut a = vec!["--aws-sigv4", &sign, "--user", &user, "-X", method];
        a.extend_from_slice(more);
        a.push(&url);
        curl(&a).unwrap()
    };
    let (new, over) =
        (CreateOptions::default(), CreateOptions { overwrite: true, ..Default::default() });
    // With a known size the parts are the smallest ones.
    let known = |o: CreateOptions, n: usize| CreateOptions { size_hint: Some(n as u64), ..o };
    // In parts, with a last one that is not full, and exactly full ones.
    for size in [30_000_001, (16 << 20) + 1, 16 << 20, 8 << 20] {
        let bytes = data(size);
        write(&*v, &d.join("parts"), known(over, size), &bytes).unwrap();
        assert!(read(&*v, &d.join("parts"), 0).unwrap() == bytes, "{server} {size}");
        let end = read(&*v, &d.join("parts"), size as u64 - 7).unwrap();
        assert_eq!(end, bytes[size - 7..]);
    }
    let bytes = data(8 << 20);
    // On the server.
    v.copy_file(&d.join("parts"), &d.join("kopie č. 1 + #"), false).unwrap();
    assert!(read(&*v, &d.join("kopie č. 1 + #"), 0).unwrap() == bytes);
    // Onto itself is no success, whatever the user has allowed.
    for overwrite in [false, true] {
        let e = v.copy_file(&d.join("parts"), &d.join("parts"), overwrite).unwrap_err();
        assert_eq!(e.kind, K::AlreadyExists);
    }
    let e = v.copy_file(&d.join("parts"), &d.join("kopie č. 1 + #"), false).unwrap_err();
    assert_eq!(e.kind, K::AlreadyExists);
    // Parts of a file that nobody wants do not stay.
    let mut w = v.create(&d.join("dropped"), known(new, 20 << 20)).unwrap();
    w.write_all(&data(20 << 20)).unwrap();
    let pending = |name: &str| -> HashSet<String> {
        let all = raw("GET", "?uploads=", &[]);
        assert!(all.contains("ListMultipartUploadsResult"), "{all}");
        let within = |u: &str, tag: &str| {
            u.split(&format!("<{tag}>")).nth(1).unwrap().split('<').next().unwrap().to_string()
        };
        let key = d.join(name).as_posix().unwrap().trim_start_matches('/').to_string();
        let all = all.split("<Upload>").skip(1).map(|u| (within(u, "Key"), within(u, "UploadId")));
        all.filter(|(k, _)| *k == key).map(|(_, id)| id).collect()
    };
    let started = pending("dropped");
    assert_eq!(started.len(), 1, "{server}: nothing was sent in parts");
    drop(w);
    vanish(server, || pending("dropped").intersection(&started).next().is_some());
    // Somebody creates the file while we are writing it.
    for size in [10, 20 << 20] {
        let mut w = v.create(&d.join("race"), known(new, size)).unwrap();
        w.write_all(&data(size)).unwrap();
        write(&*v, &d.join("race"), new, b"first").unwrap();
        assert_eq!(w.finish().unwrap_err().kind, K::AlreadyExists, "{server} {size}");
        assert_eq!(read(&*v, &d.join("race"), 0).unwrap(), b"first");
        vanish(server, || !pending("race").is_empty());
        v.remove_file(&d.join("race")).unwrap();
    }
    // A directory lives on when its last file goes away.
    let sub = d.join("jen předpona");
    write(&*v, &sub.join("a"), new, b"1").unwrap();
    write(&*v, &sub.join("b"), new, b"2").unwrap();
    assert_eq!(v.read_dir(&sub).unwrap().len(), 2);
    v.remove_file(&sub.join("a")).unwrap();
    v.rename(&sub.join("b"), &d.join("c"), false).unwrap();
    assert!(v.read_dir(&sub).unwrap().is_empty());
    v.remove_dir(&sub).unwrap();
    assert!(!v.exists(&sub).unwrap());
    // Names that would lead elsewhere. Others exist both as a file and as a
    // directory.
    let at = d.as_posix().unwrap().trim_matches('/');
    let odd = [
        format!("/{at}/odd//inside"),
        format!("/{at}/odd/both"),
        format!("/{at}/odd/both/in"),
        format!("/{at}/odd/a%2Bb%20%25c"),
    ];
    // SeaweedFS keeps files in directories and cannot store these.
    let weird = port == GARAGE;
    let odd = if weird { &odd[..] } else { &odd[3..] };
    for k in odd {
        raw("PUT", k, &["--data-binary", "x"]);
    }
    let list = v.read_dir(&d.join("odd")).unwrap();
    let mut names: Vec<_> = list.iter().map(|e| (e.display_name(), e.meta.is_dir())).collect();
    names.sort();
    let want = [("a+b %c", false), ("both", false), ("both", true)];
    let want = if weird { &want[..] } else { &want[..1] };
    assert!(names.iter().map(|(n, d)| (n.as_str(), *d)).eq(want.iter().copied()), "{names:?}");
    if weird {
        assert_eq!(v.remove_dir(&d.join("odd")).unwrap_err().kind, K::DirectoryNotEmpty);
        // Nobody knows which of the two is meant.
        let both = d.join("odd").join("both");
        for r in [
            v.remove_file(&both),
            v.remove_dir(&both),
            v.rename(&both, &d.join("c"), true),
            v.symlink_metadata(&both).map(drop),
            write(&*v, &both, over, b"y"),
        ] {
            assert_eq!(r.unwrap_err().kind, K::Unsupported);
        }
        assert_eq!(read(&*v, &both.join("in"), 0).unwrap(), b"x");
    }
    for k in odd {
        raw("DELETE", k, &[]);
    }
    let _ = v.remove_dir(&d.join("odd"));
    for e in v.read_dir(&d).unwrap() {
        v.remove_file(&e.path).unwrap();
    }
    v.remove_dir(&d).unwrap();

    // Without a bucket all of them are seen.
    let all = Connection { location: String::new(), ..l.c.clone() };
    let (v, root) = connect(&all, &l.options(), Script::new(true, &[])).unwrap();
    let mut names: Vec<_> = v.read_dir(&root).unwrap().iter().map(|e| e.display_name()).collect();
    names.sort();
    assert_eq!(names, ["data", "other"]);
    let other = root.join("other").join("přes");
    write(&*v, &root.join("data").join("from"), over, b"across").unwrap();
    v.rename(&root.join("data").join("from"), &other, true).unwrap();
    assert_eq!(read(&*v, &other, 0).unwrap(), b"across");
    v.remove_file(&other).unwrap();
    assert_eq!(write(&*v, &root.join("x"), new, b"").unwrap_err().kind, K::Unsupported);
    assert_eq!(v.mkdir(&root.join("nový")).unwrap_err().kind, K::Unsupported);
    assert_eq!(v.read_dir(&root.join("missing")).unwrap_err().kind, K::NotFound);

    // The wrong key, then the right one.
    let bad = Connection { password: Secret::new("no"), ..l.c.clone() };
    let secret: &'static str = l.c.password.expose().to_string().leak();
    let p = Script::new(true, &["neither", secret]);
    connect(&bad, &l.options(), p.clone()).unwrap();
    assert_eq!(p.asked.lock().unwrap().len(), 2);
    let e = connect(&bad, &l.options(), Script::new(true, &["a", "b", "c"])).err().unwrap();
    assert_eq!(e.kind, K::Auth, "{e}");
    let none = Connection { location: "nothing".into(), ..l.c.clone() };
    let e = connect(&none, &l.options(), Script::new(true, &[])).err().unwrap();
    assert_eq!(e.kind, K::NotFound, "{e}");
}
each! { s3_only:
    special_garage "garage" GARAGE S3Http;
    special_seaweedfs "seaweedfs" SEAWEEDFS S3Http;
}

/// What `curl` says to a WebDAV server.
fn dav(l: &Live, args: &[&str], path: &str) -> String {
    let user = format!("{}:{}", l.c.user, l.c.password.expose());
    let url = format!("http://{}:{}/{}{path}", l.c.host, l.c.port, l.c.location);
    curl(&[&["--path-as-is", "-u", &user][..], args, &[&url]].concat()).unwrap()
}

#[test]
fn special_apache() {
    let Some(l) = live(APACHE, Protocol::WebDavHttp) else { return };
    let _one = alone(APACHE);
    let (v, d) = l.place("dav");
    let (new, over) =
        (CreateOptions::default(), CreateOptions { overwrite: true, ..Default::default() });
    let at = d.as_posix().unwrap().to_string();
    // Deleting and replacing would take whole directories.
    let sub = d.join("adresář č. 1 + #");
    v.mkdir(&sub).unwrap();
    write(&*v, &sub.join("a%20b"), new, b"1").unwrap();
    write(&*v, &d.join("file"), new, b"2").unwrap();
    assert!(v.remove_file(&sub).is_err());
    assert_eq!(v.remove_dir(&sub).unwrap_err().kind, K::DirectoryNotEmpty);
    for overwrite in [false, true] {
        let e = v.rename(&d.join("file"), &sub, overwrite).unwrap_err();
        assert_eq!(e.kind, K::AlreadyExists);
        assert!(v.copy_file(&d.join("file"), &sub, overwrite).is_err());
    }
    assert!(v.copy_file(&sub, &d.join("copy"), false).is_err());
    assert!(write(&*v, &sub, over, b"x").is_err());
    assert!(v.remove_dir(&d.join("file")).is_err());
    assert!(v.read_dir(&d.join("file")).is_err());
    assert_eq!(read(&*v, &sub.join("a%20b"), 0).unwrap(), b"1");
    v.rename(&sub, &d.join("jiný"), false).unwrap();
    assert_eq!(v.read_dir(&d.join("jiný")).unwrap()[0].display_name(), "a%20b");
    // Large ones, with a size known in advance and without; and a wrong one.
    let bytes = data(5_000_000);
    let hint = |n| CreateOptions { size_hint: Some(n), ..over };
    for o in [over, hint(5_000_000)] {
        write(&*v, &d.join("big"), o, &bytes).unwrap();
        assert!(read(&*v, &d.join("big"), 0).unwrap() == bytes);
    }
    for wrong in [4_999_999, 5_000_001] {
        assert!(write(&*v, &d.join("wrong"), hint(wrong), &bytes).is_err(), "{wrong}");
        assert!(!v.exists(&d.join("wrong")).unwrap(), "{wrong}");
    }
    let e = write(&*v, &d.join("missing").join("x"), new, b"x").unwrap_err();
    assert_eq!(e.kind, K::NotFound, "{e}");
    assert_eq!(v.mkdir(&d.join("missing").join("x")).unwrap_err().kind, K::NotFound);
    // Somebody else works with it.
    let lock = "<?xml version='1.0'?><D:lockinfo xmlns:D='DAV:'><D:lockscope><D:exclusive/>\
                </D:lockscope><D:locktype><D:write/></D:locktype></D:lockinfo>";
    let r = dav(&l, &["-X", "LOCK", "--data", lock], &format!("{at}/file"));
    for r in [
        v.remove_file(&d.join("file")),
        write(&*v, &d.join("file"), over, b"x"),
        write(&*v, &d.join("file"), hint(5_000_000), &bytes),
        v.rename(&d.join("file"), &d.join("elsewhere"), false),
    ] {
        let e = r.unwrap_err();
        assert_eq!(e.kind, K::PermissionDenied, "{e}");
        assert!(e.message.to_lowercase().contains("lock"), "{e}");
    }
    let token = r.split("opaquelocktoken:").nth(1).unwrap().split('<').next().unwrap();
    let token = format!("Lock-Token: <opaquelocktoken:{token}>");
    dav(&l, &["-X", "UNLOCK", "-H", &token], &format!("{at}/file"));
    dav(&l, &["-X", "DELETE"], &format!("{at}/"));

    // Under another name, without a slash, the wrong password, no WebDAV.
    let other = Connection { location: "/jinam/".into(), ..l.c.clone() };
    let (v, root) = connect(&other, &l.options(), Script::new(true, &[])).unwrap();
    write(&*v, &root.join("alias"), over, b"x").unwrap();
    assert!(v.read_dir(&root).unwrap().iter().any(|e| e.display_name() == "alias"));
    v.remove_file(&root.join("alias")).unwrap();
    let bad = Connection { password: Secret::new("no"), ..l.c.clone() };
    let p = Script::new(true, &["neither", "heslo"]);
    connect(&bad, &l.options(), p.clone()).unwrap();
    assert_eq!(p.asked.lock().unwrap().len(), 2);
    let e = connect(&bad, &l.options(), Script::new(true, &["a", "b", "c"])).err().unwrap();
    assert_eq!(e.kind, K::Auth, "{e}");
    for (location, port) in [("nic", APACHE), ("", APACHE), ("", APACHE_TLS)] {
        let c = Connection { location: location.into(), port, ..l.c.clone() };
        let e = connect(&c, &l.options(), Script::new(true, &[])).err().unwrap();
        eprintln!("no WebDAV at {port}/{location}: {e}");
    }

    // The certificate is unknown to everybody.
    let tls = live(APACHE_TLS, Protocol::WebDav).unwrap();
    let no = Script::new(false, &[]);
    let e = connect(&tls.c, &tls.options(), no.clone()).err().unwrap();
    assert_eq!(e.kind, K::Cancelled, "{e}");
    let yes = Script::new(true, &[]);
    connect(&tls.c, &tls.options(), yes.clone()).unwrap();
    connect(&tls.c, &tls.options(), no).unwrap();
}

#[test]
fn special_nextcloud() {
    let Some(l) = live(NEXTCLOUD, Protocol::WebDavHttp) else { return };
    let _one = alone(NEXTCLOUD);
    let (v, d) = l.place("dav");
    let at = d.as_posix().unwrap().to_string();
    let over = CreateOptions { overwrite: true, ..Default::default() };
    let hint = |n| CreateOptions { size_hint: Some(n), ..over };
    assert!(v.capabilities().atomic_create && v.capabilities().set_times);
    let file = d.join("žluťoučký.bin");
    write(&*v, &file, over, b"old").unwrap();
    let id = || {
        let ask = "<d:propfind xmlns:d='DAV:' xmlns:oc='http://owncloud.org/ns'><d:prop>\
                   <oc:fileid/></d:prop></d:propfind>";
        let path = format!("{at}/%C5%BElu%C5%A5ou%C4%8Dk%C3%BD.bin");
        let r = dav(&l, &["-X", "PROPFIND", "-H", "Depth: 0", "--data", ask], &path);
        r.split("fileid>").nth(1).unwrap().to_string()
    };
    let old = id();
    let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(981_173_106);
    v.set_modified(&file, time).unwrap();
    assert_eq!(v.symlink_metadata(&file).unwrap().modified, Some(time));

    // Given up in the middle; the old file must survive.
    let bytes = data(20_000_000);
    let before = parts();
    let ours = || -> HashSet<_> { parts().difference(&before).cloned().collect() };
    let gone = |what: &str, started: &HashSet<String>| {
        vanish(what, || parts().intersection(started).next().is_some());
    };
    let mut w = v.create(&file, hint(20_000_000)).unwrap();
    w.write_all(&bytes).unwrap();
    let started = ours();
    assert_eq!(started.len(), 1, "nothing was sent in parts");
    drop(w);
    gone("given up", &started);
    assert_eq!(read(&*v, &file, 0).unwrap(), b"old");
    // Replacing keeps what belongs to the file.
    let second = d.join("druhý");
    write(&*v, &second, hint(20_000_000), &bytes).unwrap();
    assert!(read(&*v, &second, 0).unwrap() == bytes);
    write(&*v, &second, over, b"short").unwrap();
    write(&*v, &file, over, b"new").unwrap();
    write(&*v, &file, hint(20_000_000), &bytes).unwrap();
    assert!(read(&*v, &file, 0).unwrap() == bytes);
    assert_eq!(id(), old);
    // Nor is anything else left behind.
    let mut w = v.create(&file, over).unwrap();
    w.write_all(&data(40_000_000)).unwrap();
    let started = ours();
    assert_eq!(started.len(), 1, "nothing was sent in parts");
    drop(w);
    gone("of unknown size", &started);
    // Somebody was faster.
    let mut w = v.create(&d.join("race"), CreateOptions::default()).unwrap();
    w.write_all(&bytes).unwrap();
    let started = ours();
    assert_eq!(started.len(), 1, "nothing was sent in parts");
    write(&*v, &d.join("race"), over, b"first").unwrap();
    assert_eq!(w.finish().unwrap_err().kind, K::AlreadyExists);
    gone("race", &started);
    assert_eq!(read(&*v, &d.join("race"), 0).unwrap(), b"first");
    // The address that older instructions give.
    let c = Connection { location: "remote.php/webdav".into(), ..l.c.clone() };
    let (w, root) = connect(&c, &l.options(), Script::new(true, &[])).unwrap();
    assert!(w.capabilities().atomic_create);
    let same = root.join(&at[1..]).join("race");
    write(&*w, &same, over, b"third").unwrap();
    assert_eq!(read(&*v, &d.join("race"), 0).unwrap(), b"third");

    // Full. The server says so before it has everything.
    Fault::say("nextcloud", "quota");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // It may still say for five minutes that there is no limit.
        if let Some(s) = v.space(&d).unwrap() {
            assert!(s.free < 80_000_000 && s.total >= 80_000_000, "{s:?}");
        }
        let bytes = data(60_000_000);
        for o in [over, hint(60_000_000)] {
            let e = write(&*v, &d.join("full"), o, &bytes).unwrap_err();
            assert_eq!(e.kind, K::NoSpace, "{e}");
        }
        assert!(!v.exists(&d.join("full")).unwrap());
    }));
    Fault::say("nextcloud", "no-quota");
    r.unwrap();
    // It remembers for five minutes what it said about the free space.
    v.remove_file(&second).unwrap();
}
