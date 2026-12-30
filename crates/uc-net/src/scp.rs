//! For servers with a shell but without SFTP.
//!
//! Like the SCP mode of WinSCP, this drives standard commands of the remote
//! shell. Content goes through `cat` and `tail` instead of the `scp` program,
//! which many current servers do not install and which cannot resume.

use crate::{
    NetOptions, Prompter, block,
    listing::{self, Item, Style},
    names, rename_over,
    ssh::{Live, Reconnect, Service, Session, quote, ssh_err},
};
use jiff::Timestamp;
use russh::{Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, client::Msg};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    io::{self, Read, Write},
    sync::Arc,
    time::SystemTime,
};
use uc_core::{
    Accounts, CreateOptions, FileEntry, FileKind, FileMetadata, SpaceInfo, Vfs, VfsCapabilities,
    VfsError, VfsErrorKind as Kind, VfsPath, VfsResult, VfsWrite, accounts,
};
use uc_vault::Connection;

impl Service for Live {
    async fn start(session: &Session) -> VfsResult<Self> {
        session.connect().await
    }
    fn is_alive(&self) -> bool {
        !self.handle.is_closed()
    }
}

pub struct ScpVfs {
    net: Arc<Reconnect<Live>>,
    id: String,
    url: String,
    /// What the user has called the server.
    c: Connection,
}

const EXISTS: u32 = 91;
const IS_DIR: u32 = 92;
const CHANGED: u32 = 93;

/// `ls` without `--time-style`: on macOS and BSD, `T` gives whole times. The
/// time zone of the server is not known here.
const OTHER_LS: &str = "export TZ=UTC0; case \"$(ls -ldT / 2>/dev/null)\" in \
    *:??:??' '????' /') echo full; T=T;; *) echo plain; T=;; esac;";

fn q(p: &VfsPath) -> String {
    quote(p.as_posix().unwrap_or("/"))
}

async fn start(l: &Live, cmd: &str) -> VfsResult<Channel<Msg>> {
    let ch = l.handle.channel_open_session().await.map_err(ssh_err)?;
    // The login shell may be csh or fish; `sh` understands us everywhere.
    let cmd = format!("exec env LC_ALL=C sh -c {}", quote(cmd));
    ch.exec(true, names::encode(&cmd)).await.map_err(ssh_err)?;
    Ok(ch)
}

fn failure(code: Option<u32>, stderr: &[u8]) -> VfsError {
    let text = names::decode(stderr);
    let text = text.trim();
    let low = text.to_lowercase();
    let has = |s: &str| low.contains(s);
    let kind = match code {
        None => Kind::Connection,
        Some(EXISTS) => Kind::AlreadyExists,
        Some(IS_DIR) => Kind::IsADirectory,
        _ if has("no such file") || has("cannot access") => Kind::NotFound,
        _ if has("permission denied") || has("not permitted") || has("read-only") => {
            Kind::PermissionDenied
        }
        _ if has("not empty") => Kind::DirectoryNotEmpty,
        _ if has("exist") || has("cannot overwrite") => Kind::AlreadyExists,
        _ if has("no space") || has("quota") => Kind::NoSpace,
        _ if has("not a directory") => Kind::NotADirectory,
        _ => Kind::Io,
    };
    let m = match (code, text) {
        (None, "") => "the connection was lost".into(),
        (Some(EXISTS), _) => "file exists".into(),
        (Some(IS_DIR), _) => "is a directory".into(),
        (Some(CHANGED), _) => "the partial file has changed".into(),
        (Some(c), "") => format!("remote command failed ({c})"),
        (_, t) => t.to_string(),
    };
    VfsError::new(kind, m)
}

/// Output of a command that is expected to be short.
async fn run(l: &Live, cmd: &str) -> VfsResult<Vec<u8>> {
    let mut ch = start(l, cmd).await?;
    let (mut out, mut stderr, mut code) = (Vec::new(), Vec::new(), None);
    let mut whole = false;
    while let Some(m) = ch.wait().await {
        match m {
            ChannelMsg::Data { data } => out.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, .. } => stderr.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
            ChannelMsg::Failure => {
                return Err(VfsError::new(Kind::Unsupported, "the server does not run commands"));
            }
            ChannelMsg::Eof | ChannelMsg::Close => whole = true,
            _ => {}
        }
    }
    match verdict(code, whole) {
        Some(0) => Ok(out),
        code => Err(failure(code, &stderr)),
    }
}

