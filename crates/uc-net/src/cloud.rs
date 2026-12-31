//! What Google Drive and OneDrive have in common: requests with a token,
//! answers in JSON, and files sent in parts.

use crate::{
    NetOptions, Prompter, block,
    http::{Data, Http, ONCE, Patience, REPEAT, SLOW, detach, kind_of, unless},
    oauth::{Service, Tokens},
};
use bytes::{Bytes, BytesMut};
use jiff::Timestamp;
use reqwest::{Method, RequestBuilder, Response, StatusCode, header::HeaderMap};
use serde_json::Value;
use std::{
    io::{self, Read, Seek, Write},
    sync::Arc,
    time::{Duration, SystemTime},
};
use uc_core::{FileId, VfsError, VfsErrorKind as Kind, VfsResult, VfsWrite};
use uc_vault::Connection;

/// Both services want a multiple of some size, 256 and 320 KiB.
const PART: usize = 10 << 20;
/// Repetitions of one part.
const AGAIN: u32 = 6;

pub struct Api {
    pub http: Http,
    tokens: Tokens,
    /// Only requests to these addresses carry the token.
    trusted: Vec<String>,
    /// For tests, which have no encryption.
    plain: Option<String>,
}

pub fn exists() -> VfsError {
    VfsError::new(Kind::AlreadyExists, "the target exists")
}

pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// Sizes come as numbers or as text.
pub fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

pub fn time(v: &Value) -> Option<SystemTime> {
    SystemTime::try_from(v.as_str()?.parse::<Timestamp>().ok()?).ok()
}

/// Neither service keeps more than milliseconds.
pub fn time_text(t: SystemTime) -> VfsResult<String> {
    let bad = |e: jiff::Error| VfsError::new(Kind::InvalidInput, e.to_string());
    let t = Timestamp::try_from(t).map_err(bad)?;
    Ok(Timestamp::from_millisecond(t.as_millisecond()).map_err(bad)?.to_string())
}

/// The services tell files apart by a text.
pub fn file_id(id: &str) -> FileId {
    let hash = ring::digest::digest(&ring::digest::SHA256, id.as_bytes());
    let ino = hash.as_ref().first_chunk().map_or(0, |b| u64::from_le_bytes(*b));
    FileId { dev: 0, ino, born: 0 }
}

/// What the service says about a request that has failed.
fn refused(s: StatusCode, body: &[u8]) -> (VfsError, bool) {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let e = &v["error"];
    // Google has a reason in a list, Microsoft a code.
    let reason = match text(&e["errors"][0], "reason") {
        "" => text(e, "code"),
        r => r,
    };
    let busy = matches!(reason, "rateLimitExceeded" | "userRateLimitExceeded");
    let kind = match reason {
        "storageQuotaExceeded" | "quotaLimitReached" | "insufficientStorage" => Kind::NoSpace,
        "nameAlreadyExists" => Kind::AlreadyExists,
        _ if busy => Kind::Connection,
        _ if s == StatusCode::CONFLICT => Kind::AlreadyExists,
        _ => kind_of(s),
    };
    let m = match text(e, "message") {
        "" => format!("the server says {s}"),
        m => m.into(),
    };
    (VfsError::new(kind, m), busy)
}

impl Api {
    /// Signs in, with the help of the user when needed.
    pub fn connect(
        c: &Connection,
        o: &NetOptions,
        service: Service,
        trusted: Vec<String>,
        prompter: Arc<dyn Prompter>,
    ) -> VfsResult<Self> {
        let http = Http::strict(c.proxy.as_ref(), o, prompter.clone())?;
        let tokens = Tokens::new(service, &c.client_id, &c.client_secret, &c.token, prompter);
        block(async {
            match tokens.access(&http, None).await {
                Err(e) if e.kind == Kind::Auth => {
                    tokens.sign_in(&http, &c.user, &o.signed_in).await
                }
                r => r.map(drop),
            }
        })?;
        Ok(Self { http, tokens, trusted, plain: o.cloud_server.clone() })
    }

    /// This is the name of the account.
    pub fn keep(&self, account: &str) {
        self.tokens.keep(account);
    }

    fn trusts(&self, url: &str) -> bool {
        self.trusted.iter().any(|t| url.starts_with(t.as_str()))
    }

