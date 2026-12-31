//! Files in the clipboard: copied and cut here, pasted anywhere, and the other
//! way round.

use crate::{Commander, dialogs, jobs::Show, prelude::*};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime},
};
use uc_core::{FileEntry, VfsError, VfsErrorKind, VfsPath, VfsRef, VfsResult};
use uc_io::{LocalVfs, clipboard::Files};
use uc_ops::{ConflictPolicy, Start, Transfer, job::Job};

/// More than this is not fetched from servers and archives only because another
/// program might want it.
const TOO_BIG: u64 = 256 << 20;
/// So long copies of directories are taken for current, unless this program has
/// changed anything: nothing tells whether something deep inside is another.
const FRESH: Duration = Duration::from_secs(60);

/// What was copied or cut here last. The clipboard of the system knows only
/// files of this computer.
pub struct Clip {
    src: VfsRef,
    items: Vec<FileEntry>,
    cut: bool,
    /// What the clipboard of the system holds for it: copies of the files, or
    /// before there are any, their names.
    copies: Vec<PathBuf>,
    names: String,
}

/// Tests must not touch the clipboard of the user.
fn system<T: Send + 'static>(
    f: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> impl Future<Output = VfsResult<T>> {
    blocking(move || {
        if cfg!(test) {
            return Err(VfsError::unsupported("clipboard"));
        }
        Ok(f()?)
    })
}

fn is_missing<T>(r: &VfsResult<T>) -> bool {
    r.as_ref().is_err_and(|e| e.kind == VfsErrorKind::Unsupported)
}

pub fn copy(a: &mut Commander, cut: bool, window: &mut Window, cx: &mut Context<Commander>) {
    let (src, items) = (a.place(a.active).0, a.here().targets());
    if cut && !src.capabilities().write {
        return info(t!("error-unsupported"), window, cx);
    }
    let local: Option<Vec<_>> = items.iter().map(|e| src.local_path(&e.path)).collect();
    let names: Vec<_> = items.iter().map(|e| format!("{}{}", src.label(), e.path)).collect();
    let names = names.join("\n");
    let far = local.is_none();
    a.clip = Some(Clip {
        src: src.clone(),
        items: items.clone(),
        cut,
        copies: local.clone().unwrap_or_default(),
        names: names.clone(),
    });
    match local {
        Some(paths) => offer(Files { paths, cut }, window, cx),
        None => cx.write_to_clipboard(ClipboardItem::new_string(names)),
    }
    if far {
        let names = a.clip.as_ref().map(|c| c.names.clone()).unwrap_or_default();
        fetch(a, src, items, false, window, cx, move |a, copies, window, cx| {
            // Something else may have been copied meanwhile, also elsewhere.
            let ours = cx.read_from_clipboard().and_then(|c| c.text()).as_ref() == Some(&names);
            let Some(clip) = a.clip.as_mut().filter(|c| ours && c.names == names) else { return };
            match copies {
                Some(paths) => {
                    clip.copies = paths.clone();
                    offer(Files { paths, cut: false }, window, cx);
                }
                None => info(a.copies.problem(), window, cx),
            }
        });
    }
}

fn offer(files: Files, window: &mut Window, cx: &mut Context<Commander>) {
    let work = system(move || uc_io::clipboard::set(files));
    cx.spawn_in(window, async move |this, cx| {
        let r = work.await;
        if let Err(e) = r.as_ref()
            && !is_missing(&r)
        {
            let text = e.to_string();
            let _ = this.update_here(cx, |_, window, cx| notify_error(text, window, cx));
        }
    })
    .detach();
}

/// Copies of files from archives and servers for other programs, which know
/// only files of this computer.
#[derive(Default)]
pub struct Copies {
    /// Which file system and what in it.
    of: Option<(String, Vec<Version>)>,
    /// Once they are there. With the time, and what [`CHANGES`] was then.
    made: Option<(Instant, u64, HashMap<Version, PathBuf>)>,
    missing: Missing,
    /// What makes them only because something is being dragged.
    job: Option<Arc<Job>>,
}

/// How often this program may have changed what is in some directory.
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// Some work has ended, or a file was saved.
pub fn changed() {
    CHANGES.fetch_add(1, Relaxed);
}

/// Some servers tell the time only in minutes.
type Version = (VfsPath, Option<SystemTime>, u64);

