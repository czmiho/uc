use std::{
    fmt, io,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use crate::protocol::*;

/// How long a plugin may take to notice that it was cancelled.
const PATIENCE: Duration = Duration::from_secs(5);
/// The first start of Wine creates its whole directory.
const START: Duration = Duration::from_secs(120);

/// How to start the helper.
#[derive(Debug, Clone)]
pub struct HostCommand {
    /// `uc-plugin-host.exe`, of the same bitness as the plugin.
    pub program: PathBuf,
    /// Outside Windows: the directory of Wine for plugins. Never the one that
    /// the user has for other programs.
    pub wine: Option<PathBuf>,
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The helper is gone, most likely the plugin crashed it.
    Died(Option<i32>),
    /// It did not react to cancelling, so it was killed.
    Stuck,
    Cancelled,
    Failed {
        what: Failure,
        code: i32,
    },
    Protocol,
}

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::Died(Some(c)) => write!(f, "the plugin crashed ({:#x})", *c as u32),
            Self::Died(None) => f.write_str("the plugin crashed"),
            Self::Stuck => f.write_str("the plugin did not respond"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Failed { what, code } => write!(f, "{what:?}, error {code}"),
            Self::Protocol => f.write_str("unexpected answer from the helper"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Whether there is Wine on this computer.
pub fn has_wine() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("wine").is_file()))
}

pub struct Host {
    child: Child,
    stdin: ChildStdin,
    replies: mpsc::Receiver<Reply>,
    wine: bool,
    /// Links to files whose names Windows would not understand.
    #[cfg(unix)]
    links: tempfile::TempDir,
    pub bits: u32,
}

impl Drop for Host {
    fn drop(&mut self) {
        _ = self.child.kill();
        _ = self.child.wait();
    }
}

