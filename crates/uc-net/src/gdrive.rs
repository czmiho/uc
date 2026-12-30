//! Google Drive. Files have numbers there, not paths, and names need not be
//! unique, so every path has to be looked up.

use crate::{
    NetOptions, Prompter, block,
    cloud::{Api, Target, WORK, Writer, exists, file_id, header, number, text, time, time_text},
    http::{ONCE, REPEAT, encode},
    oauth::Service,
    rename_over,
};
use bytes::Bytes;
use parking_lot::Mutex;
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io::{self, Read},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use uc_core::{
    CreateOptions, FileEntry, FileKind, FileMetadata, SpaceInfo, Vfs, VfsCapabilities, VfsError,
    VfsErrorKind as Kind, VfsPath, VfsResult, VfsWrite, vfs::split_extension,
};
use uc_vault::Connection;

const FOLDER: &str = "application/vnd.google-apps.folder";
const SHORTCUT: &str = "application/vnd.google-apps.shortcut";
const OWN: &str = "application/vnd.google-apps.";
const FIELDS: &str = "id,name,mimeType,size,modifiedTime,shortcutDetails(targetId,targetMimeType)";
/// Somebody else may move a directory elsewhere, or to the trash.
const KNOWN_FOR: Duration = Duration::from_secs(30);
/// Stands for a slash in a name.
const SLASH: char = '∕';

