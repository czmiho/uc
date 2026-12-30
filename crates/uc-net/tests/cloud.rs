//! Google Drive and OneDrive against a small server that behaves as their
//! documentation says. Real accounts are not needed.

mod common;

use common::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    time::Duration,
};
use uc_core::{VfsErrorKind as K, *};
use uc_net::*;
use uc_vault::{Connection, Protocol, Secret};

const FOLDER: &str = "application/vnd.google-apps.folder";

#[derive(Clone, Default)]
struct Node {
    id: String,
    name: String,
    parent: String,
    mime: String,
    data: Vec<u8>,
    modified: String,
    trashed: bool,
    target: String,
    /// Somebody else's directory.
    shared: bool,
}

#[derive(Default)]
struct Session {
    /// Replaces this one, or creates another.
    id: Option<String>,
    parent: String,
    name: String,
    data: Vec<u8>,
    fail: bool,
}

#[derive(Default)]
struct State {
    nodes: Vec<Node>,
    sessions: HashMap<String, Session>,
    count: usize,
    origin: String,
    /// Valid tokens, and the challenge of the code that was given out.
    access: String,
    refresh: String,
    challenge: String,
    /// What was asked: method and path.
    log: Vec<String>,
    /// So many of the next requests to the interface are refused as too many.
    busy: usize,
    /// Take only this much of the next part, then break the connection.
    cut: Option<usize>,
    /// Break it after the last part is stored.
    lose_answer: bool,
    quota_full: bool,
    /// The token expires while the next part is on its way.
    expires: bool,
    /// Lists have no files in them, not even an empty list.
    broken: bool,
    /// The user does not agree.
    deny: bool,
    page: usize,
}