/// The exit status overtakes output that still waits on the server. Without
/// the end of the channel that output was lost together with the connection.
fn verdict(code: Option<u32>, whole: bool) -> Option<u32> {
    code.filter(|c| whole || *c != 0)
}

/// Lines of `ls`. `broken`: the names that contain line breaks or end with a
/// carriage return.
fn entries(list: &str, style: Style, broken: &[&str], now: Timestamp) -> VfsResult<Vec<Item>> {
    let mut by_line: HashMap<&str, Vec<&str>> = HashMap::new();
    for n in broken {
        by_line.entry(n.split('\n').next().unwrap_or(n)).or_default().push(n);
    }
    let mut items = Vec::new();
    let mut rest = list;
    while !rest.is_empty() {
        let (line, next) = rest.split_once('\n').unwrap_or((rest, ""));
        let long = listing::unix_meta(line, style, now).and_then(|(meta, at)| {
            let text = rest.get(at..)?;
            let ends = |s: &str| {
                s.is_empty()
                    || s.starts_with('\n')
                    || (meta.kind.is_symlink() && s.starts_with(" -> "))
            };
            // The first line of a name ends with the line or before an arrow.
            let first = line.get(at..)?;
            let arrows = first.match_indices(" -> ").filter(|_| meta.kind.is_symlink());
            let heads = arrows.map(|(i, _)| &first[..i]).chain([first]);
            let fits = heads
                .filter_map(|h| by_line.get(h))
                .flatten()
                .filter_map(|n| Some((*n, text.strip_prefix(n)?)));
            let (name, after) = fits.filter(|f| ends(f.1)).max_by_key(|f| f.0.len())?;
            Some((meta, name, after))
        });
        if let Some((meta, name, after)) = long {
            let (end, next) = after.split_once('\n').unwrap_or((after, ""));
            let target = end.strip_prefix(" -> ").map(Into::into);
            items.push(Item { name: name.into(), meta, target });
            rest = next;
            continue;
        }
        match listing::unix(line, style, now) {
            Some(i) => items.push(i),
            None if listing::is_noise(line) => {}
            // An incomplete list would look as if files had been deleted.
            None => {
                let m = format!("unknown format of the directory listing: {line}");
                return Err(VfsError::io(m));
            }
        }
        rest = next;
    }
    Ok(items)
}

impl ScpVfs {
    pub fn connect(
        c: &Connection,
        o: &NetOptions,
        prompter: Arc<dyn Prompter>,
    ) -> VfsResult<(Self, String)> {
        let session = Session::new(c, o, prompter)?;
        let id = session.id(c.protocol);
        let net = Arc::new(Reconnect::<Live>::new(session));
        let v = Self { net, id, url: c.url(), c: c.without_secrets() };
        let home = v.command(false, "pwd")?;
        Ok((v, names::decode(&home).trim_end_matches('\n').into()))
    }

    fn command(&self, again: bool, cmd: &str) -> VfsResult<Vec<u8>> {
        self.net.run(again, |l| async move { run(&l, cmd).await })
    }

    /// `ls` with exact times where GNU, BusyBox or BSD is there, else the standard.
    /// Then links to directories, and names that `ls` spreads over lines.
    fn list(&self, dir: &str) -> VfsResult<(Vec<Item>, HashSet<String>)> {
        let out = self.command(
            true,
            &format!(
                "if ls -d --time-style=+%s / >/dev/null 2>&1; then echo epoch; \
                 ls -lan --time-style=+%s {dir}/ || exit; \
                 else {OTHER_LS} ls -lan$T {dir}/ || exit; fi; \
                 echo; echo ///; nl=$(printf '\\nx'); nl=${{nl%x}}; cr=$(printf '\\r'); \
                 cd {dir} && for f in * .*; do \
                 if [ -L \"$f\" ] && [ -d \"$f\" ]; then printf 'd%s\\0' \"$f\"; fi; \
                 case \"$f\" in *\"$nl\"*|*\"$cr\") printf 'n%s\\0' \"$f\";; esac; done; exit 0"
            ),
        )?;
        let text = names::decode(&out);
        let (kind, text) = text.split_once('\n').unwrap_or_default();
        // The last one: a link may lead to a path that looks like this.
        let (list, rest) = text.rsplit_once("\n///\n").unwrap_or((text, ""));
        let named = |c: char| rest.split('\0').filter_map(move |s| s.strip_prefix(c));
        let broken: Vec<_> = named('n').collect();
        let style = match kind {
            "epoch" => Style::Epoch,
            "full" => Style::Full,
            _ => Style::Numbers,
        };
        let items = entries(list, style, &broken, Timestamp::now())?;
        Ok((items, named('d').map(Into::into).collect()))
    }

