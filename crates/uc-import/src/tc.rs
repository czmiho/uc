use crate::{Imported, WrongMasterPassword, check_paths, ini::Ini, master};
use base64::{Engine, prelude::BASE64_STANDARD};
use uc_core::{config::HotDir, text::TextEncoding, viewer::parse_hex};
use uc_i18n::t;
use uc_vault::{Connection, Protocol, Secret};

/// `wcx_ftp.ini`. Without the master password, passwords protected by it are
/// left out, with a warning.
pub fn total_commander(
    data: &[u8],
    password: Option<&str>,
) -> Result<Imported, WrongMasterPassword> {
    let ini = Ini::parse(data);
    let mut out = Imported::default();
    let (mut opened, mut failed, mut left_out) = (0, Vec::new(), 0);
    // [connections] keeps the order; sections without an entry are leftovers
    // of deleted connections.
    let names: Vec<String> = match ini.section("connections") {
        Some(s) => s
            .values
            .iter()
            .filter(|(k, _)| k.parse::<u32>().is_ok())
            .map(|(_, v)| v.clone())
            .collect(),
        None => Vec::new(),
    };
    for full in names {
        let Some(s) = ini.section(&full) else {
            out.warnings.push(t!("import-w-settings", name = full.clone()));
            continue;
        };
        let (folder, name) = match full.rsplit_once(['\\', '/']) {
            Some((f, n)) => (f.replace('\\', "/"), n.to_string()),
            None => (String::new(), full.clone()),
        };
        let mut c = Connection { folder, name, protocol: Protocol::Ftp, ..Default::default() };
        let mut host = s.text("host");
        for (prefix, p) in [
            ("ftps://", Protocol::FtpsImplicit),
            ("ftpes://", Protocol::FtpsExplicit),
            ("sftp://", Protocol::Sftp),
            ("ftp://", Protocol::Ftp),
        ] {
            if let Some(h) = host.strip_prefix(prefix) {
                (c.protocol, host) = (p, h.to_string());
                break;
            }
        }
        if c.protocol == Protocol::Ftp
            && (s.flag("ssl") == Some(true) || s.flag("tls") == Some(true))
        {
            c.protocol = Protocol::FtpsExplicit;
        }
        // `[::1]:21`, `host:21`, `host/dir`
        if let Some((h, dir)) = host.clone().split_once('/') {
            host = h.into();
            c.remote_dir = format!("/{dir}");
        }
        if let Some((h, p)) = host.clone().rsplit_once(':')
            && let Ok(p) = p.parse()
            && (!h.contains(':') || h.ends_with(']'))
        {
            (host, c.port) = (h.into(), p);
        }
        c.host = host.trim_matches(['[', ']']).into();
        c.user = s.text("username");
        if s.flag("anonymous") == Some(true) && c.user.is_empty() {
            c.user = "anonymous".into();
        }
        if let Some(d) = s.get("directory").filter(|d| !d.is_empty()) {
            c.remote_dir = d.into();
        }
        c.local_dir = s.text("localdir");
        c.passive = s.flag("pasvmode").unwrap_or(false);
        // How to go through it is described elsewhere, in a way of its own.
        let around = |k: &str| k.contains("proxy") || k.contains("firewall");
        if s.values.iter().any(|(k, v)| around(&k.to_lowercase()) && !matches!(v.trim(), "" | "0"))
        {
            out.warnings.push(t!("import-w-proxy", name = c.name.clone()));
        }
        match s.get("password").unwrap_or_default() {
            "" => {}
            // `!2`, then salt, encrypted password and check value.
            p if p.starts_with('!') => match (password, p.strip_prefix("!2")) {
                (None, _) => left_out += 1,
                (Some(m), Some(data)) => {
                    let data = BASE64_STANDARD.decode(data).unwrap_or_default();
                    match master::decrypt_tc(m, &data) {
                        Some(p) => {
                            c.password = Secret::new(p);
                            opened += 1;
                        }
                        None => failed.push(c.name.clone()),
                    }
                }
                (Some(_), None) => {
                    out.warnings.push(t!("import-w-password", name = c.name.clone()));
                }
            },
            p => match decode_password(p) {
                Some(p) => c.password = Secret::new(p),
                None => out.warnings.push(t!("import-w-password", name = c.name.clone())),
            },
        }
        if c.host.is_empty() {
            out.warnings.push(t!("import-w-host", name = c.name.clone()));
            continue;
        }
        check_paths(&mut c, &mut out.warnings);
        out.connections.push(c);
    }
    // The file is only wrong in places if the master password fits elsewhere.
    if opened == 0 && !failed.is_empty() {
        return Err(WrongMasterPassword);
    }
    out.warnings.extend(failed.iter().map(|n| t!("import-w-damaged", name = n.to_string())));
    if left_out > 0 {
        out.warnings.push(t!("import-w-protected", program = "Total Commander", count = left_out));
    }
    Ok(out)
}

