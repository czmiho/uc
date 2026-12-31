//! HTTP as S3, WebDAV and the clouds need it: one server, certificates that the user may
//! accept, patience with a busy server, none with a dead one.

use crate::{HostCheck, NetOptions, Prompter, RUNTIME, block, tls};
use bytes::Bytes;
use http_body::{Frame, SizeHint};
use parking_lot::Mutex;
use quick_xml::events::Event;
use reqwest::{Client, ClientBuilder, RequestBuilder, Response, StatusCode, redirect};
use rustls::client::ClientSessionMemoryCache;
use std::{
    collections::HashSet,
    io::{self, Read},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use uc_core::{VfsError, VfsErrorKind as Kind, VfsResult};
use uc_vault::{Connection, Protocol, Proxy, ProxyKind};

const TIMEOUT: &str = "the server does not answer";
const PIECE: usize = 64 << 10;

/// Certificates are checked in the middle of a handshake, which cannot wait for
/// an answer of the user. So it fails, and is repeated after the answer.
struct Judge {
    asked: Mutex<Option<HostCheck>>,
    accepted: Mutex<HashSet<String>>,
    prompter: Arc<dyn Prompter>,
}

impl Prompter for Judge {
    fn trust(&self, h: &HostCheck) -> bool {
        let known = self.accepted.lock().contains(&h.fingerprint);
        if !known {
            *self.asked.lock() = Some(h.clone());
        }
        known
    }
    fn ask(&self, a: &crate::Ask) -> Option<Vec<uc_vault::Secret>> {
        self.prompter.ask(a)
    }
}

pub struct Http {
    pub client: Client,
    /// `https://host:port` without a slash at the end.
    pub origin: String,
    judge: Arc<Judge>,
    pub timeout: Duration,
}

/// Is the request still moving?
struct Pulse {
    at: Instant,
    /// Waits for data from our side.
    starved: bool,
    /// Everything was handed over, now it is up to the server.
    sent: bool,
}

/// Content of a request.
pub enum Data {
    Bytes(Bytes),
    /// So many bytes will come.
    Channel(mpsc::Receiver<Bytes>, u64),
}

struct Body {
    data: Data,
    left: u64,
    pulse: Arc<Mutex<Pulse>>,
}

impl http_body::Body for Body {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        let next = match &mut self.data {
            Data::Bytes(b) => {
                let n = b.len().min(PIECE);
                Poll::Ready((n > 0).then(|| b.split_to(n)))
            }
            Data::Channel(rx, _) => rx.poll_recv(cx),
        };
        let mut pulse = self.pulse.lock();
        pulse.at = Instant::now();
        pulse.starved = next.is_pending();
        let r = match next {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(b) => b,
        };
        let left = self.left.checked_sub(r.as_ref().map_or(0, |b| b.len() as u64));
        pulse.sent = r.is_none() || left == Some(0);
        drop(pulse);
        Poll::Ready(match (r, left) {
            // Better to break the connection than to store a wrong file.
            (_, None) => Some(Err(io::Error::other("more data than announced"))),
            (None, Some(1..)) => Some(Err(io::Error::other("less data than announced"))),
            (None, Some(0)) => None,
            (Some(b), Some(n)) => {
                self.left = n;
                Some(Ok(Frame::data(b)))
            }
        })
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

pub fn error(e: &reqwest::Error) -> VfsError {
    // The outer layers only say that sending has failed.
    let mut inner: &dyn std::error::Error = e;
    while let Some(s) = inner.source() {
        inner = s;
    }
    VfsError::new(Kind::Connection, inner.to_string())
}

fn silence() -> VfsError {
    VfsError::new(Kind::Connection, TIMEOUT)
}

/// How stubborn to be about one request.
#[derive(Clone, Copy)]
pub struct Patience {
    /// Repetitions after a lost connection.
    pub again: u32,
    /// How many times longer than usual the server may work before it answers.
    pub slow: u32,
}
/// It has to store what it got.
pub const SLOW: u32 = 6;
/// Harmless when done twice.
pub const REPEAT: Patience = Patience { again: 1, slow: 1 };
pub const ONCE: Patience = Patience { again: 0, slow: 1 };

fn builder(o: &NetOptions) -> ClientBuilder {
    Client::builder()
        .http1_only()
        .user_agent("UltimateCommander")
        // It would send the password anywhere.
        .redirect(redirect::Policy::none())
        .connect_timeout(o.timeout)
        .tcp_keepalive(o.keepalive)
        // Shorter than what servers usually wait.
        .pool_idle_timeout(Duration::from_secs(30))
}

/// Without a proxy of its own, a connection uses the one that the environment
/// (`HTTPS_PROXY`) tells.
fn through(proxy: Option<&Proxy>, b: ClientBuilder) -> VfsResult<ClientBuilder> {
    let Some(p) = proxy else { return Ok(b) };
    if p.host.is_empty() {
        return Err(VfsError::new(Kind::InvalidInput, "the proxy has no address"));
    }
    let scheme = match p.kind {
        ProxyKind::Socks5 => "socks5h",
        ProxyKind::Http => "http",
    };
    let host = if p.host.contains(':') { format!("[{}]", p.host) } else { p.host.clone() };
    let login = match p.user.as_str() {
        "" => String::new(),
        u => format!(
            "{}:{}@",
            encode(u.as_bytes(), false),
            encode(p.password.expose().as_bytes(), false)
        ),
    };
    let url = format!("{scheme}://{login}{host}:{}", p.port());
    // The address has the password in it, so the reason is not shown.
    let proxy = reqwest::Proxy::all(url)
        .map_err(|_| VfsError::new(Kind::InvalidInput, "the address of the proxy is not valid"))?;
    Ok(b.proxy(proxy))
}

/// The user may want to cancel what a server does.
pub async fn unless<T>(
    check: &dyn Fn(u64) -> VfsResult<()>,
    f: impl Future<Output = VfsResult<T>>,
) -> VfsResult<T> {
    let mut f = std::pin::pin!(f);
    loop {
        tokio::select! {
            r = &mut f => return r,
            () = tokio::time::sleep(Duration::from_millis(200)) => check(0)?,
        }
    }
}

impl Http {
    pub fn new(c: &Connection, o: &NetOptions, prompter: Arc<dyn Prompter>) -> VfsResult<Self> {
        let tls = matches!(c.protocol, Protocol::S3 | Protocol::WebDav);
        let host = if c.host.contains(':') { format!("[{}]", c.host) } else { c.host.clone() };
        let port = match c.port() {
            p if p == c.protocol.default_port() => String::new(),
            p => format!(":{p}"),
        };
        let judge =
            Arc::new(Judge { asked: Mutex::default(), accepted: Mutex::default(), prompter });
        let config = tls::config(c, o, judge.clone())?;
        let config = config.with(Arc::new(ClientSessionMemoryCache::new(8)), false);
        let client = through(c.proxy.as_ref(), builder(o))?
            .use_preconfigured_tls((*config).clone())
            .build()
            .map_err(|e| error(&e))?;
        let origin = format!("http{}://{host}{port}", if tls { "s" } else { "" });
        // The name as it will be sent, in small letters. It gets signed.
        let origin = reqwest::Url::parse(&origin)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .filter(|o| o.contains("://"))
            .unwrap_or(origin);
        Ok(Self { client, origin, judge, timeout: o.timeout })
    }

    /// For the clouds, whose certificates are always in order.
    pub fn strict(
        proxy: Option<&Proxy>,
        o: &NetOptions,
        prompter: Arc<dyn Prompter>,
    ) -> VfsResult<Self> {
        let client = through(proxy, builder(o))?.use_preconfigured_tls(tls::strict()?).build();
        let judge =
            Arc::new(Judge { asked: Mutex::default(), accepted: Mutex::default(), prompter });
        Ok(Self {
            client: client.map_err(|e| error(&e))?,
            origin: String::new(),
            judge,
            timeout: o.timeout,
        })
    }

    /// One attempt, whatever the answer.
    pub async fn once(&self, r: RequestBuilder, data: Data, slow: u32) -> VfsResult<Response> {
        let left = match &data {
            Data::Bytes(b) => b.len() as u64,
            Data::Channel(_, n) => *n,
        };
        let pulse =
            Arc::new(Mutex::new(Pulse { at: Instant::now(), starved: false, sent: left == 0 }));
        let body = Body { data, left, pulse: pulse.clone() };
        let mut sending = std::pin::pin!(r.body(reqwest::Body::wrap(body)).send());
        loop {
            tokio::select! {
                // While the job is paused nobody comes here, and an answer that
                // is ready counts more than the time.
                biased;
                r = &mut sending => return r.map_err(|e| error(&e)),
                () = tokio::time::sleep(Duration::from_millis(200)) => {
                    let p = pulse.lock();
                    let limit = self.timeout * if p.sent { slow } else { 1 };
                    if !p.starved && p.at.elapsed() > limit {
                        return Err(silence());
                    }
                }
            }
        }
    }

    /// `make` is called for every attempt. The answer may be an error of the
    /// server, except for those that mean to come later.
    pub async fn send(
        &self,
        patience: Patience,
        mut make: impl FnMut() -> VfsResult<(RequestBuilder, Data)>,
    ) -> VfsResult<Response> {
        let start = Instant::now();
        let (mut lost, mut busy) = (0, 0);
        loop {
            let (request, data) = make()?;
            let r = self.once(request, data, patience.slow).await;
            let asked = self.judge.asked.lock().take();
            let r = match (r, asked) {
                (Err(_), Some(h)) => {
                    let (judge, check) = (self.judge.clone(), h.clone());
                    let yes = tokio::task::spawn_blocking(move || judge.prompter.trust(&check));
                    if yes.await.unwrap_or(false) {
                        self.judge.accepted.lock().insert(h.fingerprint);
                        continue;
                    }
                    return Err(VfsError::cancelled());
                }
                (r, _) => r,
            };
            let wait = match &r {
                Err(e)
                    if e.kind == Kind::Connection
                        && lost < patience.again
                        // Somebody may be waiting to cancel it.
                        && start.elapsed() < self.timeout * 2 =>
                {
                    lost += 1;
                    Duration::from_secs(if lost == 1 { 0 } else { 1 << (lost - 2).min(4) })
                }
                Ok(r)
                    if is_busy(r.status())
                        && busy < 4
                        // The others may have done something meanwhile.
                        && (patience.again > 0 || matches!(r.status().as_u16(), 429 | 503)) =>
                {
                    busy += 1;
                    let said = r.headers().get("retry-after").and_then(|v| v.to_str().ok());
                    let said = said.and_then(|v| v.parse().ok()).map(Duration::from_secs);
                    said.unwrap_or(Duration::from_millis(250 << busy)).min(self.timeout)
                }
                _ => return r,
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// The whole answer. It is for reading lists, not files.
    pub async fn text(&self, mut r: Response) -> VfsResult<Vec<u8>> {
        let mut out = Vec::new();
        // While a server works on something large it may send blanks.
        while let Some(b) = self.chunk(&mut r).await? {
            out.extend_from_slice(&b);
            if out.len() > 256 << 20 {
                return Err(VfsError::io("the answer of the server is too long"));
            }
        }
        Ok(out)
    }

    async fn chunk(&self, r: &mut Response) -> VfsResult<Option<Bytes>> {
        chunk(r, self.timeout).await
    }

    /// The content, after leaving out `skip` bytes.
    pub fn reader(&self, r: Response, skip: u64) -> VfsResult<Box<dyn Read + Send>> {
        let mut r = Reader { r, rest: Bytes::new(), timeout: self.timeout };
        uc_core::vfs::skip(&mut r, skip)?;
        Ok(Box::new(r))
    }
}

async fn chunk(r: &mut Response, timeout: Duration) -> VfsResult<Option<Bytes>> {
    match tokio::time::timeout(timeout, r.chunk()).await {
        Ok(b) => b.map_err(|e| error(&e)),
        Err(_) => Err(silence()),
    }
}

fn is_busy(s: StatusCode) -> bool {
    matches!(s.as_u16(), 429 | 502 | 503 | 504)
}

/// What a status means when the body says nothing better.
pub fn kind_of(s: StatusCode) -> Kind {
    match s.as_u16() {
        401 => Kind::Auth,
        403 | 423 => Kind::PermissionDenied,
        404 | 410 => Kind::NotFound,
        405 | 501 => Kind::Unsupported,
        412 => Kind::AlreadyExists,
        413 | 507 => Kind::NoSpace,
        _ if is_busy(s) => Kind::Connection,
        _ => Kind::Io,
    }
}

struct Reader {
    r: Response,
    rest: Bytes,
    timeout: Duration,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.rest.is_empty() {
            match block(chunk(&mut self.r, self.timeout))? {
                Some(b) => self.rest = b,
                None => return Ok(0),
            }
        }
        let n = self.rest.len().min(buf.len());
        buf[..n].copy_from_slice(&self.rest.split_to(n));
        Ok(n)
    }
}

/// Run something that outlives the caller.
pub fn detach(f: impl Future<Output = ()> + Send + 'static) {
    RUNTIME.spawn(f);
}

// --- XML ---------------------------------------------------------------------

/// An element. Names are without prefixes.
#[derive(Debug, Default)]
pub struct Node {
    pub name: String,
    pub text: String,
    pub children: Vec<Node>,
}

impl Node {
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |c| c.name == name)
    }
    pub fn get(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    pub fn text(&self, name: &str) -> &str {
        self.get(name).map_or("", |n| &n.text)
    }
}

pub fn xml(b: &[u8]) -> VfsResult<Node> {
    let bad = |e: String| VfsError::io(format!("not understood what the server says: {e}"));
    let mut r = quick_xml::Reader::from_reader(b);
    let mut stack = vec![Node::default()];
    let named = |n: &[u8]| Node { name: String::from_utf8_lossy(n).into(), ..Node::default() };
    loop {
        let e = r.read_event().map_err(|e| bad(e.to_string()))?;
        let depth = stack.len();
        let top = stack.last_mut().expect("the root stays");
        match e {
            Event::Start(s) if depth < 64 => stack.push(named(s.local_name().as_ref())),
            Event::Start(_) => return Err(bad("nested too deep".into())),
            Event::Empty(s) => top.children.push(named(s.local_name().as_ref())),
            Event::End(_) if depth > 1 => {
                let n = stack.pop().expect("checked");
                stack.last_mut().expect("checked").children.push(n);
            }
            Event::Text(t) => top.text += &t.decode().map_err(|e| bad(e.to_string()))?,
            Event::CData(t) => top.text += &t.decode().map_err(|e| bad(e.to_string()))?,
            Event::GeneralRef(t) => match t.resolve_char_ref().map_err(|e| bad(e.to_string()))? {
                Some(c) => top.text.push(c),
                None => {
                    let name = t.decode().map_err(|e| bad(e.to_string()))?;
                    let c = quick_xml::escape::resolve_predefined_entity(&name);
                    top.text += c.ok_or_else(|| bad(format!("&{name};")))?;
                }
            },
            Event::Eof if depth == 1 => return Ok(stack.remove(0)),
            Event::Eof => return Err(bad("it ends too soon".into())),
            _ => {}
        }
    }
}

pub fn escape(s: &str) -> String {
    quick_xml::escape::escape(s).into_owned()
}

/// Everything but letters, digits and `-._~`; slashes stay when `path`.
pub fn encode(b: &[u8], path: bool) -> String {
    let mut out = String::with_capacity(b.len());
    for &c in b {
        if c.is_ascii_alphanumeric() || b"-._~".contains(&c) || (path && c == b'/') {
            out.push(c as char);
        } else {
            out += &format!("%{c:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// S3 signs the name of the server as it is sent.
    #[test]
    fn names_of_servers_are_in_small_letters() {
        struct Nobody;
        impl Prompter for Nobody {
            fn trust(&self, _: &HostCheck) -> bool {
                false
            }
            fn ask(&self, _: &crate::Ask) -> Option<Vec<uc_vault::Secret>> {
                None
            }
        }
        let origin = |protocol, host: &str, port| {
            let c = Connection { protocol, host: host.into(), port, ..Default::default() };
            Http::new(&c, &NetOptions::default(), Arc::new(Nobody)).unwrap().origin
        };
        assert_eq!(origin(Protocol::S3Http, "NAS", 9000), "http://nas:9000");
        assert_eq!(origin(Protocol::S3, "Minio.Test", 0), "https://minio.test");
        assert_eq!(origin(Protocol::WebDav, "::1", 8443), "https://[::1]:8443");
    }

    #[test]
    fn reads_xml() {
        let n = xml(
            "<?xml version='1.0'?><D:a xmlns:D='DAV:'><D:b>x &amp; &#382;<![CDATA[<y>]]></D:b><c/>\
             <b> 2 </b></D:a>"
                .as_bytes(),
        )
        .unwrap();
        let a = n.get("a").unwrap();
        assert_eq!(a.text("b"), "x & ž<y>");
        assert_eq!(a.all("b").count(), 2);
        assert!(a.get("c").is_some() && a.get("d").is_none());
        for bad in ["<a><b></a>", "<a>", "<a>&nic;</a>", "HTTP <"] {
            assert!(xml(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(xml("<a>".repeat(100_000).as_bytes()).is_err());
        assert_eq!(escape("a<&\"b"), "a&lt;&amp;&quot;b");
        assert_eq!(encode("a b/č+~".as_bytes(), true), "a%20b/%C4%8D%2B~");
        assert_eq!(encode(b"a/b", false), "a%2Fb");
    }
}
