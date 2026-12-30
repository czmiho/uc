//! OneDrive through Microsoft Graph.

use crate::{
    NetOptions, Prompter, block,
    cloud::{Api, Target, WORK, Writer, exists, file_id, header, number, text, time, time_text},
    http::{ONCE, REPEAT, encode},
    oauth::Service,
    rename_over,
};
use bytes::Bytes;
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use uc_core::{
    CreateOptions, FileEntry, FileKind, FileMetadata, SpaceInfo, Vfs, VfsCapabilities, VfsError,
    VfsErrorKind as Kind, VfsPath, VfsResult, VfsWrite,
};
use uc_vault::Connection;

const FIELDS: &str =
    "id,name,size,folder,file,package,remoteItem,fileSystemInfo,lastModifiedDateTime";
/// A copying on the server that has not moved for so long is lost.
const STANDS: Duration = Duration::from_secs(300);
const CONFLICT: &str = "@microsoft.graph.conflictBehavior";

struct Shared {
    api: Api,
    /// `…/v1.0/me/drive`
    base: String,
    drive: String,
    account: String,
}

pub struct OneDriveVfs(Arc<Shared>);

fn meta(v: &Value) -> FileMetadata {
    // Notebooks count as directories. What others share is only a link here:
    // nobody wants to delete their files together with it.
    let is_dir = |v: &Value| ["folder", "package"].iter().any(|k| v[k].is_object());
    let kind = match (is_dir(&v["remoteItem"]), is_dir(v)) {
        (true, _) => FileKind::Symlink { to_dir: true },
        (_, true) => FileKind::Dir,
        _ => FileKind::File,
    };
    let size = if kind == FileKind::File { number(&v["size"]).unwrap_or(0) } else { 0 };
    FileMetadata {
        // The other time is when the server got it.
        modified: time(&v["fileSystemInfo"]["lastModifiedDateTime"])
            .or_else(|| time(&v["lastModifiedDateTime"])),
        id: Some(file_id(text(v, "id"))),
        ..FileMetadata::new(kind, size)
    }
}

/// Everything after the address of the service.
fn place(p: &VfsPath, what: &str) -> VfsResult<String> {
    let p = p.as_posix().ok_or_else(|| VfsError::unsupported("a local path"))?;
    let p = p.trim_matches('/');
    let what = if what.is_empty() { String::new() } else { format!("/{what}") };
    if p.is_empty() {
        return Ok(format!("/root{what}"));
    }
    let end = if what.is_empty() { "" } else { ":" };
    Ok(format!("/root:/{}{end}{what}", encode(p.as_bytes(), true)))
}

fn name(p: &VfsPath) -> VfsResult<(VfsPath, String)> {
    match (p.parent(), p.file_name().and_then(|n| n.into_string().ok())) {
        (Some(dir), Some(name)) => Ok((dir, name)),
        _ => Err(VfsError::unsupported("changing the root")),
    }
}

impl Shared {
    fn url(&self, p: &VfsPath, what: &str) -> VfsResult<String> {
        Ok(format!("{}{}", self.base, place(p, what)?))
    }

    async fn item(&self, p: &VfsPath) -> VfsResult<Value> {
        self.api.get(&format!("{}?$select={FIELDS}", self.url(p, "")?)).await
    }

