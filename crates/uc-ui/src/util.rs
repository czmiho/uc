use crate::prelude::*;
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};
use tempfile::TempPath;
use uc_core::{VfsError, VfsPath, VfsRef, VfsResult};
use uc_ops::{Answer, JobCtx};

/// Run blocking work in its own thread. Reading a dead network share may take
/// minutes, so the shared worker threads of the toolkit are not for it.
pub fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> VfsResult<T> + Send + 'static,
) -> impl Future<Output = VfsResult<T>> {
    let (tx, rx) = async_channel::bounded(1);
    let spawned = std::thread::Builder::new().name("uc-work".into()).spawn(move || {
        let _ = tx.send_blocking(f());
    });
    async move {
        spawned?;
        // Closed without a value: the thread panicked.
        rx.recv().await.unwrap_or_else(|_| Err(VfsError::io("internal error")))
    }
}

/// Work for a window. It is cancelled when the window drops or replaces this.
pub struct Work(Arc<JobCtx>);

impl Default for Work {
    fn default() -> Self {
        Self(Arc::new(JobCtx::detached(|_| Answer::Cancel)))
    }
}
impl Work {
    pub fn ctx(&self) -> Arc<JobCtx> {
        self.0.clone()
    }
}
impl Drop for Work {
    fn drop(&mut self) {
        self.0.job.cancel();
    }
}

/// A private copy of a file from a server, `None` when it is longer than `max`.
pub fn fetch(ctx: &JobCtx, vfs: &VfsRef, path: &VfsPath, max: u64) -> VfsResult<Option<TempPath>> {
    let (mut f, to) = tempfile::NamedTempFile::new_in(temp_dir())?.into_parts();
    let mut r = vfs.open_read(path, 0)?;
    let mut buf = vec![0; 256 << 10];
    let mut left = max;
    loop {
        ctx.check()?;
        let n = match std::io::Read::read(&mut r, &mut buf) {
            // Still unpacking what is before it.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            n => n?,
        };
        if n == 0 {
            return Ok(Some(to));
        }
        // Not every server tells the size beforehand.
        let Some(l) = left.checked_sub(n as u64) else { return Ok(None) };
        left = l;
        std::io::Write::write_all(&mut f, &buf[..n])?;
    }
}

static DIR: LazyLock<parking_lot::Mutex<Option<tempfile::TempDir>>> = LazyLock::new(|| {
    parking_lot::Mutex::new(tempfile::Builder::new().prefix("ultimatecommander-").tempdir().ok())
});

/// Delete the temporary files, except for changes that were not uploaded.
pub fn clean_temp(keep: &[&Path]) {
    let Some(d) = DIR.lock().take() else { return };
    if !keep.is_empty() {
        clean_dir(&d.keep(), keep);
    }
}

fn clean_dir(dir: &Path, keep: &[&Path]) {
    let list = std::fs::read_dir(dir).into_iter().flatten().flatten();
    for p in list.map(|e| e.path()).filter(|p| !keep.iter().any(|k| k.starts_with(p))) {
        let _ = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
    }
}

/// Copies for viewers and editors; deleted at exit.
pub fn temp_dir() -> PathBuf {
    DIR.lock().as_ref().map_or_else(std::env::temp_dir, |d| d.path().to_path_buf())
}

/// A fresh directory for one file, so that it can keep its name.
pub fn temp_slot() -> VfsResult<PathBuf> {
    Ok(tempfile::Builder::new().prefix("f").tempdir_in(temp_dir())?.keep())
}

pub fn notify_error(e: impl std::fmt::Display, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::error(e.to_string()), cx);
}

/// For what the system does later on its own.
pub fn report(window: &mut Window, cx: &mut App) -> uc_io::programs::Report {
    let (tx, rx) = async_channel::bounded(1);
    let told = window.spawn(cx, async move |cx| {
        if let Ok(e) = rx.recv().await {
            let _ = cx.update(|window, cx| notify_error(e, window, cx));
        }
    });
    told.detach();
    Box::new(move |e| _ = tx.try_send(e))
}

pub fn info(text: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::info(text), cx);
}

/// Icon button of a tool bar.
pub fn icon_button(id: impl Into<ElementId>, icon: IconName, tip: String) -> Button {
    Button::new(id).ghost().xsmall().icon(Icon::from(icon)).tooltip(tip)
}

/// `2026-12-24` or `2026-12-24 18:30`, also with seconds, in local time. A bare date means its
/// start, or its last minute for the upper limit.
pub fn parse_date(s: &str, end: bool) -> Result<Option<i64>, String> {
    use jiff::{
        civil::{Date, DateTime},
        tz::TimeZone,
    };
    let local = |t| TimeZone::system().to_timestamp(t).ok().map(|t| t.as_second());
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if let Ok(t) = DateTime::strptime("%Y-%m-%d %H:%M:%S", s) {
        return Ok(local(t));
    }
    let t = DateTime::strptime("%Y-%m-%d %H:%M", s).ok().or_else(|| {
        let d = Date::strptime("%Y-%m-%d", s).ok()?;
        Some(if end { d.at(23, 59, 0, 0) } else { d.at(0, 0, 0, 0) })
    });
    // The last minute belongs to the time span as a whole.
    t.and_then(local)
        .map(|t| Some(t + if end { 59 } else { 0 }))
        .ok_or_else(|| t!("invalid-date", text = s.to_string()))
}

/// The toolkit gives work of an entity to the window that drew it last. Other
/// windows draw things of the main one too, so that may be a wrong window, or
/// none when it has just been closed. These keep to the window they started in.
pub trait UpdateHere<T> {
    fn update_here<R>(
        &self,
        cx: &mut AsyncWindowContext,
        f: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
    ) -> Result<R>;
}

impl<T: 'static> UpdateHere<T> for WeakEntity<T> {
    fn update_here<R>(
        &self,
        cx: &mut AsyncWindowContext,
        f: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
    ) -> Result<R> {
        cx.update(|window, cx| self.update(cx, |this, cx| f(this, window, cx)))?
    }
}

/// See [`UpdateHere`].
pub trait InWindow<T> {
    fn later(
        &mut self,
        window: &Window,
        f: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static,
    );

    fn listen<E: EventEmitter<V>, V: 'static>(
        &mut self,
        emitter: &Entity<E>,
        window: &mut Window,
        f: impl FnMut(&mut T, &Entity<E>, &V, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription;
}

impl<T: 'static> InWindow<T> for Context<'_, T> {
    fn later(
        &mut self,
        window: &Window,
        f: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) {
        let this = self.weak_entity();
        window.defer(self, move |window, cx| {
            let _ = this.update(cx, |this, cx| f(this, window, cx));
        });
    }

    fn listen<E: EventEmitter<V>, V: 'static>(
        &mut self,
        emitter: &Entity<E>,
        window: &mut Window,
        mut f: impl FnMut(&mut T, &Entity<E>, &V, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let this = self.weak_entity();
        window.subscribe(emitter, self, move |emitter, event, window, cx| {
            let _ = this.update(cx, |this, cx| f(this, &emitter, event, window, cx));
        })
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    #[test]
    fn cleaning_keeps_what_was_not_stored() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        for n in ["f1/kept.txt", "f2/other.txt"] {
            std::fs::create_dir(p(n).parent().unwrap()).unwrap();
            std::fs::write(p(n), n).unwrap();
        }
        std::fs::write(p("download"), "x").unwrap();
        super::clean_dir(d.path(), &[&p("f1/kept.txt")]);
        assert_eq!(std::fs::read_to_string(p("f1/kept.txt")).unwrap(), "f1/kept.txt");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }
}
