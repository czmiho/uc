use serde::{Deserialize, Serialize};
use std::fmt;
use zeroize::Zeroizing;

/// Wiped from memory when dropped and never printed.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(Zeroizing::new(s.into()))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_empty() { "Secret(empty)" } else { "Secret(***)" })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    #[default]
    Sftp,
    Scp,
    Ftp,
    /// Starts plain and switches to TLS.
    FtpsExplicit,
    FtpsImplicit,
    S3,
    S3Http,
    WebDav,
    WebDavHttp,
    GoogleDrive,
    OneDrive,
}

impl Protocol {
    pub const ALL: [Self; 11] = [
        Self::Sftp,
        Self::Scp,
        Self::Ftp,
        Self::FtpsExplicit,
        Self::FtpsImplicit,
        Self::S3,
        Self::S3Http,
        Self::WebDav,
        Self::WebDavHttp,
        Self::GoogleDrive,
        Self::OneDrive,
    ];
    pub fn default_port(self) -> u16 {
        match self {
            Self::Sftp | Self::Scp => 22,
            Self::Ftp | Self::FtpsExplicit => 21,
            Self::FtpsImplicit => 990,
            Self::S3 | Self::WebDav | Self::GoogleDrive | Self::OneDrive => 443,
            Self::S3Http | Self::WebDavHttp => 80,
        }
    }
    pub fn is_ssh(self) -> bool {
        matches!(self, Self::Sftp | Self::Scp)
    }
    /// With certificates.
    pub fn is_tls(self) -> bool {
        matches!(self, Self::FtpsExplicit | Self::FtpsImplicit | Self::S3 | Self::WebDav)
    }
    pub fn is_ftp(self) -> bool {
        matches!(self, Self::Ftp | Self::FtpsExplicit | Self::FtpsImplicit)
    }
    pub fn is_s3(self) -> bool {
        matches!(self, Self::S3 | Self::S3Http)
    }
    pub fn is_webdav(self) -> bool {
        matches!(self, Self::WebDav | Self::WebDavHttp)
    }
    /// Has no server to fill in; the user signs in with a browser.
    pub fn is_cloud(self) -> bool {
        matches!(self, Self::GoogleDrive | Self::OneDrive)
    }
    pub fn name(self) -> &'static str {
        [
            "SFTP",
            "SCP",
            "FTP",
            "FTPS (explicit TLS)",
            "FTPS (implicit TLS)",
            "S3",
            "S3 (HTTP)",
            "WebDAV",
            "WebDAV (HTTP)",
            "Google Drive",
            "OneDrive",
        ][self as usize]
    }
    pub fn scheme(self) -> &'static str {
        [
            "sftp", "scp", "ftp", "ftpes", "ftps", "s3", "s3+http", "davs", "dav", "gdrive",
            "onedrive",
        ][self as usize]
    }
}

/// SSH server in front of the target (ProxyJump).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Jump {
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(skip_serializing_if = "Secret::is_empty")]
    pub password: Secret,
    pub key_file: String,
}