/// Total Commander's obfuscation: Delphi's random generator with fixed seeds.
struct Random(u32);
impl Random {
    fn next(&mut self, max: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0x0808_8405).wrapping_add(1);
        ((self.0 as u64 * max as u64) >> 32) as u32
    }
}

fn swaps(len: usize) -> Vec<(usize, usize)> {
    let mut r = Random(12345);
    (0..256).map(|_| (r.next(len as u32) as usize, r.next(len as u32) as usize)).collect()
}

fn decode_password(hex: &str) -> Option<String> {
    let mut b = parse_hex(hex)?;
    // The last four bytes are a checksum.
    let len = b.len().checked_sub(4).filter(|n| *n > 0)?;
    b.truncate(len);
    let mut r = Random(849_521);
    b.iter_mut().for_each(|b| *b = b.rotate_left(r.next(8)));
    swaps(len).into_iter().for_each(|(x, y)| b.swap(x, y));
    r = Random(42_340);
    b.iter_mut().for_each(|b| *b ^= r.next(256) as u8);
    r = Random(54_321);
    b.iter_mut().for_each(|b| *b = b.wrapping_sub(r.next(256) as u8));
    // How the checksum is made is not known, so damage shows only here.
    if b.iter().any(|b| *b < b' ') {
        return None;
    }
    Some(TextEncoding::detect(&b).decode(&b))
}