    /// `None` when nothing is there.
    async fn there(&self, p: &VfsPath) -> VfsResult<Option<Value>> {
        match self.item(p).await {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind == Kind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn children(&self, p: &VfsPath, limit: usize) -> VfsResult<Vec<Value>> {
        let mut url =
            format!("{}?$select={FIELDS}&$top={}", self.url(p, "children")?, limit.min(1000));
        let mut out = Vec::new();
        loop {
            let mut v = self.api.get(&url).await?;
            // Without the list it does not mean that nothing is there.
            let Value::Array(l) = v["value"].take() else {
                return Err(VfsError::io("no list of files in the answer"));
            };
            out.extend(l);
            match text(&v, "@odata.nextLink") {
                "" => return Ok(out),
                _ if out.len() >= limit => return Ok(out),
                next => url = self.api.address(next)?,
            }
        }
    }

    /// Goes to the recycle bin.
    async fn delete(&self, v: &Value) -> VfsResult<()> {
        let url = self.numbered(v);
        self.api.json(REPEAT, Method::DELETE, &url, None).await.map(drop)
    }

    fn numbered(&self, v: &Value) -> String {
        format!("{}/items/{}", self.base, encode(text(v, "id").as_bytes(), false))
    }

    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> VfsResult<()> {
        let v = self.item(from).await?;
        let ((old, _), (new, name)) = (name(from)?, name(to)?);
        // Only the case of letters may change.
        if self.there(to).await?.is_some_and(|t| t["id"] != v["id"]) {
            return Err(exists());
        }
        let mut body = json!({ "name": name });
        if old != new {
            body["parentReference"] = json!({ "id": self.item(&new).await?["id"] });
        }
        self.api.json(ONCE, Method::PATCH, &self.numbered(&v), Some(body)).await.map(drop)
    }

    async fn copy(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        let v = self.item(from).await?;
        if meta(&v).kind.is_dir_like() {
            return Err(VfsError::unsupported("copying a directory on the server"));
        }
        let (dir, name) = name(to)?;
        if self.there(to).await?.is_some() {
            let m = "copying over a file on the server";
            return Err(if overwrite { VfsError::unsupported(m) } else { exists() });
        }
        let dir = json!({ "driveId": self.drive, "id": self.item(&dir).await?["id"] });
        let body = Bytes::from(json!({ "parentReference": dir, "name": name }).to_string());
        let url = format!("{}/copy", self.numbered(&v));
        let client = &self.api.http.client;
        let make = || client.post(&url).header("content-type", "application/json");
        let r = self.api.run(WORK, make, &body).await?;
        let progress = self.api.address(header(r.headers(), "location"))?;
        // It is done meanwhile, and there is no way to be told.
        let mut wait = Duration::from_millis(200);
        let mut last = (Value::Null, Instant::now());
        loop {
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(5));
            let r = self.api.run(REPEAT, || client.get(&progress), &Bytes::new()).await?;
            if r.status().is_redirection() {
                return Ok(());
            }
            let b = self.api.http.text(r).await?;
            let mut v: Value = serde_json::from_slice(&b).unwrap_or_default();
            match text(&v, "status") {
                "completed" => return Ok(()),
                "failed" | "cancelled" | "deleteFailed" => {
                    let kind = match text(&v["error"], "code") {
                        "nameAlreadyExists" => Kind::AlreadyExists,
                        _ => Kind::Io,
                    };
                    let m = match text(&v["error"], "message") {
                        "" => "the server could not copy the file",
                        m => m,
                    };
                    return Err(VfsError::new(kind, m));
                }
                "" => return Err(VfsError::io("not understood how the copying goes")),
                _ if v["percentageComplete"] != last.0 => {
                    last = (v["percentageComplete"].take(), Instant::now());
                }
                _ if last.1.elapsed() > STANDS => {
                    return Err(VfsError::io("the server does not go on with the copying"));
                }
                _ => {}
            }
        }
    }
}

impl OneDriveVfs {
    pub fn connect(c: &Connection, o: &NetOptions, prompter: Arc<dyn Prompter>) -> VfsResult<Self> {
        let tenant = match c.location.trim() {
            "" => "common",
            t if t.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b)) => t,
            _ => return Err(VfsError::new(Kind::InvalidInput, "wrong directory (tenant)")),
        };
        let at = |real: &str, test: &str| match &o.cloud_server {
            Some(s) => format!("{s}/microsoft{test}"),
            None => real.to_string(),
        };
        let login = at("https://login.microsoftonline.com", "/login");
        let service = Service {
            authorize: format!("{login}/{tenant}/oauth2/v2.0/authorize"),
            token: format!("{login}/{tenant}/oauth2/v2.0/token"),
            scope: "Files.ReadWrite offline_access",
            needed: "Files.ReadWrite",
            here: "localhost",
            // The browser may be signed in to another account.
            extra: &[("prompt", "select_account")],
        };
        let base = at("https://graph.microsoft.com/v1.0", "/v1.0");
        // It is a program on a computer, which has no secret.
        let c = Connection { client_secret: Default::default(), ..c.clone() };
        let api = Api::connect(&c, o, service, vec![format!("{base}/")], prompter)?;
        let base = format!("{base}/me/drive");
        let v = block(api.get(&base))?;
        let user = &v["owner"]["user"];
        let account = match (text(user, "email"), text(user, "displayName")) {
            ("", name) => name,
            (mail, _) => mail,
        };
        api.keep(account);
        let (drive, account) = (text(&v, "id").to_string(), account.to_string());
        Ok(Self(Arc::new(Shared { api, base, drive, account })))
    }
}