    fn stat(&self, path: &VfsPath, follow: bool) -> VfsResult<FileMetadata> {
        let f = q(path);
        let l = if follow { "L" } else { "" };
        let out = self
            .command(
                true,
                &format!(
                    "ls -lnd{l} --time-style=+%s {f} 2>/dev/null && exit; \
                     {OTHER_LS} ls -lnd{l}$T {f}"
                ),
            )
            .map_err(|e| e.at(path))?;
        let text = names::decode(&out);
        let (style, line) = match text.split_once('\n') {
            Some(("full", l)) => (Style::Full, l),
            Some(("plain", l)) => (Style::Numbers, l),
            _ => (Style::Epoch, text.as_str()),
        };
        let (mut m, _) = listing::unix_meta(line, style, Timestamp::now())
            .ok_or_else(|| VfsError::io("cannot read the attributes").at(path))?;
        // `ls -L` of BSD shows the link itself when it leads nowhere.
        if follow && m.kind.is_symlink() {
            return Err(VfsError::new(Kind::NotFound, "the link leads nowhere").at(path));
        }
        m.hidden = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if m.is_dir() {
            m.size = 0;
        }
        Ok(m)
    }
}

struct Reader {
    ch: Channel<Msg>,
    data: Vec<u8>,
    pos: usize,
    stderr: Vec<u8>,
    code: Option<u32>,
    whole: bool,
    done: bool,
}

