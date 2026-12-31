//! WebDAV: files over HTTP, from Apache or nginx to Nextcloud.

use crate::{
    Ask, AskKind, Field, NetOptions, Prompter, RUNTIME, block,
    http::{Data, Http, Node, ONCE, Patience, REPEAT, SLOW, detach, encode, kind_of, unless, xml},
    names,
};
use bytes::{Bytes, BytesMut};
use jiff::{Timestamp, fmt::rfc2822};
use parking_lot::RwLock;
use percent_encoding::percent_decode_str;
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use ring::rand::SystemRandom;
use std::{
    io::{self, Read, Seek, Write},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::mpsc, task::JoinHandle};
use uc_core::{
    CreateOptions, FileEntry, FileKind, FileMetadata, SpaceInfo, Vfs, VfsCapabilities, VfsError,
    VfsErrorKind as Kind, VfsPath, VfsResult, VfsWrite,
};
use uc_vault::{Connection, Secret};

/// Smaller files are kept in memory, so that they can be sent again.
const SMALL: u64 = 1 << 20;
const PIECE: usize = 256 << 10;
/// Of a file for Nextcloud. This much is lost with a connection.
const PART: u64 = 16 << 20;

const PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/><oc:fileid/></d:prop></d:propfind>"#;
const QUOTA: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:quota-available-bytes/><d:quota-used-bytes/></d:prop></d:propfind>"#;

/// Parts can be sent again.
const STUBBORN: Patience = Patience { again: 5, slow: SLOW };
/// Once, but it may take long: a copy of a whole tree. A server that is gone
/// is noticed earlier, by the system.
const WORK: Patience = Patience { slow: 30, ..ONCE };
/// How fast even a small server puts a file together, in bytes per second.
const JOIN: u64 = 5 << 20;

struct Shared {
    c: Connection,
    http: Http,
    /// Directory on the server that is the root here, encoded, without a slash
    /// at the end.
    base: String,
    /// How deep the root is in the answers of the server.
    depth: usize,
    secret: RwLock<Secret>,
    /// ownCloud or Nextcloud.
    cloud: bool,
    parts: Option<Parts>,
}

/// Where Nextcloud takes files in parts. A plain `PUT` writes into the old file,
/// which would not survive a broken connection, and moving another one over it
/// would lose its shares and versions. The parts wait aside until the server
/// has all of them.
struct Parts {
    /// `…/dav/uploads/joe/`
    uploads: String,
    /// The root as `…/dav/files/joe/dir`, which is the only one it accepts.
    files: String,
}

impl Parts {
    /// `base` may be the older `…/remote.php/webdav/dir` as well.
    fn new(base: &str, user: &str) -> Option<Self> {
        let user = encode(user.as_bytes(), false);
        let (server, user, dir) = match base.split_once("/remote.php/dav/files/") {
            Some((s, rest)) => match rest.split_once('/') {
                Some((u, dir)) => (s, u.to_string(), format!("/{dir}")),
                None => (s, rest.to_string(), String::new()),
            },
            None => {
                let (s, dir) = base.split_once("/remote.php/webdav")?;
                (s, user, dir.to_string())
            }
        };
        Some(Self {
            uploads: format!("{server}/remote.php/dav/uploads/{user}/"),
            files: format!("{server}/remote.php/dav/files/{user}{dir}"),
        })
    }
}

pub struct WebDavVfs(Arc<Shared>);

/// One `response`: decoded path, and the properties that it has.
struct Item {
    path: Vec<String>,
    props: Vec<Node>,
}

impl Item {
    fn get(&self, name: &str) -> Option<&Node> {
        self.props.iter().find(|p| p.name == name)
    }
    fn text(&self, name: &str) -> &str {
        self.get(name).map_or("", |n| n.text.trim())
    }
    fn meta(&self) -> FileMetadata {
        let dir = self.get("resourcetype").is_some_and(|t| t.get("collection").is_some());
        let size = if dir { 0 } else { self.text("getcontentlength").parse().unwrap_or(0) };
        let t = self.text("getlastmodified");
        let t = rfc2822::parse(t).map(|t| t.timestamp()).or_else(|_| t.parse::<Timestamp>());
        FileMetadata {
            modified: t.and_then(SystemTime::try_from).ok(),
            ..FileMetadata::new(if dir { FileKind::Dir } else { FileKind::File }, size)
        }
    }
}

