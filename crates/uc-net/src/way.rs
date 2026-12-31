//! How to reach a server: directly, through a proxy, or through an SSH server.

use crate::{
    NetOptions, Prompter, block, spawn,
    ssh::{Live, Reconnect, Session, ssh_err},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use socket2::{SockRef, TcpKeepalive};
use std::{io, net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use uc_core::{VfsError, VfsErrorKind as Kind, VfsPath, VfsResult};
use uc_vault::{Connection, Protocol, Proxy, ProxyKind};

fn lost(host: &str, m: impl ToString) -> VfsError {
    VfsError::new(Kind::Connection, m.to_string()).at(host)
}

const SILENT: &str = "the server does not answer";

/// The first address that answers.
async fn reach(host: &str, port: u16, limit: Duration) -> VfsResult<TcpStream> {
    let find = tokio::time::timeout(limit, tokio::net::lookup_host((host, port)));
    let all = find.await.map_err(|_| lost(host, SILENT))?.map_err(|e| lost(host, e))?;
    let mut last = lost(host, "the server has no address");
    for a in all {
        match tokio::time::timeout(limit, TcpStream::connect(a)).await {
            Ok(Ok(s)) => {
                // The control connection of FTP is silent during a transfer, and
                // routers forget such ones.
                let every = Duration::from_secs(15);
                let alive = TcpKeepalive::new().with_time(every).with_interval(every);
                let _ = SockRef::from(&s).set_tcp_keepalive(&alive);
                return Ok(s);
            }
            Ok(Err(e)) => last = lost(host, e),
            Err(_) => last = lost(host, SILENT),
        }
    }
    Err(last)
}

pub async fn tcp(
    proxy: Option<&Proxy>,
    host: &str,
    port: u16,
    limit: Duration,
) -> VfsResult<TcpStream> {
    let Some(p) = proxy else { return reach(host, port, limit).await };
    if p.host.is_empty() {
        // Connecting directly is not what the user has asked for.
        return Err(VfsError::new(Kind::InvalidInput, "the proxy has no address"));
    }
    let mut s = reach(&p.host, p.port(), limit).await?;
    let ask = async {
        match p.kind {
            ProxyKind::Socks5 => socks(&mut s, p, host, port).await,
            ProxyKind::Http => tunnel(&mut s, p, host, port).await,
        }
    };
    let r = tokio::time::timeout(limit, ask).await.map_err(|_| lost(&p.host, SILENT))?;
    r.map_err(|e| lost(host, format!("proxy {}: {e}", p.host)))?;
    Ok(s)
}

fn refused(m: &str) -> io::Error {
    io::Error::other(m.to_string())
}

/// RFC 1928 and 1929. The proxy looks the name up.
async fn socks(s: &mut TcpStream, p: &Proxy, host: &str, port: u16) -> io::Result<()> {
    let with_name = !p.user.is_empty();
    s.write_all(if with_name { &[5, 2, 0, 2] } else { &[5, 1, 0] }).await?;
    let mut b = [0; 2];
    s.read_exact(&mut b).await?;
    match b {
        [5, 0] => {}
        [5, 2] if with_name => {
            let (user, pw) = (p.user.as_bytes(), p.password.expose().as_bytes());
            let long = |_| refused("the name or password is too long");
            let mut m = vec![1, u8::try_from(user.len()).map_err(long)?];
            m.extend(user);
            m.push(u8::try_from(pw.len()).map_err(long)?);
            m.extend(pw);
            s.write_all(&m).await?;
            s.read_exact(&mut b).await?;
            if b[1] != 0 {
                return Err(refused("wrong name or password"));
            }
        }
        [5, _] => return Err(refused("it wants a name and password")),
        _ => return Err(refused("this is not a SOCKS5 proxy")),
    }
    let mut m = vec![5, 1, 0];
    match host.parse() {
        Ok(std::net::IpAddr::V4(a)) => {
            m.push(1);
            m.extend(a.octets());
        }
        Ok(std::net::IpAddr::V6(a)) => {
            m.push(4);
            m.extend(a.octets());
        }
        Err(_) => {
            m.push(3);
            m.push(u8::try_from(host.len()).map_err(|_| refused("the name is too long"))?);
            m.extend(host.as_bytes());
        }
    }
    m.extend(port.to_be_bytes());
    s.write_all(&m).await?;
    let mut b = [0; 4];
    s.read_exact(&mut b).await?;
    if b[1] != 0 {
        let why = [
            "it failed",
            "it does not allow this server",
            "the network cannot be reached",
            "the server cannot be reached",
            "the server refused the connection",
            "it took too long",
            "it does not know the command",
            "it does not know this kind of address",
        ];
        return Err(refused(why.get(b[1] as usize - 1).unwrap_or(&why[0])));
    }
    // Its own address, which nobody needs.
    let len = match b[3] {
        1 => 4,
        4 => 16,
        _ => s.read_u8().await? as usize,
    };
    s.read_exact(&mut vec![0; len + 2]).await?;
    Ok(())
}

/// `CONNECT` of an HTTP proxy.
async fn tunnel(s: &mut TcpStream, p: &Proxy, host: &str, port: u16) -> io::Result<()> {
    if host.contains(|c: char| c.is_control() || c == ' ') {
        return Err(refused("the server has no valid name"));
    }
    let host = if host.contains(':') { format!("[{host}]") } else { host.into() };
    let mut m = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n");
    if !p.user.is_empty() {
        let login = BASE64_STANDARD.encode(format!("{}:{}", p.user, p.password.expose()));
        m += &format!("Proxy-Authorization: Basic {login}\r\n");
    }
    m += "\r\n";
    s.write_all(m.as_bytes()).await?;
    let mut head = Vec::new();
    // What follows belongs to the server already.
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 16 << 10 {
            return Err(refused("this is not an HTTP proxy"));
        }
        head.push(s.read_u8().await?);
    }
    let head = String::from_utf8_lossy(&head);
    let line = head.lines().next().unwrap_or_default();
    match line.split(' ').nth(1) {
        Some(c) if c.len() == 3 && c.starts_with('2') => Ok(()),
        Some("407") => Err(refused("wrong name or password")),
        _ => Err(refused(line)),
    }
}

/// The beginning of the identity of a server: behind another proxy there may be
/// another one with the same address.
pub(crate) fn through_proxy(p: Option<&Proxy>) -> String {
    p.map(|p| format!("{}:{}>", p.host, p.port())).unwrap_or_default()
}

/// A server may show different files to the owner of a certificate.
pub(crate) fn owner(c: &Connection) -> String {
    if c.certificate.is_empty() { String::new() } else { format!("{}>", c.certificate) }
}

/// The path on the server itself. Neither the protocol nor the user matters:
/// both may lead to the same file.
pub(crate) fn address(c: &Connection, path: &VfsPath) -> Option<String> {
    let path = path.as_posix()?.trim_matches('/');
    let below = match c.location.trim_matches('/') {
        l if l.is_empty() || !(c.protocol.is_s3() || c.protocol.is_webdav()) => String::new(),
        l => format!("{l}/"),
    };
    let whole = format!("{}/{below}{path}", c.host.to_lowercase());
    Some(whole.trim_end_matches('/').into())
}

/// The identity of servers of the web.
pub(crate) fn web_id(c: &Connection) -> String {
    through_proxy(c.proxy.as_ref()) + &owner(c) + &c.url()
}

/// Connections for protocols that want a socket of their own.
pub struct Way {
    proxy: Option<Proxy>,
    gate: Option<Reconnect<Live>>,
    limit: Duration,
}

impl Way {
    pub fn new(c: &Connection, o: &NetOptions, prompter: Arc<dyn Prompter>) -> VfsResult<Self> {
        let gate = c.jump.as_ref().map(|j| {
            if j.host.is_empty() {
                return Err(VfsError::new(Kind::InvalidInput, "the jump host has no address"));
            }
            let gate = Connection {
                protocol: Protocol::Sftp,
                host: j.host.clone(),
                port: j.port,
                user: j.user.clone(),
                password: j.password.clone(),
                key_file: j.key_file.clone(),
                use_agent: c.use_agent,
                proxy: c.proxy.clone(),
                ..Default::default()
            };
            Ok(Reconnect::new(Session::new(&gate, o, prompter)?))
        });
        Ok(Self { proxy: c.proxy.clone(), gate: gate.transpose()?, limit: o.timeout })
    }

    pub fn is_direct(&self) -> bool {
        self.proxy.is_none() && self.gate.is_none()
    }

    /// The same address means another server behind another gate.
    pub fn id(&self) -> String {
        match &self.gate {
            // With the proxy in front of it.
            Some(g) => g.session.id(Protocol::Sftp) + ">",
            None => through_proxy(self.proxy.as_ref()),
        }
    }

    pub fn dial(&self, host: &str, port: u16) -> VfsResult<std::net::TcpStream> {
        let s = match &self.gate {
            None => block(tcp(self.proxy.as_ref(), host, port, self.limit))?,
            // The gate may have been lost while nobody needed it.
            Some(g) => g.run(true, |gate| through(gate, host, port, self.limit))?,
        };
        let s = s.into_std()?;
        s.set_nonblocking(false)?;
        Ok(s)
    }
}

/// A socket on this computer whose other end is the server.
async fn through(gate: Arc<Live>, host: &str, port: u16, limit: Duration) -> VfsResult<TcpStream> {
    let open = gate.handle.channel_open_direct_tcpip(host, port as u32, "127.0.0.1", 0);
    let far = tokio::time::timeout(limit, open)
        .await
        .map_err(|_| lost(host, SILENT))?
        .map_err(|e| ssh_err(e).at(host))?;
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let near = TcpStream::connect(l.local_addr()?).await?;
    let mut inside = loop {
        let (s, from) = l.accept().await?;
        // Another program may have been faster.
        if from == near.local_addr()? {
            break s;
        }
    };
    let _ = inside.set_nodelay(true);
    spawn(async move {
        let _ = tokio::io::copy_bidirectional(&mut inside, &mut far.into_stream()).await;
        drop(gate);
    });
    Ok(near)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_file_in_several_ways() {
        let at = |protocol, location: &str, path: &str| {
            let (host, location) = ("Host".into(), location.into());
            let c = Connection { protocol, host, location, ..Default::default() };
            address(&c, &VfsPath::posix(path)).unwrap()
        };
        assert_eq!(at(Protocol::Sftp, "", "/a/b"), at(Protocol::Scp, "", "/a/b"));
        assert_eq!(at(Protocol::WebDav, "files", "/x/a"), at(Protocol::WebDav, "/files/x/", "/a"));
        assert_ne!(at(Protocol::WebDav, "files", "/a"), at(Protocol::WebDav, "", "/a"));
    }
}
