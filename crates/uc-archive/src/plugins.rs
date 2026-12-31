//! Archives that only a packer plugin of Total Commander understands. Each
//! open archive has a helper process of its own with the plugin in it.

use crate::source::{Check, copy_checked};
use parking_lot::{Mutex, RwLock};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, channel},
    },
    time::Duration,
};
use uc_core::{config::PluginConfig, *};
use uc_i18n::t;
use uc_plugin::{
    Error, Host, HostCommand,
    protocol::{E_UNKNOWN_FORMAT, Entry, Failure, PK_CAPS_BY_CONTENT},
};

#[derive(Default)]
struct Setup {
    plugins: Vec<PluginConfig>,
    data: PathBuf,
}

static SETUP: RwLock<Setup> = RwLock::new(Setup { plugins: Vec::new(), data: PathBuf::new() });

/// The plugins to use from now on. In `data` they keep their settings and, on
/// other systems than Windows, it holds their directory of Wine.
pub fn set_plugins(plugins: &[PluginConfig], data: &Path) {
    let plugins = plugins.iter().filter(|p| p.enabled).cloned().collect();
    *SETUP.write() = Setup { plugins, data: data.into() };
}

/// The one for files with such a name.
pub(crate) fn by_name(name: &str) -> Option<PluginConfig> {
    let setup = SETUP.read();
    let (_, ext) = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty())?;
    setup.plugins.iter().find(|p| p.handles(ext)).cloned()
}

pub(crate) fn all() -> Vec<PluginConfig> {
    SETUP.read().plugins.clone()
}

/// Of the two variants lying next to each other the one with 64 bits, as Total
/// Commander does it.
fn variant(file: &str) -> PathBuf {
    let other = PathBuf::from(format!("{file}64"));
    if !file.ends_with("64") && other.is_file() { other } else { file.into() }
}

fn command(plugin: &Path) -> VfsResult<HostCommand> {
    let wide = plugin.to_string_lossy().ends_with("64");
    let name = if wide { "uc-plugin-host.exe" } else { "uc-plugin-host32.exe" };
    let mut dirs: Vec<PathBuf> =
        std::env::var_os("UC_PLUGIN_HOST").map(Into::into).into_iter().collect();
    if let Some(d) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        dirs.extend([d.into(), d.join("../lib/ultimatecommander")]);
    }
    // Nothing can be added into a signed app of macOS.
    dirs.push(SETUP.read().data.clone());
    let missing = |m| VfsError::new(VfsErrorKind::Io, m);
    let program = dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file());
    let program = program.ok_or_else(|| missing(t!("plugin-no-host", name = name)))?;
    let wine = if cfg!(windows) {
        None
    } else if uc_plugin::has_wine() {
        Some(SETUP.read().data.join("wine"))
    } else {
        return Err(missing(t!("plugin-no-wine")));
    };
    Ok(HostCommand { program, wine })
}

fn error(e: Error) -> VfsError {
    match e {
        Error::Io(e) => e.into(),
        Error::Cancelled => VfsError::cancelled(),
        Error::Failed { what: Failure::Open | Failure::Read, code: E_UNKNOWN_FORMAT } => {
            VfsError::new(VfsErrorKind::Unsupported, "not an archive")
        }
        Error::Failed { what: Failure::Load | Failure::NotAPlugin, .. } => {
            VfsError::io(t!("plugin-not-loaded"))
        }
        Error::Failed { code, .. } => failed(code),
        Error::Died(_) => VfsError::io(t!("plugin-crashed")),
        Error::Stuck => VfsError::io(t!("plugin-stuck")),
        Error::Protocol => VfsError::io(e.to_string()),
    }
}

fn failed(code: i32) -> VfsError {
    VfsError::io(t!("plugin-error", code = code.to_string()))
}

fn start(
    file: &str,
    go: &mut dyn FnMut() -> bool,
) -> VfsResult<(Host, uc_plugin::protocol::Plugin)> {
    let file = variant(file);
    let mut h = Host::start(&command(&file)?).map_err(error)?;
    let data = SETUP.read().data.clone();
    std::fs::create_dir_all(&data)?;
    let p = h.load(&file, &data.join("plugins.ini"), go).map_err(error)?;
    Ok((h, p))
}