/// `HTTP/1.1 200 OK`
fn status(s: &str) -> StatusCode {
    let n = s.split_whitespace().nth(1).and_then(|n| n.parse().ok());
    n.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// The path may come with the name of the server, which can even be another
/// one behind a proxy.
fn segments(href: &str) -> Vec<String> {
    let href = href.trim();
    let path = match href.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |p| p.1),
        None => href,
    };
    let decode = |s: &str| names::decode(&percent_decode_str(s).collect::<Vec<_>>());
    path.split('/').filter(|s| !s.is_empty()).map(decode).collect()
}

fn items(doc: Node) -> VfsResult<Vec<Item>> {
    let list = doc.children.into_iter().find(|n| n.name == "multistatus");
    let list = list.ok_or_else(|| VfsError::io("this is not an answer of a WebDAV server"))?;
    let item = |r: Node| {
        let path = segments(r.text("href"));
        let good = |p: &Node| p.name == "propstat" && status(p.text("status")).is_success();
        let props = r.children.into_iter().filter(good).flat_map(|p| p.children);
        let props = props.filter(|p| p.name == "prop").flat_map(|p| p.children).collect();
        Item { path, props }
    };
    Ok(list.children.into_iter().filter(|n| n.name == "response").map(item).collect())
}

fn refused(s: StatusCode, said: &str) -> VfsError {
    let kind = match s.as_u16() {
        // The directory for it is missing.
        409 => Kind::NotFound,
        _ => kind_of(s),
    };
    let m = match (said.trim(), s.as_u16()) {
        ("", 423) => "the file is locked by somebody".into(),
        ("", _) => format!("the server says {s}"),
        (said, _) => said.to_string(),
    };
    VfsError::new(kind, m)
}

fn is_dir() -> VfsError {
    VfsError::io("it is a directory")
}

fn exists() -> VfsError {
    VfsError::new(Kind::AlreadyExists, "the target exists")
}

fn method(m: &str) -> Method {
    Method::from_bytes(m.as_bytes()).expect("a valid name")
}

impl Shared {
    fn url(&self, path: &str) -> String {
        format!("{}{}{path}", self.http.origin, self.base)
    }

    /// `/dir/file`, encoded.
    fn path(&self, p: &VfsPath, dir: bool) -> VfsResult<String> {
        let p = p.as_posix().ok_or_else(|| VfsError::unsupported("a local path"))?;
        let p = encode(&names::encode(p.trim_matches('/')), true);
        Ok(if dir && !p.is_empty() { format!("/{p}/") } else { format!("/{p}") })
    }

    fn request(&self, m: &str, path: &str) -> RequestBuilder {
        self.request_at(m, &self.url(path))
    }

    fn request_at(&self, m: &str, url: &str) -> RequestBuilder {
        let r = self.http.client.request(method(m), url);
        if self.c.user.is_empty() {
            return r;
        }
        r.basic_auth(&self.c.user, Some(self.secret.read().expose()))
    }

    /// Errors of the server come back as such.
    async fn check(&self, r: Response) -> VfsResult<Response> {
        let s = r.status();
        if s.is_success() {
            return Ok(r);
        }
        let header = |n: &str| {
            r.headers().get(n).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string()
        };
        if s.is_redirection() {
            return Err(VfsError::io(format!("the server sends us to {}", header("location"))));
        }
        let asks = header("www-authenticate").to_lowercase();
        if s == StatusCode::UNAUTHORIZED && !asks.is_empty() && !asks.contains("basic") {
            let m = "the server wants a way of signing in that is not supported";
            return Err(VfsError::unsupported(m));
        }
        let body = self.http.text(r).await.unwrap_or_default();
        let body = xml(&body).unwrap_or_default();
        Err(refused(s, body.get("error").map_or("", |e| e.text("message"))))
    }

    async fn run(
        &self,
        patience: Patience,
        make: impl Fn() -> RequestBuilder,
        body: &Bytes,
    ) -> VfsResult<Response> {
        let r = self.http.send(patience, || Ok((make(), Data::Bytes(body.clone())))).await?;
        self.check(r).await
    }

    /// For a change of more than one file, which may fail in part.
    async fn work(&self, make: impl Fn() -> RequestBuilder, body: &Bytes) -> VfsResult<()> {
        self.work_for(WORK, make, body).await
    }

