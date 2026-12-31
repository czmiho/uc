#![cfg(unix)]
mod common;
#[path = "common/ssh_server.rs"]
mod ssh_server;

use common::*;
use russh::keys::{PrivateKey, ssh_key::LineEnding};
use ssh_server::{Rules, new_key, start, start_with};
use std::{fs, os::unix::ffi::OsStrExt, path::Path, sync::Arc, sync::atomic::Ordering::SeqCst};
use uc_core::{VfsErrorKind as K, *};
use uc_net::*;
use uc_vault::{Connection, Jump, Protocol, Secret};

fn conn(port: u16, protocol: Protocol) -> Connection {
    Connection {
        protocol,
        host: "127.0.0.1".into(),
        port,
        user: "joe".into(),
        password: Secret::new("pw"),
        use_agent: false,
        ..Default::default()
    }
}

fn pw() -> Rules {
    Rules { password: Some("pw"), ..Default::default() }
}

fn save(k: &PrivateKey, f: &Path, pass: &str) {
    let k = if pass.is_empty() { k.clone() } else { k.encrypt(&mut rand::rng(), pass).unwrap() };
    fs::write(f, k.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
}

fn check(rules: Rules, protocol: Protocol) {
    let d = tempfile::tempdir().unwrap();
    let s = start(rules);
    let (v, home) =
        connect(&conn(s.port, protocol), &options(d.path()), Script::new(true, &[])).unwrap();
    assert!(home.as_posix().unwrap().starts_with('/'));
    conformance(&*v, &VfsPath::posix(d.path().to_str().unwrap()));

    // Names that are not UTF-8, modes, and hidden files.
    // The disks of macOS take no such names.
    let raw: &[u8] = if cfg!(target_os = "macos") { b"cafe" } else { b"caf\xe9 \xff" };
    let raw = std::ffi::OsStr::from_bytes(raw);
    fs::write(d.path().join(raw), "x").unwrap();
    fs::write(d.path().join(".hidden"), "").unwrap();
    let l = v.read_dir(&VfsPath::posix(d.path().to_str().unwrap())).unwrap();
    let e = l.iter().find(|e| e.meta.size == 1).unwrap();
    assert_eq!(read(&*v, &e.path, 0).unwrap(), b"x");
    v.set_mode(&e.path, 0o640).unwrap();
    assert_eq!(v.symlink_metadata(&e.path).unwrap().mode, Some(0o640));
    v.remove_file(&e.path).unwrap();
    assert!(!d.path().join(raw).exists());
    assert!(l.iter().any(|e| e.name == ".hidden" && e.meta.hidden));
}

#[test]
fn sftp() {
    check(pw(), Protocol::Sftp);
}

#[test]
fn sftp_of_openssh() {
    let p = "/usr/lib/openssh/sftp-server";
    if Path::new(p).exists() {
        check(Rules { sftp_program: Some(p), ..pw() }, Protocol::Sftp);
    }
}

#[test]
fn scp() {
    check(pw(), Protocol::Scp);
}

#[test]
fn scp_names_with_line_breaks() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let s = start(pw());
    let (v, _) =
        connect(&conn(s.port, Protocol::Scp), &options(o.path()), Script::new(true, &[])).unwrap();
    let mut want = ["a", "a\n", "a\r", "r\rs", "b\nc\nd", "b", "e\ntotal 0", "z"];
    for n in want {
        fs::write(d.path().join(n), n).unwrap();
    }
    std::os::unix::fs::symlink("/", d.path().join("l\nk")).unwrap();
    let list = v.read_dir(&VfsPath::posix(d.path().to_str().unwrap())).unwrap();
    let (mut links, mut files): (Vec<_>, Vec<_>) =
        list.iter().partition(|e| e.meta.kind.is_symlink());
    let link = links.pop().unwrap();
    assert_eq!((link.name.to_str(), link.meta.kind.is_dir_like()), (Some("l\nk"), true));
    files.sort_by(|a, b| a.name.cmp(&b.name));
    want.sort();
    assert_eq!(files.iter().map(|e| e.name.to_str().unwrap()).collect::<Vec<_>>(), want);
    for f in files {
        assert_eq!(f.meta.size, f.name.len() as u64);
        assert_eq!(v.symlink_metadata(&f.path).unwrap().size, f.meta.size);
    }
}

/// The user wants a tunnel, so there is no direct connection without one.
#[test]
fn jump_host_without_an_address() {
    let d = tempfile::tempdir().unwrap();
    let s = start(pw());
    let c = Connection { jump: Some(Default::default()), ..conn(s.port, Protocol::Sftp) };
    let e = connect(&c, &options(d.path()), Script::new(true, &[])).err().unwrap();
    assert_eq!(e.kind, VfsErrorKind::InvalidInput);
}

