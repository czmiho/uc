//! Disks and other places for the volume bar, and news about them.

use crate::platform;
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{Mutex, Once, mpsc},
    time::{Duration, Instant},
};
use uc_core::SpaceInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VolumeKind {
    #[default]
    Fixed,
    /// It may disappear at any time.
    Removable,
    Optical,
    Network,
    Memory,
    Home,
}

/// A mounted disk or drive letter.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Volume {
    /// Short, for the volume bar.
    pub label: String,
    /// The name of the medium, or the server behind a drive letter.
    pub name: String,
    pub file_system: String,
    /// What the system calls the device, where that is not the path.
    pub device: String,
    pub path: PathBuf,
    pub kind: VolumeKind,
    pub space: Option<SpaceInfo>,
}

impl Volume {
    pub(crate) fn new(label: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self { label: label.into(), path: path.into(), ..Self::default() }
    }

    pub fn can_eject(&self) -> bool {
        match self.kind {
            VolumeKind::Removable | VolumeKind::Optical => true,
            VolumeKind::Network => !self.device.is_empty(),
            _ => false,
        }
    }
}

/// So long a disk may think about its name and its free space.
const PATIENCE: Duration = Duration::from_secs(2);

/// Disks that are being asked: by how many threads, and whether somebody has
/// already waited in vain. Then nobody else asks until it answers.
static ASKED: Mutex<Option<HashMap<PathBuf, (u32, bool)>>> = Mutex::new(None);

fn asked<T>(f: impl FnOnce(&mut HashMap<PathBuf, (u32, bool)>) -> T) -> T {
    f(ASKED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default())
}

/// Returns false for a silent disk.
fn start_asking(p: &Path) -> bool {
    asked(|a| {
        let (threads, silent) = a.entry(p.into()).or_default();
        *threads += !*silent as u32;
        !*silent
    })
}

fn answered(p: &Path) {
    asked(|a| {
        if let Some((threads, _)) = a.get_mut(p) {
            *threads -= 1;
            if *threads == 0 {
                a.remove(p);
            }
        }
    });
}

/// All volumes. A dead server or a sleeping disk only lacks its details, it
/// does not hold up the others.
pub fn volumes() -> Vec<Volume> {
    detailed(platform::list_volumes(), platform::describe, PATIENCE)
}

fn detailed(mut all: Vec<Volume>, describe: fn(&mut Volume), patience: Duration) -> Vec<Volume> {
    let (tx, rx) = mpsc::channel();
    let mut waiting = HashSet::new();
    for (i, v) in all.iter().enumerate() {
        if !start_asking(&v.path) {
            continue;
        }
        let (mut v, path, tx) = (v.clone(), v.path.clone(), tx.clone());
        let started = std::thread::Builder::new().name("uc-volume".into()).spawn(move || {
            describe(&mut v);
            answered(&v.path);
            let _ = tx.send((i, v));
        });
        match started {
            Ok(_) => drop(waiting.insert(i)),
            Err(_) => answered(&path),
        }
    }
    let end = Instant::now() + patience;
    while !waiting.is_empty() {
        let Ok((i, v)) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) else {
            break;
        };
        waiting.remove(&i);
        all[i] = v;
    }
    asked(|a| {
        for i in waiting {
            // Not there any more: it has answered right now.
            if let Some((_, silent)) = a.get_mut(&all[i].path) {
                *silent = true;
            }
        }
    });
    all
}

type Listener = Box<dyn Fn() -> bool + Send>;
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

/// Calls `f` from another thread whenever a disk comes or goes, until it
/// returns false.
pub fn watch(f: impl Fn() -> bool + Send + 'static) {
    static START: Once = Once::new();
    let listeners = || LISTENERS.lock().unwrap_or_else(|e| e.into_inner());
    listeners().push(Box::new(f));
    START.call_once(|| {
        // Without the thread the list is only read when the user asks for it.
        let _ = std::thread::Builder::new().name("uc-volumes".into()).spawn(move || {
            let mut watcher = platform::VolumeWatcher::new();
            loop {
                watcher.wait();
                // Several partitions of one disk come together.
                std::thread::sleep(Duration::from_millis(300));
                listeners().retain(|f| f());
            }
        });
    });
}

/// Safely remove a medium, or disconnect a network drive. The error says who
/// is still using it, as far as the system tells.
pub fn eject(v: &Volume) -> io::Result<()> {
    platform::eject(v)
}

/// Does `path` lie on a volume of this list?
pub fn find<'a>(all: &'a [Volume], path: &Path) -> Option<&'a Volume> {
    all.iter().filter(|v| path.starts_with(&v.path)).max_by_key(|v| v.path.as_os_str().len())
}

/// What was copied to a disk that may be pulled out is really there afterwards.
/// Only Linux keeps gigabytes of it in memory.
pub fn flush_removable(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return platform::flush_removable(path);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        Ok(())
    }
}

/// Runs a program of the system; what it complains about becomes the error.
#[cfg(unix)]
pub(crate) fn run(program: &str, args: &[&std::ffi::OsStr]) -> io::Result<()> {
    let out = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .env("LC_ALL", "C.UTF-8")
        .output()?;
    if out.status.success() {
        return Ok(());
    }
    let text = [&out.stderr[..], &out.stdout[..]].concat();
    Err(io::Error::other(String::from_utf8_lossy(&text).trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

    #[test]
    fn deepest_volume_wins() {
        let all = [Volume::new("/", "/"), Volume::new("a", "/media/a")];
        let at = |p: &str| find(&all, Path::new(p)).map(|v| v.label.as_str());
        assert_eq!(at("/media/a/b"), Some("a"));
        assert_eq!(at("/media/ab"), Some("/"));
    }

    #[test]
    fn volumes_have_details() {
        let all = volumes();
        assert!(all.iter().any(|v| v.space.is_some()), "{all:?}");
    }

    /// Several windows and events ask at the same time, and one server is dead.
    #[test]
    fn a_silent_disk_does_not_hold_up_the_others() {
        static ANSWERS: AtomicBool = AtomicBool::new(false);
        static ASKED: AtomicU32 = AtomicU32::new(0);
        fn describe(v: &mut Volume) {
            if v.path.ends_with("dead") {
                ASKED.fetch_add(1, Relaxed);
                while !ANSWERS.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            v.label = "known".into();
        }
        let ask = |patience| {
            let list = ["/test/a", "/test/dead", "/test/b"].map(|p| Volume::new("?", p));
            detailed(list.to_vec(), describe, patience)
        };
        let labels = |l: Vec<Volume>| l.into_iter().map(|v| v.label).collect::<Vec<_>>();
        let some = Duration::from_millis(500);
        let many: Vec<_> = (0..8).map(|_| std::thread::spawn(move || ask(some))).collect();
        for t in many {
            assert_eq!(labels(t.join().unwrap()), ["known", "?", "known"]);
        }
        // Nobody waits for it again until it answers.
        let (before, start) = (ASKED.load(Relaxed), Instant::now());
        assert_eq!(labels(ask(Duration::from_secs(60))), ["known", "?", "known"]);
        assert!(ASKED.load(Relaxed) == before && start.elapsed() < Duration::from_secs(30));
        ANSWERS.store(true, Relaxed);
        let end = Instant::now() + Duration::from_secs(30);
        while labels(ask(Duration::from_secs(5))) != ["known"; 3] {
            assert!(Instant::now() < end);
        }
    }
}