struct Cloud(Arc<Mutex<State>>);

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct Reply(u16, Vec<(&'static str, String)>, Vec<u8>);

fn ok(v: Value) -> Reply {
    Reply(200, vec![], v.to_string().into_bytes())
}
fn google_error(status: u16, reason: &str) -> Reply {
    let e = json!({ "errors": [{ "reason": reason }], "code": status, "message": reason });
    Reply(status, vec![], json!({ "error": e }).to_string().into_bytes())
}
fn graph_error(status: u16, code: &str) -> Reply {
    let e = json!({ "error": { "code": code, "message": code } });
    Reply(status, vec![], e.to_string().into_bytes())
}

fn decode(s: &str) -> String {
    let (mut out, mut b) = (Vec::new(), s.bytes());
    while let Some(c) = b.next() {
        if c == b'%' {
            let h = [b.next().unwrap(), b.next().unwrap()];
            out.push(u8::from_str_radix(std::str::from_utf8(&h).unwrap(), 16).unwrap());
        } else {
            out.push(c);
        }
    }
    String::from_utf8(out).unwrap()
}

fn fields(s: &str) -> HashMap<String, String> {
    let pairs = s.split('&').filter_map(|p| p.split_once('='));
    pairs.map(|(k, v)| (decode(k), decode(v))).collect()
}

fn now() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    stamp(t.as_secs())
}

/// RFC 3339 without a library, good for this century.
fn stamp(s: u64) -> String {
    let (mut days, rest) = (s / 86400, s % 86400);
    let mut year = 1970;
    let long = |y: u64| y % 4 == 0;
    while days >= 365 + u64::from(long(year)) {
        days -= 365 + u64::from(long(year));
        year += 1;
    }
    let mut month = 1;
    for n in [31, 28 + u64::from(long(year)), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if days < n {
            break;
        }
        days -= n;
        month += 1;
    }
    let (h, m, s) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{year}-{month:02}-{:02}T{h:02}:{m:02}:{s:02}.000Z", days + 1)
}

impl State {
    fn new_id(&mut self) -> String {
        self.count += 1;
        format!("id-0000000{:08}", self.count)
    }
    fn add(&mut self, parent: &str, name: &str, mime: &str, data: &[u8]) -> String {
        let id = self.new_id();
        self.nodes.push(Node {
            id: id.clone(),
            name: name.into(),
            parent: parent.into(),
            mime: mime.into(),
            data: data.into(),
            modified: now(),
            ..Default::default()
        });
        id
    }
    fn node(&mut self, id: &str) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }
    fn children(&self, dir: &str) -> Vec<Node> {
        self.nodes.iter().filter(|n| n.parent == dir && !n.trashed).cloned().collect()
    }
    /// Finds a file as OneDrive does, where the case does not matter.
    fn walk(&self, path: &str) -> Option<Node> {
        let mut at = self.nodes[0].clone();
        for name in path.split('/').filter(|n| !n.is_empty()) {
            let mut all = self.children(&at.id).into_iter();
            at = all.find(|n| n.name.to_lowercase() == name.to_lowercase())?;
        }
        Some(at)
    }

    fn token(&mut self, r: &Request) -> Reply {
        let f = fields(&String::from_utf8_lossy(&r.body));
        let bad = |e: &str| {
            let v = json!({ "error": e, "error_description": format!("{e} said") });
            Reply(400, vec![], v.to_string().into_bytes())
        };
        assert_eq!(f["client_id"], "my-client");
        // A public client must not send one to Microsoft.
        assert_eq!(f.contains_key("client_secret"), r.path.starts_with("/google"));
        match f["grant_type"].as_str() {
            "authorization_code" => {
                let hash =
                    ring::digest::digest(&ring::digest::SHA256, f["code_verifier"].as_bytes());
                use base64::Engine;
                let hash = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash);
                if f["code"] != "the/code" || hash != self.challenge {
                    return bad("invalid_grant");
                }
            }
            "refresh_token" if f["refresh_token"] == self.refresh => {}
            _ => return bad("invalid_grant"),
        }
        self.count += 1;
        self.access = format!("access-{}", self.count);
        self.refresh = format!("refresh-{}", self.count);
        let scope = match r.path.starts_with("/google") {
            true => "https://www.googleapis.com/auth/drive",
            false => "Files.ReadWrite",
        };
        ok(json!({
            "access_token": self.access, "refresh_token": self.refresh,
            "expires_in": 3599, "scope": scope, "token_type": "Bearer",
        }))
    }

    /// `None` breaks the connection.
    fn part(&mut self, id: &str, r: &Request) -> Option<Reply> {
        let google = r.path.starts_with("/google");
        if r.method == "DELETE" {
            self.sessions.remove(id);
            return Some(Reply(if google { 499 } else { 204 }, vec![], vec![]));
        }
        if !self.sessions.contains_key(id) {
            return Some(Reply(404, vec![], vec![]));
        }
        let have = |s: &Session| match google {
            true if s.data.is_empty() => Reply(308, vec![], vec![]),
            true => Reply(308, vec![("range", format!("bytes=0-{}", s.data.len() - 1))], vec![]),
            false => {
                let v = json!({ "nextExpectedRanges": [format!("{}-", s.data.len())] });
                Reply(202, vec![], v.to_string().into_bytes())
            }
        };
        let cut = self.cut.take();
        let s = self.sessions.get_mut(id).unwrap();
        if r.method == "GET" {
            let mut state = have(s);
            state.0 = 200;
            return Some(state);
        }
        let range = r.headers["content-range"].strip_prefix("bytes ").unwrap().to_string();
        let (range, total) = range.split_once('/').unwrap();
        if range == "*" {
            return Some(have(s));
        }
        let (from, to) = range.split_once('-').unwrap();
        let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
        assert_eq!(to + 1 - from, r.body.len());
        if from != s.data.len() {
            return Some(graph_error(416, "invalidRange"));
        }
        if let Some(n) = cut {
            s.data.extend(&r.body[..n]);
            return None;
        }
        s.data.extend(&r.body);
        if total.parse() != Ok(s.data.len()) {
            assert_eq!((to + 1) % (320 << 10), 0);
            return Some(have(s));
        }
        let s = self.sessions.remove(id).unwrap();
        let taken = self.children(&s.parent).into_iter().find(|n| n.name == s.name);
        let id = match (s.id.or(taken.map(|n| n.id)), s.fail) {
            (Some(_), true) => return Some(graph_error(409, "nameAlreadyExists")),
            (Some(id), _) => {
                let n = self.node(&id).unwrap();
                (n.data, n.modified) = (s.data, now());
                id
            }
            (None, _) => self.add(&s.parent, &s.name, "application/octet-stream", &s.data),
        };
        if std::mem::take(&mut self.lose_answer) {
            return None;
        }
        Some(Reply(201, vec![], json!({ "id": id }).to_string().into_bytes()))
    }

    /// The address for the parts.
    fn session(&mut self, path: &str, s: Session) -> String {
        let id = self.new_id();
        self.sessions.insert(id.clone(), s);
        format!("{}/{path}/{id}", self.origin)
    }

    fn google(&mut self, r: &Request) -> Reply {
        let kinds: HashMap<_, _> =
            self.nodes.iter().map(|n| (n.id.clone(), n.mime.clone())).collect();
        let about = |n: &Node| {
            let mut v = json!({ "id": n.id, "name": n.name, "mimeType": n.mime,
                "modifiedTime": n.modified });
            if n.mime == "application/vnd.google-apps.shortcut" {
                let mime = kinds.get(&n.target);
                v["shortcutDetails"] = json!({ "targetId": n.target, "targetMimeType": mime });
            } else if n.mime != FOLDER {
                v["size"] = n.data.len().to_string().into();
            }
            v
        };
        let body: Value = serde_json::from_slice(&r.body).unwrap_or_default();
        let upload = r.path.starts_with("/google/upload");
        let path = r.path.rsplit_once("/drive/v3").unwrap().1.to_string();
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let name = || body["name"].as_str().unwrap().to_string();
        match (r.method.as_str(), &parts[..]) {
            ("GET", ["about"]) => ok(json!({
                "user": { "emailAddress": "joe@example.com" },
                "storageQuota": { "limit": "1000", "usage": "300" },
            })),
            ("GET", ["files"]) => {
                let q = &r.query["q"];
                let (dir, rest) = q.strip_prefix('\'').unwrap().split_once('\'').unwrap();
                if self.node(dir).is_none() {
                    return google_error(404, "notFound");
                }
                let rest = rest.strip_prefix(" in parents and trashed = false").unwrap();
                let names: Vec<String> = rest
                    .split("name = ")
                    .skip(1)
                    .map(|n| n.trim_end_matches([')', ' ']).trim_end_matches(" or"))
                    .map(|n| n[1..n.len() - 1].replace("\\'", "'").replace("\\\\", "\\"))
                    .collect();
                let mut l = self.children(dir);
                // The real one does not care about the case.
                l.retain(|n| {
                    let same = |x: &String| x.to_lowercase() == n.name.to_lowercase();
                    names.is_empty() || names.iter().any(same)
                });
                let from: usize = r.query.get("pageToken").map_or(0, |t| t.parse().unwrap());
                let page: Vec<_> = l.iter().skip(from).take(self.page).map(about).collect();
                let mut v = json!({ "files": page });
                if from + self.page < l.len() {
                    v["nextPageToken"] = (from + self.page).to_string().into();
                }
                ok(v)
            }
            ("POST", ["files"]) => {
                let parent = body["parents"][0].as_str().unwrap().to_string();
                if upload {
                    let s = Session { parent, name: name(), ..Default::default() };
                    let url = self.session("google/upload/drive/v3/session", s);
                    return Reply(200, vec![("location", url)], vec![]);
                }
                let id = self.add(&parent, &name(), body["mimeType"].as_str().unwrap(), b"");
                ok(about(self.node(&id).unwrap()))
            }
            ("GET", ["files", "root"]) => ok(json!({ "id": self.nodes[0].id })),
            ("GET", ["files", id, "export"]) => {
                let to = r.query["mimeType"].clone();
                assert!(self.node(id).is_some());
                Reply(200, vec![], format!("made as {}", &to[to.len() - 8..]).into_bytes())
            }
            ("POST", ["files", id, "copy"]) => {
                let n = self.node(id).unwrap().clone();
                let id = self.add(body["parents"][0].as_str().unwrap(), &name(), &n.mime, &n.data);
                ok(json!({ "id": id }))
            }
            ("PATCH", ["files", id]) if upload => {
                if r.query["uploadType"] == "media" {
                    self.node(id).unwrap().data = r.body.clone();
                    return ok(json!({}));
                }
                let s = Session { id: Some(id.to_string()), ..Default::default() };
                let url = self.session("google/upload/drive/v3/session", s);
                Reply(200, vec![("location", url)], vec![])
            }
            ("PATCH", ["files", id]) => {
                let Some(n) = self.node(id) else { return google_error(404, "notFound") };
                if let Some(x) = body["name"].as_str() {
                    n.name = x.into();
                }
                if let Some(x) = body["modifiedTime"].as_str() {
                    n.modified = x.into();
                }
                n.trashed |= body["trashed"] == true;
                if let Some(x) = r.query.get("addParents") {
                    assert_eq!(n.parent, r.query["removeParents"]);
                    n.parent = x.clone();
                }
                ok(json!({ "id": id }))
            }
            ("GET", ["files", id]) => {
                let Some(n) = self.node(id).map(|n| n.clone()) else {
                    return google_error(404, "notFound");
                };
                if r.query.get("alt").is_some_and(|a| a == "media") {
                    return content(&n.data, r);
                }
                ok(about(&n))
            }
            _ => panic!("{} {}", r.method, r.path),
        }
    }

    fn microsoft(&mut self, r: &Request) -> Reply {
        let about = |n: &Node| {
            let mut v = json!({ "id": n.id, "name": n.name, "size": n.data.len(),
                "lastModifiedDateTime": "2020-01-01T00:00:00Z",
                "fileSystemInfo": { "lastModifiedDateTime": n.modified } });
            match n.shared {
                true => v["remoteItem"] = json!({ "id": "x", "folder": {} }),
                false => v[if n.mime == FOLDER { "folder" } else { "file" }] = json!({}),
            }
            v
        };
        let body: Value = serde_json::from_slice(&r.body).unwrap_or_default();
        let path = r.path.strip_prefix("/microsoft/v1.0/me/drive").unwrap();
        if path.is_empty() {
            return ok(json!({
                "id": "drive1", "owner": { "user": { "displayName": "Joe K" } },
                "quota": { "total": 1000, "remaining": 700 },
            }));
        }
        let missing = || graph_error(404, "itemNotFound");
        let (node, what, parent, name) = if let Some(p) = path.strip_prefix("/root:") {
            let (p, what) = p.split_once(":/").unwrap_or((p, ""));
            let (dir, name) = p.rsplit_once('/').unwrap();
            (self.walk(p), what, self.walk(dir), name.to_string())
        } else if let Some(what) = path.strip_prefix("/root") {
            (self.walk(""), what.trim_start_matches('/'), None, String::new())
        } else {
            let (id, what) = path
                .strip_prefix("/items/")
                .unwrap()
                .split_once('/')
                .unwrap_or((path.strip_prefix("/items/").unwrap(), ""));
            (self.node(id).cloned(), what, None, String::new())
        };
        let fail = |b: &str| b == "fail";
        match (r.method.as_str(), what) {
            ("POST", "createUploadSession") => {
                let Some(parent) = parent else { return missing() };
                let how = body["item"]["@microsoft.graph.conflictBehavior"].as_str().unwrap();
                let s = Session { parent: parent.id, name, fail: fail(how), ..Default::default() };
                let url = self.session("microsoft/upload", s);
                ok(json!({ "uploadUrl": url }))
            }
            ("PUT", "content") => {
                assert!(r.body.is_empty());
                let how = &r.query["@microsoft.graph.conflictBehavior"];
                match (node, parent) {
                    (Some(_), _) if fail(how) => graph_error(409, "nameAlreadyExists"),
                    (Some(n), _) => {
                        self.node(&n.id).unwrap().data.clear();
                        ok(json!({}))
                    }
                    (None, Some(p)) => ok(json!({ "id": self.add(&p.id, &name, "x", b"") })),
                    _ => missing(),
                }
            }
            (_, _) if node.is_none() => missing(),
            ("GET", "") => ok(about(&node.unwrap())),
            ("GET", "children") => {
                let l = self.children(&node.unwrap().id);
                let from: usize = r.query.get("skip").map_or(0, |t| t.parse().unwrap());
                let page: Vec<_> = l.iter().skip(from).take(self.page).map(about).collect();
                let mut v = json!({ "value": page });
                if from + self.page < l.len() {
                    let next = format!("{}{}?skip={}", self.origin, r.path, from + self.page);
                    v["@odata.nextLink"] = next.into();
                }
                ok(v)
            }
            ("GET", "content") => {
                let url = format!("{}/microsoft/file/{}", self.origin, node.unwrap().id);
                Reply(302, vec![("location", url)], vec![])
            }
            ("POST", "children") => {
                let (dir, name) = (node.unwrap().id, body["name"].as_str().unwrap());
                if self.children(&dir).iter().any(|n| n.name == name) {
                    return graph_error(409, "nameAlreadyExists");
                }
                ok(json!({ "id": self.add(&dir, name, FOLDER, b"") }))
            }
            ("POST", "copy") => {
                let (n, dir) = (node.unwrap(), body["parentReference"]["id"].as_str().unwrap());
                assert_eq!(body["parentReference"]["driveId"], "drive1");
                self.add(dir, body["name"].as_str().unwrap(), &n.mime, &n.data);
                let url = format!("{}/microsoft/monitor/2", self.origin);
                Reply(202, vec![("location", url)], vec![])
            }
            ("PATCH", "") => {
                let n = self.node(&node.unwrap().id).unwrap();
                if let Some(x) = body["name"].as_str() {
                    n.name = x.into();
                }
                if let Some(x) = body["parentReference"]["id"].as_str() {
                    n.parent = x.into();
                }
                if let Some(x) = body["fileSystemInfo"]["lastModifiedDateTime"].as_str() {
                    n.modified = x.into();
                }
                ok(json!({}))
            }
            ("DELETE", "") => {
                self.node(&node.unwrap().id).unwrap().trashed = true;
                Reply(204, vec![], vec![])
            }
            _ => panic!("{} {}", r.method, r.path),
        }
    }

    fn answer(&mut self, r: &Request) -> Option<Reply> {
        self.log.push(format!("{} {}", r.method, r.path));
        let google = r.path.starts_with("/google");
        if r.path.ends_with("/auth") || r.path.ends_with("/authorize") {
            let q = &r.query;
            assert_eq!((&*q["response_type"], &*q["code_challenge_method"]), ("code", "S256"));
            assert_eq!(q["client_id"], "my-client");
            self.challenge = q["code_challenge"].clone();
            let what = if self.deny { "error=access_denied" } else { "code=the%2Fcode" };
            let to = format!("{}/?state={}&{what}", q["redirect_uri"], q["state"]);
            return Some(Reply(302, vec![("location", to)], vec![]));
        }
        if r.path.ends_with("/token") {
            return Some(self.token(r));
        }
        if let Some(id) = r.path.strip_prefix("/google/upload/drive/v3/session/") {
            if std::mem::take(&mut self.expires) {
                self.access = "another".into();
            }
            if r.headers.get("authorization") != Some(&format!("Bearer {}", self.access)) {
                return Some(Reply(401, vec![], b"{}".to_vec()));
            }
            return self.part(id, r);
        }
        let signed = r.headers.get("authorization").cloned();
        if let Some(p) = r.path.strip_prefix("/microsoft/") {
            let free = ["upload/", "file/", "monitor/"].iter().any(|x| p.starts_with(x));
            // The token must not leave the interface.
            assert_eq!(signed.is_none(), free, "{}", r.path);
            if let Some(id) = p.strip_prefix("upload/") {
                return self.part(id, r);
            }
            if let Some(id) = p.strip_prefix("file/") {
                let n = self.node(id).unwrap().clone();
                return Some(content(&n.data, r));
            }
            if p.strip_prefix("monitor/").is_some() {
                self.count += 1;
                let done = self.count % 2 == 0;
                let status = if done { "completed" } else { "inProgress" };
                return Some(Reply(202, vec![], json!({"status": status}).to_string().into()));
            }
        }
        if signed != Some(format!("Bearer {}", self.access)) {
            return Some(Reply(401, vec![], b"{}".to_vec()));
        }
        if self.busy > 0 {
            self.busy -= 1;
            return Some(match google {
                true => google_error(403, "userRateLimitExceeded"),
                false => graph_error(429, "tooManyRequests"),
            });
        }
        if self.quota_full && r.path.contains("pload") {
            return Some(match google {
                true => google_error(403, "storageQuotaExceeded"),
                false => graph_error(507, "quotaLimitReached"),
            });
        }
        let list = r.path.ends_with("/files") || r.path.ends_with("/children");
        if self.broken && list && r.method == "GET" {
            return Some(ok(json!({})));
        }
        Some(if google { self.google(r) } else { self.microsoft(r) })
    }
}