/// Documents of Google have no content of their own, only what it makes of
/// them.
fn export(mime: &str) -> Option<(&'static str, &'static str)> {
    Some(match mime.strip_prefix(OWN)? {
        "document" => {
            ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document")
        }
        "spreadsheet" => {
            ("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
        }
        "presentation" => {
            ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation")
        }
        "drawing" => ("pdf", "application/pdf"),
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq)]
struct Item {
    id: String,
    name: String,
    mime: String,
    size: u64,
    modified: Option<SystemTime>,
    /// Of a shortcut.
    target: Option<(String, String)>,
}

impl Item {
    fn new(v: &Value) -> Self {
        let target = &v["shortcutDetails"];
        let mime = text(v, "mimeType").to_string();
        Self {
            id: text(v, "id").into(),
            name: text(v, "name").into(),
            size: number(&v["size"]).unwrap_or(0),
            modified: time(&v["modifiedTime"]),
            target: (mime == SHORTCUT)
                .then(|| (text(target, "targetId").into(), text(target, "targetMimeType").into())),
            mime,
        }
    }
    fn is_dir(&self) -> bool {
        self.mime == FOLDER
    }
    /// The directory itself, or the one that a shortcut leads to.
    fn dir(&self) -> Option<&str> {
        match &self.target {
            Some((id, mime)) => (mime == FOLDER).then_some(id),
            None => self.is_dir().then_some(&self.id),
        }
    }
    /// Has no content that could be copied as it is.
    fn is_document(&self) -> bool {
        self.mime.starts_with(OWN) && !self.is_dir() && self.target.is_none()
    }
    /// Reading gives what Google makes of it, also through a shortcut.
    fn converts(&self) -> bool {
        let mime = self.target.as_ref().map_or(&self.mime, |t| &t.1);
        mime.starts_with(OWN) && mime != FOLDER && mime != SHORTCUT
    }
    /// What to call it so that it is shown as `name`.
    fn stored(&self, name: &str) -> VfsResult<String> {
        if self.shown() == name {
            // Otherwise a slash in it would be lost.
            return Ok(self.name.clone());
        }
        let Some((ext, _)) = export(&self.mime) else { return Ok(name.into()) };
        let stem = name.strip_suffix(ext).and_then(|n| n.strip_suffix('.'));
        stem.map(Into::into).ok_or_else(|| {
            let m = format!("a document of Google is always shown as .{ext}");
            VfsError::new(Kind::InvalidName, m)
        })
    }
    fn meta(&self) -> FileMetadata {
        let kind = match &self.target {
            Some((_, mime)) => FileKind::Symlink { to_dir: mime == FOLDER },
            None if self.is_dir() => FileKind::Dir,
            None => FileKind::File,
        };
        FileMetadata {
            modified: self.modified,
            id: Some(file_id(&self.id)),
            ..FileMetadata::new(kind, self.size)
        }
    }
    fn shown(&self) -> String {
        let name = self.name.replace('/', &SLASH.to_string());
        match export(&self.mime) {
            Some((ext, _)) => format!("{name}.{ext}"),
            None => name,
        }
    }
    /// The end of the number tells apart files of the same name. It does not
    /// depend on the others, so that no name passes to another file.
    fn mark(&self) -> String {
        let n = self.id.char_indices().rev().nth(7).map_or(0, |(i, _)| i);
        format!(" {{{}}}", &self.id[n..])
    }
    fn marked(&self) -> String {
        let (stem, ext) = split_extension(&self.shown());
        let dot = if ext.is_empty() { "" } else { "." };
        format!("{stem}{}{dot}{ext}", self.mark())
    }
    fn is_called(&self, name: &str) -> bool {
        self.shown() == name || (name.contains(&self.mark()) && self.marked() == name)
    }
}

/// `a {12345678}.txt` was made from `a.txt`.
fn without_mark(name: &str) -> Option<String> {
    let (stem, ext) = split_extension(name);
    let (stem, mark) = stem.strip_suffix('}')?.rsplit_once(" {")?;
    let dot = if ext.is_empty() { "" } else { "." };
    (mark.len() == 8).then(|| format!("{stem}{dot}{ext}"))
}

/// What the files that are shown in this way may be called in reality.
fn real_names(shown: &str) -> Vec<String> {
    let mut all = vec![shown.to_string()];
    all.extend(without_mark(shown));
    for i in 0..all.len() {
        let (stem, ext) = split_extension(&all[i]);
        if matches!(ext.as_str(), "docx" | "xlsx" | "pptx" | "pdf") {
            all.push(stem);
        }
    }
    all
}

/// Any of the signs that stand for a slash may also be what it looks like.
/// `None` when there are too many of them.
fn with_slashes(name: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = name.split(SLASH).collect();
    let mut all = vec![parts[0].to_string()];
    for p in &parts[1..] {
        if all.len() > 8 {
            return None;
        }
        all = all.iter().flat_map(|a| ['/', SLASH].map(|c| format!("{a}{c}{p}"))).collect();
    }
    Some(all)
}

/// Takes out the path and everything below it.
fn drop_tree<V>(l: &mut BTreeMap<String, V>, path: &str) {
    l.remove(path);
    let below = format!("{}/", path.trim_end_matches('/'));
    let from = l.range(below.clone()..).map(|(k, _)| k);
    let old: Vec<_> = from.take_while(|k| k.starts_with(&below)).cloned().collect();
    old.iter().for_each(|k| _ = l.remove(k));
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

struct Shared {
    api: Api,
    /// `…/drive/v3`
    base: String,
    upload: String,
    account: String,
    /// The number of the top directory.
    root: String,
    /// Directories by path.
    dirs: Mutex<BTreeMap<String, (String, Instant)>>,
    /// Paths of documents, whose content is made only when it is read.
    documents: Mutex<BTreeMap<String, ()>>,
}

pub struct DriveVfs(Arc<Shared>);

fn missing() -> VfsError {
    VfsError::new(Kind::NotFound, "not found")
}

fn ambiguous() -> VfsError {
    VfsError::new(Kind::InvalidName, "there are more files of this name")
}

fn posix(p: &VfsPath) -> VfsResult<&str> {
    p.as_posix().ok_or_else(|| VfsError::unsupported("a local path"))
}

/// The directory and the name in it.
fn split(p: &VfsPath) -> VfsResult<(VfsPath, String)> {
    let name = posix(p)?.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_string();
    match p.parent() {
        Some(dir) if !name.is_empty() => Ok((dir, name)),
        _ => Err(VfsError::unsupported("changing the root")),
    }
}

impl Shared {
    fn file(&self, id: &str) -> String {
        format!("{}/files/{}", self.base, encode(id.as_bytes(), false))
    }

    async fn list(&self, dir: &str, more: &str, limit: usize) -> VfsResult<Vec<Item>> {
        let q = format!("{} in parents and trashed = false{more}", quote(dir));
        let url = format!(
            "{}/files?pageSize={}&fields=nextPageToken,files({FIELDS})&q={}",
            self.base,
            limit.min(1000),
            encode(q.as_bytes(), false)
        );
        let (mut out, mut page) = (Vec::new(), String::new());
        loop {
            let v = self.api.get(&format!("{url}{page}")).await?;
            // Without the list it does not mean that nothing is there.
            let files = v["files"].as_array();
            let files = files.ok_or_else(|| VfsError::io("no list of files in the answer"))?;
            out.extend(files.iter().map(Item::new));
            match text(&v, "nextPageToken") {
                "" => return Ok(out),
                _ if out.len() >= limit => return Ok(out),
                next => page = format!("&pageToken={}", encode(next.as_bytes(), false)),
            }
        }
    }

    /// All files that `name` may mean.
    async fn search(&self, dir: &str, name: &str) -> VfsResult<Vec<Item>> {
        let names = real_names(name);
        let names: Option<Vec<_>> = names.iter().map(|n| with_slashes(n)).collect();
        let more = names.map_or_else(String::new, |names| {
            let names = names.concat();
            let names: Vec<_> = names.iter().map(|n| format!("name = {}", quote(n))).collect();
            format!(" and ({})", names.join(" or "))
        });
        let mut l = self.list(dir, &more, usize::MAX).await?;
        l.retain(|i| i.is_called(name));
        // The plain name comes first.
        if l.iter().any(|i| i.shown() == name) {
            l.retain(|i| i.shown() == name);
        }
        Ok(l)
    }

    fn forget(&self, path: &VfsPath) {
        let p = path.as_posix().unwrap_or_default();
        drop_tree(&mut self.dirs.lock(), p);
        drop_tree(&mut self.documents.lock(), p);
    }

    fn learn(&self, path: &VfsPath, i: &Item) {
        let Some(p) = path.as_posix() else { return };
        if let Some(id) = i.dir() {
            self.dirs.lock().insert(p.into(), (id.into(), Instant::now()));
        }
        if i.converts() {
            self.documents.lock().insert(p.into(), ());
        } else {
            self.documents.lock().remove(p);
        }
    }

    /// The number of a directory.
    async fn dir(&self, path: &VfsPath) -> VfsResult<String> {
        let path = posix(path)?;
        let mut id = self.root.clone();
        let mut at = VfsPath::posix("/");
        for name in path.split('/').filter(|n| !n.is_empty()) {
            at = at.join(name);
            let known = self.dirs.lock().get(at.as_posix().unwrap_or_default()).cloned();
            if let Some((known, when)) = known
                && when.elapsed() < KNOWN_FOR
            {
                id = known;
                continue;
            }
            let found = self.search(&id, name).await?;
            let i = found.first().ok_or_else(missing)?;
            if found.len() > 1 {
                return Err(ambiguous());
            }
            let Some(dir) = i.dir() else {
                return Err(VfsError::new(Kind::NotADirectory, "not a directory"));
            };
            self.learn(&at, i);
            id = dir.into();
        }
        Ok(id)
    }

    /// The directory of a file and what is there under its name.
    async fn look(&self, path: &VfsPath) -> VfsResult<(String, Vec<Item>)> {
        let (dir, name) = split(path)?;
        let known = self.dirs.lock().contains_key(posix(&dir)?);
        let mut id = self.dir(&dir).await?;
        let found = match self.search(&id, &name).await {
            // The directory is another one by now.
            Err(e) if known && e.kind == Kind::NotFound => {
                self.dirs.lock().clear();
                id = self.dir(&dir).await?;
                self.search(&id, &name).await?
            }
            r => r?,
        };
        if let [one] = &found[..] {
            self.learn(path, one);
        }
        Ok((id, found))
    }

    /// The only file of this name, and its directory.
    async fn one(&self, path: &VfsPath) -> VfsResult<(String, Item)> {
        let (dir, mut found) = self.look(path).await?;
        match found.len() {
            0 => Err(missing()),
            1 => Ok((dir, found.remove(0))),
            _ => Err(ambiguous()),
        }
    }

    async fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        if posix(path)?.trim_matches('/').is_empty() {
            return Ok(FileMetadata::new(FileKind::Dir, 0));
        }
        // To know that something is there, any of them will do.
        self.look(path).await?.1.first().map(Item::meta).ok_or_else(missing)
    }

    async fn trash(&self, id: &str) -> VfsResult<()> {
        let body = json!({ "trashed": true });
        self.api.json(REPEAT, Method::PATCH, &self.file(id), Some(body)).await.map(drop)
    }

    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> VfsResult<()> {
        let (old_dir, i) = self.one(from).await?;
        let (new_dir, there) = self.look(to).await?;
        if there.iter().any(|t| t.id != i.id) {
            return Err(exists());
        }
        let name = split(to)?.1;
        let body = json!({ "name": i.stored(&name)? });
        let mut url = format!("{}?fields=id", self.file(&i.id));
        if old_dir != new_dir {
            url += &format!("&addParents={new_dir}&removeParents={old_dir}");
        }
        self.api.json(ONCE, Method::PATCH, &url, Some(body)).await?;
        self.forget(from);
        self.forget(to);
        Ok(())
    }
}

impl DriveVfs {
    pub fn connect(c: &Connection, o: &NetOptions, prompter: Arc<dyn Prompter>) -> VfsResult<Self> {
        let at = |real: &str, test: &str| match &o.cloud_server {
            Some(s) => format!("{s}/google{test}"),
            None => real.to_string(),
        };
        let service = Service {
            authorize: at("https://accounts.google.com/o/oauth2/v2/auth", "/auth"),
            token: at("https://oauth2.googleapis.com/token", "/token"),
            scope: "https://www.googleapis.com/auth/drive",
            needed: "auth/drive",
            here: "127.0.0.1",
            // Without these it does not always give a token for the next time.
            extra: &[("access_type", "offline"), ("prompt", "consent")],
        };
        let base = at("https://www.googleapis.com/drive/v3", "/drive/v3");
        let upload = at("https://www.googleapis.com/upload/drive/v3", "/upload/drive/v3");
        let trusted = vec![format!("{base}/"), format!("{upload}/")];
        let api = Api::connect(c, o, service, trusted, prompter)?;
        let (about, root) = block(async {
            let about = api.get(&format!("{base}/about?fields=user(emailAddress)")).await?;
            VfsResult::Ok((about, api.get(&format!("{base}/files/root?fields=id")).await?))
        })?;
        let account = text(&about["user"], "emailAddress").to_string();
        api.keep(&account);
        Ok(Self(Arc::new(Shared {
            api,
            base,
            upload,
            account,
            root: text(&root, "id").into(),
            dirs: Mutex::default(),
            documents: Mutex::default(),
        })))
    }
}

impl Vfs for DriveVfs {
    fn id(&self) -> String {
        self.label()
    }
    fn label(&self) -> String {
        format!("gdrive://{}", self.0.account)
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
        let s = &self.0;
        // Reading a panel again is a way to see what others have done. A job may
        // still need to know which of the files are documents.
        drop_tree(&mut s.dirs.lock(), posix(path)?);
        let list = block(async {
            let id = s.dir(path).await?;
            s.list(&id, "", usize::MAX).await
        })
        .map_err(|e| e.at(path))?;
        let mut names: HashMap<String, usize> = HashMap::new();
        for i in &list {
            *names.entry(i.shown()).or_default() += 1;
        }
        let mut out = Vec::new();
        for i in list {
            let mut name = i.shown();
            if names[&name] > 1 {
                name = i.marked();
            }
            // These would lead elsewhere here.
            if matches!(name.as_str(), "" | "." | "..") {
                continue;
            }
            let p = path.join(&name);
            s.learn(&p, &i);
            out.push(FileEntry::new(p, i.meta()));
        }
        Ok(out)
    }

    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        block(self.0.metadata(path)).map_err(|e| e.at(path))
    }

    fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        let m = self.symlink_metadata(path)?;
        if !m.kind.is_symlink() {
            return Ok(m);
        }
        block(async {
            let (id, _) = self.0.one(path).await?.1.target.ok_or_else(missing)?;
            let v = self.0.api.get(&format!("{}?fields={FIELDS}", self.0.file(&id))).await?;
            Ok(Item::new(&v).meta())
        })
        .map_err(|e: VfsError| e.at(path))
    }

    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        let s = &self.0;
        let r = block(async {
            let i = s.one(path).await?.1;
            if i.dir().is_some() {
                return Err(VfsError::new(Kind::IsADirectory, "is a directory"));
            }
            let (id, mime) = i.target.unwrap_or((i.id, i.mime));
            if let Some((_, to)) = export(&mime) {
                let url =
                    format!("{}/export?mimeType={}", s.file(&id), encode(to.as_bytes(), false));
                // It cannot be told where to start.
                return Ok((s.api.content(&url, 0).await?.0, offset));
            }
            if mime.starts_with(OWN) {
                return Err(VfsError::unsupported("reading what can only be opened in a browser"));
            }
            s.api.content(&format!("{}?alt=media", s.file(&id)), offset).await
        });
        match r {
            Ok((r, skip)) => s.api.http.reader(r, skip).map_err(|e| e.at(path)),
            // Exactly at the end there is nothing to send.
            Err(_) if offset > 0 && self.metadata(path)?.size == offset => {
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
        block(to.place()).map_err(|e| e.at(path))?;
        Ok(Box::new(Writer::new(Arc::new(to), o.size_hint)))
    }

    fn mkdir(&self, path: &VfsPath) -> VfsResult<()> {
        let s = &self.0;
        block(async {
            let (dir, there) = s.look(path).await?;
            if !there.is_empty() {
                return Err(exists());
            }
            let body = json!({ "name": split(path)?.1, "mimeType": FOLDER, "parents": [dir] });
            let url = format!("{}/files?fields={FIELDS}", s.base);
            let v = s.api.json(ONCE, Method::POST, &url, Some(body)).await?;
            s.learn(path, &Item::new(&v));
            Ok(())
        })
        .map_err(|e| e.at(path))
    }

    /// Everything goes to the trash of the service, from where it can be
    /// brought back.
    fn remove_file(&self, path: &VfsPath) -> VfsResult<()> {
        let s = &self.0;
        block(async {
            let i = s.one(path).await?.1;
            if i.is_dir() {
                return Err(VfsError::new(Kind::IsADirectory, "is a directory"));
            }
            s.trash(&i.id).await
        })
        .map_err(|e| e.at(path))?;
        s.forget(path);
        Ok(())
    }

    fn remove_dir(&self, path: &VfsPath) -> VfsResult<()> {
        let s = &self.0;
        block(async {
            let i = s.one(path).await?.1;
            if !i.is_dir() {
                return Err(VfsError::new(Kind::NotADirectory, "not a directory"));
            }
            if !s.list(&i.id, "", 1).await?.is_empty() {
                let m = "the directory is not empty";
                return Err(VfsError::new(Kind::DirectoryNotEmpty, m));
            }
            s.trash(&i.id).await
        })
        .map_err(|e| e.at(path))?;
        s.forget(path);
        Ok(())
    }

    fn trash(&self, path: &VfsPath) -> VfsResult<()> {
        let s = &self.0;
        block(async { s.trash(&s.one(path).await?.1.id).await }).map_err(|e| e.at(path))?;
        s.forget(path);
        Ok(())
    }

    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        if from == to {
            return Ok(());
        }
        let rename = |a: &VfsPath, b: &VfsPath| block(self.0.rename(a, b)).map_err(|e| e.at(a));
        if overwrite { rename_over(self, from, to, &rename) } else { rename(from, to) }
    }

    fn copy_file(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        let s = &self.0;
        block(async {
            let i = s.one(from).await?.1;
            if i.is_dir() || i.target.is_some() {
                return Err(VfsError::unsupported("copying on the server"));
            }
            let (dir, there) = s.look(to).await?;
            if !there.is_empty() {
                // The usual way keeps the file with its history and sharing.
                return Err(if overwrite {
                    VfsError::unsupported("copying over a file on the server")
                } else {
                    exists()
                });
            }
            let body = json!({ "parents": [dir], "name": i.stored(&split(to)?.1)? });
            let url = format!("{}/copy?fields=id", s.file(&i.id));
            s.api.json(WORK, Method::POST, &url, Some(body)).await.map(drop)
        })
        .map_err(|e| e.at(from))
    }

    fn read_link(&self, path: &VfsPath) -> VfsResult<std::ffi::OsString> {
        Err(VfsError::unsupported("copying a shortcut").at(path))
    }

    fn set_modified(&self, path: &VfsPath, t: SystemTime) -> VfsResult<()> {
        let s = &self.0;
        block(async {
            let i = s.one(path).await?.1;
            let body = json!({ "modifiedTime": time_text(t)? });
            s.api.json(REPEAT, Method::PATCH, &s.file(&i.id), Some(body)).await.map(drop)
        })
        .map_err(|e| e.at(path))
    }

    fn space(&self, path: &VfsPath) -> VfsResult<Option<SpaceInfo>> {
        let s = &self.0;
        let v = block(s.api.get(&format!("{}/about?fields=storageQuota", s.base)));
        let v = &v.map_err(|e| e.at(path))?["storageQuota"];
        // There may be no limit.
        Ok(number(&v["limit"]).map(|total| SpaceInfo {
            total,
            free: total.saturating_sub(number(&v["usage"]).unwrap_or(0)),
        }))
    }

    fn converts(&self, path: &VfsPath) -> bool {
        path.as_posix().is_some_and(|p| self.0.documents.lock().contains_key(p))
    }
}