    /// An address that came from the service.
    pub fn address(&self, url: &str) -> VfsResult<String> {
        let good = url.starts_with("https://")
            || self.plain.as_ref().is_some_and(|p| url.starts_with(&format!("{p}/")));
        if good { Ok(url.into()) } else { Err(VfsError::io("no address in the answer")) }
    }

    /// Redirections count as an answer, too.
    pub async fn run(
        &self,
        patience: Patience,
        make: impl Fn() -> RequestBuilder,
        body: &Bytes,
    ) -> VfsResult<Response> {
        let (mut renewed, mut busy) = (false, 0);
        loop {
            let url = make().build().map_err(|e| crate::http::error(&e))?.url().to_string();
            let token = match self.trusts(&url) {
                true => Some(self.tokens.access(&self.http, None).await?),
                false => None,
            };
            let request = || {
                let r = make();
                let r = match &token {
                    Some(t) => r.bearer_auth(t.expose()),
                    None => r,
                };
                Ok((r, Data::Bytes(body.clone())))
            };
            let r = self.http.send(patience, request).await?;
            let s = r.status();
            if s.is_success() || s.is_redirection() {
                return Ok(r);
            }
            if s == StatusCode::UNAUTHORIZED && !renewed && token.is_some() {
                self.tokens.access(&self.http, token.as_ref()).await?;
                renewed = true;
                continue;
            }
            let (e, limited) = refused(s, &self.http.text(r).await.unwrap_or_default());
            if !limited || busy >= AGAIN {
                return Err(e);
            }
            busy += 1;
            // Different for each request, so that they do not meet again.
            let extra = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
            let extra = extra.map_or(0, |d| d.subsec_nanos() % 500);
            tokio::time::sleep(Duration::from_millis((250 << busy) + u64::from(extra))).await;
        }
    }

    pub async fn json(
        &self,
        patience: Patience,
        method: Method,
        url: &str,
        body: Option<Value>,
    ) -> VfsResult<Value> {
        let make = || {
            let r = self.http.client.request(method.clone(), url);
            if body.is_some() { r.header("content-type", "application/json") } else { r }
        };
        let body = body.as_ref().map_or_else(Bytes::new, |b| b.to_string().into());
        let r = self.run(patience, make, &body).await?;
        let b = self.http.text(r).await?;
        if b.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&b).map_err(|e| VfsError::io(format!("not understood: {e}")))
    }

    pub async fn get(&self, url: &str) -> VfsResult<Value> {
        self.json(REPEAT, Method::GET, url, None).await
    }

    /// The content from `offset`. `url` may lead to another server.
    pub async fn content(&self, url: &str, offset: u64) -> VfsResult<(Response, u64)> {
        let mut url = url.to_string();
        for _ in 0..5 {
            let make = || {
                let r = self.http.client.get(&url);
                if offset > 0 { r.header("range", format!("bytes={offset}-")) } else { r }
            };
            let r = self.run(REPEAT, make, &Bytes::new()).await?;
            if !r.status().is_redirection() {
                let skip = if r.status() == StatusCode::PARTIAL_CONTENT { 0 } else { offset };
                return Ok((r, skip));
            }
            url = self.address(header(r.headers(), "location"))?;
        }
        Err(VfsError::io("the server sends us around"))
    }
}

pub fn header<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default()
}

/// How a service takes a file.
pub trait Target: Send + Sync {
    fn api(&self) -> &Api;
    /// Does it have to know the size in advance?
    fn wants_size(&self) -> bool;
    /// Nothing has changed since `create` that would forbid it.
    fn check(&self) -> VfsResult<()>;
    /// A file with nothing in it.
    fn empty(&self) -> VfsResult<()>;
    /// Returns the address for the parts.
    fn begin(&self, total: Option<u64>) -> VfsResult<String>;
    /// Is the file there although the last answer was lost?
    fn arrived(&self, _size: u64) -> bool {
        false
    }
}

pub struct Writer {
    to: Arc<dyn Target>,
    buffer: BytesMut,
    /// The whole file, when its size is needed and not known.
    aside: Option<tempfile::SpooledTempFile>,
    size: Option<u64>,
    url: Option<String>,
    sent: u64,
}