/// The name of a partial file can be guessed; a hard link in its place must
/// not be written to.
#[test]
fn partial_file_of_scp_with_another_name() {
    let (d, o) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let s = start(pw());
    let (v, _) =
        connect(&conn(s.port, Protocol::Scp), &options(o.path()), Script::new(true, &[])).unwrap();
    let f = d.path().join("f");
    let p = VfsPath::posix(f.to_str().unwrap());
    let append = || {
        let mut w = v.create(&p, CreateOptions { append_at: Some(3), ..Default::default() })?;
        w.write_all(b"def")?;
        w.finish()
    };
    fs::write(&f, "abc").unwrap();
    append().unwrap();
    assert_eq!(fs::read(&f).unwrap(), b"abcdef");
    fs::write(&f, "abc").unwrap();
    fs::hard_link(&f, d.path().join("other")).unwrap();
    assert!(append().is_err());
    assert_eq!(fs::read(&f).unwrap(), b"abc");
}

#[test]
fn missing_sftp_suggests_scp() {
    let d = tempfile::tempdir().unwrap();
    let s = start(Rules { no_sftp: true, ..pw() });
    let e = connect(&conn(s.port, Protocol::Sftp), &options(d.path()), Script::new(true, &[]))
        .err()
        .unwrap();
    assert!(e.to_string().contains("SCP"), "{e}");
}

#[test]
fn host_keys() {
    let d = tempfile::tempdir().unwrap();
    let o = options(d.path());
    let s = start(pw());
    let c = conn(s.port, Protocol::Sftp);
    let e = connect(&c, &o, Script::new(false, &[])).err().unwrap();
    assert!(e.is_cancelled());
    let p = Script::new(true, &[]);
    connect(&c, &o, p.clone()).unwrap();
    assert!(p.hosts.lock().unwrap()[0].fingerprint.starts_with("SHA256:"));
    // Known now.
    connect(&c, &o, Script::new(false, &[])).unwrap();
    // Another key for the same address is refused without a question.
    let kh = o.known_hosts.as_ref().unwrap();
    let text = fs::read_to_string(kh).unwrap();
    let other = new_key().public_key().to_openssh().unwrap();
    let key = text.split_whitespace().last().unwrap();
    fs::write(kh, text.replace(key, other.split(' ').nth(1).unwrap())).unwrap();
    let p = Script::new(true, &[]);
    let e = connect(&c, &o, p.clone()).err().unwrap();
    assert!(e.kind == K::Auth && e.to_string().contains("CHANGED"), "{e}");
    assert!(p.hosts.lock().unwrap().is_empty());
}

#[test]
fn passwords_and_codes() {
    let d = tempfile::tempdir().unwrap();
    let o = options(d.path());
    let s = start(pw());
    let c = Connection { password: Secret::new("old"), ..conn(s.port, Protocol::Sftp) };
    // The saved password is wrong, then a typing error, then right.
    let p = Script::new(true, &["typo", "pw"]);
    connect(&c, &o, p.clone()).unwrap();
    assert!(p.asked.lock().unwrap().iter().all(|a| a.retry && a.target == "joe@127.0.0.1"));
    let e = connect(&c, &o, Script::new(true, &["a", "b"])).err().unwrap();
    assert!(e.kind == K::Auth && e.to_string().contains("password"), "{e}");
    assert!(connect(&c, &o, Script::new(true, &[])).err().unwrap().is_cancelled());

    let s = start(Rules { code: Some("123456"), password: Some("pw"), ..Default::default() });
    // Only the code is asked; the password is known.
    let c = conn(s.port, Protocol::Sftp);
    let mut rules = c.clone();
    rules.password = Secret::new("pw");
    let p = Script::new(true, &["123456"]);
    connect(&rules, &o, p.clone()).unwrap();
    assert_eq!(*s.logins.lock().unwrap(), ["code"]);
    assert_eq!(p.asked.lock().unwrap().len(), 1);
    assert!(connect(&rules, &o, Script::new(true, &["1", "2", "3"])).is_err());
    assert_eq!(s.logins.lock().unwrap().len(), 1);
}