impl Jump {
    /// `user@host:port` as `ssh -J` takes it.
    pub fn address(&self) -> String {
        let user = if self.user.is_empty() { String::new() } else { format!("{}@", self.user) };
        let port = if self.port == 0 { String::new() } else { format!(":{}", self.port) };
        // The port has to be told from the last part of an IPv6 address.
        let host =
            if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        format!("{user}{host}{port}")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyKind {
    #[default]
    Socks5,
    /// With `CONNECT`.
    Http,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Proxy {
    pub kind: ProxyKind,
    pub host: String,
    /// 0: the usual one.
    pub port: u16,
    pub user: String,
    #[serde(skip_serializing_if = "Secret::is_empty")]
    pub password: Secret,
}

impl Proxy {
    pub fn port(&self) -> u16 {
        match (self.port, self.kind) {
            (0, ProxyKind::Socks5) => 1080,
            (0, ProxyKind::Http) => 8080,
            (p, _) => p,
        }
    }
    /// `host:port`
    pub fn address(&self) -> String {
        Jump { host: self.host.clone(), port: self.port, ..Default::default() }.address()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    /// `Work/Servers`; empty for the top level.
    pub folder: String,
    pub name: String,
    pub protocol: Protocol,
    pub host: String,
    /// 0: default of the protocol.
    pub port: u16,
    pub user: String,
    #[serde(skip_serializing_if = "Secret::is_empty")]
    pub password: Secret,
    pub key_file: String,
    #[serde(skip_serializing_if = "Secret::is_empty")]
    pub passphrase: Secret,
    pub use_agent: bool,
    pub remote_dir: String,
    pub local_dir: String,
    /// FTP: passive mode.
    pub passive: bool,
    /// FTP: convert line ends of text files.
    pub ascii: bool,
    pub jump: Option<Jump>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<Proxy>,
    /// TLS: a PEM file with the certificate of the user and its key.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub certificate: String,
    /// S3: the bucket, empty for all of them. WebDAV: path on the server.
    /// OneDrive: the directory (tenant) of an organization, empty for any.
    pub location: String,
    /// S3 only.
    pub region: String,
    /// S3: `bucket.host/key` instead of `host/bucket/key`.
    pub bucket_in_host: bool,
    /// Clouds: the application that the user has registered for this program.
    pub client_id: String,
    #[serde(skip_serializing_if = "Secret::is_empty")]
    pub client_secret: Secret,
    /// What the user got by signing in. With it no password is needed.
    #[serde(skip_serializing_if = "Secret::is_empty")]
    pub token: Secret,
    /// Bytes per second, 0 is unlimited.
    pub speed_limit: u64,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            folder: String::new(),
            name: String::new(),
            protocol: Protocol::Sftp,
            host: String::new(),
            port: 0,
            user: String::new(),
            password: Secret::default(),
            key_file: String::new(),
            passphrase: Secret::default(),
            use_agent: true,
            remote_dir: String::new(),
            local_dir: String::new(),
            passive: true,
            ascii: false,
            jump: None,
            proxy: None,
            certificate: String::new(),
            location: String::new(),
            region: String::new(),
            bucket_in_host: false,
            client_id: String::new(),
            client_secret: Secret::default(),
            token: Secret::default(),
            speed_limit: 0,
        }
    }
}

impl Connection {
    pub fn port(&self) -> u16 {
        if self.port == 0 { self.protocol.default_port() } else { self.port }
    }
    /// Folder and name; unique within a vault.
    pub fn key(&self) -> (String, String) {
        (self.folder.clone(), self.name.clone())
    }
    pub fn url(&self) -> String {
        self.url_of(&self.user)
    }
    /// To show. The user of S3 is a long key that says nothing.
    pub fn label(&self) -> String {
        self.url_of(if self.protocol.is_s3() { "" } else { &self.user })
    }
    fn url_of(&self, user: &str) -> String {
        if self.protocol.is_cloud() {
            return format!("{}://{user}", self.protocol.scheme());
        }
        let user = if user.is_empty() { String::new() } else { format!("{user}@") };
        let port = if self.port() == self.protocol.default_port() {
            String::new()
        } else {
            format!(":{}", self.port())
        };
        let host =
            if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        // It decides what is seen there, unlike a directory to start in.
        let path = match self.location.trim_matches('/') {
            l if l.is_empty() || !(self.protocol.is_s3() || self.protocol.is_webdav()) => {
                String::new()
            }
            l => format!("/{l}"),
        };
        format!("{}://{user}{host}{port}{path}", self.protocol.scheme())
    }
    /// What people paste for a server: `web.example.com`, `::1`, or a whole
    /// address like `https://joe@cloud.example.com:8443/remote.php/dav`.
    pub fn set_address(&mut self, address: &str) {
        let (scheme, rest) = address.split_once("://").unwrap_or(("", address));
        let scheme = scheme.to_ascii_lowercase();
        self.protocol = match (scheme.as_str(), self.protocol) {
            ("https", p) if p.is_s3() => Protocol::S3,
            ("http", p) if p.is_s3() => Protocol::S3Http,
            ("https", _) => Protocol::WebDav,
            ("http", _) => Protocol::WebDavHttp,
            (s, p) => Protocol::ALL.into_iter().find(|p| p.scheme() == s).unwrap_or(p),
        };
        // There is no server in it.
        if self.protocol.is_cloud() {
            return;
        }
        let decode = |s: &str| {
            percent_encoding::percent_decode_str(s).decode_utf8_lossy().trim().to_string()
        };
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let (server, path) = rest.split_once('/').unwrap_or((rest, ""));
        let server = match server.rsplit_once('@') {
            Some((user, server)) => {
                // A password does not belong there, it would be seen.
                self.user = decode(user.split(':').next().unwrap_or_default());
                server
            }
            None => server,
        };
        self.host = server.into();
        if let Some((h, p)) = server.rsplit_once(':')
            && let Ok(p) = p.parse()
            && (!h.contains(':') || h.ends_with(']'))
        {
            (self.host, self.port) = (h.into(), p);
        }
        self.host = self.host.trim_matches(['[', ']']).into();
        let path = decode(path.trim_matches('/'));
        if path.is_empty() {
            return;
        }
        if self.protocol.is_webdav() {
            self.location = path;
        } else if self.protocol.is_s3() {
            let (bucket, dir) = path.split_once('/').unwrap_or((&path, ""));
            self.location = bucket.into();
            if !dir.is_empty() {
                self.remote_dir = format!("/{dir}");
            }
        } else {
            self.remote_dir = format!("/{path}");
        }
    }
    /// Which server it is, whatever its name in the list.
    pub fn server(&self) -> impl PartialEq + use<> {
        let protocol = if self.protocol.is_ssh() { Protocol::Sftp } else { self.protocol };
        // Behind another one there may be another server of the same name.
        let gate = self.jump.as_ref().map(|j| (j.host.clone(), j.port));
        let proxy = self.proxy.as_ref().map(|p| (p.host.clone(), p.port()));
        let app = self.client_id.clone();
        // Of SSH the configuration may tell another port than the usual one.
        let port = if self.protocol.is_ssh() { self.port } else { self.port() };
        (protocol, self.host.clone(), port, self.user.clone(), gate, proxy, app)
    }

    /// Takes the secrets that are missing from the version it replaces.
    pub fn keep_secrets(&mut self, old: &Self) {
        let keep = |new: &mut Secret, old: &Secret| {
            if new.is_empty() {
                *new = old.clone();
            }
        };
        let app = |c: &Self| (c.protocol, c.client_id.clone());
        if self.protocol.is_cloud() && app(self) == app(old) {
            keep(&mut self.client_secret, &old.client_secret);
            // The user is who has signed in, not somebody from another list.
            if self.token.is_empty() && !old.token.is_empty() && self.location == old.location {
                (self.token, self.user) = (old.token.clone(), old.user.clone());
            }
        } else if self.server() == old.server() {
            keep(&mut self.password, &old.password);
        }
        if (&self.key_file, &self.certificate) == (&old.key_file, &old.certificate) {
            keep(&mut self.passphrase, &old.passphrase);
        }
        if let (Some(n), Some(o)) = (&mut self.jump, &old.jump)
            && (&n.host, n.port, &n.user) == (&o.host, o.port, &o.user)
        {
            keep(&mut n.password, &o.password);
        }
        if let (Some(n), Some(o)) = (&mut self.proxy, &old.proxy)
            && (&n.host, n.port(), &n.user) == (&o.host, o.port(), &o.user)
        {
            keep(&mut n.password, &o.password);
        }
    }

    pub fn without_secrets(&self) -> Self {
        let mut c = self.clone();
        c.password = Secret::default();
        c.passphrase = Secret::default();
        c.client_secret = Secret::default();
        c.token = Secret::default();
        if let Some(j) = &mut c.jump {
            j.password = Secret::default();
        }
        if let Some(p) = &mut c.proxy {
            p.password = Secret::default();
        }
        c
    }
}

#[cfg(test)]
mod address_tests {
    use super::*;

    /// A list for sharing has no passwords, and those of another server are not
    /// for this one.
    #[test]
    fn secrets_stay_with_their_server() {
        let old = Connection {
            host: "a".into(),
            password: Secret::new("p"),
            passphrase: Secret::new("k"),
            ..Default::default()
        };
        let mut new = Connection { name: "other".into(), ..old.without_secrets() };
        new.keep_secrets(&old);
        assert_eq!((new.password.expose(), new.passphrase.expose()), ("p", "k"));
        let mut new = Connection { host: "b".into(), ..old.without_secrets() };
        new.keep_secrets(&old);
        assert!(new.password.is_empty());
        // The usual port may be written out.
        let old = Connection { protocol: Protocol::Ftp, ..old };
        let mut new = Connection { port: 21, ..old.without_secrets() };
        new.keep_secrets(&old);
        assert_eq!(new.password.expose(), "p");
    }

    /// In the list of a colleague there is the account of the colleague.
    #[test]
    fn a_cloud_stays_signed_in() {
        let old = Connection {
            protocol: Protocol::GoogleDrive,
            client_id: "app".into(),
            user: "me".into(),
            client_secret: Secret::new("s"),
            token: Secret::new("t"),
            ..Default::default()
        };
        let mut new = Connection { user: "colleague".into(), ..old.without_secrets() };
        new.keep_secrets(&old);
        assert_eq!((new.client_secret.expose(), new.token.expose()), ("s", "t"));
        assert_eq!(new.user, "me");
        let mut new = Connection { client_id: "other".into(), ..old.without_secrets() };
        new.keep_secrets(&old);
        assert!(new.client_secret.is_empty() && new.token.is_empty());
    }

    #[test]
    fn pasted_addresses() {
        let set = |protocol, a: &str| {
            let mut c = Connection { protocol, ..Default::default() };
            c.set_address(a);
            let dir = if c.location.is_empty() { &c.remote_dir } else { &c.location };
            format!("{:?} {} {} {} {dir}", c.protocol, c.user, c.host, c.port)
        };
        use Protocol::*;
        assert_eq!(set(Sftp, "web.test"), "Sftp  web.test 0 ");
        assert_eq!(set(Sftp, "[::1]"), "Sftp  ::1 0 ");
        assert_eq!(set(Sftp, "fe80::1:22"), "Sftp  fe80::1:22 0 ");
        assert_eq!(set(Scp, "joe@web.test:2222"), "Scp joe web.test 2222 ");
        assert_eq!(set(Ftp, "web.test:21/pub"), "Ftp  web.test 21 /pub");
        assert_eq!(set(WebDav, "::1"), "WebDav  ::1 0 ");
        assert_eq!(set(Sftp, "sftp://joe@web.test:2222/srv/"), "Sftp joe web.test 2222 /srv");
        assert_eq!(set(Ftp, "ftp://[::1]:21"), "Ftp  ::1 21 ");
        assert_eq!(
            set(Sftp, "https://joe:x@cloud.test/remote.php/dav/files/Joe%20K/"),
            "WebDav joe cloud.test 0 remote.php/dav/files/Joe K"
        );
        assert_eq!(set(WebDav, "http://nas.test:5005/a?b"), "WebDavHttp  nas.test 5005 a");
        assert_eq!(set(WebDavHttp, "nas.test/dav"), "WebDavHttp  nas.test 0 dav");
        assert_eq!(set(S3, "http://127.0.0.1:9000/data"), "S3Http  127.0.0.1 9000 data");
        let mut c = Connection { protocol: S3, ..Default::default() };
        c.set_address("s3.test/bucket/a/b");
        assert_eq!((c.location.as_str(), c.remote_dir.as_str()), ("bucket", "/a/b"));
        assert_eq!(c.url(), "s3://s3.test/bucket");
        c.user = "KEY".into();
        assert_eq!(c.url(), "s3://KEY@s3.test/bucket");
        assert_eq!(c.label(), "s3://s3.test/bucket");
    }
}