impl Host {
    pub fn start(how: &HostCommand) -> Result<Self, Error> {
        let mut c = match &how.wine {
            None => Command::new(&how.program),
            Some(prefix) => {
                std::fs::create_dir_all(prefix)?;
                // Wine refuses a relative one.
                let prefix = std::path::absolute(prefix)?;
                let mut c = Command::new("wine");
                c.arg(&how.program).env("WINEPREFIX", prefix).env("WINEDEBUG", "-all");
                // No offers to download Mono and Gecko, no entries in the menu
                // of the desktop.
                c.env("WINEDLLOVERRIDES", "mscoree,mshtml,winemenubuilder.exe=");
                c
            }
        };
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child =
            c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let (tx, replies) = mpsc::channel();
        std::thread::spawn(move || {
            for line in out.lines() {
                let Some(r) = line.ok().and_then(|l| serde_json::from_str(&l).ok()) else { break };
                if tx.send(r).is_err() {
                    break;
                }
            }
        });
        let mut h = Self {
            child,
            stdin,
            replies,
            wine: how.wine.is_some(),
            #[cfg(unix)]
            links: tempfile::tempdir()?,
            bits: 0,
        };
        match h.replies.recv_timeout(START) {
            Ok(Reply::Hello { version: VERSION, bits }) => h.bits = bits,
            Ok(_) => return Err(Error::Protocol),
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(Error::Stuck),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(h.died()),
        }
        Ok(h)
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    fn died(&mut self) -> Error {
        // The output closes a moment before the process ends.
        let end = Instant::now() + PATIENCE;
        loop {
            match self.child.try_wait() {
                Ok(Some(s)) => return Error::Died(s.code()),
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
                _ => return Error::Died(None),
            }
        }
    }

    /// Sends the request and hands all replies but the last one to `on`,
    /// which returns whether to go on. It is also asked every 100 ms with
    /// `None`, as a stuck plugin says nothing.
    fn call(
        &mut self,
        r: &Request,
        on: &mut dyn FnMut(Option<Reply>) -> bool,
    ) -> Result<Reply, Error> {
        if self.write(r).is_err() {
            return Err(self.died());
        }
        let mut cancelled: Option<Instant> = None;
        loop {
            let go = match self.replies.recv_timeout(Duration::from_millis(100)) {
                Ok(Reply::Failed { .. } | Reply::Done) if cancelled.is_some() => {
                    return Err(Error::Cancelled);
                }
                Ok(Reply::Failed { what, code }) => return Err(Error::Failed { what, code }),
                Ok(r @ (Reply::Done | Reply::Loaded(_) | Reply::Recognized { .. })) => {
                    return Ok(r);
                }
                Ok(r) => on(Some(r)),
                Err(mpsc::RecvTimeoutError::Timeout) => on(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(self.died()),
            };
            match cancelled {
                None if !go => {
                    cancelled = Some(Instant::now());
                    _ = self.write(&Request::Cancel);
                }
                Some(t) if t.elapsed() > PATIENCE => {
                    _ = self.child.kill();
                    return Err(Error::Stuck);
                }
                _ => {}
            }
        }
    }

    fn write(&mut self, r: &Request) -> io::Result<()> {
        let mut line = serde_json::to_vec(r)?;
        line.push(b'\n');
        self.stdin.write_all(&line)
    }

    /// For what takes only a moment, unless the plugin is stuck.
    fn quick(&mut self, r: &Request, go: &mut dyn FnMut() -> bool) -> Result<Reply, Error> {
        let end = Instant::now() + START;
        let mut late = false;
        let r = self.call(r, &mut |_| {
            late |= Instant::now() > end;
            !late && go()
        });
        if late && matches!(r, Err(Error::Cancelled)) { Err(Error::Stuck) } else { r }
    }

    pub fn load(
        &mut self,
        plugin: &Path,
        ini: &Path,
        go: &mut dyn FnMut() -> bool,
    ) -> Result<Plugin, Error> {
        let r = Request::Load { plugin: self.path(plugin)?, ini: self.path(ini)? };
        match self.quick(&r, go)? {
            Reply::Loaded(p) => Ok(p),
            _ => Err(Error::Protocol),
        }
    }

    pub fn recognize(&mut self, file: &Path, go: &mut dyn FnMut() -> bool) -> Result<bool, Error> {
        let r = Request::Recognize { file: self.path(file)? };
        match self.quick(&r, go)? {
            Reply::Recognized { yes } => Ok(yes),
            _ => Err(Error::Protocol),
        }
    }

    pub fn list(
        &mut self,
        archive: &Path,
        go: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<Entry>, Error> {
        let mut all = Vec::new();
        let r = Request::List { archive: self.path(archive)? };
        self.call(&r, &mut |r| {
            if let Some(Reply::Entry(e)) = r {
                all.push(e);
            }
            go()
        })?;
        Ok(all)
    }

    /// Unpacks entries to the given files, `None` only tests them. `on` gets
    /// progress as the plugin reports it. Returns the error of each entry.
    pub fn extract(
        &mut self,
        archive: &Path,
        items: &[(u32, Option<PathBuf>)],
        on: &mut dyn FnMut(Option<i32>) -> bool,
    ) -> Result<Vec<(u32, i32)>, Error> {
        let mut wanted = Vec::new();
        for (index, to) in items {
            let to = to.as_deref().map(|t| self.path(t)).transpose()?;
            wanted.push(Item { index: *index, to });
        }
        wanted.sort_by_key(|i| i.index);
        let r = Request::Extract { archive: self.path(archive)?, items: wanted };
        let mut results = Vec::new();
        self.call(&r, &mut |r| match r {
            Some(Reply::Item { index, mut code }) => {
                // Catalogues of disks have only names, yet they report success.
                let to = items.iter().find(|i| i.0 == index).and_then(|i| i.1.as_ref());
                if code == 0 && to.is_some_and(|t| !t.exists()) {
                    code = E_NOT_SUPPORTED;
                }
                results.push((index, code));
                on(None)
            }
            Some(Reply::Progress { size }) => on(Some(size)),
            _ => on(None),
        })?;
        Ok(results)
    }

    /// The path as the helper sees it.
    fn path(&self, p: &Path) -> Result<String, Error> {
        let p = std::path::absolute(p)?;
        if !self.wine {
            return Ok(p.to_str().ok_or(Error::Protocol)?.to_string());
        }
        if let Some(w) = wine_path(&p) {
            return Ok(w);
        }
        #[cfg(unix)]
        {
            let n = std::fs::read_dir(self.links.path())?.count();
            // Plugins decide by the extension.
            let ext = p.extension().and_then(|e| e.to_str()).filter(|e| fits(e));
            let link = self.links.path().join(match ext {
                Some(e) => format!("{n}.{e}"),
                None => n.to_string(),
            });
            std::os::unix::fs::symlink(&p, &link)?;
            wine_path(&link).ok_or(Error::Protocol)
        }
        #[cfg(not(unix))]
        Err(Error::Protocol)
    }
}

/// Windows allows such a name, so Wine finds the file under it.
fn fits(name: &str) -> bool {
    !name.contains(|c: char| c < ' ' || "\\:*?\"<>|".contains(c)) && !name.ends_with(['.', ' '])
}

/// Wine shows the root directory as the disk Z.
fn wine_path(p: &Path) -> Option<String> {
    let parts: Vec<_> = p.to_str()?.split('/').skip(1).collect();
    parts.iter().all(|n| fits(n)).then(|| format!("Z:\\{}", parts.join("\\")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_for_wine() {
        let w = |p: &str| wine_path(Path::new(p));
        assert_eq!(w("/home/a b/č.zip").as_deref(), Some("Z:\\home\\a b\\č.zip"));
        for p in ["/a:b", "/a\\b", "/dir./x", "/x "] {
            assert_eq!(w(p), None, "{p}");
        }
    }
}