#[test]
fn keys() {
    let d = tempfile::tempdir().unwrap();
    let mut o = options(d.path());
    let key = new_key();
    let f = d.path().join("key");
    let rules = Rules { key: Some(key.public_key().clone()), ..Default::default() };
    let s = start(rules.clone());
    let c = Connection {
        password: Secret::default(),
        key_file: f.to_str().unwrap().into(),
        ..conn(s.port, Protocol::Sftp)
    };
    let e = connect(&c, &o, Script::new(true, &[])).err().unwrap();
    assert!(e.kind == K::Auth && e.to_string().contains("key"), "{e}");
    save(&key, &f, "");
    connect(&c, &o, Script::new(true, &[])).unwrap();
    // Encrypted: asked twice, or taken from the vault.
    save(&key, &f, "phrase");
    let p = Script::new(true, &["wrong", "phrase"]);
    connect(&c, &o, p.clone()).unwrap();
    assert!(
        matches!(&p.asked.lock().unwrap()[1].kind, AskKind::Passphrase(f) if f.ends_with("key"))
    );
    let v = Connection { passphrase: Secret::new("phrase"), ..c.clone() };
    connect(&v, &o, Script::new(true, &[])).unwrap();

    // Everything from the SSH configuration, under an alias.
    save(&key, &f, "");
    let cfg = o.ssh_config.clone().unwrap();
    fs::write(
        &cfg,
        format!(
            "Host work\n HostName 127.0.0.1\n Port {}\n User joe\n IdentityFile {}\n",
            s.port,
            f.display()
        ),
    )
    .unwrap();
    let alias = Connection { host: "work".into(), use_agent: false, ..Default::default() };
    connect(&alias, &o, Script::new(true, &[])).unwrap();
    o.ssh_config = None;

    // Key and password together.
    let s = start(Rules { password: Some("pw"), key_and_password: true, ..rules });
    let c = Connection { port: s.port, password: Secret::new("pw"), ..c };
    connect(&c, &o, Script::new(true, &[])).unwrap();
    assert_eq!(*s.logins.lock().unwrap(), ["password"]);
}

