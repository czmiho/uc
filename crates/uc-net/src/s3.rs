//! S3 of Amazon and the many services and servers that speak the same way.
//!
//! There are no directories, only names with slashes. A directory is what
//! names have in common, or an empty object with a slash at the end.

use crate::{
    Ask, AskKind, Field, NetOptions, Prompter, RUNTIME, block,
    http::{self, Data, Http, Node, Patience, REPEAT, SLOW, encode, escape, kind_of, xml},
    names, sigv4,
};
use bytes::{Bytes, BytesMut};
use jiff::{Timestamp, fmt::rfc2822};
use md5::{Digest, Md5};
use parking_lot::{Mutex, RwLock};
use reqwest::{Method, Response, StatusCode};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    io::{self, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::SystemTime,
};
use tokio::task::JoinSet;
use uc_core::{
    CreateOptions, FileEntry, FileKind, FileMetadata, Vfs, VfsCapabilities, VfsError,
    VfsErrorKind as Kind, VfsPath, VfsResult, VfsWrite,
};
use uc_vault::{Connection, Protocol, Secret};

/// Larger files go in parts, some of them at the same time.
const PART: u64 = 8 << 20;
const PARALLEL: usize = 4;
const MAX_PARTS: u64 = 10_000;
/// Larger ones are copied on the server in parts of this size.
const COPY: u64 = 1 << 30;

/// A part is what a lost connection costs.
const STUBBORN: Patience = Patience { again: 5, slow: SLOW };

struct Shared {
    c: Connection,
    http: Http,
    /// The host without a bucket.
    host: String,
    secret: RwLock<Secret>,
    region: String,
    in_host: bool,
    /// Entries left in a directory that exists only by them.
    left: Mutex<HashMap<(String, String), usize>>,
    /// Names that are an object and a directory at once, as seen in the last
    /// list. One path cannot tell which of the two is meant.
    both: Mutex<HashSet<(String, String)>>,
    /// The service refuses `If-None-Match`.
    plain: AtomicBool,
}

pub struct S3Vfs(Arc<Shared>);

/// What a path means.
enum Place {
    /// All buckets.
    Root,
    /// Bucket and name, without a slash around; empty is the bucket itself.
    Key(String, String),
}

/// One page of a list.
#[derive(Default)]
struct Page {
    files: Vec<(String, FileMetadata)>,
    dirs: Vec<String>,
    next: Option<String>,
}

struct Head {
    meta: FileMetadata,
    etag: String,
    /// What else belongs to the object and has to be copied with it.
    more: Headers,
}

fn whole_seconds(t: Timestamp) -> Option<SystemTime> {
    // Lists have fractions, which a question about one object does not tell.
    Timestamp::from_second(t.as_second()).and_then(SystemTime::try_from).ok()
}

fn file(size: u64, modified: Option<Timestamp>) -> FileMetadata {
    FileMetadata {
        modified: modified.and_then(whole_seconds),
        ..FileMetadata::new(FileKind::File, size)
    }
}

fn dir() -> FileMetadata {
    FileMetadata::new(FileKind::Dir, 0)
}

fn exists() -> VfsError {
    VfsError::new(Kind::AlreadyExists, "the target exists")
}

fn missing() -> VfsError {
    VfsError::new(Kind::NotFound, "not found")
}

fn header<'a>(r: &'a Response, name: &str) -> &'a str {
    r.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or_default()
}

/// From the body of an error, or of an answer that went wrong on the way.
fn refused(status: StatusCode, error: Option<&Node>) -> VfsError {
    let Some(e) = error else {
        return VfsError::new(kind_of(status), format!("the server says {status}"));
    };
    let code = e.text("Code");
    let kind = match code {
        // Garage: "Forbidden: Invalid signature", "Forbidden: No such key: …"
        "AccessDenied" if e.text("Message").starts_with("Forbidden: Invalid signature") => {
            Kind::Auth
        }
        "AccessDenied" if e.text("Message").starts_with("Forbidden: No such key") => Kind::Auth,
        "AccessDenied" | "AllAccessDisabled" | "InvalidObjectState" => Kind::PermissionDenied,
        "InvalidAccessKeyId"
        | "SignatureDoesNotMatch"
        | "ExpiredToken"
        | "InvalidToken"
        | "AuthorizationHeaderMalformed" => Kind::Auth,
        "NoSuchKey" | "NoSuchBucket" | "NoSuchUpload" => Kind::NotFound,
        "PreconditionFailed" | "ConditionalRequestConflict" => Kind::AlreadyExists,
        "NotImplemented" => Kind::Unsupported,
        "QuotaExceeded" | "EntityTooLarge" => Kind::NoSpace,
        "SlowDown" | "InternalError" | "ServiceUnavailable" | "RequestTimeout" => Kind::Connection,
        // We name only parts that the server has confirmed. After an outage
        // the rest of a broken attempt may still have spoiled one of them; only
        // sending the file again helps.
        "InvalidPart" => Kind::Connection,
        _ => kind_of(status),
    };
    let mut m = match e.text("Message") {
        "" => code.to_string(),
        m => m.to_string(),
    };
    if !e.text("Region").is_empty() {
        m += &format!(" (region {})", e.text("Region"));
    }
    if !e.text("Endpoint").is_empty() {
        m += &format!(" ({})", e.text("Endpoint"));
    }
    VfsError::new(kind, m)
}