/// Whether the file is a plugin that works here.
pub fn try_plugin(file: &str) -> VfsResult<()> {
    start(file, &mut || true).map(drop)
}

/// A copy of an archive that is not on the disk, for all plugins that try it.
pub(crate) type Fetched = Option<(Arc<tempfile::TempDir>, PathBuf)>;

/// Files unpacked in advance may take this much.
const AHEAD: u64 = 64 << 20;

struct Work {
    host: Option<Host>,
    /// Unpacked and not read yet.
    ready: HashMap<u32, tempfile::TempPath>,
    /// How many files were unpacked the last time.
    batch: usize,
}

struct Inner {
    plugin: String,
    /// The archive on the local disk.
    path: PathBuf,
    seen: Option<FileMetadata>,
    vfs: (VfsRef, VfsPath),
    /// Files in the order of the archive and their sizes.
    files: Vec<(u32, u64)>,
    /// Everything unpacked.
    temp: tempfile::TempDir,
    _copy: Option<Arc<tempfile::TempDir>>,
    work: Mutex<Work>,
}

#[derive(Clone)]
pub(crate) struct Plugged(Arc<Inner>);

impl Plugged {
    /// Lists the archive. Fails with `Unsupported` when the plugin does not
    /// know such a file; without `by_name` it is asked first.
    pub fn open(
        plugin: &PluginConfig,
        by_name: bool,
        vfs: &VfsRef,
        path: &VfsPath,
        temp: &Path,
        fetched: &mut Fetched,
        check: Check,
    ) -> VfsResult<(Self, Vec<Entry>)> {
        let mut go = || check().is_ok();
        let (mut host, about) = start(&plugin.file, &mut go)?;
        let no = || VfsError::new(VfsErrorKind::Unsupported, "not an archive");
        if !by_name && about.caps & PK_CAPS_BY_CONTENT == 0 {
            return Err(no());
        }
        let dir = || tempfile::Builder::new().prefix("wcx").tempdir_in(temp);
        let (local, seen) = match vfs.local_path(path) {
            Some(p) => (p, Some(vfs.metadata(path)?)),
            None => {
                if fetched.is_none() {
                    // Plugins look at the extension.
                    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let ext = name.rsplit_once('.').map(|(_, e)| e);
                    let ext = ext.filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()));
                    let dir = dir()?;
                    let p = dir.path().join(format!("archive.{}", ext.unwrap_or("bin")));
                    copy_checked(&mut *vfs.open_read(path, 0)?, &mut File::create(&p)?, check)?;
                    *fetched = Some((Arc::new(dir), p));
                }
                (fetched.as_ref().expect("just made").1.clone(), None)
            }
        };
        if !by_name && !host.recognize(&local, &mut go).map_err(error)? {
            return Err(no());
        }
        let entries = host.list(&local, &mut go).map_err(error)?;
        let files = entries.iter().filter(|e| !is_dir(e)).map(|e| (e.index, e.size)).collect();
        let inner = Inner {
            plugin: plugin.file.clone(),
            path: local,
            seen,
            vfs: (vfs.clone(), path.clone()),
            files,
            temp: dir()?,
            _copy: fetched.as_ref().map(|f| f.0.clone()),
            work: Mutex::new(Work { host: Some(host), ready: HashMap::new(), batch: 0 }),
        };
        Ok((Self(Arc::new(inner)), entries))
    }

    /// The file appears on the disk only as a whole. Until then, reading is
    /// "interrupted" again and again, as with solid archives.
    pub fn read(&self, index: u32) -> VfsResult<Reader> {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let ready = self.0.work.try_lock().and_then(|mut w| w.ready.remove(&index));
        let file = ready.map(|p| VfsResult::Ok((File::open(&p)?, p))).transpose()?;
        if file.is_none() {
            let (inner, cancel) = (self.0.clone(), cancel.clone());
            std::thread::Builder::new().name("plugin".into()).spawn(move || {
                let r = inner.unpack(index, &cancel).and_then(|p| Ok((File::open(&p)?, p)));
                _ = tx.send(r);
            })?;
        }
        Ok(Reader { file, rx, cancel })
    }
}