    async fn work_for(
        &self,
        patience: Patience,
        make: impl Fn() -> RequestBuilder,
        body: &Bytes,
    ) -> VfsResult<()> {
        let r = self.run(patience, make, body).await?;
        if r.status() != StatusCode::MULTI_STATUS {
            return Ok(());
        }
        let doc = xml(&self.http.text(r).await?)?;
        let responses = doc.get("multistatus").into_iter().flat_map(|m| m.all("response"));
        let all = responses
            .flat_map(|r| r.all("status").chain(r.all("propstat").flat_map(|p| p.all("status"))));
        match all.map(|s| status(&s.text)).find(|s| !s.is_success()) {
            Some(s) => Err(refused(s, "")),
            None => Ok(()),
        }
    }

    async fn find(&self, path: &str, depth: &str, props: &'static str) -> VfsResult<Vec<Item>> {
        let make = || {
            self.request("PROPFIND", path)
                .header("depth", depth)
                .header("content-type", "application/xml; charset=utf-8")
        };
        let body = Bytes::from_static(props.as_bytes());
        let mut r = self.http.send(REPEAT, || Ok((make(), Data::Bytes(body.clone())))).await?;
        // Apache wants a slash after a directory.
        let there = r.headers().get("location").and_then(|l| l.to_str().ok()).unwrap_or_default();
        if r.status().is_redirection() && !path.ends_with('/') && there.ends_with('/') {
            let make = || {
                self.request("PROPFIND", &format!("{path}/"))
                    .header("depth", depth)
                    .header("content-type", "application/xml; charset=utf-8")
            };
            r = self.http.send(REPEAT, || Ok((make(), Data::Bytes(body.clone())))).await?;
        }
        let r = self.check(r).await?;
        items(xml(&self.http.text(r).await?)?)
    }