fn content(data: &[u8], r: &Request) -> Reply {
    let Some(range) = r.headers.get("range") else { return Reply(200, vec![], data.into()) };
    let from: usize =
        range.strip_prefix("bytes=").unwrap().strip_suffix('-').unwrap().parse().unwrap();
    if from >= data.len() {
        return google_error(416, "requestedRangeNotSatisfiable");
    }
    Reply(206, vec![], data[from..].into())
}

fn serve(s: TcpStream, state: &Mutex<State>) -> Option<()> {
    let mut input = BufReader::new(s.try_clone().ok()?);
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let mut words = line.split(' ');
        let (method, target) = (words.next()?.to_string(), words.next()?.to_string());
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            input.read_line(&mut line).ok()?;
            let Some((k, v)) = line.trim_end().split_once(": ") else { break };
            headers.insert(k.to_lowercase(), v.to_string());
        }
        let n = headers.get("content-length").map_or(0, |n| n.parse().unwrap());
        let mut body = vec![0; n];
        input.read_exact(&mut body).ok()?;
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let r = Request { method, path: decode(path), query: fields(query), headers, body };
        let Reply(status, headers, body) = state.lock().unwrap().answer(&r)?;
        let mut out = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\n", body.len());
        for (k, v) in headers {
            out += &format!("{k}: {v}\r\n");
        }
        let mut s = &s;
        s.write_all(format!("{out}\r\n").as_bytes()).ok()?;
        s.write_all(&body).ok()?;
        if r.headers.get("connection").is_some_and(|c| c == "close") {
            return None;
        }
    }
}