impl Vfs for OneDriveVfs {
    /// Two accounts may have the same name.
    fn id(&self) -> String {
        format!("{}#{}", self.label(), self.0.drive)
    }
    fn label(&self) -> String {
        format!("onedrive://{}", self.0.account)
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities {
            write: true,
            rename: true,
            read_from: true,
            atomic_create: true,
            set_times: true,
            trash: true,
            remote: true,
            ..VfsCapabilities::READ_ONLY
        }
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }

    fn read_dir(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        let list = block(self.0.children(path, usize::MAX)).map_err(|e| e.at(path))?;
        let good = |n: &str| !n.is_empty() && !n.contains('/') && n != "." && n != "..";
        let list = list.iter().filter(|v| good(text(v, "name")));
        Ok(list.map(|v| FileEntry::new(path.join(text(v, "name")), meta(v))).collect())
    }

    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        block(self.0.item(path)).map(|v| meta(&v)).map_err(|e| e.at(path))
    }

    fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        let m = self.symlink_metadata(path)?;
        Ok(if m.kind.is_symlink() { FileMetadata { kind: FileKind::Dir, ..m } } else { m })
    }

    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        let api = &self.0.api;
        match block(api.content(&self.0.url(path, "content")?, offset)) {
            Ok((r, skip)) => api.http.reader(r, skip).map_err(|e| e.at(path)),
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
        let to = New { s: self.0.clone(), path: path.clone(), overwrite: o.overwrite };
        to.check()?;
        Ok(Box::new(Writer::new(Arc::new(to), o.size_hint)))
    }

    fn mkdir(&self, path: &VfsPath) -> VfsResult<()> {
        block(async {
            let (dir, name) = name(path)?;
            let body = json!({ "name": name, "folder": {}, CONFLICT: "fail" });
            let url = self.0.url(&dir, "children")?;
            self.0.api.json(ONCE, Method::POST, &url, Some(body)).await.map(drop)
        })
        .map_err(|e| e.at(path))
    }

    /// The service keeps it in its recycle bin.
    fn remove_file(&self, path: &VfsPath) -> VfsResult<()> {
        block(async {
            let v = self.0.item(path).await?;
            if meta(&v).is_dir() {
                return Err(VfsError::new(Kind::IsADirectory, "is a directory"));
            }
            self.0.delete(&v).await
        })
        .map_err(|e| e.at(path))
    }

    fn remove_dir(&self, path: &VfsPath) -> VfsResult<()> {
        name(path)?;
        block(async {
            let v = self.0.item(path).await?;
            // What others share only disappears from here.
            if !v["remoteItem"].is_object() {
                if !v["folder"].is_object() {
                    return Err(VfsError::new(Kind::NotADirectory, "not a directory"));
                }
                if !self.0.children(path, 1).await?.is_empty() {
                    let m = "the directory is not empty";
                    return Err(VfsError::new(Kind::DirectoryNotEmpty, m));
                }
            }
            self.0.delete(&v).await
        })
        .map_err(|e| e.at(path))
    }

    fn trash(&self, path: &VfsPath) -> VfsResult<()> {
        name(path)?;
        block(async { self.0.delete(&self.0.item(path).await?).await }).map_err(|e| e.at(path))
    }

    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        if from == to {
            return Ok(());
        }
        let rename = |a: &VfsPath, b: &VfsPath| block(self.0.rename(a, b)).map_err(|e| e.at(a));
        if overwrite { rename_over(self, from, to, &rename) } else { rename(from, to) }
    }

    fn copy_file(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        block(self.0.copy(from, to, overwrite)).map_err(|e| e.at(from))
    }

    fn set_modified(&self, path: &VfsPath, t: SystemTime) -> VfsResult<()> {
        block(async {
            let body = json!({ "fileSystemInfo": { "lastModifiedDateTime": time_text(t)? } });
            let url = self.0.url(path, "")?;
            self.0.api.json(REPEAT, Method::PATCH, &url, Some(body)).await.map(drop)
        })
        .map_err(|e| e.at(path))
    }

    fn space(&self, path: &VfsPath) -> VfsResult<Option<SpaceInfo>> {
        let v = block(self.0.api.get(&format!("{}?$select=quota", self.0.base)));
        let v = &v.map_err(|e| e.at(path))?["quota"];
        let (total, free) = (number(&v["total"]), number(&v["remaining"]));
        Ok(total.zip(free).filter(|q| q.0 > 0).map(|(total, free)| SpaceInfo { total, free }))
    }

    fn windows_names(&self, _: &VfsPath) -> bool {
        true
    }
}