    async fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        let list = self.find(&self.path(path, false)?, "0", PROPS).await?;
        let m = list.first().map(Item::meta);
        m.ok_or_else(|| VfsError::new(Kind::NotFound, "not found"))
    }

    async fn vacant(&self, path: &VfsPath) -> VfsResult<()> {
        match self.metadata(path).await {
            Ok(_) => Err(exists()),
            Err(e) if e.kind == Kind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The answer to a long work was lost, or something on the way did not want
    /// to wait for it. The server may still be working.
    /// `false`: nothing has come of it in that time.
    async fn settled(
        &self,
        limit: Duration,
        done: impl AsyncFn() -> VfsResult<bool>,
    ) -> VfsResult<bool> {
        let (start, mut wait, mut lost) = (Instant::now(), 1, 0);
        loop {
            match done().await {
                Ok(true) => return Ok(true),
                Ok(false) => lost = 0,
                Err(e) if e.kind == Kind::Connection && lost < 3 => lost += 1,
                Err(e) => return Err(e),
            }
            if start.elapsed() > limit {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_secs(wait)).await;
            wait = (wait * 2).min(10);
        }
    }

    /// `MOVE` or `COPY`.
    async fn transfer(
        &self,
        m: &str,
        from: &VfsPath,
        to: &VfsPath,
        overwrite: bool,
        dir: bool,
    ) -> VfsResult<()> {
        match self.metadata(to).await {
            // It would replace a directory with all that is in it.
            Ok(t) if t.is_dir() || dir || !overwrite => return Err(exists()),
            Err(e) if e.kind != Kind::NotFound => return Err(e),
            _ => {}
        }
        let (source, target) = (self.path(from, dir)?, self.url(&self.path(to, dir)?));
        let make = || {
            self.request(m, &source)
                .header("destination", &target)
                .header("overwrite", if overwrite { "T" } else { "F" })
        };
        let size = if m == "COPY" { self.metadata(from).await?.size } else { 0 };
        let (limit, patience) = match m {
            "COPY" => self.joining(size),
            _ => (Duration::from_secs(60), WORK),
        };
        let start = Instant::now();
        let r = self.work_for(patience, make, &Bytes::new()).await;
        let unknown = matches!(&r, Err(e) if e.kind == Kind::Connection);
        // Of a copied directory nobody can tell whether all is there, nor of a
        // file that has been there before.
        if !unknown || m == "COPY" && (dir || overwrite) {
            return r;
        }
        let done = async || match (self.metadata(to).await, m) {
            (Ok(t), "COPY") => Ok(t.size == size),
            (Ok(_), _) => match self.metadata(from).await {
                Err(e) if e.kind == Kind::NotFound => Ok(true),
                r => r.map(|_| false),
            },
            (Err(e), _) if e.kind == Kind::NotFound => Ok(false),
            (Err(e), _) => Err(e),
        };
        // Lost at once, so perhaps the server has never heard of it.
        let quick = self.http.timeout;
        if m == "COPY" && start.elapsed() < quick {
            if self.settled(quick, done).await == Ok(true) {
                return Ok(());
            }
            match self.work_for(patience, make, &Bytes::new()).await {
                // The first wish is being fulfilled: it is there or locked.
                Err(e) if e.kind == Kind::AlreadyExists || e.kind == Kind::PermissionDenied => {}
                Err(e) if e.kind == Kind::Connection && start.elapsed() > 3 * quick => {}
                r => return r,
            }
        }
        if self.settled(limit, done).await == Ok(true) { Ok(()) } else { r }
    }

    fn put(&self, path: &str, overwrite: bool) -> RequestBuilder {
        let r = self.request("PUT", path).header("content-type", "application/octet-stream");
        // Not every server heeds this, so it is only the last safeguard.
        if overwrite { r } else { r.header("if-none-match", "*") }
    }
}

impl WebDavVfs {
    pub fn connect(
        c: &Connection,
        o: &NetOptions,
        prompter: Arc<dyn Prompter>,
    ) -> VfsResult<(Self, String)> {
        let base = c.location.trim_matches('/');
        let base = if base.is_empty() {
            String::new()
        } else {
            format!("/{}", encode(&names::encode(base), true))
        };
        let mut s = Shared {
            http: Http::new(c, o, prompter.clone())?,
            base,
            depth: 0,
            secret: RwLock::new(c.password.clone()),
            cloud: false,
            parts: None,
            c: c.clone(),
        };
        let target = c.url();
        for attempt in 0..3 {
            if s.secret.read().is_empty() && !c.user.is_empty() {
                let ask = Ask {
                    kind: AskKind::Password,
                    target: target.clone(),
                    fields: vec![Field { label: "Password".into(), echo: false }],
                    retry: attempt > 0,
                };
                let a = prompter.ask(&ask).ok_or_else(VfsError::cancelled)?;
                *s.secret.write() = a.into_iter().next().unwrap_or_default();
            }
            match block(s.find("/", "0", PROPS)) {
                Ok(list) => {
                    let root = list.first().filter(|r| r.meta().is_dir()).ok_or_else(|| {
                        VfsError::io("there is no directory at this address").at(&target)
                    })?;
                    s.depth = root.path.len();
                    s.cloud = root.get("fileid").is_some();
                    let parts = Parts::new(&s.base, &c.user).filter(|_| s.cloud);
                    s.parts = parts.filter(|p| {
                        let url = format!("{}{}", s.http.origin, p.uploads);
                        let ask = || s.request_at("PROPFIND", &url).header("depth", "0");
                        block(s.run(REPEAT, ask, &Bytes::new())).is_ok()
                    });
                    return Ok((Self(Arc::new(s)), "/".into()));
                }
                Err(e) if e.kind == Kind::Auth && attempt < 2 && !c.user.is_empty() => {
                    *s.secret.write() = Secret::default();
                }
                Err(e) if e.kind == Kind::Unsupported && e.message.contains("405") => {
                    let m = "there is no WebDAV at this address, the path may be missing";
                    return Err(VfsError::io(m).at(&target));
                }
                Err(e) => return Err(e.at(&target)),
            }
        }
        unreachable!("the last attempt returns")
    }
}

impl Vfs for WebDavVfs {
    fn id(&self) -> String {
        crate::way::web_id(&self.0.c)
    }
    fn label(&self) -> String {
        self.0.c.url()
    }
    fn address(&self, path: &VfsPath) -> Option<String> {
        crate::way::address(&self.0.c, path)
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities {
            write: true,
            rename: true,
            read_from: true,
            atomic_create: self.0.parts.is_some(),
            set_times: self.0.cloud,
            remote: true,
            ..VfsCapabilities::READ_ONLY
        }
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }

    fn read_dir(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        let s = &self.0;
        let list = block(s.find(&s.path(path, true)?, "1", PROPS)).map_err(|e| e.at(path))?;
        let own = path.as_posix().unwrap_or_default().split('/').filter(|s| !s.is_empty()).count();
        let own = s.depth + own;
        let mut out = Vec::new();
        for i in list {
            let meta = i.meta();
            match i.path.get(own) {
                None if meta.is_dir() => {}
                None => return Err(VfsError::io("not a directory").at(path)),
                // These cannot be reached, and must not lead elsewhere here.
                Some(n) if n.contains('/') || matches!(n.as_str(), "." | "..") => {}
                Some(n) if i.path.len() == own + 1 => {
                    out.push(FileEntry::new(path.join(n), meta));
                }
                Some(_) => {}
            }
        }
        Ok(out)
    }

    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        block(self.0.metadata(path)).map_err(|e| e.at(path))
    }

    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        let s = &self.0;
        let p = s.path(path, false)?;
        let make = || {
            let r = s.request("GET", &p);
            if offset > 0 { r.header("range", format!("bytes={offset}-")) } else { r }
        };
        match block(s.run(REPEAT, make, &Bytes::new())) {
            Ok(r) => {
                let skip = if r.status() == StatusCode::PARTIAL_CONTENT { 0 } else { offset };
                s.http.reader(r, skip).map_err(|e| e.at(path))
            }
            // Exactly at the end there is nothing to send.
            Err(_) if offset > 0 && self.symlink_metadata(path)?.size == offset => {
                Ok(Box::new(io::empty()))
            }
            Err(e) => Err(e.at(path)),
        }
    }

    fn create(&self, path: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        if o.append_at.is_some() {
            return Err(VfsError::unsupported("adding to a file").at(path));
        }
        let s = self.0.clone();
        // A small file finds out by the final `MOVE`, just as reliably.
        let small = s.parts.is_some() && o.size_hint.is_some_and(|n| n <= PART);
        if !o.overwrite && !small {
            block(s.vacant(path)).map_err(|e| e.at(path))?;
        }
        let url = s.path(path, false)?;
        let body = match o.size_hint {
            size if s.parts.is_some() => {
                let part = PART.max(size.unwrap_or(0).div_ceil(5000)) as usize;
                Upload::Parts { buffer: BytesMut::new(), part, at: None, next: 1, total: 0 }
            }
            Some(n) if n > SMALL => {
                let (tx, sending) = send(&s, &url, o.overwrite, n);
                Upload::Direct { buffer: BytesMut::new(), tx, sending }
            }
            // The size has to be told before the content.
            _ => Upload::Later(tempfile::SpooledTempFile::new(SMALL as usize)),
        };
        Ok(Box::new(Writer { s, url, overwrite: o.overwrite, body }))
    }

    fn mkdir(&self, path: &VfsPath) -> VfsResult<()> {
        let s = &self.0;
        let p = s.path(path, true)?;
        let r = block(s.run(ONCE, || s.request("MKCOL", &p), &Bytes::new()));
        r.map(drop).map_err(|e| {
            let e = if e.kind == Kind::Unsupported { exists() } else { e };
            e.at(path)
        })
    }

    fn remove_file(&self, path: &VfsPath) -> VfsResult<()> {
        let s = &self.0;
        block(async {
            // It would delete a directory with everything in it.
            if s.metadata(path).await?.is_dir() {
                return Err(is_dir());
            }
            let p = s.path(path, false)?;
            s.work(|| s.request("DELETE", &p), &Bytes::new()).await
        })
        .map_err(|e| e.at(path))
    }

    fn remove_dir(&self, path: &VfsPath) -> VfsResult<()> {
        let s = &self.0;
        let p = s.path(path, true)?;
        if p == "/" {
            return Err(VfsError::unsupported("deleting the root").at(path));
        }
        // The same here. Names that are not shown count as well.
        let list = block(s.find(&p, "1", PROPS)).map_err(|e| e.at(path))?;
        if list.len() > 1 {
            let m = "the directory is not empty";
            return Err(VfsError::new(Kind::DirectoryNotEmpty, m).at(path));
        }
        if !list.first().is_some_and(|i| i.meta().is_dir()) {
            return Err(VfsError::io("not a directory").at(path));
        }
        block(s.work(|| s.request("DELETE", &p), &Bytes::new())).map_err(|e| e.at(path))
    }

    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        if from == to {
            return Ok(());
        }
        block(async {
            let dir = self.0.metadata(from).await?.is_dir();
            self.0.transfer("MOVE", from, to, overwrite, dir).await
        })
        .map_err(|e| e.at(from))
    }

    fn copy_file(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        if from == to {
            return Err(exists().at(to));
        }
        block(async {
            if self.0.metadata(from).await?.is_dir() {
                return Err(is_dir());
            }
            self.0.transfer("COPY", from, to, overwrite, false).await
        })
        .map_err(|e| e.at(from))
    }

    fn set_modified(&self, path: &VfsPath, time: SystemTime) -> VfsResult<()> {
        let s = &self.0;
        if !s.cloud {
            return Err(VfsError::unsupported("changing timestamps").at(path));
        }
        let t = time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><d:propertyupdate xmlns:d="DAV:"><d:set><d:prop><d:lastmodified>{t}</d:lastmodified></d:prop></d:set></d:propertyupdate>"#
        );
        let p = s.path(path, false)?;
        let make = || s.request("PROPPATCH", &p).header("content-type", "application/xml");
        block(s.work(make, &body.into())).map_err(|e| e.at(path))
    }

    fn space(&self, path: &VfsPath) -> VfsResult<Option<SpaceInfo>> {
        // What is used counts only from the directory that is asked.
        let list = block(self.0.find("/", "0", QUOTA)).map_err(|e| e.at(path))?;
        // Negative numbers mean that there is no limit, or that it is unknown.
        let n = |name| list.first().and_then(|i| i.text(name).parse::<u64>().ok());
        Ok(n("quota-available-bytes").map(|free| SpaceInfo {
            free,
            total: free.saturating_add(n("quota-used-bytes").unwrap_or(0)),
        }))
    }
}