/// A file that is being written.
struct New {
    s: Arc<Shared>,
    path: VfsPath,
    overwrite: bool,
}

impl New {
    /// The directory, and the file to be replaced. A replaced file stays the
    /// same one, with its history and sharing.
    async fn place(&self) -> VfsResult<(String, Option<String>)> {
        let (dir, there) = self.s.look(&self.path).await?;
        match &there[..] {
            [] => Ok((dir, None)),
            _ if !self.overwrite => Err(exists()),
            [i] if i.is_dir() => Err(VfsError::new(Kind::IsADirectory, "is a directory")),
            [i] if i.is_document() || i.target.is_some() => {
                Err(VfsError::unsupported("replacing a document or a shortcut of Google"))
            }
            [i] => Ok((dir, Some(i.id.clone()))),
            _ => Err(ambiguous()),
        }
    }

    async fn start(&self, kind: &str) -> VfsResult<(Method, String, Value)> {
        let (dir, old) = self.place().await?;
        Ok(match old {
            Some(id) => {
                let id = encode(id.as_bytes(), false);
                let url = format!("{}/files/{id}?uploadType={kind}", self.s.upload);
                (Method::PATCH, url, json!({}))
            }
            None => {
                let url = format!("{}/files?uploadType={kind}", self.s.upload);
                (Method::POST, url, json!({ "name": split(&self.path)?.1, "parents": [dir] }))
            }
        })
    }
}

