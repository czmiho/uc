//! OpenSSH `known_hosts`, including hashed names, wildcards and `@revoked`.

use crate::ssh_config::matches;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::hmac;
use std::{fs, io::Write, path::Path};

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Known,
    Unknown,
    /// Another key is on record: maybe a new server, maybe an attacker.
    Changed {
        line: usize,
    },
    Revoked {
        line: usize,
    },
}

/// How the host is written in the file.
fn label(host: &str, port: u16) -> String {
    if port == 22 { host.into() } else { format!("[{host}]:{port}") }
}

fn names_match(field: &str, label: &str) -> bool {
    match field.strip_prefix("|1|").and_then(|r| r.split_once('|')) {
        Some((salt, hash)) => {
            let (Ok(salt), Ok(hash)) = (STANDARD.decode(salt), STANDARD.decode(hash)) else {
                return false;
            };
            let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt);
            hmac::verify(&key, label.as_bytes(), &hash).is_ok()
        }
        None => matches(field.split(','), label),
    }
}

struct Entry<'a> {
    line: usize,
    marker: Option<&'a str>,
    kind: &'a str,
    key: &'a str,
}

fn entries<'a>(text: &'a str, label: &str) -> Vec<Entry<'a>> {
    text.lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let mut w = l.split_whitespace().peekable();
            let marker = w.next_if(|w| w.starts_with('@'));
            let names = w.next().filter(|n| !n.starts_with('#'))?;
            let e = Entry { line: i + 1, marker, kind: w.next()?, key: w.next()? };
            names_match(names, label).then_some(e)
        })
        .collect()
}

/// `kind` and `key` as in the file: `ssh-ed25519 AAAA…`.
pub fn check(file: &Path, host: &str, port: u16, key: &str) -> std::io::Result<Verdict> {
    let text = match fs::read(file) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        // Treating an unreadable file as empty would hide a changed key.
        Err(e) => return Err(e),
    };
    let all = entries(&text, &label(host, port));
    if let Some(e) = all.iter().find(|e| e.marker == Some("@revoked") && e.key == key) {
        return Ok(Verdict::Revoked { line: e.line });
    }
    let mut plain = all.iter().filter(|e| e.marker.is_none());
    Ok(match plain.clone().find(|e| e.key == key).or_else(|| plain.next()) {
        Some(e) if e.key == key => Verdict::Known,
        Some(e) => Verdict::Changed { line: e.line },
        None => Verdict::Unknown,
    })
}

/// Key types on record, to ask the server for the one we can check.
pub fn kinds(file: &Path, host: &str, port: u16) -> Vec<String> {
    let text = String::from_utf8_lossy(&fs::read(file).unwrap_or_default()).into_owned();
    entries(&text, &label(host, port))
        .iter()
        .filter(|e| e.marker.is_none())
        .map(|e| e.kind.to_string())
        .collect()
}

pub fn learn(file: &Path, host: &str, port: u16, kind: &str, key: &str) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        fs::create_dir_all(d)?;
    }
    let old = fs::read(file).unwrap_or_default();
    let nl = if old.is_empty() || old.ends_with(b"\n") { "" } else { "\n" };
    let mut f = fs::OpenOptions::new().append(true).create(true).open(file)?;
    f.write_all(format!("{nl}{} {kind} {key}\n", label(host, port)).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("sub/known_hosts");
        let c = |h: &str, p, k: &str| check(&f, h, p, k).unwrap();
        assert_eq!(c("a", 22, "K1"), Verdict::Unknown);
        learn(&f, "a", 22, "ssh-ed25519", "K1").unwrap();
        learn(&f, "a", 2222, "ssh-rsa", "K2").unwrap();
        assert_eq!(c("a", 22, "K1"), Verdict::Known);
        assert_eq!(c("a", 2222, "K1"), Verdict::Changed { line: 2 });
        assert_eq!(c("b", 22, "K1"), Verdict::Unknown);
        assert_eq!(kinds(&f, "a", 2222), ["ssh-rsa"]);
        fs::write(
            &f,
            "# a ssh-ed25519 K0\n\n*.test,!bad.test\tssh-ed25519  K3 comment\n@revoked * ssh-ed25519 K9\n@cert-authority * ssh-rsa CA",
        )
        .unwrap();
        assert_eq!(c("x.test", 22, "K3"), Verdict::Known);
        assert_eq!(c("bad.test", 22, "K3"), Verdict::Unknown);
        assert_eq!(c("x.test", 22, "K9"), Verdict::Revoked { line: 4 });
        // No newline at the end of the file.
        learn(&f, "n", 22, "ssh-rsa", "K5").unwrap();
        assert_eq!(c("n", 22, "K5"), Verdict::Known);
    }

    #[test]
    fn hashed_names() {
        let salt = [7u8; 20];
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt);
        let h = STANDARD.encode(hmac::sign(&key, b"[h.test]:2200"));
        let field = format!("|1|{}|{h}", STANDARD.encode(salt));
        assert!(names_match(&field, "[h.test]:2200"));
        assert!(!names_match(&field, "h.test"));
        // Made by `ssh-keygen -H` for the name `example.test`.
        assert!(names_match(HASHED, "example.test"));
    }
    const HASHED: &str = "|1|p6T1TtfZ5PmVedQcnq6N56qCxTg=|tSn+FkCV21k7IFQfZOiGhzVYeso=";
}