impl Cloud {
    fn start() -> Self {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = State {
            origin: format!("http://{}", l.local_addr().unwrap()),
            page: 3,
            ..Default::default()
        };
        s.add("", "root", FOLDER, b"");
        let state = Arc::new(Mutex::new(s));
        let all = state.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let state = all.clone();
                std::thread::spawn(move || serve(c, &state));
            }
        });
        Self(state)
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
    fn options(&self) -> NetOptions {
        NetOptions { cloud_server: Some(self.state().origin.clone()), ..options("/none".as_ref()) }
    }
    fn connection(&self, protocol: Protocol) -> Connection {
        self.state().refresh = "refresh-0".into();
        Connection {
            protocol,
            client_id: "my-client".into(),
            client_secret: Secret::new("my-secret"),
            token: Secret::new("refresh-0"),
            ..Default::default()
        }
    }
    fn open(&self, protocol: Protocol) -> VfsRef {
        let c = self.connection(protocol);
        connect(&c, &self.options(), Script::new(false, &[])).unwrap().0
    }
}

const BOTH: [Protocol; 2] = [Protocol::GoogleDrive, Protocol::OneDrive];

fn at(p: &str) -> VfsPath {
    VfsPath::posix(p)
}

#[test]
fn both_behave_like_any_other_disk() {
    for p in BOTH {
        let cloud = Cloud::start();
        let v = cloud.open(p);
        conformance(&*v, &v.root());
        let s = v.space(&v.root()).unwrap().unwrap();
        assert_eq!((s.total, s.free), (1000, 700));
        let label = v.label();
        assert!(["gdrive://joe@example.com", "onedrive://Joe K"].contains(&&*label), "{label}");
        // Nothing is ever lost, and no unfinished file stays there.
        std::thread::sleep(Duration::from_millis(200));
        let s = cloud.state();
        assert!(s.sessions.is_empty());
        assert!(s.nodes.iter().skip(1).all(|n| n.trashed));
    }
}