pub(crate) fn is_dir(e: &Entry) -> bool {
    e.attributes & 0x10 != 0 || e.name.ends_with(['\\', '/'])
}

impl Inner {
    fn unpack(&self, index: u32, cancel: &AtomicBool) -> VfsResult<tempfile::TempPath> {
        let mut w = self.work.lock();
        if cancel.load(Relaxed) {
            return Err(VfsError::cancelled());
        }
        if let Some(p) = w.ready.remove(&index) {
            return Ok(p);
        }
        if let Some(seen) = &self.seen
            && !self.vfs.0.metadata(&self.vfs.1)?.is_same_version(seen)
        {
            return Err(VfsError::io(t!("error-archive-stale")).at(&self.vfs.1));
        }
        // To get to one file, the plugin goes through all before it. When they
        // are wanted one after another, more and more are taken at once.
        let used = w.ready.len() * 2 <= w.batch;
        w.batch = if used { (w.batch * 8).clamp(1, 1024) } else { 1 };
        w.ready.clear();
        let mut left = AHEAD;
        let from = self.files.iter().position(|f| f.0 == index).unwrap_or(0);
        let next = self.files[from..].iter().skip(1).take(w.batch - 1);
        let next = next.map_while(|&(i, size)| {
            left = left.checked_sub(size)?;
            Some(i)
        });
        let wanted: Vec<u32> = std::iter::once(index).chain(next).collect();
        match self.extract(&mut w, &wanted, cancel) {
            // It may be the fault of a file nobody has asked for.
            Err(e) if wanted.len() > 1 && !e.is_cancelled() => {
                w.batch = 1;
                w.ready.clear();
                self.extract(&mut w, &[index], cancel)
            }
            r => r,
        }
    }

    fn extract(
        &self,
        w: &mut Work,
        wanted: &[u32],
        cancel: &AtomicBool,
    ) -> VfsResult<tempfile::TempPath> {
        let host = match &mut w.host {
            Some(h) => h,
            None => {
                let go = &mut || !cancel.load(Relaxed);
                w.host.insert(start(&self.plugin, go)?.0)
            }
        };
        let to = |i: &u32| self.temp.path().join(i.to_string());
        let items: Vec<_> = wanted.iter().map(|i| (*i, Some(to(i)))).collect();
        // Deletes also what is left of an unfinished work.
        let mut files: HashMap<u32, _> = wanted
            .iter()
            .map(|i| Ok((*i, tempfile::TempPath::try_from_path(to(i))?)))
            .collect::<io::Result<_>>()?;
        let r = host.extract(&self.path, &items, &mut |_| !cancel.load(Relaxed));
        if matches!(r, Err(Error::Died(_) | Error::Stuck | Error::Io(_) | Error::Protocol)) {
            w.host = None;
        }
        let mut result = Err(failed(0));
        for (i, code) in r.map_err(error)? {
            let Some(p) = files.remove(&i) else { continue };
            match (code, i == wanted[0]) {
                (0, true) => result = Ok(p),
                (0, false) => _ = w.ready.insert(i, p),
                (code, true) => result = Err(failed(code)),
                // Whoever wants it will hear about it then.
                (_, false) => {}
            }
        }
        result
    }
}

pub(crate) struct Reader {
    /// The file has to be closed before Windows lets it be deleted.
    file: Option<(File, tempfile::TempPath)>,
    rx: Receiver<VfsResult<(File, tempfile::TempPath)>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}

impl Read for Reader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let f = match &mut self.file {
            Some(f) => f,
            None => match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => self.file.insert(r?),
                Err(RecvTimeoutError::Timeout) => return Err(io::ErrorKind::Interrupted.into()),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other(t!("plugin-crashed")));
                }
            },
        };
        f.0.read(b)
    }
}
