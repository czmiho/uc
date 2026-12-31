use crate::{
    Imported, WrongMasterPassword, check_paths,
    ini::{Ini, Section},
    master,
};
use uc_core::{text::TextEncoding, viewer::parse_hex};
use uc_i18n::t;
use uc_vault::{Connection, Jump, Protocol, Proxy, ProxyKind, Secret};

/// `WinSCP.ini`, or a `.reg` export of its registry key. Without the master
/// password, passwords protected by it are left out, with a warning.
pub fn winscp(data: &[u8], password: Option<&str>) -> Result<Imported, WrongMasterPassword> {
    let text = TextEncoding::detect(data).decode(data);
    let ini = if text.trim_start_matches('\u{feff}').trim_start().starts_with("Windows Registry")
        || text.trim_start_matches('\u{feff}').starts_with("REGEDIT4")
    {
        from_reg(&text)
    } else {
        Ini::parse(data)
    };
    let mut out = Imported::default();
    let security = ini
        .0
        .iter()
        .find(|s| s.name.ends_with("Security") && s.flag("UseMasterPassword") == Some(true));
    if let (Some(s), Some(p)) = (security, password)
        && let Some(v) = s.get("MasterPasswordVerifier").and_then(parse_hex)
        && !master::is_right(p, &v)
    {
        return Err(WrongMasterPassword);
    }
    let mut count = Protected::default();
    for s in &ini.0 {
        let Some(raw) = s.name.strip_prefix(r"Sessions\") else { continue };
        let full = unescape(raw);
        if full == "Default Settings" {
            continue;
        }
        if let Some(c) = session(s, &full, password, &mut count, &mut out.warnings) {
            out.connections.push(c);
        }
    }
    // An export of the sessions alone has no check value.
    if security.is_none() && count.opened == 0 && count.failed > 0 {
        return Err(WrongMasterPassword);
    }
    if count.left_out > 0 {
        let n = count.left_out;
        out.warnings.push(t!("import-w-protected", program = "WinSCP", count = n));
    }
    Ok(out)
}

/// Passwords that need the master password.
#[derive(Default)]
struct Protected {
    left_out: usize,
    opened: usize,
    failed: usize,
}

fn session(
    s: &Section,
    full: &str,
    master: Option<&str>,
    count: &mut Protected,
    warnings: &mut Vec<String>,
) -> Option<Connection> {
    let (folder, name) = full.rsplit_once('/').unwrap_or(("", full));
    let text = |k: &str| unescape(s.get(k).unwrap_or_default());
    let host = text("HostName");
    if host.is_empty() {
        // A workspace or an empty folder.
        return None;
    }
    let ftp = match s.number("Ftps").unwrap_or(0) {
        0 => Protocol::Ftp,
        1 => Protocol::FtpsImplicit,
        _ => Protocol::FtpsExplicit,
    };
    let protocol = match s.number("FSProtocol") {
        Some(0) => Protocol::Scp,
        None | Some(1 | 2) => Protocol::Sftp,
        Some(5) => ftp,
        Some(6) if ftp == Protocol::Ftp => Protocol::WebDavHttp,
        Some(6) => Protocol::WebDav,
        Some(7) if ftp == Protocol::Ftp => Protocol::S3Http,
        Some(7) => Protocol::S3,
        Some(_) => {
            warnings.push(t!("import-w-protocol", name = name.to_string()));
            return None;
        }
    };
    let user = text("UserName");
    let mut c = Connection {
        folder: folder.into(),
        name: name.into(),
        protocol,
        port: s.number("PortNumber").and_then(|p| p.try_into().ok()).unwrap_or(0),
        key_file: text("PublicKeyFile"),
        use_agent: s.flag("TryAgent").unwrap_or(true),
        remote_dir: text("RemoteDirectory"),
        local_dir: text("LocalDirectory"),
        passive: s.flag("FtpPasvMode").unwrap_or(true),
        ..Default::default()
    };
    let mut secret = |key: &str, user: &str, host: &str| -> Secret {
        let p = s.get(key).unwrap_or_default();
        if p.is_empty() {
            return Secret::default();
        }
        let plain = match (protected(p), master) {
            (Some(_), None) => {
                count.left_out += 1;
                return Secret::default();
            }
            (Some(data), Some(m)) => {
                let plain = master::decrypt_winscp(m, &data);
                *if plain.is_some() { &mut count.opened } else { &mut count.failed } += 1;
                plain
            }
            (None, _) => decode_password(p, &format!("{user}{host}")),
        };
        plain.map(Secret::new).unwrap_or_else(|| {
            warnings.push(t!("import-w-password", name = name.to_string()));
            Secret::default()
        })
    };
    c.password = secret("Password", &user, &host);
    if s.flag("Tunnel") == Some(true) {
        let (h, u) = (text("TunnelHostName"), text("TunnelUserName"));
        c.jump = Some(Jump {
            password: secret("TunnelPassword", &u, &h),
            port: s.number("TunnelPortNumber").and_then(|p| p.try_into().ok()).unwrap_or(22),
            key_file: text("TunnelPublicKeyFile"),
            host: h,
            user: u,
        });
    }
    let method = s.get("ProxyMethod").unwrap_or_default().to_ascii_lowercase();
    let kind = match method.as_str() {
        "2" | "socks5" => Some(ProxyKind::Socks5),
        "3" | "http" => Some(ProxyKind::Http),
        _ => None,
    };
    if let Some(kind) = kind {
        let user = text("ProxyUsername");
        // Its own defaults are not written down.
        let host = Some(text("ProxyHost")).filter(|h| !h.is_empty()).unwrap_or("proxy".into());
        let password = match text("ProxyPassword") {
            p if p.is_empty() => secret("ProxyPasswordEnc", &user, &host),
            p => Secret::new(p),
        };
        let port = s.number("ProxyPort").and_then(|p| p.try_into().ok()).unwrap_or(80);
        c.proxy = Some(Proxy { kind, host, port, user, password });
    }
    if kind.is_none() && !matches!(method.as_str(), "" | "0" | "none") {
        warnings.push(t!("import-w-proxy", name = name.to_string()));
    }
    (c.host, c.user) = (host, user);
    if c.protocol.is_webdav() {
        // There it is the way to the files, not just where to begin.
        c.location = std::mem::take(&mut c.remote_dir).trim_matches('/').into();
    } else if c.protocol.is_s3() {
        let dir = std::mem::take(&mut c.remote_dir);
        let (bucket, dir) = dir.trim_matches('/').split_once('/').unwrap_or((&dir, ""));
        c.location = bucket.trim_matches('/').into();
        if !dir.is_empty() {
            c.remote_dir = format!("/{dir}");
        }
        c.region = text("S3DefaultRegion");
        c.bucket_in_host = s.number("S3UrlStyle").unwrap_or(0) == 0;
    }
    check_paths(&mut c, warnings);
    Some(c)
}

/// `%20` escapes over UTF-8, with an optional escaped byte order mark.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let hex = b
            .get(i + 1..i + 3)
            .filter(|_| b[i] == b'%')
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(h) => {
                out.push(h);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    TextEncoding::detect(&out).decode(&out).trim_start_matches('\u{feff}').into()
}

const MAGIC: u8 = 0xa3;
const FLAG: u8 = 0xff;
/// Kinds of an entry that starts with `FLAG`.
const SHORT: u8 = 0;
const MASTER: u8 = 1;
const LONG: u8 = 2;

/// The encrypted bytes, if the master password is needed for this entry.
fn protected(hex: &str) -> Option<Vec<u8>> {
    let mut b = parse_hex(hex)?;
    b.starts_with(&[!(FLAG ^ MAGIC), !(MASTER ^ MAGIC)]).then(|| b.split_off(2))
}

/// WinSCP hides passwords by XOR with a constant and random padding. The
/// result starts with user and host, which proves that it was read correctly.
fn decode_password(hex: &str, key: &str) -> Option<String> {
    let bytes = parse_hex(hex)?;
    let mut it = bytes.iter().map(|b| !(b ^ MAGIC));
    let first = it.next()?;
    let len = if first == FLAG {
        match it.next()? {
            SHORT => it.next()? as usize,
            LONG => (it.next()? as usize) << 8 | it.next()? as usize,
            _ => return None,
        }
    } else {
        first as usize
    };
    let skip = it.next()? as usize;
    let plain: Vec<u8> = it.skip(skip).take(len).collect();
    if plain.len() != len {
        return None;
    }
    let plain = TextEncoding::detect(&plain).decode(&plain);
    if first == FLAG { plain.strip_prefix(key).map(Into::into) } else { Some(plain) }
}

/// Turn a registry export into the sections of the INI file.
fn from_reg(text: &str) -> Ini {
    let mut out: Vec<Section> = Vec::new();
    for l in text.lines().map(str::trim) {
        if let Some(k) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = k.split_once(r"\WinSCP 2\").map_or("", |(_, n)| n);
            out.push(Section { name: name.into(), values: Vec::new() });
            continue;
        }
        let (Some(s), Some((k, v))) = (out.last_mut(), l.split_once('=')) else { continue };
        let value = if let Some(h) = v.strip_prefix("dword:") {
            u32::from_str_radix(h, 16).unwrap_or(0).to_string()
        } else {
            v.trim_matches('"').replace("\\\"", "\"").replace(r"\\", r"\")
        };
        s.values.push((k.trim_matches('"').into(), value));
    }
    Ini(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(p: &str, key: &str, pad: usize) -> String {
        let full = format!("{key}{p}");
        let mut b = match full.len() {
            n @ ..256 => vec![FLAG, SHORT, n as u8, pad as u8],
            n => vec![FLAG, LONG, (n >> 8) as u8, n as u8, pad as u8],
        };
        b.extend(std::iter::repeat_n(0x55, pad));
        b.extend(full.bytes());
        b.extend([1, 2, 3]);
        b.iter().map(|b| format!("{:02X}", !b ^ MAGIC)).collect()
    }

    #[test]
    fn ini_file() {
        let data = format!(
            "[Configuration\\Interface]\nx=1\n[Sessions\\Default%20Settings]\nHostName=x\n\
             [Sessions\\My%20Work/Web%20%C4%8D]\nHostName=web.test\nPortNumber=2222\nUserName=joe\nFSProtocol=2\n\
             Password={}\nPublicKeyFile=C:%5Ckeys%5Cid.ppk\nRemoteDirectory=/var/www\nTunnel=1\n\
             TunnelHostName=jump.test\nTunnelUserName=j\n\
             ProxyMethod=3\nProxyHost=proxy.test\nProxyUsername=p\nProxyPasswordEnc={}\n\
             [Sessions\\ftp]\nHostName=f.test\nFSProtocol=5\nFtps=3\nFtpPasvMode=0\nPassword=0123\n\
             [Sessions\\dav]\nHostName=d\nFSProtocol=6\nFtps=1\nPortNumber=443\nRemoteDirectory=/remote.php/dav\n\
             [Sessions\\s3]\nHostName=s\nFSProtocol=7\nS3UrlStyle=1\nS3DefaultRegion=x\nRemoteDirectory=/b/a/c\n\
             ProxyMethod=1\n[Sessions\\new]\nHostName=d\nFSProtocol=99\n[Sessions\\empty/]\n",
            encode("heslo č", "joeweb.test", 7),
            encode("pp", "pproxy.test", 3)
        );
        let i = winscp(data.as_bytes(), None).unwrap();
        let c = &i.connections;
        assert_eq!(c.len(), 4);
        assert_eq!(c[2].url(), "davs://d/remote.php/dav");
        assert_eq!((c[3].url().as_str(), c[3].remote_dir.as_str()), ("s3+http://s/b", "/a/c"));
        assert_eq!((c[3].region.as_str(), c[3].bucket_in_host), ("x", false));
        assert_eq!((c[0].folder.as_str(), c[0].name.as_str()), ("My Work", "Web č"));
        assert_eq!(c[0].password.expose(), "heslo č");
        assert_eq!((c[0].protocol, c[0].port), (Protocol::Sftp, 2222));
        let j = c[0].jump.as_ref().unwrap();
        assert_eq!((j.host.as_str(), j.port, j.user.as_str()), ("jump.test", 22, "j"));
        let p = c[0].proxy.as_ref().unwrap();
        assert_eq!((p.kind, p.host.as_str(), p.port), (ProxyKind::Http, "proxy.test", 80));
        assert_eq!((p.user.as_str(), p.password.expose()), ("p", "pp"));
        assert_eq!(c[1].proxy, None);
        assert_eq!((c[1].protocol, c[1].passive), (Protocol::FtpsExplicit, false));
        // .ppk, SOCKS4, unreadable password, unsupported protocol, and a Windows path
        // where that is a foreign one.
        let want = if cfg!(windows) { 4 } else { 5 };
        assert_eq!(i.warnings.len(), want, "{:?}", i.warnings);
    }

    #[test]
    fn registry_export() {
        let t = format!(
            "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\Software\\Martin Prikryl\\WinSCP 2\\Sessions\\a%20b]\r\n\
             \"HostName\"=\"h.test\"\r\n\"PortNumber\"=dword:00000016\r\n\"UserName\"=\"u\"\r\n\"FSProtocol\"=dword:00000000\r\n\"Password\"=\"{}\"\r\n",
            encode("x", "uh.test", 0)
        );
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(TextEncoding::Utf16Le.encode(&t).unwrap());
        for d in [t.as_bytes(), &utf16] {
            let c = &winscp(d, None).unwrap().connections[0];
            assert_eq!((c.name.as_str(), c.port, c.protocol), ("a b", 22, Protocol::Scp));
            assert_eq!(c.password.expose(), "x");
        }
    }

    #[test]
    fn master_password() {
        // Made by a separate program that follows the source code of WinSCP.
        let data = format!(
            "[Configuration\\Security]\nUseMasterPassword=1\nMasterPasswordVerifier=101112131415161718191A1B1C1D1E1F6465666768696A6B6C6D6E6F707172732D042E0D64F123AF5E0D\n\
             [Sessions\\a]\nHostName=h\nUserName=u\nPassword=A35D0102030405060708090A0B0C0D0E0F10229EA74617123E759D41684CC3F9AF4BC57AD1D94575528ECC421A\n\
             Tunnel=1\nTunnelHostName=j\nTunnelPassword=A35D02030405060708090A0B0C0D0E0F1011A76B68B23AA986C56F31726BA1E0FF13283D0AD28429B3B468583D6AE3B87F787D7B965CBD12CF6ED617EBB1504B0C42198CD51E1D4545F1CF8CB23CA4\n\
             [Sessions\\old]\nHostName=h\nUserName=u\nPassword={}\n",
            encode("from before", "uh", 3)
        );
        let read = |p| winscp(data.as_bytes(), p);
        let i = read(Some("Hlavní heslo")).unwrap();
        assert_eq!(i.connections[0].password.expose(), "tajné č. 1");
        assert_eq!(i.connections[0].jump.as_ref().unwrap().password.expose(), "x".repeat(40));
        assert_eq!(i.connections[1].password.expose(), "from before");
        assert!(i.warnings.is_empty(), "{:?}", i.warnings);

        assert_eq!(read(Some("hlavní heslo")), Err(WrongMasterPassword));

        // Only the sessions were exported.
        let part = &data[data.find("[Sessions").unwrap()..];
        let i = winscp(part.as_bytes(), Some("Hlavní heslo")).unwrap();
        assert_eq!(i.connections[0].password.expose(), "tajné č. 1");
        assert_eq!(winscp(part.as_bytes(), Some("x")), Err(WrongMasterPassword));

        let i = read(None).unwrap();
        assert!(i.connections[0].password.is_empty());
        assert_eq!(i.connections[1].password.expose(), "from before");
        assert_eq!(i.warnings.len(), 1);
    }

    proptest::proptest! {
        #[test]
        fn password_round_trip(p in "[^\0]{0,200}", pad in 0usize..50) {
            proptest::prop_assert_eq!(decode_password(&encode(&p, "userhost", pad), "userhost"), Some(p));
        }
        #[test]
        fn garbage_does_not_panic(d in proptest::collection::vec(0u8.., 0..300)) {
            let _ = winscp(&d, Some("x"));
        }
    }
}