fn ask(server: &str, target: &str) -> String {
    let mut s = TcpStream::connect(server.replace("localhost", "127.0.0.1")).unwrap();
    write!(s, "GET {target} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n").unwrap();
    let mut a = String::new();
    s.read_to_string(&mut a).unwrap();
    a
}

/// The user looks at the page and the browser goes back.
fn browser(url: String) {
    let (server, page) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let answer = ask(server, &format!("/{page}"));
    let back = answer.lines().find_map(|l| l.strip_prefix("location: http://")).unwrap();
    let (here, target) = back.split_once('/').unwrap();
    let wanted = if page.starts_with("google") { "127.0.0.1:" } else { "localhost:" };
    assert!(here.starts_with(wanted), "{here}");
    // An idle connection, an icon and a stranger do no harm.
    let _idle = TcpStream::connect(here.replace("localhost", "127.0.0.1")).unwrap();
    assert!(ask(here, "/favicon.ico").contains("404"));
    assert!(ask(here, "/?code=evil&state=guess").contains("404"));
    let a = ask(here, &format!("/{target}"));
    assert!(a.contains(if target.contains("error=") { "access_denied" } else { "can be closed" }));
}

#[test]
fn signs_in_with_the_browser() {
    for p in BOTH {
        let cloud = Cloud::start();
        let mut c = cloud.connection(p);
        let sign_in = |c: &Connection| {
            let script = Arc::new(Script { browser: Some(browser), ..Default::default() });
            (connect(c, &cloud.options(), script.clone()), script)
        };
        // Neither nothing nor a token that is not valid any more is an error.
        for old in ["", "expired"] {
            c.token = Secret::new(old);
            let (r, script) = sign_in(&c);
            let (v, home) = r.unwrap();
            assert_eq!(home, at("/"));
            assert!(v.read_dir(&home).unwrap().is_empty());
            let kept = script.kept.lock().unwrap().last().unwrap().clone();
            assert_eq!(kept.0, cloud.state().refresh);
            assert!(["joe@example.com", "Joe K"].contains(&&*kept.1));
        }
        cloud.state().deny = true;
        let e = sign_in(&c).0.err().unwrap();
        assert_eq!((e.kind, e.message.as_str()), (K::PermissionDenied, "access_denied"));
        // Closing the dialog.
        let e = connect(&c, &cloud.options(), Script::new(false, &[])).err().unwrap();
        assert_eq!(e.kind, K::Cancelled);
    }
}