impl Writer {
    pub fn new(to: Arc<dyn Target>, size: Option<u64>) -> Self {
        let aside =
            (to.wants_size() && size.is_none()).then(|| tempfile::SpooledTempFile::new(PART));
        Self { to, buffer: BytesMut::new(), aside, size, url: None, sent: 0 }
    }

    /// `last` is the end of the file.
    fn part(&mut self, last: bool, check: &dyn Fn(u64) -> VfsResult<()>) -> VfsResult<()> {
        let data = self.buffer.split().freeze();
        let end = self.sent + data.len() as u64;
        let wrong = match self.size {
            Some(n) => end > n || (last && end != n),
            None => false,
        };
        if wrong && self.to.wants_size() {
            return Err(VfsError::io("the file has changed its size meanwhile"));
        }
        let total = if self.to.wants_size() { self.size } else { last.then_some(end) };
        let url = match &self.url {
            Some(u) => u.clone(),
            None => self.url.insert(self.to.begin(total)?).clone(),
        };
        let google = !self.to.wants_size();
        let start = self.sent;
        let part = Part { api: self.to.api(), url: &url, data, start, total, last, google };
        match block(unless(check, part.send())) {
            Err(e) if last && e.kind == Kind::Connection && self.to.arrived(end) => {}
            r => r?,
        }
        self.sent = end;
        if last {
            self.url = None;
        }
        Ok(())
    }

    fn push(&mut self, b: &[u8], check: &dyn Fn(u64) -> VfsResult<()>) -> VfsResult<usize> {
        if self.buffer.len() == PART {
            self.part(false, check)?;
        }
        let n = b.len().min(PART - self.buffer.len());
        self.buffer.extend_from_slice(&b[..n]);
        Ok(n)
    }
}