fn version(e: &FileEntry) -> Version {
    (e.path.clone(), e.meta.modified, e.meta.size)
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Missing {
    #[default]
    Wait,
    TooBig,
    /// Some could not be read.
    Skipped,
    /// This system does not allow such a name.
    Name,
}

impl Copies {
    /// Why there are none.
    pub fn problem(&self) -> String {
        match self.missing {
            Missing::Wait => t!("drag-wait"),
            Missing::TooBig => t!("clip-too-big"),
            Missing::Skipped => t!("clip-not-all"),
            Missing::Name => t!("error-unsupported"),
        }
    }

    pub fn of(&self, vfs: &VfsRef, e: &FileEntry) -> Option<PathBuf> {
        let made = &self.made.as_ref()?.2;
        self.of.as_ref().filter(|o| o.0 == vfs.id())?;
        made.get(&version(e)).cloned()
    }

    /// The files were dropped here, so nobody else wants them.
    pub fn not_needed(&mut self) {
        if let Some(j) = self.job.take().filter(|j| !j.state().is_finished()) {
            j.cancel();
            self.of = None;
        }
    }
}

/// Files that are being dragged may end in another program.
pub fn prepare(
    a: &mut Commander,
    src: VfsRef,
    items: Vec<FileEntry>,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    if items.iter().any(|e| src.local_path(&e.path).is_none()) {
        fetch(a, src, items, true, window, cx, |_, _, _, _| {});
    }
}

/// Nothing is fetched twice, and nothing big without being asked for.
fn fetch(
    a: &mut Commander,
    src: VfsRef,
    items: Vec<FileEntry>,
    dragged: bool,
    window: &mut Window,
    cx: &mut Context<Commander>,
    done: impl FnOnce(&mut Commander, Option<Vec<PathBuf>>, &mut Window, &mut Context<Commander>)
    + 'static,
) {
    let wanted: Vec<_> = items.iter().map(version).collect();
    let of = Some((src.id(), wanted.clone()));
    if a.copies.of == of {
        let dirs = items.iter().any(|e| e.meta.kind.is_dir_like());
        let fresh = |t: &Instant, n| t.elapsed() < FRESH && n == CHANGES.load(Relaxed);
        let usable = |t: &Instant, n| !dirs || dragged && fresh(t, n);
        match &a.copies.made {
            Some((at, n, made)) if usable(at, *n) => {
                let copy = |v| made.get(v).filter(|p| p.symlink_metadata().is_ok()).cloned();
                if let Some(all) = wanted.iter().map(copy).collect::<Option<Vec<_>>>() {
                    return done(a, Some(all), window, cx);
                }
            }
            // On the way already.
            None if dragged && a.copies.job.as_ref().is_some_and(|j| !j.state().is_finished()) => {
                return;
            }
            _ => {}
        }
    }
    a.copies.not_needed();
    let slot = match temp_slot() {
        Ok(s) => s,
        Err(e) => return notify_error(e, window, cx),
    };
    // Results of a search may have the same names. Some disks do not tell
    // capitals from small letters.
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut slots: Vec<(PathBuf, Vec<FileEntry>)> = Vec::new();
    let mut copies = Vec::new();
    for e in &items {
        let count = seen.entry(uc_core::text::fold(&e.name.to_string_lossy())).or_default();
        if *count == slots.len() {
            slots.push((slot.join(count.to_string()), Vec::new()));
        }
        let (dir, list) = &mut slots[*count];
        list.push(e.clone());
        copies.push(dir.join(&e.name));
        *count += 1;
    }
    a.copies = Copies { of: of.clone(), ..Default::default() };
    let mut options = a.transfer_options();
    options.conflict = ConflictPolicy::Skip;
    let missing = Arc::new(Mutex::new(Missing::Name));
    let why = missing.clone();
    let job = a.start_job(
        t!("job-fetch", name = dialogs::what(&items)),
        src.id(),
        Start::Now,
        Show::Quiet,
        window,
        cx,
        move |ctx| {
            let small = |t: &uc_ops::walk::Totals| {
                if t.bytes > TOO_BIG {
                    *why.lock() = Missing::TooBig;
                    return Err(VfsError::cancelled());
                }
                ctx.check()
            };
            // Some sizes are not known before the end.
            ctx.give_up_after(TOO_BIG);
            let all = || {
                let t = uc_ops::walk::totals(&*src, items, false, &mut |t| small(t))?;
                small(&t)?;
                for (slot, items) in slots {
                    std::fs::create_dir(&slot)?;
                    let t = Transfer {
                        src: src.clone(),
                        items,
                        dst: Arc::new(LocalVfs),
                        dst_dir: VfsPath::local(slot),
                        rename_to: None,
                        keep_structure_from: None,
                        remove_source: false,
                        options: options.clone(),
                    };
                    t.run(ctx)?;
                }
                Ok::<_, VfsError>(())
            };
            let r = all();
            if ctx.has_enough() {
                *why.lock() = Missing::TooBig;
            } else if ctx.job.skipped() > 0 {
                *why.lock() = Missing::Skipped;
            }
            // Not stopped by the user.
            if *why.lock() == Missing::TooBig && !ctx.is_cancelled() { Ok(()) } else { r }
        },
        move |a, ok, window, cx| {
            let missing = *missing.lock();
            // Names that this system does not allow were changed.
            let there = || copies.iter().all(|p| p.symlink_metadata().is_ok());
            let copies = (ok && missing == Missing::Name && there()).then_some(copies);
            if ok && a.copies.of == of {
                let made = |c: &Vec<PathBuf>| wanted.into_iter().zip(c.iter().cloned()).collect();
                a.copies.made =
                    copies.as_ref().map(|c| (Instant::now(), CHANGES.load(Relaxed), made(c)));
                a.copies.missing = missing;
            }
            if ok {
                done(a, copies, window, cx);
            }
        },
    );
    a.copies.job = dragged.then_some(job);
}

/// Into the directory of the active panel.
pub fn paste(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let side = a.active;
    if a.here().vfs.capabilities().virtual_list {
        return info(t!("error-unsupported"), window, cx);
    }
    let to = a.place(side);
    let work = system(uc_io::clipboard::get);
    cx.spawn_in(window, async move |this, cx| {
        let r = work.await;
        let _ = this.update_here(cx, |a, window, cx| {
            let missing = is_missing(&r);
            let found = match r {
                Ok(f) => f,
                Err(_) if missing => None,
                Err(e) => return notify_error(e, window, cx),
            };
            let text = || cx.read_from_clipboard().and_then(|c| c.text());
            // What was taken here is moved as it is, with all it has.
            let own = a.clip.as_ref().is_some_and(|c| match &found {
                Some(f) => f.paths == c.copies && c.src.local_path(&c.items[0].path).is_none(),
                None => missing || c.copies.is_empty() && text().as_ref() == Some(&c.names),
            });
            if own && let Some(c) = &a.clip {
                let (src, items, cut) = (c.src.clone(), c.items.clone(), c.cut);
                a.net.is_open_again(&src);
                if dialogs::transfer_now(a, src, items, to, cut, window, cx) && cut {
                    used_up(a, window, cx);
                }
                return;
            }
            match found {
                Some(files) => paste_files(files, to, window, cx),
                None => info(t!("clip-empty"), window, cx),
            }
        });
    })
    .detach();
}

/// Files of this computer.
fn paste_files(
    files: Files,
    to: (VfsRef, VfsPath),
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    dialogs::look_at(files.paths, window, cx, move |a, items, window, cx| {
        let vfs = Arc::new(LocalVfs);
        if dialogs::transfer_now(a, vfs, items, to, files.cut, window, cx) && files.cut {
            used_up(a, window, cx);
        }
    });
}

/// What was cut can be pasted only once.
fn used_up(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    a.clip = None;
    let work = system(uc_io::clipboard::clear);
    cx.spawn_in(window, async move |_, _| drop(work.await)).detach();
}

/// Tell the clipboard of the system where our windows are.
#[cfg(target_os = "linux")]
pub fn attach(window: &Window) {
    use raw_window_handle::{HasDisplayHandle, RawDisplayHandle as D};
    use uc_io::clipboard::{attach_wayland, attach_x11};
    if cfg!(test) {
        return;
    }
    let Ok(h) = HasDisplayHandle::display_handle(window) else { return };
    let r = match h.as_raw() {
        // SAFETY: the connection lives until the program quits, which calls
        // `detach` before.
        D::Wayland(w) => unsafe { attach_wayland(w.display.as_ptr()) },
        D::Xcb(_) | D::Xlib(_) => attach_x11(),
        _ => return,
    };
    if let Err(e) = r {
        eprintln!("clipboard: {e}");
    }
}
