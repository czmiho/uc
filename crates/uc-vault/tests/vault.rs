use proptest::prelude::*;
use std::{fs, time::Duration};
use uc_vault::*;

/// Fast enough for hundreds of test cases.
const WEAK: KdfParams = KdfParams { memory: 64, passes: 1, lanes: 1 };

fn conn(name: &str) -> Connection {
    Connection {
        folder: "Work/Servers".into(),
        name: name.into(),
        host: "example.test".into(),
        user: "me".into(),
        password: Secret::new("t0p-s3cret"),
        passphrase: Secret::new("phr4se"),
        jump: Some(Jump { password: Secret::new("jump-pw"), ..Default::default() }),
        ..Default::default()
    }
}

fn add(l: &mut Vec<Connection>, name: &str) -> Result<(), ()> {
    l.push(conn(name));
    Ok(())
}

#[test]
fn life_cycle() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("vault.ucvault");
    let mut v = Vault::new(f.clone());
    v.create("master", WEAK).unwrap();
    v.update(|c| add(c, "a")).unwrap().unwrap();
    assert!(v.create("other", WEAK).is_err(), "never replaces a vault");
    let raw = fs::read_to_string(&f).unwrap();
    for s in ["t0p-s3cret", "phr4se", "example", "Work"] {
        assert!(!raw.contains(s));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
    }
    v.lock();
    assert!(matches!(v.connections(), Err(VaultError::Locked)));
    assert!(matches!(v.update(|c| add(c, "b")), Err(VaultError::Locked)));
    assert!(matches!(v.unlock("Master"), Err(VaultError::WrongPassword)));
    assert!(v.is_locked());
    v.unlock("master").unwrap();
    assert_eq!(v.connections().unwrap(), [conn("a")]);

    let key = v.key_for_keychain().unwrap();
    let mut w = Vault::new(f.clone());
    for bad in
        ["", "zz", &key[1..], &key[2..], &format!("{}00", *key), &key.replace(&key[..1], "x")]
    {
        assert!(matches!(w.unlock_with_key(bad), Err(VaultError::WrongPassword)));
    }
    assert!(w.is_locked());
    w.unlock_with_key(&key).unwrap();
    assert_eq!(w.connections().unwrap(), [conn("a")]);
    v.change_password("new").unwrap();
    let mut w = Vault::new(f);
    assert!(w.unlock("master").is_err());
    assert!(w.unlock_with_key(&key).is_err());
    w.unlock("new").unwrap();
    w.timeout = Some(Duration::ZERO);
    assert!(w.lock_if_idle());
    assert!(!w.lock_if_idle());
}

#[test]
fn failed_save_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("sub");
    let mut v = Vault::new(dir.join("v"));
    v.create("p", WEAK).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    fs::write(&dir, "in the way").unwrap();
    assert!(v.update(|c| add(c, "a")).is_err());
    assert!(v.connections().unwrap().is_empty());
}

#[test]
fn exports() {
    let list = [conn("a"), conn("b")];
    let e = export_encrypted(&list, "pw", WEAK).unwrap();
    assert_eq!(import(&e, Some("pw")).unwrap(), list);
    assert!(matches!(import(&e, Some("x")), Err(VaultError::WrongPassword)));
    assert!(matches!(import(&e, None), Err(VaultError::Locked)));
    let p = export_plain(&list);
    let text = String::from_utf8(p.clone()).unwrap();
    for s in ["t0p-s3cret", "phr4se", "jump-pw"] {
        assert!(!text.contains(s));
    }
    let back = import(&p, None).unwrap();
    assert_eq!(back[0].host, "example.test");
    assert!(back[0].password.is_empty());
    assert!(import(b"nonsense", None).is_err());
}

#[test]
fn secrets_are_not_printed() {
    let s = format!("{:?}", conn("a"));
    assert!(!s.contains("s3cret") && !s.contains("phr4se") && !s.contains("jump-pw"));
}

#[test]
fn hostile_parameters_are_refused() {
    let e = String::from_utf8(export_encrypted(&[], "p", WEAK).unwrap()).unwrap();
    let e = e.replace("\"memory\": 64", "\"memory\": 4294967295");
    assert!(matches!(import(e.as_bytes(), Some("p")), Err(VaultError::Format(_))));
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..Default::default() })]
    #[test]
    fn any_content_survives(name in ".*", pw in ".*", secret in ".*", port: u16) {
        let mut c = conn(&name);
        c.password = Secret::new(secret);
        c.port = port;
        let e = export_encrypted(std::slice::from_ref(&c), &pw, WEAK).unwrap();
        prop_assert_eq!(import(&e, Some(&pw)).unwrap(), vec![c]);
    }

    /// Changing any character of the file is noticed.
    #[test]
    fn tampering_is_detected(pos: prop::sample::Index, digit in 0u8..16) {
        let e = export_encrypted(&[conn("a")], "pw", WEAK).unwrap();
        let hexes: Vec<usize> = (0..e.len()).filter(|i| e[*i].is_ascii_hexdigit()).collect();
        let i = *pos.get(&hexes);
        let mut t = e.clone();
        t[i] = b"0123456789abcdef"[digit as usize];
        prop_assume!(t != e);
        prop_assert!(import(&t, Some("pw")).is_err());
    }
}

#[test]
fn changes_of_another_instance_are_not_lost() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("v");
    let mut a = Vault::new(f.clone());
    a.create("m", WEAK).unwrap();
    let mut b = Vault::new(f);
    b.unlock("m").unwrap();
    a.update(|c| add(c, "a")).unwrap().unwrap();
    assert!(matches!(b.update(|c| add(c, "b")), Err(VaultError::Changed)));
    assert!(matches!(b.change_password("x"), Err(VaultError::Changed)));
    b.lock();
    b.unlock("m").unwrap();
    b.update(|c| add(c, "b")).unwrap().unwrap();
    assert_eq!(b.connections().unwrap().len(), 2);
    // Removed on purpose: it must not come back.
    std::fs::remove_file(d.path().join("v")).unwrap();
    let clear = |c: &mut Vec<Connection>| {
        c.clear();
        Ok::<_, ()>(())
    };
    assert!(matches!(b.update(clear), Err(VaultError::Changed)));
    assert!(!d.path().join("v").exists());
}

/// Nothing is written when the change was refused.
#[test]
fn a_refused_change_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("v");
    let mut v = Vault::new(f.clone());
    v.create("m", WEAK).unwrap();
    v.update(|c| add(c, "a")).unwrap().unwrap();
    let before = std::fs::read(&f).unwrap();
    let refuse = |c: &mut Vec<Connection>| {
        c.clear();
        Err::<(), _>("no")
    };
    assert_eq!(v.update(refuse).unwrap(), Err("no"));
    assert_eq!(v.connections().unwrap().len(), 1);
    v.update(|_| Ok::<_, ()>(())).unwrap().unwrap();
    assert!(std::fs::read(&f).unwrap() == before);
}