type Sending = JoinHandle<VfsResult<()>>;

/// Send a body of `size` bytes, which come through the channel.
fn send(s: &Arc<Shared>, url: &str, overwrite: bool, size: u64) -> (mpsc::Sender<Bytes>, Sending) {
    let (tx, rx) = mpsc::channel(4);
    let (s, url, mut rx) = (s.clone(), url.to_string(), Some(rx));
    let sending = RUNTIME.spawn(async move {
        let make = || match rx.take() {
            Some(rx) => Ok((s.put(&url, overwrite), Data::Channel(rx, size))),
            // The content has gone. Whoever has it can start again.
            None => Err(VfsError::new(Kind::Connection, "the server is busy")),
        };
        let r = s.http.send(Patience { slow: SLOW, ..ONCE }, make).await?;
        s.check(r).await.map(drop)
    });
    (tx, sending)
}

enum Upload {
    /// `at` is the address of the directory for the parts.
    Parts {
        buffer: BytesMut,
        part: usize,
        at: Option<String>,
        next: u32,
        total: u64,
    },
    Direct {
        buffer: BytesMut,
        tx: mpsc::Sender<Bytes>,
        sending: Sending,
    },
    Later(tempfile::SpooledTempFile),
}

struct Writer {
    s: Arc<Shared>,
    url: String,
    overwrite: bool,
    body: Upload,
}