impl Reader {
    async fn fill(&mut self) -> VfsResult<()> {
        while self.pos == self.data.len() && !self.done {
            match self.ch.wait().await {
                Some(ChannelMsg::Data { data }) => (self.data, self.pos) = (data.to_vec(), 0),
                Some(ChannelMsg::ExtendedData { data, .. }) => self.stderr.extend_from_slice(&data),
                Some(ChannelMsg::ExitStatus { exit_status }) => self.code = Some(exit_status),
                Some(ChannelMsg::Eof | ChannelMsg::Close) => self.whole = true,
                Some(_) => {}
                None => {
                    self.done = true;
                    // Without a status the connection broke in the middle.
                    let code = verdict(self.code, self.whole);
                    if code != Some(0) {
                        return Err(failure(code, &self.stderr));
                    }
                }
            }
        }
        Ok(())
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        block(self.fill())?;
        let n = buf.len().min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct Writer {
    rx: ChannelReadHalf,
    tx: ChannelWriteHalf<Msg>,
    stderr: Vec<u8>,
    code: Option<u32>,
}

impl Writer {
    /// Follow the command until it ends.
    async fn ended(&mut self) -> VfsResult<()> {
        while let Some(m) = self.rx.wait().await {
            match m {
                ChannelMsg::ExtendedData { data, .. } => self.stderr.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => self.code = Some(exit_status),
                _ => {}
            }
        }
        if self.code == Some(0) { Ok(()) } else { Err(failure(self.code, &self.stderr)) }
    }

    async fn send(&mut self, data: Vec<u8>) -> VfsResult<()> {
        let tx = &self.tx;
        // Sending waits for the server to accept more data. That never comes
        // once the command or the connection has ended, so watch for it.
        let sent = {
            let send = tx.data_bytes(data);
            tokio::pin!(send);
            loop {
                tokio::select! {
                    r = &mut send => break r.is_ok(),
                    m = self.rx.wait() => match m {
                        Some(ChannelMsg::ExtendedData { data, .. }) => {
                            self.stderr.extend_from_slice(&data)
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            self.code = Some(exit_status)
                        }
                        Some(_) => {}
                        None => break false,
                    },
                }
            }
        };
        if sent {
            return Ok(());
        }
        self.ended().await?;
        Err(VfsError::io("the server stopped reading"))
    }
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        block(self.send(buf.to_vec()))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl VfsWrite for Writer {
    fn finish(mut self: Box<Self>) -> VfsResult<()> {
        block(async {
            let sent = self.tx.eof().await;
            self.ended().await?;
            sent.map_err(ssh_err)
        })
    }
}

impl Vfs for ScpVfs {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn label(&self) -> String {
        self.url.clone()
    }
    fn address(&self, path: &VfsPath) -> Option<String> {
        crate::way::address(&self.c, path)
    }
    fn capabilities(&self) -> VfsCapabilities {
        VfsCapabilities {
            write: true,
            rename: true,
            symlink: true,
            chmod: true,
            chown: true,
            set_times: true,
            read_from: true,
            append: true,
            atomic_create: false,
            remote: true,
            ..VfsCapabilities::READ_ONLY
        }
    }
    fn root(&self) -> VfsPath {
        VfsPath::posix("/")
    }

    fn read_dir(&self, path: &VfsPath) -> VfsResult<Vec<FileEntry>> {
        let (items, links) = self.list(&q(path)).map_err(|e| e.at(path))?;
        Ok(items
            .into_iter()
            .map(|mut i| {
                match &mut i.meta.kind {
                    FileKind::Symlink { to_dir } => *to_dir = links.contains(&i.name),
                    FileKind::Dir => i.meta.size = 0,
                    _ => {}
                }
                FileEntry::new(path.join(i.name), i.meta)
            })
            .collect())
    }

    fn symlink_metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        let mut m = self.stat(path, false)?;
        if m.kind.is_symlink() {
            m.kind = FileKind::Symlink { to_dir: self.metadata(path).is_ok_and(|m| m.is_dir()) };
        }
        Ok(m)
    }

    fn metadata(&self, path: &VfsPath) -> VfsResult<FileMetadata> {
        self.stat(path, true)
    }

    fn open_read(&self, path: &VfsPath, offset: u64) -> VfsResult<Box<dyn Read + Send>> {
        let f = q(path);
        let cat = match offset {
            0 => format!("exec cat < {f}"),
            n => format!("exec tail -c +{} < {f}", n + 1),
        };
        // `ok` tells that the file could be opened.
        let cmd = format!("[ -d {f} ] && exit {IS_DIR}; : < {f} || exit; echo ok; {cat}");
        self.net
            .run(true, |l| {
                let cmd = &cmd;
                async move {
                    let ch = start(&l, cmd).await?;
                    let mut r = Reader {
                        ch,
                        data: Vec::new(),
                        pos: 0,
                        stderr: Vec::new(),
                        code: None,
                        whole: false,
                        done: false,
                    };
                    for want in *b"ok\n" {
                        r.fill().await?;
                        if r.data.get(r.pos) != Some(&want) {
                            return Err(VfsError::io("unexpected output of the remote shell"));
                        }
                        r.pos += 1;
                    }
                    Ok(Box::new(r) as Box<dyn Read + Send>)
                }
            })
            .map_err(|e| e.at(path))
    }

    fn create(&self, path: &VfsPath, o: CreateOptions) -> VfsResult<Box<dyn VfsWrite>> {
        let f = q(path);
        let open = match o.append_at {
            Some(n) => format!(
                "[ \"$(wc -c < {f} | tr -d ' ')\" = {n} ] || exit {CHANGED}; \
                 set -f; set -- $(ls -lnd {f}); \
                 case \"$1 $2\" in -*\" 1\") ;; *) exit {CHANGED};; esac; exec 3>>{f} || exit"
            ),
            None if o.overwrite => format!("[ -d {f} ] && exit {IS_DIR}; exec 3>{f} || exit"),
            // `set -C`: the shell opens the file with O_EXCL.
            None => format!(
                "if [ -e {f} ] || [ -L {f} ]; then exit {EXISTS}; fi; set -C; exec 3>{f} || exit; set +C"
            ),
        };
        let mode = match o.mode {
            Some(m) => format!("chmod {:o} {f} 2>/dev/null; ", m & 0o777 | 0o200),
            None => String::new(),
        };
        let cmd = format!("{open}; {mode}echo ok; exec cat >&3");
        self.net
            .run(false, |l| {
                let cmd = &cmd;
                async move {
                    let mut ch = start(&l, cmd).await?;
                    let (mut out, mut stderr, mut code) = (Vec::new(), Vec::new(), None);
                    while out != b"ok\n" {
                        // Would wait forever for something that has passed.
                        if !b"ok\n".starts_with(&out) {
                            return Err(VfsError::io("unexpected output of the remote shell"));
                        }
                        match ch.wait().await {
                            Some(ChannelMsg::Data { data }) => out.extend_from_slice(&data),
                            Some(ChannelMsg::ExtendedData { data, .. }) => {
                                stderr.extend_from_slice(&data)
                            }
                            Some(ChannelMsg::ExitStatus { exit_status }) => {
                                code = Some(exit_status)
                            }
                            Some(_) => {}
                            None => return Err(failure(code, &stderr)),
                        }
                    }
                    let (rx, tx) = ch.split();
                    Ok(Box::new(Writer { rx, tx, stderr, code }) as Box<dyn VfsWrite>)
                }
            })
            .map_err(|e| e.at(path))
    }

    fn mkdir(&self, path: &VfsPath) -> VfsResult<()> {
        self.command(false, &format!("mkdir {}", q(path))).map(drop).map_err(|e| e.at(path))
    }

    fn remove_file(&self, path: &VfsPath) -> VfsResult<()> {
        let f = q(path);
        // `rm -f` keeps quiet about missing files, so ask first.
        self.command(
            false,
            &format!(
                "[ -L {f} ] || [ -e {f} ] || {{ echo 'No such file' >&2; exit 1; }}; rm -f {f}"
            ),
        )
        .map(drop)
        .map_err(|e| e.at(path))
    }

    fn remove_dir(&self, path: &VfsPath) -> VfsResult<()> {
        self.command(false, &format!("rmdir {}", q(path))).map(drop).map_err(|e| e.at(path))
    }

    fn rename(&self, from: &VfsPath, to: &VfsPath, overwrite: bool) -> VfsResult<()> {
        let mv = |from: &VfsPath, to: &VfsPath, taken: &str| {
            let (a, b) = (q(from), q(to));
            let cmd = format!("b={b}; if {taken}; then exit {EXISTS}; fi; mv -f {a} \"$b\"");
            self.command(false, &cmd).map(drop)
        };
        let free = |a: &VfsPath, b: &VfsPath| mv(a, b, r#"[ -e "$b" ] || [ -L "$b" ]"#);
        if !overwrite {
            free(from, to)
        } else {
            // `mv` would move the file into a directory, also into one behind a
            // link. That link has to go first.
            match mv(from, to, r#"[ -d "$b" ]"#) {
                Err(e) if e.kind == Kind::AlreadyExists => rename_over(self, from, to, &free),
                r => r,
            }
        }
        .map_err(|e| e.at(from))
    }

    fn read_link(&self, path: &VfsPath) -> VfsResult<OsString> {
        let out = self.command(true, &format!("readlink {}", q(path))).map_err(|e| e.at(path))?;
        Ok(names::decode(out.strip_suffix(b"\n").unwrap_or(&out)).into())
    }

    fn symlink(&self, target: &OsString, link: &VfsPath) -> VfsResult<()> {
        let (t, l) = (quote(&target.to_string_lossy()), q(link));
        self.command(
            false,
            &format!("if [ -e {l} ] || [ -L {l} ]; then exit {EXISTS}; fi; ln -s -- {t} {l}"),
        )
        .map(drop)
        .map_err(|e| e.at(link))
    }

    fn set_mode(&self, path: &VfsPath, mode: u32) -> VfsResult<()> {
        self.command(true, &format!("chmod {:o} {}", mode & 0o7777, q(path)))
            .map(drop)
            .map_err(|e| e.at(path))
    }

    fn set_owner(&self, path: &VfsPath, uid: Option<u32>, gid: Option<u32>) -> VfsResult<()> {
        let text = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
        let (cmd, owner) = match uid {
            Some(_) if gid.is_some() => ("chown", format!("{}:{}", text(uid), text(gid))),
            Some(_) => ("chown", text(uid)),
            None => ("chgrp", text(gid)),
        };
        self.command(true, &format!("{cmd} -h {owner} {}", q(path)))
            .map(drop)
            .map_err(|e| e.at(path))
    }

    fn accounts(&self) -> VfsResult<Accounts> {
        accounts::from_files(self)
    }

    fn set_modified(&self, path: &VfsPath, time: SystemTime) -> VfsResult<()> {
        let t = Timestamp::try_from(time).map_err(|e| VfsError::io(e.to_string()).at(path))?;
        let t = t.strftime("%Y%m%d%H%M.%S");
        self.command(true, &format!("TZ=UTC touch -m -t {t} {}", q(path)))
            .map(drop)
            .map_err(|e| e.at(path))
    }

    fn space(&self, path: &VfsPath) -> VfsResult<Option<SpaceInfo>> {
        let out = self.command(true, &format!("df -Pk {}", q(path))).map_err(|e| e.at(path))?;
        let text = names::decode(&out);
        let n: Vec<u64> = text
            .lines()
            .nth(1)
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|w| w.parse().ok())
            .collect();
        Ok(match n[..] {
            [total, _, free, ..] => Some(SpaceInfo { total: total * 1024, free: free * 1024 }),
            _ => None,
        })
    }
}