#[test]
fn renews_its_token_and_waits_when_asked_to() {
    for p in BOTH {
        let cloud = Cloud::start();
        let c = cloud.connection(p);
        let script = Script::new(false, &[]);
        let v = connect(&c, &cloud.options(), script.clone()).unwrap().0;
        cloud.state().access = "another".into();
        cloud.state().busy = 2;
        write(&*v, &at("/a"), CreateOptions::default(), b"abc").unwrap();
        assert_eq!(read(&*v, &at("/a"), 1).unwrap(), b"bc");
        // The last one is remembered, the earlier ones do not work any more.
        assert_eq!(script.kept.lock().unwrap().last().unwrap().0, cloud.state().refresh);
        cloud.state().quota_full = true;
        let e = write(&*v, &at("/b"), CreateOptions::default(), b"abc").unwrap_err();
        assert_eq!(e.kind, K::NoSpace);
    }
}

#[test]
fn a_part_goes_on_after_a_lost_connection() {
    let data: Vec<u8> = (0..25_000_000u32).map(|i| ((i * 7) >> 3) as u8).collect();
    for p in BOTH {
        let cloud = Cloud::start();
        let v = cloud.open(p);
        for size_hint in [Some(data.len() as u64), None] {
            let name = at(if size_hint.is_some() { "/known" } else { "/unknown" });
            let mut w = v.create(&name, CreateOptions { size_hint, ..Default::default() }).unwrap();
            let (first, rest) = data.split_at(12_000_000);
            cloud.state().cut = Some(1_000_000);
            w.write_all(first).unwrap();
            cloud.state().cut = Some(0);
            w.write_all(rest).unwrap();
            cloud.state().lose_answer = p == Protocol::OneDrive;
            w.finish().unwrap();
            assert!(read(&*v, &name, 0).unwrap() == data);
        }
        // Given up in the middle.
        cloud.state().log.clear();
        let mut w = v.create(&at("/given up"), CreateOptions::default()).unwrap();
        let o = CreateOptions { size_hint: Some(data.len() as u64), ..Default::default() };
        let mut known = v.create(&at("/given up"), o).unwrap();
        w.write_all(&data[..11_000_000]).unwrap();
        known.write_all(&data[..11_000_000]).unwrap();
        drop((w, known));
        std::thread::sleep(Duration::from_millis(300));
        assert!(cloud.state().sessions.is_empty());
        assert!(cloud.state().log.iter().any(|l| l.starts_with("DELETE ")));
        assert!(!v.exists(&at("/given up")).unwrap());
        // A file that has become longer or shorter must not be stored.
        if p == Protocol::OneDrive {
            for n in [2, 4] {
                let o = CreateOptions { size_hint: Some(n), ..Default::default() };
                assert!(write(&*v, &at("/wrong"), o, b"abc").is_err());
                assert!(!v.exists(&at("/wrong")).unwrap());
            }
        }
    }
}

#[test]
fn a_replaced_file_stays_the_same_one() {
    for p in BOTH {
        let cloud = Cloud::start();
        let v = cloud.open(p);
        let over = CreateOptions { overwrite: true, ..Default::default() };
        write(&*v, &at("/a"), over, b"one").unwrap();
        let id = v.symlink_metadata(&at("/a")).unwrap().id;
        for d in [&b"two"[..], b""] {
            write(&*v, &at("/a"), over, d).unwrap();
            assert_eq!(read(&*v, &at("/a"), 0).unwrap(), d);
            assert_eq!(v.symlink_metadata(&at("/a")).unwrap().id, id);
        }
        // Somebody else was faster.
        let mut w = v.create(&at("/b"), CreateOptions::default()).unwrap();
        w.write_all(b"ours").unwrap();
        write(&*v, &at("/b"), over, b"theirs").unwrap();
        assert_eq!(w.finish().unwrap_err().kind, K::AlreadyExists);
        assert_eq!(read(&*v, &at("/b"), 0).unwrap(), b"theirs");
        // On the server, without the data coming here.
        cloud.state().log.clear();
        v.copy_file(&at("/b"), &at("/c"), false).unwrap();
        assert_eq!(v.copy_file(&at("/b"), &at("/c"), false).unwrap_err().kind, K::AlreadyExists);
        assert_eq!(v.copy_file(&at("/b"), &at("/c"), true).unwrap_err().kind, K::Unsupported);
        assert!(!cloud.state().log.iter().any(|l| l.contains("pload") || l.contains("/file/")));
        assert_eq!(read(&*v, &at("/c"), 0).unwrap(), b"theirs");
        v.mkdir(&at("/dir")).unwrap();
        write(&*v, &at("/dir/x"), over, b"x").unwrap();
        v.trash(&at("/dir")).unwrap();
        assert_eq!(v.read_dir(&at("/")).unwrap().len(), 3);
        for bad in [v.trash(&at("/")), v.remove_dir(&at("/"))] {
            assert!(bad.is_err());
        }
    }
}