impl Shared {
    async fn send_part(&self, at: &mut Option<String>, n: u32, b: Bytes) -> VfsResult<()> {
        let dir = match (&at, &self.parts) {
            (Some(at), _) => at.clone(),
            (None, Some(p)) => {
                let id: [u8; 16] = ring::rand::generate(&SystemRandom::new())
                    .map_err(|_| VfsError::io("no random numbers"))?
                    .expose();
                let id = u128::from_ne_bytes(id);
                let dir = format!("{}{}uc-{id:032x}", self.http.origin, p.uploads);
                // It may be there although the answer was lost.
                let dir = at.insert(dir).clone();
                self.run(ONCE, || self.request_at("MKCOL", &dir), &Bytes::new()).await?;
                dir
            }
            (None, None) => return Err(VfsError::unsupported("sending in parts")),
        };
        let url = format!("{dir}/{n:05}");
        self.run(STUBBORN, || self.request_at("PUT", &url), &b).await.map(drop)
    }

    /// How long the server may work with so much data.
    fn joining(&self, total: u64) -> (Duration, Patience) {
        let limit = Duration::from_secs(120 + total / JOIN);
        let slow = limit.as_secs().div_ceil(self.http.timeout.as_secs().max(1));
        (limit, Patience { slow: slow as u32, ..ONCE })
    }