/// `[DirMenu]` of `wincmd.ini`. Submenus become `Menu/Entry`.
pub fn hotlist(data: &[u8]) -> (Vec<HotDir>, Vec<String>) {
    let ini = Ini::parse(data);
    let (mut out, mut warnings) = (Vec::new(), Vec::new());
    let Some(s) = ini.section("DirMenu") else { return (out, warnings) };
    if let Some(f) = s.get("RedirectSection") {
        warnings.push(t!("import-w-list", file = f.to_string()));
    }
    let mut menus: Vec<String> = Vec::new();
    for i in 1.. {
        let Some(title) = s.get(&format!("menu{i}")) else { break };
        let title = title.replace("&&", "\0").replace('&', "").replace('\0', "&");
        match title.as_str() {
            "-" => continue,
            "--" => {
                menus.pop();
                continue;
            }
            t if t.starts_with('-') => {
                menus.push(t[1..].replace('/', "-"));
                continue;
            }
            _ => {}
        }
        let cmd = s.text(&format!("cmd{i}"));
        let path = match cmd.get(..3) {
            Some(p) if p.eq_ignore_ascii_case("cd ") => cmd[3..].trim().trim_matches('"'),
            _ => {
                warnings.push(t!("import-w-not-dir", name = title.to_string()));
                continue;
            }
        };
        if crate::windows_path(path) {
            warnings.push(t!(
                "import-w-windows-path",
                name = title.to_string(),
                path = path.to_string()
            ));
        }
        let mut name = menus.clone();
        name.push(title.replace('/', "-"));
        out.push(HotDir { name: name.join("/"), path: path.into(), server: None });
    }
    (out, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inverse of `decode_password`, written from its description.
    fn encode(p: &[u8]) -> String {
        let mut b = p.to_vec();
        let mut r = Random(54_321);
        b.iter_mut().for_each(|b| *b = b.wrapping_add(r.next(256) as u8));
        r = Random(42_340);
        b.iter_mut().for_each(|b| *b ^= r.next(256) as u8);
        swaps(b.len()).into_iter().rev().for_each(|(x, y)| b.swap(x, y));
        r = Random(849_521);
        b.iter_mut().for_each(|b| *b = b.rotate_right(r.next(8)));
        b.extend([0; 4]);
        b.iter().map(|b| format!("{b:02X}")).collect()
    }

    #[test]
    fn connections() {
        let data = format!(
            "[General]\r\nx=1\r\n[connections]\r\n1=Web\r\n2=Práce\\Záloha\r\n3=tls\r\n4=gone\r\n5=master\r\ndefault=Web\r\n\
             [Web]\r\nhost=ftp.example.test:2121\r\nusername=joe\r\npassword={}\r\ndirectory=/www\r\nlocaldir=C:\\web\r\npasvmode=1\r\n\
             [Práce\\Záloha]\r\nhost=ftps://b.test\r\npasvmode=0\r\n[tls]\r\nhost=[::1]:21\r\nssl=1\r\n\
             [master]\r\nhost=m\r\npassword=!abc\r\n[old]\r\nhost=deleted\r\n",
            encode(b"P@ss w0rd")
        );
        for enc in [TextEncoding::Utf8, TextEncoding::Windows1250] {
            let i = total_commander(&enc.encode(&data).unwrap(), None).unwrap();
            let c = &i.connections;
            assert_eq!(c.len(), 4);
            assert_eq!(
                (c[0].host.as_str(), c[0].port, c[0].passive),
                ("ftp.example.test", 2121, true)
            );
            assert_eq!(c[0].password.expose(), "P@ss w0rd");
            assert_eq!(c[0].remote_dir, "/www");
            assert_eq!((c[1].folder.as_str(), c[1].name.as_str()), ("Práce", "Záloha"));
            assert_eq!((c[1].protocol, c[1].passive), (Protocol::FtpsImplicit, false));
            assert_eq!(
                (c[2].host.as_str(), c[2].port, c[2].protocol),
                ("::1", 21, Protocol::FtpsExplicit)
            );
            assert!(c[3].password.is_empty());
            assert_eq!(i.warnings.len(), 2, "{:?}", i.warnings);
        }
    }

    #[test]
    fn master_password() {
        // Made by EncryptPassword of tccrypt 1.1, the program in which
        // Christian Ghisler published the format.
        let (a, b) = (
            "!2AQgPFh0kKzI5QEdOVVxjanF4f4aNlJuiqbC3vsXM09qRBWFXWvxHnPl0asVURRt9eb07Io7s2g==",
            "!2CRAXHiUsMzpBSE9WXWRrcnmAh46VnKOqsbi/xs3U2+Lu8pKlThCEjCGZ+ejHhYtS2OJdfXygSRYSS3/RQPvYCmEucl+JygYBBKegxSZVPs7L6zVXODn1",
        );
        let file = |a: &str, b: &str| {
            format!(
                "[connections]\n1=a\n2=b\n3=c\n[a]\nhost=a\npassword={a}\n[b]\nhost=b\npassword={b}\n\
                 [c]\nhost=c\npassword={}\n",
                encode(b"plain")
            )
        };
        let read = |f: &str, p| total_commander(f.as_bytes(), p);
        let all = |i: &Imported| -> Vec<String> {
            i.connections.iter().map(|c| c.password.expose().to_string()).collect()
        };
        let good = file(a, b);
        let i = read(&good, Some("Hlavní heslo")).unwrap();
        assert_eq!(
            all(&i),
            ["tajné č. 1", "a-much-longer-password-of-more-than-32-bytes", "plain"]
        );
        assert!(i.warnings.is_empty(), "{:?}", i.warnings);

        assert_eq!(read(&good, Some("hlavní heslo")), Err(WrongMasterPassword));
        let i = read(&good, None).unwrap();
        assert_eq!((all(&i), i.warnings.len()), (vec!["".into(), "".into(), "plain".into()], 1));

        // One damaged entry does not spoil the others.
        let i = read(&file(a, &b.replace("CRAX", "CRAY")), Some("Hlavní heslo")).unwrap();
        assert_eq!(
            (all(&i)[0].as_str(), all(&i)[1].as_str(), i.warnings.len()),
            ("tajné č. 1", "", 1)
        );
        // Nothing is protected: a password in the form does no harm.
        assert!(read(&file("", ""), Some("x")).unwrap().warnings.is_empty());
    }

    #[test]
    fn menu() {
        let (h, w) = hotlist(
            b"[DirMenu]\nmenu1=&Home\ncmd1=cd /home/me\nmenu2=-Work\nmenu3=A && B\ncmd3=cd \"/w/a b\"\n\
              menu4=--\nmenu5=-\nmenu6=Calc\ncmd6=calc.exe\nmenu7=End\ncmd7=cd /end\n",
        );
        let l: Vec<_> = h.iter().map(|h| (h.name.as_str(), h.path.as_str())).collect();
        assert_eq!(l, [("Home", "/home/me"), ("Work/A & B", "/w/a b"), ("End", "/end")]);
        assert_eq!(w.len(), 1);
    }

    proptest::proptest! {
        #[test]
        fn password_round_trip(p in "[ -~]{1,40}") {
            proptest::prop_assert_eq!(decode_password(&encode(p.as_bytes())), Some(p));
        }
        #[test]
        fn garbage_does_not_panic(d in proptest::collection::vec(0u8.., 0..300)) {
            let _ = total_commander(&d, Some("x"));
            hotlist(&d);
        }
    }
}