#[test]
fn agent() {
    use std::process::{Command, Stdio};
    let d = tempfile::tempdir().unwrap();
    let sock = d.path().join("agent");
    struct Agent(std::process::Child);
    impl Drop for Agent {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut a = Command::new("ssh-agent");
    let mut a = match a.args(["-D", "-a"]).arg(&sock).stdout(Stdio::null()).spawn() {
        Ok(a) => Agent(a),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return eprintln!("skipped: no ssh-agent");
        }
        Err(e) => panic!("ssh-agent: {e}"),
    };
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::os::unix::net::UnixStream::connect(&sock).is_err() {
        assert_eq!(a.0.try_wait().unwrap(), None, "ssh-agent has ended");
        assert!(std::time::Instant::now() < end, "ssh-agent does not answer");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let key = new_key();
    let f = d.path().join("k");
    save(&key, &f, "");
    fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let ok = Command::new("ssh-add")
        .arg(&f)
        .env("SSH_AUTH_SOCK", &sock)
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    fs::remove_file(&f).unwrap();
    let s = start(Rules { key: Some(key.public_key().clone()), ..Default::default() });
    let o = options(d.path());
    fs::write(o.ssh_config.as_ref().unwrap(), format!("IdentityAgent {}\n", sock.display()))
        .unwrap();
    let c =
        Connection { password: Secret::default(), use_agent: true, ..conn(s.port, Protocol::Sftp) };
    assert!(ok);
    connect(&c, &o, Script::new(true, &[])).unwrap();
    // The agent has unlocked it, so nobody is asked.
    save(&key, &f, "phrase");
    let c = Connection { key_file: f.to_str().unwrap().into(), ..c };
    connect(&c, &o, Script::new(true, &[])).unwrap();
}

/// Refusing to unlock a key that is only at hand leads to the password.
#[test]
fn a_locked_key_can_be_left_out() {
    let d = tempfile::tempdir().unwrap();
    let (o, f) = (options(d.path()), d.path().join("k"));
    save(&new_key(), &f, "phrase");
    let config = format!("IdentityFile {}\n", f.display());
    fs::write(o.ssh_config.as_ref().unwrap(), config).unwrap();
    let s = start(Rules { key: Some(new_key().public_key().clone()), ..pw() });
    let c = Connection {
        password: Secret::default(),
        use_agent: false,
        ..conn(s.port, Protocol::Sftp)
    };
    let p = Script::new(true, &[]);
    assert!(connect(&c, &o, p.clone()).err().unwrap().is_cancelled());
    let asked = p.asked.lock().unwrap();
    let kinds: Vec<_> = asked.iter().map(|a| matches!(a.kind, AskKind::Password)).collect();
    assert_eq!(kinds, [false, true]);
}

#[test]
fn jump_hosts() {
    let d = tempfile::tempdir().unwrap();
    let o = options(d.path());
    let (gate, inner) =
        (start(Rules { password: Some("gate"), ..Default::default() }), start(pw()));
    let mut c = conn(inner.port, Protocol::Sftp);
    c.jump = Some(Jump {
        host: "127.0.0.1".into(),
        port: gate.port,
        user: "g".into(),
        password: Secret::new("gate"),
        ..Default::default()
    });
    let (v, _) = connect(&c, &o, Script::new(true, &[])).unwrap();
    assert!(v.exists(&VfsPath::posix("/")).unwrap());
    assert_eq!(*gate.logins.lock().unwrap(), ["password", "forward 127.0.0.1"]);

    // The same through ProxyJump, with the password asked for.
    fs::write(
        o.ssh_config.as_ref().unwrap(),
        format!(
            "Host in\n HostName localhost\n Port {}\n ProxyJump g@127.0.0.1:{}\n",
            inner.port, gate.port
        ),
    )
    .unwrap();
    let c = Connection { host: "in".into(), port: 0, jump: None, ..c };
    connect(&c, &o, Script::new(true, &["gate"])).unwrap();
    assert_eq!(gate.logins.lock().unwrap().last().unwrap(), "forward localhost");
}

#[test]
fn through_a_proxy() {
    let d = tempfile::tempdir().unwrap();
    let o = options(d.path());
    let s = start(pw());
    let (at, log) = proxy();
    let mut c = conn(s.port, Protocol::Sftp);
    for kind in [uc_vault::ProxyKind::Socks5, uc_vault::ProxyKind::Http] {
        c.proxy = Some(through_proxy(at, kind, "pw"));
        connect(&c, &o, Script::new(true, &[])).unwrap();
        assert_eq!(log.lock().unwrap().pop().unwrap(), format!("127.0.0.1:{}", s.port));
    }
    // Passwords need not be kept.
    let kind = uc_vault::ProxyKind::Http;
    c.proxy = Some(uc_vault::Proxy { password: Secret::default(), ..through_proxy(at, kind, "") });
    let p = Script::new(true, &["pw"]);
    connect(&c, &o, p.clone()).unwrap();
    assert!(p.asked.lock().unwrap()[0].target.ends_with(&at.to_string()));
    c.proxy = Some(uc_vault::Proxy::default());
    let e = connect(&c, &o, Script::new(true, &[])).err().unwrap();
    assert_eq!(e.kind, K::InvalidInput);
}

#[test]
fn lost_connection_resumes_without_questions() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a"), d.path().join("b"));
    let data: Vec<u8> = (0..5_000_000u32).map(|i| ((i * 31) >> 5) as u8).collect();
    for protocol in [Protocol::Sftp, Protocol::Scp] {
        for upload in [false, true] {
            for x in [&a, &b] {
                let _ = fs::remove_dir_all(x);
                fs::create_dir(x).unwrap();
            }
            fs::write(a.join("f"), &data).unwrap();
            let s = start_with(pw(), new_key());
            let w = wire::start(s.port);
            let mut c = conn(w.port, protocol);
            c.password = Secret::default();
            let p = Script::new(true, &["pw"]);
            let _ = fs::remove_file(d.path().join("known_hosts"));
            let (net, _) = connect(&c, &options(d.path()), p.clone()).unwrap();
            let local: VfsRef = Arc::new(uc_io::LocalVfs);
            let posix = |p: &Path| VfsPath::posix(p.to_str().unwrap());
            w.budget.store(2_000_000, SeqCst);
            let ctx = if upload {
                copy(local, VfsPath::local(a.join("f")), net.clone(), posix(&b))
            } else {
                copy(net.clone(), posix(&a).join("f"), local, VfsPath::local(&b))
            }
            .unwrap();
            assert!(fs::read(b.join("f")).unwrap() == data);
            assert_eq!(fs::read_dir(&b).unwrap().count(), 1, "no partial file is left");
            assert_eq!(w.connections.load(SeqCst), 2, "{protocol:?} {upload}");
            assert_eq!(p.asked.lock().unwrap().len(), 1, "the password is remembered");
            assert!(ctx.job.log().iter().any(|l| l.contains("connection lost")));
            // Idle loss: the next listing just works.
            w.budget.store(1, SeqCst);
            let _ = net.read_dir(&posix(&b));
            assert_eq!(net.read_dir(&posix(&b)).unwrap().len(), 1);
        }
    }
}

#[test]
fn terminal_command_is_quoted() {
    let c = Connection { port: 2222, ..conn(0, Protocol::Sftp) };
    let v = ssh_command(&c, "/a b'; rm -rf /");
    assert_eq!(v[..7], ["ssh", "-t", "-p", "2222", "-l", "joe", "--"]);
    assert_eq!(v[8], r#"cd '/a b'\''; rm -rf /' && exec "$SHELL" -l"#);
}