    /// The parts become a file.
    async fn join(&self, dir: &str, path: &str, overwrite: bool, total: u64) -> VfsResult<()> {
        let files = self.parts.as_ref().map_or("", |p| &p.files);
        let to = format!("{}{files}{path}", self.http.origin);
        let from = format!("{dir}/.file");
        let make = || {
            self.request_at("MOVE", &from)
                .header("destination", &to)
                .header("overwrite", if overwrite { "T" } else { "F" })
                .header("oc-total-length", total)
        };
        let (_, patience) = self.joining(total);
        let mut r = self.work_for(patience, make, &Bytes::new()).await;
        if !matches!(&r, Err(e) if e.kind == Kind::Connection) {
            return r;
        }
        // The directory with the parts disappears after all is done.
        let parts = || self.request_at("PROPFIND", dir).header("depth", "0");
        let done = async || match self.run(REPEAT, parts, &Bytes::new()).await {
            Err(e) if e.kind == Kind::NotFound => Ok(true),
            r => r.map(|_| false),
        };
        let limit = self.http.timeout + Duration::from_secs(total / JOIN);
        for last in [false, true] {
            match self.settled(limit, done).await {
                Ok(true) => {
                    let there = self.find(path, "0", PROPS).await?;
                    if there.first().is_some_and(|i| i.meta().size == total) {
                        return Ok(());
                    }
                    break;
                }
                // Perhaps it has never heard of it.
                Ok(false) if !last => {
                    r = self.work_for(patience, make, &Bytes::new()).await;
                    if r.is_ok() {
                        return r;
                    }
                }
                // The server cannot be reached, so a new attempt has a chance.
                Err(e) if e.kind == Kind::Connection => return Err(e),
                _ => break,
            }
        }
        // Sending all of it again would end in the same way.
        r.map_err(|e| VfsError::io(e.message))
    }
}

async fn pass(tx: &mpsc::Sender<Bytes>, sending: &mut Sending, b: Bytes) -> VfsResult<()> {
    match tx.send(b).await {
        Ok(()) => Ok(()),
        Err(_) => Err(early(sending).await),
    }
}

/// All is sent and only the answer is missing. A server that has all may still
/// make the file after a cancelled job, so somebody has to remove it.
fn answer(
    s: Arc<Shared>,
    url: &str,
    overwrite: bool,
    mut sending: Sending,
    check: &dyn Fn(u64) -> VfsResult<()>,
) -> VfsResult<()> {
    let r = block(unless(check, async {
        (&mut sending).await.map_err(|e| VfsError::io(e.to_string()))?
    }));
    if r.as_ref().is_err_and(VfsError::is_cancelled) && !overwrite {
        let url = url.to_string();
        detach(async move {
            if let Ok(Ok(())) = sending.await {
                let _ = s.run(REPEAT, || s.request("DELETE", &url), &Bytes::new()).await;
            }
        });
    } else if r.is_err() {
        sending.abort();
    }
    r
}

/// The server has answered before it got everything. It hardly liked it.
async fn early(sending: &mut Sending) -> VfsError {
    match sending.await {
        Ok(Err(e)) => e,
        Ok(Ok(())) => VfsError::io("the server did not want the whole file"),
        Err(e) => VfsError::io(e.to_string()),
    }
}

impl Writer {
    fn push(&mut self, b: &[u8], check: &dyn Fn(u64) -> VfsResult<()>) -> VfsResult<usize> {
        match &mut self.body {
            Upload::Later(f) => Ok(f.write(b)?),
            Upload::Parts { buffer, part, at, next, total } => {
                if buffer.len() == *part {
                    block(unless(check, self.s.send_part(at, *next, buffer.split().freeze())))?;
                    *next += 1;
                }
                let n = b.len().min(*part - buffer.len());
                buffer.extend_from_slice(&b[..n]);
                *total += n as u64;
                Ok(n)
            }
            Upload::Direct { buffer, tx, sending } => {
                buffer.extend_from_slice(b);
                if buffer.len() >= PIECE {
                    block(unless(check, pass(tx, sending, buffer.split().freeze())))?;
                }
                Ok(b.len())
            }
        }
    }
}