impl Write for Writer {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match &mut self.aside {
            Some(f) => f.write(b),
            None => Ok(self.push(b, &|_| Ok(()))?),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl VfsWrite for Writer {
    fn write_while(&mut self, b: &[u8], check: &dyn Fn(u64) -> VfsResult<()>) -> VfsResult<()> {
        if self.aside.is_some() {
            return Ok(self.write_all(b)?);
        }
        let mut rest = b;
        while !rest.is_empty() {
            let n = self.push(rest, check)?;
            rest = &rest[n..];
        }
        Ok(())
    }
    fn finish(self: Box<Self>) -> VfsResult<()> {
        self.finish_while(&|_| Ok(()))
    }
    fn finish_while(mut self: Box<Self>, check: &dyn Fn(u64) -> VfsResult<()>) -> VfsResult<()> {
        if let Some(mut f) = self.aside.take() {
            self.size = Some(f.stream_position()?);
            f.rewind()?;
            let mut b = vec![0; 256 << 10];
            loop {
                let n = f.read(&mut b)?;
                check(n as u64)?;
                if n == 0 {
                    break;
                }
                self.write_while(&b[..n], check)?;
            }
        }
        self.to.check()?;
        if self.sent == 0 && self.buffer.is_empty() {
            return self.to.empty();
        }
        self.part(true, check)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // The service forgets it by itself, but only after days.
        if let Some(url) = self.url.take() {
            let to = self.to.clone();
            detach(async move {
                let make = || to.api().http.client.delete(&url);
                let _ = to.api().run(REPEAT, make, &Bytes::new()).await;
            });
        }
    }
}

/// What the server has of a file.
enum Took {
    Until(u64),
    All,
    /// It knows nothing about it any more.
    Lost,
    /// It is worth asking again after so many seconds.
    Unsure(u64),
}

/// One answer. `bytes=0-42` of Google, `["43-"]` of Microsoft, and only to a
/// question about the state it says that with 200.
fn received(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    question: bool,
) -> VfsResult<Took> {
    let odd = || VfsError::io("not understood how much the server has");
    let next = || {
        let v: Value = serde_json::from_slice(body).unwrap_or_default();
        v["nextExpectedRanges"][0].as_str()?.split('-').next()?.parse().ok()
    };
    Ok(match status.as_u16() {
        202 => Took::Until(next().ok_or_else(odd)?),
        200 | 201 => match next().filter(|_| question) {
            Some(n) => Took::Until(n),
            None => Took::All,
        },
        308 => match header(headers, "range") {
            "" => Took::Until(0),
            r => {
                let last = r.rsplit('-').next().and_then(|n| n.parse::<u64>().ok());
                Took::Until(last.ok_or_else(odd)? + 1)
            }
        },
        // Expired, or unknown after all.
        404 | 410 => Took::Lost,
        // It has this part already.
        416 if !question => Took::Unsure(0),
        _ => {
            let (e, limited) = refused(status, body);
            let later = limited || status.is_server_error() || e.kind == Kind::Connection;
            if !later || e.kind == Kind::NoSpace {
                return Err(e);
            }
            Took::Unsure(header(headers, "retry-after").parse().unwrap_or(0).min(60))
        }
    })
}

/// One part of a file.
struct Part<'a> {
    api: &'a Api,
    url: &'a str,
    data: Bytes,
    start: u64,
    /// Of the whole file.
    total: Option<u64>,
    last: bool,
    google: bool,
}

impl Part<'_> {
    /// Send what is missing from `at` on, or ask how much is there.
    async fn attempt(&self, at: Option<u64>) -> VfsResult<Took> {
        let Self { api, url, .. } = self;
        let size = self.total.map_or("*".into(), |n| n.to_string());
        let end = self.start + self.data.len() as u64;
        let client = &api.http.client;
        let (r, data) = match at {
            Some(at) => {
                let range = format!("bytes {at}-{}/{size}", end - 1);
                let rest = self.data.slice((at - self.start) as usize..);
                (client.put(*url).header("content-range", range), rest)
            }
            None if self.google => {
                let range = format!("bytes */{size}");
                (client.put(*url).header("content-range", range), Bytes::new())
            }
            None => (client.get(*url), Bytes::new()),
        };
        let token = match api.trusts(url) {
            true => Some(api.tokens.access(&api.http, None).await?),
            false => None,
        };
        let r = match &token {
            Some(t) => r.bearer_auth(t.expose()),
            None => r,
        };
        let r = api.http.once(r, Data::Bytes(data), SLOW).await?;
        let (status, headers) = (r.status(), r.headers().clone());
        if status == StatusCode::UNAUTHORIZED && token.is_some() {
            // It has expired while the part was on its way.
            api.tokens.access(&api.http, token.as_ref()).await?;
            return Ok(Took::Unsure(0));
        }
        received(status, &headers, &api.http.text(r).await?, at.is_none())
    }

    /// After a lost connection it goes on where the server is.
    async fn send(&self) -> VfsResult<()> {
        let end = self.start + self.data.len() as u64;
        let mut at = Some(self.start);
        let mut failed = 0;
        loop {
            let mut wait = 0;
            let e = match self.attempt(at).await {
                Ok(Took::All) if self.last => return Ok(()),
                Ok(Took::All) => {
                    return Err(VfsError::io("the server has ended the file early"));
                }
                // The whole file can be sent again.
                Ok(Took::Lost) => {
                    let m = "the server has forgotten the unfinished file";
                    return Err(VfsError::new(Kind::Connection, m));
                }
                Ok(Took::Until(n)) if n < self.start => {
                    return Err(VfsError::new(Kind::Connection, "the server has lost a part"));
                }
                Ok(Took::Until(n)) if n >= end && !self.last => return Ok(()),
                // Google may take only a piece.
                Ok(Took::Until(n)) if n < end && at.is_none_or(|at| n > at) => {
                    at = Some(n);
                    continue;
                }
                Ok(Took::Until(_)) => VfsError::io("the server does not take the file"),
                Ok(Took::Unsure(n)) => {
                    wait = n;
                    VfsError::new(Kind::Connection, "the server is busy")
                }
                Err(e) if e.kind == Kind::Connection => e,
                Err(e) => return Err(e),
            };
            failed += 1;
            if failed > AGAIN {
                return Err(e);
            }
            let wait = Duration::from_secs(wait).max(Duration::from_millis(125 << failed));
            tokio::time::sleep(wait).await;
            at = None;
        }
    }
}

pub const WORK: Patience = Patience { slow: SLOW, ..ONCE };
