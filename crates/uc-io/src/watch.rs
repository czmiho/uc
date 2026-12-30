//! Tells when something in a directory changes.

use crate::platform;
use notify::{Event, EventKind, RecursiveMode, Watcher as _, event::AccessKind};
use std::path::Path;

/// Watches as long as it lives.
pub struct Watcher(#[allow(dead_code)] notify::RecommendedWatcher);

/// `None` where the system does not tell, or where watching would do harm.
/// `changed` comes from another thread, many times. May take a moment.
pub fn watch(dir: &Path, changed: impl Fn() + Send + 'static) -> Option<Watcher> {
    if platform::is_network(dir) || holds_disk(dir) {
        return None;
    }
    let mut w = notify::recommended_watcher(move |e: notify::Result<Event>| {
        // Reading, which we do ourselves, changes nothing.
        let read = |k: &EventKind| match k {
            EventKind::Access(AccessKind::Close(m)) => *m != notify::event::AccessMode::Write,
            k => k.is_access(),
        };
        if e.is_ok_and(|e| !read(&e.kind)) {
            changed();
        }
    })
    .ok()?;
    w.watch(dir, RecursiveMode::NonRecursive).ok()?;
    Some(Watcher(w))
}

/// Windows does not let go a disk with a directory that is being watched.
fn holds_disk(dir: &Path) -> bool {
    use crate::VolumeKind::{Fixed, Home};
    cfg!(windows)
        && !crate::volumes::find(&crate::volumes::volumes(), dir)
            .is_some_and(|v| matches!(v.kind, Fixed | Home))
}