impl Write for Writer {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        Ok(self.push(b, &|_| Ok(()))?)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl VfsWrite for Writer {
    fn write_while(&mut self, b: &[u8], check: &dyn Fn(u64) -> VfsResult<()>) -> VfsResult<()> {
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
        let s = self.s.clone();
        let file = match &mut self.body {
            Upload::Parts { total: 0, .. } => {
                let make = || s.put(&self.url, self.overwrite);
                return block(s.run(ONCE, make, &Bytes::new())).map(drop);
            }
            Upload::Parts { buffer, at, next, total, .. } => {
                return block(unless(check, async {
                    s.send_part(at, *next, buffer.split().freeze()).await?;
                    let dir = at.clone().unwrap_or_default();
                    s.join(&dir, &self.url, self.overwrite, *total).await?;
                    // The server has cleaned up after itself.
                    *at = None;
                    Ok(())
                }));
            }
            Upload::Direct { buffer, tx, sending } => {
                let rest = buffer.split().freeze();
                // Nothing is sent after the end.
                let tx = std::mem::replace(tx, mpsc::channel(1).0);
                if !rest.is_empty() {
                    block(unless(check, pass(&tx, sending, rest)))?;
                }
                drop(tx);
                let sending = std::mem::replace(sending, RUNTIME.spawn(async { Ok(()) }));
                return answer(s, &self.url, self.overwrite, sending, check);
            }
            Upload::Later(f) => f,
        };
        let size = file.stream_position()?;
        file.rewind()?;
        if size <= SMALL {
            let mut b = Vec::new();
            file.read_to_end(&mut b)?;
            // After a lost answer the file would seem to belong to somebody else.
            let patience = if self.overwrite { REPEAT } else { ONCE };
            let (to, url, overwrite) = (s.clone(), self.url.clone(), self.overwrite);
            let sending = RUNTIME.spawn(async move {
                let make = || to.put(&url, overwrite);
                to.run(Patience { slow: SLOW, ..patience }, make, &b.into()).await.map(drop)
            });
            return answer(s, &self.url, self.overwrite, sending, check);
        }
        let (tx, mut sending) = send(&s, &self.url, self.overwrite, size);
        let r = (|| {
            loop {
                let mut b = vec![0; PIECE];
                let n = file.read(&mut b)?;
                b.truncate(n);
                if n == 0 {
                    break;
                }
                check(n as u64)?;
                block(unless(check, pass(&tx, &mut sending, b.into())))?;
            }
            Ok(())
        })();
        if r.is_err() {
            sending.abort();
            return r;
        }
        drop(tx);
        answer(s, &self.url, self.overwrite, sending, check)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Without the rest the server must not take it for a whole file.
        match &mut self.body {
            Upload::Direct { sending, .. } => sending.abort(),
            Upload::Parts { at, .. } => {
                if let Some(dir) = at.take() {
                    let s = self.s.clone();
                    detach(async move {
                        let make = || s.request_at("DELETE", &dir);
                        // Often the connection has just been lost.
                        let _ = s.run(STUBBORN, make, &Bytes::new()).await;
                    });
                }
            }
            Upload::Later(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_parts_go() {
        let p = |base| Parts::new(base, "Joe K").map(|p| (p.uploads, p.files));
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(
            p("/cloud/remote.php/dav/files/id/a%20b/c"),
            pair("/cloud/remote.php/dav/uploads/id/", "/cloud/remote.php/dav/files/id/a%20b/c")
        );
        assert_eq!(
            p("/remote.php/webdav"),
            pair("/remote.php/dav/uploads/Joe%20K/", "/remote.php/dav/files/Joe%20K")
        );
        assert_eq!(p("/public.php/dav/files/token"), None);
        assert_eq!(p(""), None);
    }

    #[test]
    fn answers() {
        let x = r#"<?xml version="1.0"?><D:multistatus xmlns:D="DAV:" xmlns:oc="o">
          <D:response><D:href>https://jinde.example:8443/dav/a%20b/</D:href>
            <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop>
              <D:status>HTTP/1.1 200 OK</D:status></D:propstat>
            <D:propstat><D:prop><oc:fileid/><D:getcontentlength>5</D:getcontentlength></D:prop>
              <D:status>HTTP/1.1 404 Not Found</D:status></D:propstat></D:response>
          <D:response><D:href>/dav/a%20b/x%2Fy%25.txt</D:href>
            <D:propstat><D:prop><D:resourcetype/><D:getcontentlength>12</D:getcontentlength>
              <D:getlastmodified>Fri, 25 Dec 2026 04:59:30 GMT</D:getlastmodified></D:prop>
              <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
        let l = items(xml(x.as_bytes()).unwrap()).unwrap();
        assert_eq!(l[0].path, ["dav", "a b"]);
        assert!(l[0].meta().is_dir() && l[0].get("fileid").is_none());
        assert_eq!(l[1].path, ["dav", "a b", "x/y%.txt"]);
        let m = l[1].meta();
        assert_eq!((m.kind, m.size), (FileKind::File, 12));
        let t = m.modified.unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(t, 1_798_174_770);
        assert!(items(xml(b"<html/>").unwrap()).is_err());
        assert_eq!(refused(StatusCode::LOCKED, "").kind, Kind::PermissionDenied);
        assert_eq!(refused(StatusCode::INSUFFICIENT_STORAGE, "").kind, Kind::NoSpace);
    }
}