impl Target for New {
    fn api(&self) -> &Api {
        &self.s.api
    }
    fn wants_size(&self) -> bool {
        false
    }
    fn check(&self) -> VfsResult<()> {
        block(self.place()).map(drop).map_err(|e| e.at(&self.path))
    }
    fn begin(&self, _: Option<u64>) -> VfsResult<String> {
        block(async {
            let (method, url, body) = self.start("resumable").await?;
            let client = &self.s.api.http.client;
            let make = || {
                client
                    .request(method.clone(), &url)
                    .header("content-type", "application/json; charset=UTF-8")
            };
            // An unused address does no harm.
            let r = self.s.api.run(REPEAT, make, &body.to_string().into()).await?;
            self.s.api.address(header(r.headers(), "location"))
        })
        .map_err(|e: VfsError| e.at(&self.path))
    }
    fn empty(&self) -> VfsResult<()> {
        block(async {
            let (dir, old) = self.place().await?;
            let api = &self.s.api;
            let Some(id) = old else {
                // Without content it becomes an empty file.
                let body = json!({
                    "name": split(&self.path)?.1,
                    "parents": [dir],
                    "mimeType": "application/octet-stream",
                });
                let url = format!("{}/files?fields=id", self.s.base);
                return api.json(ONCE, Method::POST, &url, Some(body)).await.map(drop);
            };
            let id = encode(id.as_bytes(), false);
            let url = format!("{}/files/{id}?uploadType=media", self.s.upload);
            let make =
                || api.http.client.patch(&url).header("content-type", "application/octet-stream");
            api.run(REPEAT, make, &Bytes::new()).await.map(drop)
        })
        .map_err(|e| e.at(&self.path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, name: &str, mime: &str) -> Item {
        Item::new(&json!({ "id": id, "name": name, "mimeType": mime }))
    }

    #[test]
    fn names_of_files() {
        let a = item("0123456789abcdef", "a/b.txt", "text/plain");
        assert_eq!(a.shown(), "a∕b.txt");
        assert_eq!(a.marked(), "a∕b {89abcdef}.txt");
        assert!(a.is_called("a∕b.txt") && a.is_called("a∕b {89abcdef}.txt"));
        assert!(!a.is_called("a∕b {00000000}.txt"));
        let d = item("0123456789abcdef", "Report", "application/vnd.google-apps.document");
        assert_eq!((d.shown(), d.is_document()), ("Report.docx".into(), true));
        assert_eq!(d.marked(), "Report {89abcdef}.docx");
        let form = item("1", "Form", "application/vnd.google-apps.form");
        assert_eq!((form.shown(), form.is_document()), ("Form".into(), true));
        assert_eq!(form.marked(), "Form {1}");
        assert_eq!(
            real_names("Report {89abcdef}.docx"),
            ["Report {89abcdef}.docx", "Report.docx", "Report {89abcdef}", "Report"]
        );
        assert_eq!(real_names("a.txt"), ["a.txt"]);
        assert_eq!(d.stored("New.docx").unwrap(), "New");
        assert_eq!(d.stored("New").unwrap_err().kind, Kind::InvalidName);
        assert_eq!(
            (a.stored("a∕b.txt").unwrap(), a.stored("c").unwrap()),
            ("a/b.txt".into(), "c".into())
        );
        assert_eq!(with_slashes("a∕b∕c").unwrap(), ["a/b/c", "a/b∕c", "a∕b/c", "a∕b∕c"]);
        assert_eq!(with_slashes("a").unwrap(), ["a"]);
        assert!(with_slashes("a∕∕∕∕∕∕").is_none());
        let mut l: BTreeMap<_, _> =
            ["/a", "/a b", "/a/b", "/a/c/d", "/b"].map(|k| (k.to_string(), ())).into();
        drop_tree(&mut l, "/a");
        assert_eq!(l.keys().collect::<Vec<_>>(), ["/a b", "/b"]);
        drop_tree(&mut l, "/");
        assert!(l.is_empty());
        assert_eq!(quote(r"it's \ here"), r"'it\'s \\ here'");
    }
}