struct New {
    s: Arc<Shared>,
    path: VfsPath,
    overwrite: bool,
}

impl New {
    /// A replaced file stays the same one, with its history and sharing.
    fn conflict(&self) -> &'static str {
        if self.overwrite { "replace" } else { "fail" }
    }
}

impl Target for New {
    fn api(&self) -> &Api {
        &self.s.api
    }
    fn wants_size(&self) -> bool {
        true
    }
    fn check(&self) -> VfsResult<()> {
        match block(self.s.there(&self.path)).map_err(|e| e.at(&self.path))? {
            Some(v) if meta(&v).kind.is_dir_like() && self.overwrite => {
                Err(VfsError::new(Kind::IsADirectory, "is a directory").at(&self.path))
            }
            Some(_) if !self.overwrite => Err(exists().at(&self.path)),
            _ => Ok(()),
        }
    }
    fn begin(&self, _: Option<u64>) -> VfsResult<String> {
        block(async {
            let body = json!({ "item": { CONFLICT: self.conflict() } });
            let url = self.s.url(&self.path, "createUploadSession")?;
            let v = self.s.api.json(REPEAT, Method::POST, &url, Some(body)).await?;
            self.s.api.address(text(&v, "uploadUrl"))
        })
        .map_err(|e: VfsError| e.at(&self.path))
    }
    /// Nothing was there before, so it can only be this one.
    fn arrived(&self, size: u64) -> bool {
        let there = || block(self.s.there(&self.path)).ok().flatten();
        !self.overwrite && there().is_some_and(|v| number(&v["size"]) == Some(size))
    }
    fn empty(&self) -> VfsResult<()> {
        block(async {
            let url = self.s.url(&self.path, "content")?;
            let url = format!("{url}?{CONFLICT}={}", self.conflict());
            let client = &self.s.api.http.client;
            let make = || client.put(&url).header("content-type", "application/octet-stream");
            let patience = if self.overwrite { REPEAT } else { ONCE };
            self.s.api.run(patience, make, &Bytes::new()).await.map(drop)
        })
        .map_err(|e| e.at(&self.path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_of_files() {
        let p = |p: &str, w: &str| place(&VfsPath::posix(p), w).unwrap();
        assert_eq!(p("/", ""), "/root");
        assert_eq!(p("/", "children"), "/root/children");
        assert_eq!(p("/a b/č#%.txt", ""), "/root:/a%20b/%C4%8D%23%25.txt");
        assert_eq!(p("/a/b:c", "content"), "/root:/a/b%3Ac:/content");
        assert!(name(&VfsPath::posix("/")).is_err());
    }
}