type Headers = Vec<(Cow<'static, str>, String)>;

impl Shared {
    /// Sign and send. Errors of the server come back as such.
    async fn ask(
        &self,
        method: Method,
        (bucket, key): (&str, &str),
        query: &[(&str, &str)],
        headers: Headers,
        data: Bytes,
        patience: Patience,
    ) -> VfsResult<Response> {
        let payload = sigv4::sha256(&data);
        let query = sigv4::query(query);
        // A name with dots would not fit the certificate.
        let fits = !(bucket.contains('.') && self.c.protocol == Protocol::S3);
        let in_host = self.in_host && !bucket.is_empty() && fits;
        let host = if in_host { format!("{bucket}.{}", self.host) } else { self.host.clone() };
        let path = match (bucket, in_host) {
            ("", _) => "/".to_string(),
            (_, true) => format!("/{}", encode(key.as_bytes(), true)),
            (b, false) if key.is_empty() => format!("/{b}"),
            (b, false) => format!("/{b}/{}", encode(key.as_bytes(), true)),
        };
        let scheme = self.http.origin.split("://").next().unwrap_or("https");
        let url = match query.as_str() {
            "" => format!("{scheme}://{host}{path}"),
            q => format!("{scheme}://{host}{path}?{q}"),
        };
        let head = method == Method::HEAD;
        let r = self
            .http
            .send(patience, || {
                let now = Timestamp::now();
                let time = now.strftime("%Y%m%dT%H%M%SZ").to_string();
                let mut signed: Vec<(&str, &str)> =
                    headers.iter().map(|(k, v)| (&**k, v.as_str())).collect();
                signed.extend([("x-amz-content-sha256", payload.as_str()), ("x-amz-date", &time)]);
                let mut r = self.http.client.request(method.clone(), &url);
                for (k, v) in &signed {
                    r = r.header(*k, *v);
                }
                // Without a key only what is open to everybody.
                if !self.c.user.is_empty() {
                    signed.push(("host", &host));
                    let secret = self.secret.read();
                    let key = sigv4::Key {
                        id: &self.c.user,
                        secret: secret.expose(),
                        region: &self.region,
                        service: "s3",
                    };
                    let m = method.as_str();
                    let a = sigv4::authorization(&key, now, m, &path, &query, &signed, &payload);
                    r = r.header("authorization", a);
                }
                Ok((r, Data::Bytes(data.clone())))
            })
            .await?;
        let status = r.status();
        if status.is_success() {
            return Ok(r);
        }
        if head {
            return Err(match status.as_u16() {
                // There is no text that could say more.
                301 | 400 => VfsError::new(
                    Kind::Auth,
                    format!("the server says {status}; is the region right?"),
                ),
                _ => refused(status, None),
            });
        }
        let body = self.http.text(r).await.unwrap_or_default();
        let body = xml(&body).unwrap_or_default();
        Err(refused(status, body.get("Error")))
    }

    /// For answers that are documents. Long work may begin with a good status
    /// and end with an error.
    async fn document(&self, r: Response) -> VfsResult<Node> {
        let status = r.status();
        let mut doc = xml(&self.http.text(r).await?)?;
        if let Some(e) = doc.get("Error") {
            return Err(refused(status, Some(e)));
        }
        doc.children.pop().ok_or_else(|| VfsError::io("the answer of the server is empty"))
    }

    fn place(&self, p: &VfsPath) -> VfsResult<Place> {
        let p = p.as_posix().ok_or_else(|| VfsError::unsupported("a local path"))?;
        let p = p.trim_matches('/');
        Ok(match self.c.location.trim_matches('/') {
            "" if p.is_empty() => Place::Root,
            "" => {
                let (b, k) = p.split_once('/').unwrap_or((p, ""));
                Place::Key(b.into(), k.into())
            }
            b => Place::Key(b.into(), p.into()),
        })
    }

    /// An object, not a bucket.
    fn object(&self, p: &VfsPath) -> VfsResult<(String, String)> {
        match self.place(p)? {
            Place::Key(b, k) if !k.is_empty() => Ok((b, k)),
            _ => Err(VfsError::unsupported("creating or changing buckets").at(p)),
        }
    }

    /// What would have to choose between an object and a directory does nothing.
    fn unique(&self, bucket: &str, key: &str) -> VfsResult<()> {
        if !self.both.lock().contains(&(bucket.to_string(), key.to_string())) {
            return Ok(());
        }
        let m = "an object and a directory have the same name here; \
                 rename one of them in the console of the service";
        Err(VfsError::unsupported(m))
    }

    /// The upload may be gone because somebody else has stored the file: some
    /// services end all others then.
    async fn why(&self, e: VfsError, bucket: &str, key: &str, overwrite: bool) -> VfsError {
        let gone = e.kind == Kind::NotFound && !overwrite;
        if gone && self.head(bucket, key).await.is_ok() { exists() } else { e }
    }

    /// Names that begin with `prefix`.
    async fn page(
        &self,
        bucket: &str,
        prefix: &str,
        flat: bool,
        max: &str,
        next: Option<&str>,
    ) -> VfsResult<Page> {
        let mut q = vec![
            ("list-type", "2"),
            ("encoding-type", "url"),
            ("prefix", prefix),
            ("max-keys", max),
        ];
        if !flat {
            q.push(("delimiter", "/"));
        }
        q.extend(next.map(|n| ("continuation-token", n)));
        let r = self.ask(Method::GET, (bucket, ""), &q, vec![], Bytes::new(), REPEAT).await?;
        let doc = self.document(r).await?;
        let coded = doc.text("EncodingType") == "url";
        let name = |s: &str| match coded {
            true => names::decode(
                &percent_encoding::percent_decode_str(&s.replace('+', " ")).collect::<Vec<_>>(),
            ),
            false => s.to_string(),
        };
        let time = |s: &str| s.parse::<Timestamp>().ok();
        let files = doc.all("Contents").map(|c| {
            let size = c.text("Size").trim().parse().unwrap_or(0);
            (name(c.text("Key")), file(size, time(c.text("LastModified").trim())))
        });
        let more = doc.text("IsTruncated").trim() == "true";
        let next = doc.text("NextContinuationToken");
        if more && next.is_empty() {
            return Err(VfsError::io("the list of the server is not complete"));
        }
        Ok(Page {
            files: files.collect(),
            dirs: doc.all("CommonPrefixes").map(|c| name(c.text("Prefix"))).collect(),
            next: more.then(|| next.to_string()),
        })
    }

    async fn head(&self, bucket: &str, key: &str) -> VfsResult<Head> {
        let r = self.ask(Method::HEAD, (bucket, key), &[], vec![], Bytes::new(), REPEAT).await?;
        // The client takes the length of an answer without a body for zero.
        let size = header(&r, "content-length").parse().unwrap_or(0);
        let time = rfc2822::parse(header(&r, "last-modified")).ok();
        let kept = |n: &str| {
            let of_content = ["type", "disposition", "encoding", "language"];
            n.strip_prefix("content-").is_some_and(|n| of_content.contains(&n))
                || n == "cache-control"
                || n.starts_with("x-amz-meta-")
        };
        let more = r.headers().iter().filter(|(n, _)| kept(n.as_str()));
        let more = more.filter_map(|(n, v)| Some((n.to_string().into(), v.to_str().ok()?.into())));
        Ok(Head {
            meta: file(size, time.map(|t| t.timestamp())),
            etag: header(&r, "etag").into(),
            more: more.collect(),
        })
    }

    async fn metadata(&self, bucket: &str, key: &str) -> VfsResult<FileMetadata> {
        if key.is_empty() {
            self.page(bucket, "", true, "1", None).await?;
            return Ok(dir());
        }
        match self.head(bucket, key).await {
            Ok(h) => Ok(h.meta),
            Err(e) if e.kind == Kind::NotFound => {
                let p = self.page(bucket, &format!("{key}/"), true, "1", None).await?;
                if p.files.is_empty() { Err(e) } else { Ok(dir()) }
            }
            Err(e) => Err(e),
        }
    }

    /// SeaweedFS has real directories. Empty ones are only seen from the one
    /// above and when asked for by name.
    async fn is_real_dir(&self, bucket: &str, key: &str) -> VfsResult<bool> {
        match self.head(bucket, &format!("{key}/")).await {
            Ok(_) => Ok(true),
            Err(e) if e.kind == Kind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn vacant(&self, bucket: &str, key: &str) -> VfsResult<()> {
        match self.metadata(bucket, key).await {
            Ok(_) => Err(exists()),
            Err(e) if e.kind == Kind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Not every service heeds this, so it is only the last safeguard.
    fn only_new(&self, overwrite: bool, h: &mut Headers) {
        if !overwrite && !self.plain.load(Relaxed) {
            h.push(("if-none-match".into(), "*".into()));
        }
    }

    /// Send with the header above, and without it where it is not known.
    async fn guarded<T, F: Future<Output = VfsResult<T>>>(
        &self,
        overwrite: bool,
        f: impl Fn(Headers) -> F,
    ) -> VfsResult<T> {
        let mut h = vec![];
        self.only_new(overwrite, &mut h);
        let had = !h.is_empty();
        match f(h).await {
            Err(e) if had && e.kind == Kind::Unsupported => {
                let r = f(vec![]).await;
                if r.is_ok() {
                    self.plain.store(true, Relaxed);
                }
                r
            }
            r => r,
        }
    }

    /// Is this very content there? When an answer is lost, the next attempt
    /// finds what the first one has stored.
    async fn has(&self, bucket: &str, key: &str, etag: &str) -> bool {
        let there = self.head(bucket, key).await;
        there.is_ok_and(|h| h.etag.trim_matches('"').eq_ignore_ascii_case(etag))
    }

    async fn put(&self, bucket: &str, key: &str, data: Bytes, overwrite: bool) -> VfsResult<()> {
        let r = self.guarded(overwrite, |h| {
            self.ask(Method::PUT, (bucket, key), &[], h, data.clone(), STUBBORN)
        });
        match r.await {
            Err(e)
                if e.kind == Kind::AlreadyExists
                    && self.has(bucket, key, &sigv4::hex(Md5::digest(&data))).await =>
            {
                Ok(())
            }
            r => r.map(drop),
        }
    }

    async fn delete(&self, bucket: &str, key: &str) -> VfsResult<()> {
        self.ask(Method::DELETE, (bucket, key), &[], vec![], Bytes::new(), REPEAT).await.map(drop)
    }

    /// Something has gone from the directory of `key`. The last thing would
    /// take the directory with it.
    async fn gone(&self, bucket: &str, key: &str) -> VfsResult<()> {
        let Some((parent, _)) = key.rsplit_once('/') else { return Ok(()) };
        let id = (bucket.to_string(), parent.to_string());
        if let Some(n) = self.left.lock().get_mut(&id) {
            *n = n.saturating_sub(1);
            if *n > 0 {
                return Ok(());
            }
        }
        let prefix = format!("{parent}/");
        if self.page(bucket, &prefix, true, "1", None).await?.files.is_empty() {
            self.put(bucket, &prefix, Bytes::new(), true).await?;
        }
        Ok(())
    }

    async fn start_parts(&self, bucket: &str, key: &str, h: Headers) -> VfsResult<String> {
        let q = [("uploads", "")];
        let r = self.ask(Method::POST, (bucket, key), &q, h, Bytes::new(), REPEAT).await?;
        match self.document(r).await?.text("UploadId") {
            "" => Err(VfsError::io("the server does not take files in parts")),
            id => Ok(id.into()),
        }
    }

    async fn end_parts(
        &self,
        (bucket, key): (&str, &str),
        id: &str,
        parts: &[(u32, String)],
        overwrite: bool,
    ) -> VfsResult<()> {
        let list: String = parts
            .iter()
            .map(|(n, tag)| {
                format!("<Part><PartNumber>{n}</PartNumber><ETag>{}</ETag></Part>", escape(tag))
            })
            .collect();
        let body = Bytes::from(format!(
            "<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{list}\
             </CompleteMultipartUpload>"
        ));
        let r = self.guarded(overwrite, async |h| {
            let q = [("uploadId", id)];
            let r = self.ask(Method::POST, (bucket, key), &q, h, body.clone(), STUBBORN).await?;
            self.document(r).await.map(drop)
        });
        match (r.await, joined(parts)) {
            (Err(e), Some(tag))
                if matches!(e.kind, Kind::AlreadyExists | Kind::NotFound)
                    && self.has(bucket, key, &tag).await =>
            {
                Ok(())
            }
            (r, _) => r,
        }
    }

    /// Parts that nobody puts together would be paid for all the time.
    async fn drop_parts(&self, bucket: &str, key: &str, id: &str) {
        let q = [("uploadId", id)];
        for wait in [0, 5, 30] {
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            let r = self.ask(Method::DELETE, (bucket, key), &q, vec![], Bytes::new(), REPEAT);
            if !matches!(r.await, Err(e) if e.kind == Kind::Connection) {
                return;
            }
        }
    }

    /// On the server. Returns what has been copied.
    async fn copy(&self, from: (&str, &str), to: (&str, &str), overwrite: bool) -> VfsResult<Head> {
        let old = self.head(from.0, from.1).await?;
        if from == to {
            return Ok(old);
        }
        if !overwrite {
            self.vacant(to.0, to.1).await?;
        }
        let source = format!("/{}/{}", from.0, encode(from.1.as_bytes(), true));
        let base = vec![
            ("x-amz-copy-source".into(), source),
            ("x-amz-copy-source-if-match".into(), old.etag.clone()),
        ];
        let changed = |e: VfsError| match e.kind {
            Kind::AlreadyExists if overwrite => VfsError::io("the file changed meanwhile"),
            _ => e,
        };
        if old.meta.size <= COPY {
            self.guarded(overwrite, async |mut h| {
                h.extend(base.clone());
                let p = Patience { again: 0, slow: 30 };
                let r = self.ask(Method::PUT, to, &[], h, Bytes::new(), p).await?;
                self.document(r).await.map(drop)
            })
            .await
            .map_err(changed)?;
            return Ok(old);
        }
        let id = self.start_parts(to.0, to.1, old.more.clone()).await?;
        let r = async {
            let mut parts = Vec::new();
            let step = COPY.max(old.meta.size.div_ceil(MAX_PARTS));
            for (n, at) in (1..).zip((0..old.meta.size).step_by(step as usize)) {
                let end = (at + step).min(old.meta.size) - 1;
                let mut h = base.clone();
                h.push(("x-amz-copy-source-range".into(), format!("bytes={at}-{end}")));
                let number = n.to_string();
                let q = [("partNumber", number.as_str()), ("uploadId", &id)];
                let r = self.ask(Method::PUT, to, &q, h, Bytes::new(), STUBBORN).await;
                let doc = self.document(r.map_err(changed)?).await?;
                parts.push((n, doc.text("ETag").to_string()));
            }
            self.end_parts(to, &id, &parts, overwrite).await
        };
        if let Err(e) = r.await {
            self.drop_parts(to.0, to.1, &id).await;
            return Err(self.why(e, to.0, to.1, overwrite).await);
        }
        Ok(old)
    }
}

/// The tag of an object made of `parts`.
fn joined(parts: &[(u32, String)]) -> Option<String> {
    let mut all = Md5::new();
    for (_, tag) in parts {
        let t = tag.trim_matches('"');
        for i in (0..32).step_by(2) {
            all.update([u8::from_str_radix(t.get(i..i + 2)?, 16).ok()?]);
        }
    }
    Some(format!("{}-{}", sigv4::hex(all.finalize()), parts.len()))
}

/// `s3.eu-west-1.amazonaws.com`
fn region_of(host: &str) -> Option<&str> {
    let r = host.strip_suffix(".amazonaws.com")?.strip_prefix("s3")?.trim_start_matches(['.', '-']);
    let r = r.strip_prefix("dualstack.").unwrap_or(r);
    (!r.is_empty()).then_some(r)
}

impl S3Vfs {
    pub fn connect(
        c: &Connection,
        o: &NetOptions,
        prompter: Arc<dyn Prompter>,
    ) -> VfsResult<(Self, String)> {
        let http = Http::new(c, o, prompter.clone())?;
        let host = http.origin.split("://").nth(1).unwrap_or_default().to_string();
        let name = c.host.to_ascii_lowercase();
        let region = match c.region.trim() {
            "" => region_of(&name).unwrap_or("us-east-1"),
            r => r,
        };
        let bucket = c.location.trim_matches('/');
        if bucket.contains('/') {
            let m = "only the name of the bucket belongs here";
            return Err(VfsError::new(Kind::InvalidInput, m).at(bucket));
        }
        let in_host = c.bucket_in_host || name.ends_with(".amazonaws.com");
        let v = Self(Arc::new(Shared {
            http,
            host,
            region: region.to_string(),
            in_host,
            secret: RwLock::new(c.password.clone()),
            left: Mutex::default(),
            both: Mutex::default(),
            plain: AtomicBool::new(false),
            c: c.clone(),
        }));
        let target = c.url();
        for attempt in 0..3 {
            if v.0.secret.read().is_empty() && !c.user.is_empty() {
                let ask = Ask {
                    kind: AskKind::Password,
                    target: target.clone(),
                    fields: vec![Field { label: "Password".into(), echo: false }],
                    retry: attempt > 0,
                };
                let a = prompter.ask(&ask).ok_or_else(VfsError::cancelled)?;
                *v.0.secret.write() = a.into_iter().next().unwrap_or_default();
            }
            let r = match bucket {
                "" => v.read_dir(&v.root()).map(drop),
                b => block(v.0.page(b, "", true, "1", None)).map(drop),
            };
            match r {
                Ok(()) => return Ok((v, "/".into())),
                Err(e) if e.kind == Kind::Auth && attempt < 2 && !c.user.is_empty() => {
                    *v.0.secret.write() = Secret::default();
                }
                Err(mut e) => {
                    if bucket.is_empty() && e.kind == Kind::PermissionDenied {
                        e.message +=
                            "; this key may only be allowed to use one bucket, enter its name";
                    }
                    return Err(e.at(&target));
                }
            }
        }
        unreachable!("the last attempt returns")
    }
}

impl Vfs for S3Vfs {
    fn id(&self) -> String {
        crate::way::web_id(&self.0.c)
    }
    fn label(&self) -> String {
        self.0.c.label()
    }
    fn address(&self, path: &VfsPath) -> Option<String> {
        crate::way::address(&self.0.c, path)
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities {
            write: true,
            rename: true,
            rename_copies: true,
            read_from: true,
            atomic_create: true,
            remote: true,
            ..VfsCapabilities::READ_ONLY
        }
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }

    fn read_dir(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        let s = &self.0;
        let Place::Key(bucket, key) = s.place(path)? else {
            let list = block(async {
                let r = s.ask(Method::GET, ("", ""), &[], vec![], Bytes::new(), REPEAT).await?;
                s.document(r).await
            })?;
            let buckets = list.get("Buckets").into_iter().flat_map(|b| b.all("Bucket"));
            let entry = |b: &Node| FileEntry::new(path.join(b.text("Name")), dir());
            return Ok(buckets.map(entry).collect());
        };
        let prefix = if key.is_empty() { String::new() } else { format!("{key}/") };
        let mut out = Vec::new();
        let (mut marked, mut hidden) = (key.is_empty(), 0);
        let (mut names, mut both) = ([HashSet::new(), HashSet::new()], HashSet::new());
        let mut next = None;
        loop {
            let p = block(s.page(&bucket, &prefix, false, "1000", next.as_deref()))
                .map_err(|e| e.at(path))?;
            let dirs = p.dirs.into_iter().map(|d| (d, dir()));
            for (name, meta) in dirs.chain(p.files) {
                let n = name.strip_prefix(&prefix).unwrap_or(&name);
                match n.strip_suffix('/').unwrap_or(n) {
                    // The directory itself.
                    "" if n.is_empty() => marked = true,
                    // `a//b` and `a/../b` cannot be reached by a path, and must
                    // not lead anywhere else on this computer.
                    "" | "." | ".." => hidden += 1,
                    n => {
                        let i = usize::from(meta.is_dir());
                        names[i].insert(n.to_string());
                        if names[1 - i].contains(n) {
                            both.insert((bucket.clone(), format!("{prefix}{n}")));
                        }
                        out.push(FileEntry::new(path.join(n), meta));
                    }
                }
            }
            next = p.next;
            if next.is_none() {
                break;
            }
        }
        if out.is_empty() && hidden == 0 && !marked && !block(s.is_real_dir(&bucket, &key))? {
            return Err(missing().at(path));
        }
        {
            let mut known = s.both.lock();
            known.retain(|(b, k)| {
                *b != bucket || k.strip_prefix(&prefix).is_none_or(|n| n.contains('/'))
            });
            known.extend(both);
        }
        // One that is marked stays by itself.
        let left = if marked { usize::MAX } else { out.len() + hidden };
        s.left.lock().insert((bucket, key), left);
        Ok(out)
    }

    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        match self.0.place(path)? {
            Place::Root => Ok(dir()),
            Place::Key(b, k) => block(async {
                self.0.unique(&b, &k)?;
                match self.0.metadata(&b, &k).await {
                    Err(e) if e.kind == Kind::NotFound && self.0.is_real_dir(&b, &k).await? => {
                        Ok(dir())
                    }
                    r => r,
                }
            })
            .map_err(|e| e.at(path)),
        }
    }

    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        let (b, k) = self.0.object(path)?;
        let h = match offset {
            0 => vec![],
            n => vec![("range".into(), format!("bytes={n}-"))],
        };
        match block(self.0.ask(Method::GET, (&b, &k), &[], h, Bytes::new(), REPEAT)) {
            Ok(r) => {
                let skip = if r.status() == StatusCode::PARTIAL_CONTENT { 0 } else { offset };
                self.0.http.reader(r, skip).map_err(|e| e.at(path))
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
        let (bucket, key) = self.0.object(path)?;
        self.0.unique(&bucket, &key).map_err(|e| e.at(path))?;
        if !o.overwrite {
            block(self.0.vacant(&bucket, &key)).map_err(|e| e.at(path))?;
        }
        // All parts have to be of the same size for some services.
        let part = match o.size_hint {
            Some(n) => PART.max(n.div_ceil(MAX_PARTS).next_multiple_of(1 << 20)),
            None => 4 * PART,
        };
        Ok(Box::new(Writer {
            s: self.0.clone(),
            bucket,
            key,
            part: part as usize,
            overwrite: o.overwrite,
            buffer: BytesMut::new(),
            id: None,
            sending: JoinSet::new(),
            next: 1,
            sent: Vec::new(),
        }))
    }

    fn mkdir(&self, path: &VfsPath) -> VfsResult<()> {
        let (b, k) = self.0.object(path)?;
        block(async {
            self.0.vacant(&b, &k).await?;
            self.0.put(&b, &format!("{k}/"), Bytes::new(), false).await
        })
        .map_err(|e| e.at(path))
    }

    fn remove_file(&self, path: &VfsPath) -> VfsResult<()> {
        let (b, k) = self.0.object(path)?;
        self.0.unique(&b, &k).map_err(|e| e.at(path))?;
        block(async {
            // Deleting what is not there succeeds.
            self.0.head(&b, &k).await?;
            self.0.delete(&b, &k).await?;
            self.0.gone(&b, &k).await
        })
        .map_err(|e| e.at(path))
    }

    fn remove_dir(&self, path: &VfsPath) -> VfsResult<()> {
        let (b, k) = self.0.object(path)?;
        let prefix = format!("{k}/");
        self.0.unique(&b, &k).map_err(|e| e.at(path))?;
        block(async {
            let p = self.0.page(&b, &prefix, true, "2", None).await?;
            if p.files.iter().any(|f| f.0 != prefix) {
                return Err(VfsError::new(Kind::DirectoryNotEmpty, "the directory is not empty"));
            }
            if p.files.is_empty() && !self.0.is_real_dir(&b, &k).await? {
                return Err(missing());
            }
            self.0.delete(&b, &prefix).await?;
            self.0.left.lock().remove(&(b.clone(), k.clone()));
            self.0.gone(&b, &k).await
        })
        .map_err(|e| e.at(path))
    }

    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        let (a, b) = (self.0.object(from)?, self.0.object(to)?);
        if a == b {
            return Ok(());
        }
        self.0.unique(&a.0, &a.1).map_err(|e| e.at(from))?;
        self.0.unique(&b.0, &b.1).map_err(|e| e.at(to))?;
        block(async {
            let by_copy = || {
                let m = "directories can only be moved file by file here";
                VfsError::new(Kind::CrossDevice, m)
            };
            if self.0.metadata(&a.0, &a.1).await?.is_dir() {
                return Err(by_copy());
            }
            let (a, b) = ((a.0.as_str(), a.1.as_str()), (b.0.as_str(), b.1.as_str()));
            let old = match self.0.copy(a, b, overwrite).await {
                Err(e) if e.kind == Kind::Unsupported => return Err(by_copy()),
                r => r?,
            };
            // The copy may have taken long.
            if self.0.head(a.0, a.1).await?.etag != old.etag {
                return Err(VfsError::io("the file changed while it was being moved, both stay"));
            }
            self.0.delete(a.0, a.1).await?;
            self.0.gone(a.0, a.1).await
        })
        .map_err(|e| e.at(from))
    }

    fn copy_file(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        let (a, b) = (self.0.object(from)?, self.0.object(to)?);
        if a == b {
            return Err(exists().at(to));
        }
        self.0.unique(&a.0, &a.1).map_err(|e| e.at(from))?;
        self.0.unique(&b.0, &b.1).map_err(|e| e.at(to))?;
        block(self.0.copy((&a.0, &a.1), (&b.0, &b.1), overwrite)).map(drop).map_err(|e| e.at(from))
    }
}

struct Writer {
    s: Arc<Shared>,
    bucket: String,
    key: String,
    part: usize,
    overwrite: bool,
    buffer: BytesMut,
    /// Of an upload in parts.
    id: Option<String>,
    sending: JoinSet<VfsResult<(u32, String)>>,
    next: u32,
    sent: Vec<(u32, String)>,
}

impl Writer {
    async fn collect(&mut self, most: usize) -> VfsResult<()> {
        while self.sending.len() > most {
            if let Some(r) = self.sending.join_next().await {
                self.sent.push(r.map_err(|e| VfsError::io(e.to_string()))??);
            }
        }
        Ok(())
    }

    async fn why(&self, e: VfsError) -> VfsError {
        self.s.why(e, &self.bucket, &self.key, self.overwrite).await
    }

    async fn send_part(&mut self) -> VfsResult<()> {
        let id = match &self.id {
            Some(id) => id.clone(),
            None => {
                let id = self.s.start_parts(&self.bucket, &self.key, vec![]).await?;
                self.id.insert(id).clone()
            }
        };
        if u64::from(self.next) > MAX_PARTS {
            return Err(VfsError::io("the file is too large to be sent without knowing its size"));
        }
        self.collect(PARALLEL - 1).await?;
        let (s, bucket, key) = (self.s.clone(), self.bucket.clone(), self.key.clone());
        let (n, data) = (self.next, self.buffer.split().freeze());
        self.next += 1;
        self.sending.spawn_on(
            async move {
                let number = n.to_string();
                let q = [("partNumber", number.as_str()), ("uploadId", &id)];
                let r = s.ask(Method::PUT, (&bucket, &key), &q, vec![], data, STUBBORN).await?;
                match header(&r, "etag") {
                    "" => Err(VfsError::io("the server does not confirm a part")),
                    tag => Ok((n, tag.to_string())),
                }
            },
            RUNTIME.handle(),
        );
        Ok(())
    }
}

impl Writer {
    fn push(&mut self, b: &[u8], check: &dyn Fn(u64) -> VfsResult<()>) -> VfsResult<usize> {
        if self.buffer.len() == self.part {
            block(http::unless(check, async {
                match self.send_part().await {
                    Err(e) => Err(self.why(e).await),
                    r => r,
                }
            }))?;
        }
        let n = b.len().min(self.part - self.buffer.len());
        self.buffer.extend_from_slice(&b[..n]);
        Ok(n)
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
        block(http::unless(check, async {
            if self.id.is_some() {
                let r = match self.send_part().await {
                    Ok(()) => self.collect(0).await,
                    e => e,
                };
                if let Err(e) = r {
                    return Err(self.why(e).await);
                }
                self.sent.sort();
            }
            if !self.overwrite {
                match self.s.head(&self.bucket, &self.key).await {
                    Ok(_) => return Err(exists()),
                    Err(e) if e.kind == Kind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            let Some(id) = &self.id else {
                let data = self.buffer.split().freeze();
                return self.s.put(&self.bucket, &self.key, data, self.overwrite).await;
            };
            let at = (self.bucket.as_str(), self.key.as_str());
            if let Err(e) = self.s.end_parts(at, id, &self.sent, self.overwrite).await {
                return Err(self.why(e).await);
            }
            self.id = None;
            Ok(())
        }))
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let (s, bucket, key) = (self.s.clone(), self.bucket.clone(), self.key.clone());
            let mut sending = std::mem::take(&mut self.sending);
            http::detach(async move {
                // A part that arrives later would stay.
                sending.shutdown().await;
                s.drop_parts(&bucket, &key, &id).await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions() {
        assert_eq!(region_of("s3.eu-west-1.amazonaws.com"), Some("eu-west-1"));
        assert_eq!(region_of("s3-us-west-2.amazonaws.com"), Some("us-west-2"));
        assert_eq!(region_of("s3.dualstack.eu-west-1.amazonaws.com"), Some("eu-west-1"));
        assert_eq!(region_of("s3.amazonaws.com"), None);
        assert_eq!(region_of("minio.example"), None);
    }

    #[test]
    fn errors() {
        let e = |code: &str, status| {
            let x = format!("<Error><Code>{code}</Code><Message>m</Message></Error>");
            let status = StatusCode::from_u16(status).unwrap();
            refused(status, xml(x.as_bytes()).unwrap().get("Error")).kind
        };
        assert_eq!(e("NoSuchBucket", 404), Kind::NotFound);
        assert_eq!(e("InvalidAccessKeyId", 403), Kind::Auth);
        assert_eq!(e("AccessDenied", 403), Kind::PermissionDenied);
        assert_eq!(e("Unheard", 412), Kind::AlreadyExists);
        assert_eq!(e("InternalError", 200), Kind::Connection);
        assert_eq!(refused(StatusCode::NOT_FOUND, None).kind, Kind::NotFound);
    }

    #[test]
    fn tags_of_joined_objects() {
        // Two parts, `a` and `b`.
        let tag = |t: &str| format!("\"{t}\"");
        let parts = [
            (1, tag("0cc175b9c0f1b6a831c399e269772661")),
            (2, tag("92eb5ffee6ae2fec3ad71c777531578f")),
        ];
        let all =
            Md5::new().chain_update(Md5::digest("a")).chain_update(Md5::digest("b")).finalize();
        assert_eq!(joined(&parts), Some(format!("{}-2", sigv4::hex(all))));
        assert_eq!(joined(&[(1, "č".into())]), None);
    }
}