#[test]
fn case_of_names() {
    let cloud = Cloud::start();
    let v = cloud.open(Protocol::OneDrive);
    let new = CreateOptions::default();
    write(&*v, &at("/a"), new, b"a").unwrap();
    assert_eq!(write(&*v, &at("/A"), new, b"b").unwrap_err().kind, K::AlreadyExists);
    v.rename(&at("/a"), &at("/A"), false).unwrap();
    assert_eq!(v.read_dir(&at("/")).unwrap()[0].name, "A");
    let v = cloud.open(Protocol::GoogleDrive);
    write(&*v, &at("/a"), new, b"b").unwrap();
    assert_eq!(read(&*v, &at("/A"), 0).unwrap(), b"a");
    assert_eq!(read(&*v, &at("/a"), 0).unwrap(), b"b");
}

fn names(v: &VfsRef, p: &str) -> Vec<String> {
    let mut l: Vec<_> = v.read_dir(&at(p)).unwrap().iter().map(|e| e.display_name()).collect();
    l.sort();
    l
}

#[test]
fn peculiar_files_of_google() {
    let cloud = Cloud::start();
    let v = cloud.open(Protocol::GoogleDrive);
    let (root, one, two, dir) = {
        let mut s = cloud.state();
        let root = s.nodes[0].id.clone();
        let one = s.add(&root, "same.txt", "text/plain", b"first");
        let two = s.add(&root, "same.txt", "text/plain", b"second");
        s.add(&root, "a/b", "text/plain", b"slash");
        s.add(&root, "Report", "application/vnd.google-apps.document", b"");
        s.add(&root, "Form", "application/vnd.google-apps.form", b"");
        s.add(&root, "..", "text/plain", b"");
        let dir = s.add(&root, "dir", FOLDER, b"");
        s.add(&dir, "in it", "text/plain", b"deep");
        let link = s.add(&root, "link", "application/vnd.google-apps.shortcut", b"");
        s.node(&link).unwrap().target = dir.clone();
        (root, one, two, dir)
    };
    let mark = |id: &str| format!("/same {{{}}}.txt", &id[id.len() - 8..]);
    let (first, second) = (at(&mark(&one)), at(&mark(&two)));
    let mut want = vec!["Form", "Report.docx", "a∕b", "dir", "link"];
    let marked = [mark(&one)[1..].to_string(), mark(&two)[1..].to_string()];
    want.extend(marked.iter().map(|s| s.as_str()));
    want.sort();
    assert_eq!(names(&v, "/"), want);

    // Two files of one name: neither is taken for the other.
    assert_eq!(read(&*v, &second, 0).unwrap(), b"second");
    assert!(v.exists(&at("/same.txt")).unwrap());
    assert_eq!(read(&*v, &at("/same.txt"), 0).unwrap_err().kind, K::InvalidName);
    let over = CreateOptions { overwrite: true, ..Default::default() };
    assert_eq!(write(&*v, &at("/same.txt"), over, b"x").unwrap_err().kind, K::InvalidName);
    assert_eq!(v.remove_file(&at("/same.txt")).unwrap_err().kind, K::InvalidName);
    v.remove_file(&first).unwrap();
    assert_eq!(v.remove_file(&first).unwrap_err().kind, K::NotFound);
    assert_eq!(read(&*v, &second, 0).unwrap(), b"second");
    assert_eq!(read(&*v, &at("/same.txt"), 0).unwrap(), b"second");

    assert_eq!(read(&*v, &at("/a∕b"), 0).unwrap(), b"slash");
    // Moving it keeps the slash.
    v.rename(&at("/a∕b"), &at("/dir/a∕b"), false).unwrap();
    assert!(cloud.state().nodes.iter().any(|n| n.name == "a/b" && n.parent == dir));

    let report = at("/Report.docx");
    assert!(v.converts(&report) && !v.converts(&second));
    assert_eq!(read(&*v, &report, 0).unwrap(), b"made as document");
    assert_eq!(read(&*v, &report, 5).unwrap(), b"as document");
    assert_eq!(write(&*v, &report, over, b"x").unwrap_err().kind, K::Unsupported);
    v.rename(&report, &at("/New.docx"), false).unwrap();
    assert!(cloud.state().nodes.iter().any(|n| n.name == "New" && n.parent == root));
    assert_eq!(read(&*v, &at("/Form"), 0).unwrap_err().kind, K::Unsupported);
    // The size of a document does not say how much will come.
    let to = tempfile::tempdir().unwrap();
    let local: VfsRef = Arc::new(uc_io::LocalVfs);
    copy(v.clone(), at("/New.docx"), local, VfsPath::local(to.path())).unwrap();
    assert_eq!(std::fs::read(to.path().join("New.docx")).unwrap(), b"made as document");

    let link = v.symlink_metadata(&at("/link")).unwrap();
    assert_eq!(link.kind, FileKind::Symlink { to_dir: true });
    assert!(v.metadata(&at("/link")).unwrap().is_dir());
    assert_eq!(names(&v, "/link"), ["a∕b", "in it"]);
    v.remove_file(&at("/link")).unwrap();
    assert_eq!(read(&*v, &at("/dir/in it"), 0).unwrap(), b"deep");

    // A directory that has been replaced by another one meanwhile.
    {
        let mut s = cloud.state();
        s.nodes.retain(|n| n.id != dir);
        let new = s.add(&root, "dir", FOLDER, b"");
        s.add(&new, "other", "text/plain", b"new");
    }
    assert_eq!(read(&*v, &at("/dir/other"), 0).unwrap(), b"new");
}

#[test]
fn an_answer_without_a_list_is_no_empty_directory() {
    for p in BOTH {
        let cloud = Cloud::start();
        let v = cloud.open(p);
        cloud.state().broken = true;
        assert_eq!(v.read_dir(&at("/")).unwrap_err().kind, K::Io);
    }
}

#[test]
fn a_token_expires_during_a_part() {
    let cloud = Cloud::start();
    let v = cloud.open(Protocol::GoogleDrive);
    cloud.state().expires = true;
    write(&*v, &at("/a"), CreateOptions::default(), b"abc").unwrap();
    assert_eq!(read(&*v, &at("/a"), 0).unwrap(), b"abc");
    assert!(!cloud.state().expires);
}

/// Copying says when to stop, also while the server gets the file.
#[test]
fn a_file_of_unknown_size_can_be_given_up() {
    let cloud = Cloud::start();
    let v = cloud.open(Protocol::OneDrive);
    let mut w = v.create(&at("/a"), CreateOptions::default()).unwrap();
    w.write_all(&vec![1; 11 << 20]).unwrap();
    // It is told how much goes on, so that it can keep to a speed.
    let n = std::cell::Cell::new(0);
    let check = |bytes| {
        n.set(n.get() + bytes);
        if n.get() > 10 << 20 { Err(VfsError::cancelled()) } else { Ok(()) }
    };
    assert!(w.finish_while(&check).unwrap_err().is_cancelled());
    assert!(!v.exists(&at("/a")).unwrap());
}

/// What others share is only a link: deleting must not reach their files.
#[test]
fn shared_directories_of_onedrive() {
    let cloud = Cloud::start();
    let v = cloud.open(Protocol::OneDrive);
    let deep = {
        let mut s = cloud.state();
        let root = s.nodes[0].id.clone();
        let mine = s.add(&root, "mine", FOLDER, b"");
        let dir = s.add(&mine, "theirs", FOLDER, b"");
        s.node(&dir).unwrap().shared = true;
        s.add(&dir, "deep", "x", b"1")
    };
    let theirs = at("/mine/theirs");
    let kind = v.symlink_metadata(&theirs).unwrap().kind;
    assert_eq!(kind, FileKind::Symlink { to_dir: true });
    assert!(v.metadata(&theirs).unwrap().is_dir());
    assert_eq!(names(&v, "/mine/theirs"), ["deep"]);
    let over = CreateOptions { overwrite: true, ..Default::default() };
    assert!(v.create(&theirs, over).is_err());
    v.remove_file(&theirs).unwrap();
    assert!(names(&v, "/mine").is_empty());
    assert!(!cloud.state().node(&deep).unwrap().trashed);
}

#[test]
fn documents_of_google_keep_their_extension() {
    const DOCUMENT: &str = "application/vnd.google-apps.document";
    let cloud = Cloud::start();
    let v = cloud.open(Protocol::GoogleDrive);
    let root = {
        let mut s = cloud.state();
        let root = s.nodes[0].id.clone();
        s.add(&root, "A", DOCUMENT, b"");
        let b = s.add(&root, "B", DOCUMENT, b"");
        s.add(&root, "plain.docx", "text/plain", b"plain");
        let sub = s.add(&root, "sub", FOLDER, b"");
        s.add(&sub, "C", DOCUMENT, b"");
        let link = s.add(&root, "link", "application/vnd.google-apps.shortcut", b"");
        s.node(&link).unwrap().target = b;
        root
    };
    // Under such a name nobody would find it.
    for (to, copy) in [("/x", false), ("/x", true), ("/x.txt", false)] {
        let r = match copy {
            true => v.copy_file(&at("/A.docx"), &at(to), false),
            false => v.rename(&at("/A.docx"), &at(to), false),
        };
        assert_eq!(r.unwrap_err().kind, K::InvalidName);
    }
    // A detour is needed to exchange two of them.
    let all = v.read_dir(&at("/")).unwrap();
    let two: Vec<_> = all.iter().filter(|e| e.display_name().len() == 6).cloned().collect();
    let new = two.iter().map(|e| if e.display_name() == "A.docx" { "B.docx" } else { "A.docx" });
    let list = uc_mrt::preview(&*v, &two, new.map(Into::into).collect(), false).unwrap();
    let id = |n: &str| v.symlink_metadata(&at(n)).unwrap().id;
    let before = (id("/A.docx"), id("/B.docx"));
    uc_mrt::execute(&*v, &uc_mrt::plan(&list, false).unwrap(), &|| Ok(())).unwrap();
    assert_eq!((id("/B.docx"), id("/A.docx")), before);

    // A file takes the place of a document.
    v.rename(&at("/plain.docx"), &at("/A.docx"), true).unwrap();
    assert_eq!(read(&*v, &at("/A.docx"), 0).unwrap(), b"plain");
    assert_eq!(names(&v, "/"), ["A.docx", "B.docx", "link", "sub"]);

    // Another look at the directory above does not make files out of them.
    v.read_dir(&at("/sub")).unwrap();
    v.read_dir(&at("/")).unwrap();
    assert!(v.converts(&at("/sub/C.docx")) && !v.converts(&at("/A.docx")));
    assert!(v.converts(&at("/link")));
    assert_eq!(read(&*v, &at("/link"), 0).unwrap(), b"made as document");

    // Only names that may be meant are asked for.
    cloud.state().add(&root, "a/b∕c", "text/plain", b"slash");
    assert_eq!(read(&*v, &at("/a∕b∕c"), 0).unwrap(), b"slash");
}
