//! Shift+F2: compare two directories and make them equal.

use crate::{
    commander::{Commander, in_main, parse_path},
    form::{self, Form},
    jobs::Show,
    prelude::*,
};
use component::menu::{ContextMenuExt as _, DropdownMenu as _};
use parking_lot::Mutex;
use std::{ffi::OsString, ops::Range, sync::Arc};
use uc_archive::{ArchiveVfs, Archives};
use uc_core::{FileEntry, VfsPath, config::SyncPreset, format, keymap::Os, mask::Mask};
use uc_ops::{
    Job, JobState, Start,
    sync::{Action, Side, SyncItem, SyncOptions, compare},
};

struct SyncView {
    app: Entity<Commander>,
    /// Where the panels were: relative paths begin there.
    start: [VfsPath; 2],
    left: Side,
    right: Side,
    o: SyncOptions,
    /// Left and right, to go elsewhere without closing the window.
    paths: [Entity<InputState>; 2],
    mask: Entity<InputState>,
    /// What was marked in the panels.
    marked: [Vec<Vec<OsString>>; 2],
    items: Vec<SyncItem>,
    /// Rows on the screen, as indexes into `items`.
    shown: Vec<usize>,
    show: Shown,
    result: Arc<Mutex<Option<Vec<SyncItem>>>>,
    /// Archives that were changed have to be opened again before the next
    /// comparison.
    stale: [bool; 2],
    again: Arc<Mutex<[Option<Arc<ArchiveVfs>>; 2]>>,
    job: Option<Arc<Job>>,
    was_running: bool,
    error: Option<String>,
    cursor: usize,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// Which rows are on the screen. Only these are carried out.
#[derive(Clone, Copy)]
struct Shown {
    to_right: bool,
    equal: bool,
    different: bool,
    to_left: bool,
    /// Files on both sides, files on one side.
    pairs: bool,
    singles: bool,
}

impl Shown {
    fn shows(&self, i: &SyncItem) -> bool {
        let kind = match (i.suggested, i.action) {
            (Action::Equal, _) => self.equal,
            (_, Action::ToRight | Action::DeleteLeft) => self.to_right,
            (_, Action::ToLeft | Action::DeleteRight) => self.to_left,
            _ => self.different,
        };
        kind && if i.left.is_some() && i.right.is_some() { self.pairs } else { self.singles }
    }
}

pub fn open(a: &mut Commander, cx: &mut Context<Commander>) {
    let app = cx.entity();
    let side = |i: usize| {
        let (vfs, path) = a.place(i);
        Side { vfs, path }
    };
    let (left, right) = (side(0), side(1));
    let stale = [&left, &right].map(|s| a.stale_archives.contains(&s.vfs.id()));
    // Exact, since flat lists and results have files of many directories.
    let marked: [Vec<Vec<OsString>>; 2] = [0, 1].map(|i| {
        let (p, base) = (a.panel(i), a.place(i).1);
        let marked = if p.selected_count() > 0 { p.targets() } else { Vec::new() };
        marked.into_iter().filter_map(|e| e.path.relative_to(&base)).collect()
    });
    let ignore_hour = a.config.io.ignore_hour;
    // Local disks of these systems do not tell `a` from `A`.
    let ignore_case =
        Os::CURRENT != Os::Linux && [&left, &right].iter().any(|s| s.path.as_local().is_some());
    crate::tool_window(&t!("cmd-sync-dirs"), 1040., 680., cx, move |window, cx| {
        cx.new(|cx| {
            let mask = cx.new(|cx| InputState::new(window, cx));
            let mut path = |s: &Side| {
                let text = s.path.to_string();
                cx.new(|cx| {
                    let mut i = InputState::new(window, cx);
                    i.set_value(text, window, cx);
                    i
                })
            };
            let paths = [path(&left), path(&right)];
            let mut subs = vec![
                cx.observe(&app, |v: &mut SyncView, _, cx| v.poll(cx)),
                cx.subscribe_in(&mask, window, |v, _, e: &InputEvent, _, cx| match e {
                    InputEvent::PressEnter { .. } => v.compare(cx),
                    InputEvent::Change => {
                        v.outdated();
                        cx.notify();
                    }
                    _ => {}
                }),
            ];
            for p in &paths {
                subs.push(cx.subscribe_in(p, window, |v, _, e: &InputEvent, _, cx| match e {
                    InputEvent::PressEnter { .. } => v.compare(cx),
                    InputEvent::Change => {
                        v.outdated();
                        cx.notify();
                    }
                    _ => {}
                }));
            }
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            cx.on_release(|v: &mut SyncView, cx| {
                // The comparison ends with the window, copying does not.
                if let Some(j) = v.job.as_ref().filter(|j| j.queue == "compare") {
                    j.cancel();
                }
                // The panels have to open them by themselves then.
                if v.stale != [false; 2] {
                    let sides = [&v.left, &v.right].into_iter().zip(v.stale);
                    let ids: Vec<_> = sides.filter(|s| s.1).map(|s| s.0.vfs.id()).collect();
                    v.app.update(cx, |a, _| a.stale_archives.extend(ids));
                    refresh_panels(v.app.clone(), cx);
                }
            })
            .detach();
            SyncView {
                app,
                start: [left.path.clone(), right.path.clone()],
                left,
                right,
                o: SyncOptions { ignore_hour, ignore_case, ..Default::default() },
                paths,
                mask,
                marked,
                items: Vec::new(),
                shown: Vec::new(),
                show: Shown {
                    to_right: true,
                    equal: false,
                    different: true,
                    to_left: true,
                    pairs: true,
                    singles: true,
                },
                result: Arc::default(),
                stale,
                again: Arc::default(),
                job: None,
                was_running: false,
                error: None,
                cursor: 0,
                scroll: UniformListScrollHandle::new(),
                focus,
                _subs: subs,
            }
        })
    });
}

fn refresh_panels(app: Entity<Commander>, cx: &mut App) {
    cx.defer(move |cx| {
        let main = app.read(cx).window;
        let _ = main.update(cx, |_, window, cx| {
            app.update(cx, |a, cx| a.refresh_all(window, cx));
        });
    });
}

fn symbol(a: Action) -> &'static str {
    match a {
        Action::Equal => "=",
        Action::ToRight => "→",
        Action::ToLeft => "←",
        Action::DeleteLeft => "✗ ·",
        Action::DeleteRight => "· ✗",
        Action::Undecided => "≠",
        Action::Ignore => "–",
    }
}

impl SyncView {
    fn running(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.state().is_finished())
    }

    /// The options have changed: what was found with the old ones must not be
    /// carried out.
    fn outdated(&mut self) {
        if let Some(j) = self.job.as_ref().filter(|j| j.queue == "compare") {
            j.cancel();
        }
        self.result = Arc::default();
        self.items.clear();
        self.shown.clear();
    }

    /// What the field says. A name that text cannot express stays as long as it
    /// is not touched. Others always start from the same place, also the second
    /// time.
    fn typed_path(&self, n: usize, cx: &App) -> VfsPath {
        let (text, start) = (self.paths[n].read(cx).value(), &self.start[n]);
        if *text == start.to_string() {
            return start.clone();
        }
        parse_path(&text, &*[&self.left, &self.right][n].vfs, start)
    }

    fn compare(&mut self, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        self.was_running = true;
        self.error = None;
        let [l, r] = [0, 1].map(|n| self.typed_path(n, cx));
        (self.left.path, self.right.path) = (l, r);
        let mask = self.mask.read(cx).value().trim().to_string();
        self.o.mask = (!mask.is_empty()).then(|| Mask::parse(&mask));
        let mut sides = [self.left.clone(), self.right.clone()];
        let (o, out) = (self.o.clone(), self.result.clone());
        *out.lock() = None;
        let (stale, again) = (self.stale, self.again.clone());
        let old = self.archives(cx);
        self.items.clear();
        self.shown.clear();
        let [l, r] = &sides;
        let title = t!("job-compare", left = l.path.to_string(), right = r.path.to_string());
        self.job = Some(self.app.update(cx, |a, cx| {
            let job = a.jobs.submit(title, "compare", Start::Now, move |ctx| {
                let same = sides[0].vfs.id() == sides[1].vfs.id();
                for n in 0..2 {
                    if let Some(a) = old[n].as_ref().filter(|_| stale[n]) {
                        // Both sides may be in one archive.
                        let known = again.lock()[0].clone().filter(|_| same);
                        let a = match known {
                            Some(a) => a,
                            None => Arc::new(a.again(&|| ctx.check())?),
                        };
                        sides[n].vfs = a.clone();
                        again.lock()[n] = Some(a);
                    }
                }
                *out.lock() = Some(compare(ctx, &sides[0], &sides[1], &o)?);
                Ok(())
            });
            a.watch(job.clone(), Show::Nothing, cx, |_, _, _, _| {});
            job
        }));
        cx.notify();
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        // Every move in the main window gets here.
        let running = self.running();
        if !std::mem::replace(&mut self.was_running, running) {
            return;
        }
        if running {
            return cx.notify();
        }
        // The panels and this window go on with the same one, which can be
        // changed again.
        if self.job.as_ref().is_some_and(|j| j.queue == "compare") && self.stale != [false; 2] {
            let new = std::mem::take(&mut *self.again.lock());
            for (n, new) in new.into_iter().enumerate() {
                if let Some(new) = new {
                    self.app.update(cx, |a, _| a.add_archive(new.clone()));
                    [&mut self.left, &mut self.right][n].vfs = new;
                    self.stale[n] = false;
                }
            }
            refresh_panels(self.app.clone(), cx);
        }
        let new = self.result.lock().take();
        if let Some(items) = new {
            self.items = items;
            self.cursor = 0;
            self.filter();
        }
        if let Some(JobState::Failed(e)) =
            self.job.as_ref().filter(|j| j.queue == "compare").map(|j| j.state())
        {
            self.error = Some(e.to_string());
        }
        cx.notify();
    }

    fn filter(&mut self) {
        self.shown = (0..self.items.len()).filter(|i| self.show.shows(&self.items[*i])).collect();
        self.cursor = self.cursor.min(self.shown.len().saturating_sub(1));
    }

    /// Another action for one row, or for all rows where it is possible.
    fn set_action(&mut self, a: Option<Action>, all: bool, cx: &mut Context<Self>) {
        let rows = if all { 0..self.shown.len() } else { self.cursor..self.cursor + 1 };
        for i in self.shown.get(rows).unwrap_or_default() {
            let i = &mut self.items[*i];
            let a = a.unwrap_or(i.suggested);
            if i.suggested != Action::Equal && i.allows(a) {
                i.action = a;
            }
        }
        cx.notify();
    }

    fn row_menu(&self, mut menu: PopupMenu, this: &Entity<Self>) -> PopupMenu {
        let Some(item) = self.shown.get(self.cursor).map(|i| &self.items[*i]) else { return menu };
        let choices = [
            (t!("sync-to-right"), Some(Action::ToRight)),
            (t!("sync-to-left"), Some(Action::ToLeft)),
            (t!("sync-delete-left"), Some(Action::DeleteLeft)),
            (t!("sync-delete-right"), Some(Action::DeleteRight)),
            (t!("sync-ignore"), Some(Action::Ignore)),
            (t!("sync-suggested"), None),
        ];
        let entry = |label: String, a: Option<Action>, all: bool| {
            let this = this.clone();
            PopupMenuItem::new(label)
                .on_click(move |_, _, cx| this.update(cx, |v, cx| v.set_action(a, all, cx)))
        };
        if item.suggested != Action::Equal {
            for (label, a) in &choices {
                if a.is_none_or(|a| item.allows(a)) {
                    menu = menu.item(entry(label.clone(), *a, false));
                }
            }
            menu = menu.separator();
        }
        if item.left.is_some() && item.right.is_some() {
            let v = this.clone();
            let compare = PopupMenuItem::new(t!("cmd-compare-content"));
            menu = menu
                .item(
                    compare.on_click(move |_, _, cx| {
                        v.update(cx, |v, cx| v.compare_files(v.cursor, cx))
                    }),
                )
                .separator();
        }
        for (label, a) in choices {
            menu = menu.item(entry(t!("sync-for-all", action = label), a, true));
        }
        menu
    }

    /// The next possible action of a row.
    fn cycle(&mut self, row: usize, cx: &mut Context<Self>) {
        const ORDER: [Action; 6] = [
            Action::ToRight,
            Action::ToLeft,
            Action::DeleteRight,
            Action::DeleteLeft,
            Action::Undecided,
            Action::Ignore,
        ];
        let Some(item) = self.shown.get(row).map(|i| &mut self.items[*i]) else { return };
        if item.suggested == Action::Equal {
            return;
        }
        let at = ORDER.iter().position(|a| *a == item.action).unwrap_or(0);
        let next =
            (1..=ORDER.len()).map(|k| ORDER[(at + k) % ORDER.len()]).find(|a| item.allows(*a));
        item.action = next.unwrap_or(Action::Ignore);
        cx.notify();
    }

    fn count(&self, f: impl Fn(Action) -> bool) -> i64 {
        self.shown.iter().filter(|i| f(self.items[**i].action)).count() as i64
    }

    /// The archives that the actions would change.
    fn archives(&self, cx: &App) -> [Option<Arc<ArchiveVfs>>; 2] {
        let a = self.app.read(cx);
        [&self.left, &self.right].map(|s| a.archive(&s.vfs))
    }

    fn synchronize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let copy = self.count(|a| matches!(a, Action::ToLeft | Action::ToRight));
        let delete = self.count(|a| matches!(a, Action::DeleteLeft | Action::DeleteRight));
        if self.running() || copy + delete == 0 {
            return info(t!("sync-nothing"), window, cx);
        }
        let to = [
            self.count(|a| matches!(a, Action::ToLeft | Action::DeleteLeft)),
            self.count(|a| matches!(a, Action::ToRight | Action::DeleteRight)),
        ];
        let fixed = |a: &Option<Arc<ArchiveVfs>>| a.as_ref().is_some_and(|a| !a.can_change());
        if self.archives(cx).iter().zip(to).any(|(a, n)| n > 0 && fixed(a)) {
            return info(t!("archive-read-only"), window, cx);
        }
        let this = cx.entity();
        let mut f = Form::new(t!("cmd-sync-dirs"))
            .field(form::note(t!("sync-confirm", copy = copy, delete = delete)))
            .field(form::note(format!(
                "{}{}\n{}{}",
                self.left.vfs.label(),
                self.left.path,
                self.right.vfs.label(),
                self.right.path
            )));
        let empty = |side: fn(&SyncItem) -> bool| !self.items.iter().any(side);
        let empty = if empty(|i| i.left.is_some()) {
            Some(&self.left)
        } else {
            empty(|i| i.right.is_some()).then_some(&self.right)
        };
        if let Some(s) = empty.filter(|_| delete > 0) {
            // A disk that is not there looks the same.
            f = f.field(form::note(t!("sync-empty-side", path = s.path.to_string())));
        }
        if delete > 0 {
            f = f.field(form::check("trash", t!("sync-trash"), true));
        }
        let f = if delete > 0 {
            f.danger("ok", t!("sync-start"))
        } else {
            f.button("ok", t!("sync-start"))
        };
        f.open(window, cx, move |_, v, _, cx| {
            let trash = v.flag("trash");
            this.update(cx, |s, cx| s.run(trash, cx));
            Ok(())
        });
    }

    fn run(&mut self, trash: bool, cx: &mut Context<Self>) {
        let items: Vec<_> = self.shown.iter().map(|i| self.items[*i].clone()).collect();
        let (l, r) = (self.left.clone(), self.right.clone());
        self.was_running = true;
        let title = t!("job-sync", left = l.path.to_string(), right = r.path.to_string());
        let archives: Archives = self.archives(cx);
        let options = self.app.read(cx).transfer_options();
        let queue = uc_ops::queue_name(&[&l.vfs, &r.vfs]);
        let ids = archives.each_ref().map(|a| a.as_ref().map(|a| uc_core::Vfs::id(&**a)));
        let changed: Arc<Mutex<[bool; 2]>> = Arc::default();
        let out = changed.clone();
        let view = cx.weak_entity();
        self.job = Some(self.app.update(cx, |a, cx| {
            let job = a.jobs.submit(title, queue, Start::Now, move |ctx| {
                let pack = uc_archive::PackOptions {
                    verify: options.io.verify_after_copy,
                    temp_dir: temp_dir(),
                    ..Default::default()
                };
                let (to, mut done) = ([&l, &r], [false; 2]);
                let r =
                    uc_archive::sync(ctx, to, &archives, &items, trash, &options, &pack, &mut done);
                // Also when only the first one was finished before it was stopped.
                *out.lock() = done;
                r
            });
            a.watch(job.clone(), Show::Quiet, cx, move |a, _, window, cx| {
                let mut changed = *changed.lock();
                if ids[0] == ids[1] {
                    changed = [changed[0] || changed[1]; 2];
                }
                if view.upgrade().is_none() {
                    let ids = ids.into_iter().zip(changed).filter_map(|(id, c)| id.filter(|_| c));
                    a.stale_archives.extend(ids);
                }
                // Otherwise the comparison opens them, and then the panels follow.
                if view.upgrade().is_none() || changed == [false; 2] {
                    a.refresh_all(window, cx);
                }
                // Show what is left.
                cx.defer(move |cx| {
                    let _ = view.update(cx, |v, cx| {
                        v.stale = [0, 1].map(|n| v.stale[n] || changed[n]);
                        v.compare(cx)
                    });
                });
            });
            job
        }));
        cx.notify();
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let place = |n: usize| {
            let vfs = &[&self.left, &self.right][n].vfs;
            [vfs.label(), self.typed_path(n, cx).to_string()]
        };
        let o = &self.o;
        let preset = SyncPreset {
            name: String::new(),
            left: place(0),
            right: place(1),
            mask: self.mask.read(cx).value().trim().to_string(),
            subdirs: o.subdirs,
            by_content: o.by_content,
            ignore_time: o.ignore_time,
            asymmetric: o.asymmetric,
            ignore_case: o.ignore_case,
        };
        let app = self.app.clone();
        let names = app.read(cx).config.sync.iter().map(|p| p.name.clone()).collect();
        Form::new(t!("sync-save-preset"))
            .field(form::combo("name", t!("sync-preset-name"), String::new(), names))
            .button("ok", t!("save"))
            .open(window, cx, move |_, v, _, cx| {
                let name = v.text("name").trim().to_string();
                if name.is_empty() {
                    return Err(String::new());
                }
                let new = SyncPreset { name, ..preset.clone() };
                in_main(&app, cx, move |a, window, cx| {
                    match a.config.sync.iter_mut().find(|p| p.name == new.name) {
                        Some(p) => *p = new,
                        None => a.config.sync.push(new),
                    }
                    a.save_config(window, cx);
                });
                Ok(())
            });
    }

    fn use_preset(&mut self, p: &SyncPreset, window: &mut Window, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        (self.o.subdirs, self.o.by_content, self.o.ignore_time) =
            (p.subdirs, p.by_content, p.ignore_time);
        (self.o.asymmetric, self.o.ignore_case, self.o.only) = (p.asymmetric, p.ignore_case, None);
        self.mask.update(cx, |i, cx| i.set_value(p.mask.clone(), window, cx));
        let sides = [(&self.left, &p.left), (&self.right, &p.right)];
        if sides.iter().all(|(s, p)| s.vfs.label() == p[0]) {
            for (i, p) in self.paths.iter().zip([&p.left, &p.right]) {
                i.update(cx, |i, cx| i.set_value(p[1].clone(), window, cx));
            }
        } else {
            info(t!("sync-preset-elsewhere"), window, cx);
        }
        self.outdated();
        cx.notify();
    }

    fn presets(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (this, app) = (cx.entity(), self.app.clone());
        Button::new("presets").small().label(t!("sync-presets")).dropdown_caret(true).dropdown_menu(
            move |mut menu, _, cx| {
                let presets = app.read(cx).config.sync.clone();
                let v = this.clone();
                menu = menu.item(PopupMenuItem::new(t!("sync-save-preset")).on_click(
                    move |_, window, cx| v.update(cx, |v, cx| v.save_preset(window, cx)),
                ));
                if presets.is_empty() {
                    return menu;
                }
                menu = menu.separator();
                for p in &presets {
                    let (v, p) = (this.clone(), p.clone());
                    menu = menu.item(PopupMenuItem::new(p.name.clone()).on_click(
                        move |_, window, cx| v.update(cx, |v, cx| v.use_preset(&p, window, cx)),
                    ));
                }
                menu = menu.separator().label(t!("sync-delete-preset"));
                for p in presets {
                    let app = app.clone();
                    menu = menu.item(PopupMenuItem::new(format!("✗ {}", p.name)).on_click(
                        move |_, _, cx| {
                            let name = p.name.clone();
                            in_main(&app, cx, move |a, window, cx| {
                                a.config.sync.retain(|p| p.name != name);
                                a.save_config(window, cx);
                            })
                        },
                    ));
                }
                menu
            },
        )
    }

    fn compare_files(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(i) = self.shown.get(row).map(|i| &self.items[*i]) else { return };
        if let (Some(l), Some(r)) = (i.left.clone(), i.right.clone())
            && !l.meta.is_dir()
            && !r.meta.is_dir()
        {
            crate::compare::open_files(
                [(self.left.vfs.clone(), l), (self.right.vfs.clone(), r)],
                cx,
            );
        }
    }

    fn rows(
        &mut self,
        r: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let c = colors(cx);
        let cells = |e: &Option<FileEntry>, name: String, mirror: bool| {
            let (size, date) = match e {
                Some(e) if e.meta.is_dir() => (t!("dir-mark"), String::new()),
                Some(e) => (
                    size_text(e.meta.size, "", px(90.), false, window),
                    e.meta.modified.map(format::date_time).unwrap_or_default(),
                ),
                None => Default::default(),
            };
            let name = if e.is_some() { name } else { String::new() };
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .when(mirror, |d| d.flex_row_reverse())
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(div().w(px(90.)).flex_none().text_right().child(size))
                .child(div().w(date_width()).flex_none().text_right().text_color(c.dim).child(date))
        };
        r.filter_map(|row| {
            let i = &self.items[*self.shown.get(row)?];
            let color = match i.action {
                Action::ToRight => c.exec,
                Action::ToLeft => c.link,
                Action::DeleteLeft | Action::DeleteRight | Action::Undecided => c.error,
                Action::Equal | Action::Ignore => c.dim,
            };
            Some(
                h_flex()
                    .id(("item", row))
                    .w_full()
                    .h(px(20.))
                    .px_2()
                    .gap_2()
                    .when(row % 2 == 1, |d| d.bg(c.stripe))
                    .when(row == self.cursor, |d| d.bg(c.cursor))
                    .child(cells(&i.left, i.name(), false))
                    .child(
                        div()
                            .id(("action", row))
                            .w(px(44.))
                            .text_center()
                            .cursor_pointer()
                            .font_weight(FontWeight::BOLD)
                            .text_color(color)
                            .child(symbol(i.action))
                            .on_click(cx.listener(move |v, _, _, cx| v.cycle(row, cx))),
                    )
                    .child(cells(&i.right, i.name(), true))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |v, _, _, cx| {
                            v.cursor = row;
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, e: &MouseDownEvent, window, cx| {
                            v.cursor = row;
                            v.focus.focus(window, cx);
                            if e.click_count == 2 {
                                v.compare_files(row, cx);
                            }
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            )
        })
        .collect()
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) && e.keystroke.key != "escape" {
            return;
        }
        let last = self.shown.len().saturating_sub(1);
        match e.keystroke.key.as_str() {
            "escape" => return window.remove_window(),
            "down" => self.cursor = (self.cursor + 1).min(last),
            "up" => self.cursor = self.cursor.saturating_sub(1),
            "pagedown" => self.cursor = (self.cursor + 20).min(last),
            "pageup" => self.cursor = self.cursor.saturating_sub(20),
            "space" => self.cycle(self.cursor, cx),
            "f3" | "enter" => self.compare_files(self.cursor, cx),
            _ => return,
        }
        self.scroll.scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        cx.notify();
    }
}

impl Render for SyncView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let running = self.running();
        let flag = |id: &'static str,
                    label: String,
                    on: bool,
                    cx: &mut Context<Self>,
                    set: fn(&mut Self, bool)| {
            Checkbox::new(id).label(label).checked(on).on_click(cx.listener(
                move |v, on: &bool, _, cx| {
                    set(v, *on);
                    v.filter();
                    cx.notify();
                },
            ))
        };
        let head = |s: &Side, i: usize| {
            let input = &self.paths[i];
            let pick = ["pick-left", "pick-right"][i];
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .children(Some(s.vfs.label()).filter(|l| !l.is_empty()))
                .child(Input::new(input).id(["left", "right"][i]).small())
                .when(s.vfs.local_path(&s.path).is_some(), |d| {
                    d.child(folder_button(pick, input, false))
                })
        };
        let toggle = |id: &'static str,
                      label: String,
                      tip: String,
                      on: bool,
                      cx: &mut Context<Self>,
                      get: fn(&mut Shown) -> &mut bool| {
            Button::new(id).small().outline().label(label).tooltip(tip).selected(on).on_click(
                cx.listener(move |v, _, _, cx| {
                    let on = get(&mut v.show);
                    *on = !*on;
                    v.filter();
                    cx.notify();
                }),
            )
        };
        let show = self.show;
        let this = cx.entity();
        let status = match (&self.error, &self.job) {
            (Some(e), _) => e.clone(),
            (_, Some(j)) if running => format!("{} … {}", j.title, j.progress().current),
            _ => {
                let (mut n, mut single) = ([0i64; 5], 0i64);
                for i in &self.items {
                    if i.left.is_none() || i.right.is_none() {
                        single += 1;
                    }
                    match i.action {
                        Action::ToRight => n[0] += 1,
                        Action::ToLeft => n[1] += 1,
                        Action::DeleteLeft | Action::DeleteRight => n[2] += 1,
                        Action::Undecided => n[3] += 1,
                        Action::Equal => n[4] += 1,
                        Action::Ignore => {}
                    }
                }
                let [right, left, delete, undecided, equal] = n;
                t!(
                    "sync-status",
                    right = right,
                    left = left,
                    delete = delete,
                    undecided = undecided,
                    equal = equal,
                    single = single,
                    shown = self.shown.len() as i64,
                    all = self.items.len() as i64
                )
            }
        };
        let stop = self.job.clone();
        v_flex()
            .id("sync")
            .size_full()
            .p_2()
            .gap_2()
            .bg(c.bar)
            .text_color(c.text)
            .on_key_down(cx.listener(|v, e, window, cx| v.key(e, window, cx)))
            .child(h_flex().gap_4().child(head(&self.left, 0)).child(head(&self.right, 1)))
            .child(
                h_flex()
                    .gap_4()
                    .flex_wrap()
                    .child(flag("subdirs", t!("sync-subdirs"), self.o.subdirs, cx, |v, on| {
                        v.o.subdirs = on;
                        v.outdated()
                    }))
                    .child(flag(
                        "content",
                        t!("sync-by-content"),
                        self.o.by_content,
                        cx,
                        |v, on| {
                            v.o.by_content = on;
                            v.outdated()
                        },
                    ))
                    .child(flag(
                        "no-time",
                        t!("sync-ignore-time"),
                        self.o.ignore_time,
                        cx,
                        |v, on| {
                            v.o.ignore_time = on;
                            v.outdated()
                        },
                    ))
                    .child(flag(
                        "asymmetric",
                        t!("sync-asymmetric"),
                        self.o.asymmetric,
                        cx,
                        |v, on| {
                            v.o.asymmetric = on;
                            v.outdated()
                        },
                    ))
                    .child(flag("no-case", t!("ignore-case"), self.o.ignore_case, cx, |v, on| {
                        v.o.ignore_case = on;
                        v.outdated()
                    }))
                    .when(self.marked.iter().any(|m| !m.is_empty()), |d| {
                        let on = self.o.only.is_some();
                        d.child(flag("only-marked", t!("sync-only-marked"), on, cx, |v, on| {
                            v.o.only = on.then(|| v.marked.clone());
                            v.outdated()
                        }))
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(t!("mask"))
                    .child(Input::new(&self.mask).id("mask").small().w(px(220.)))
                    .when_some(self.job.as_ref().filter(|_| running), |d, j| {
                        d.child(crate::transfers::pause_button(j))
                    })
                    .child(if running {
                        Button::new("stop").small().danger().label(t!("stop")).on_click(
                            move |_, _, _| {
                                if let Some(j) = &stop {
                                    j.cancel();
                                }
                            },
                        )
                    } else {
                        Button::new("compare")
                            .small()
                            .primary()
                            .label(t!("sync-compare"))
                            .on_click(cx.listener(|v, _, _, cx| v.compare(cx)))
                    })
                    .child(
                        Button::new("synchronize")
                            .small()
                            .label(t!("sync-start"))
                            .disabled(running || self.items.is_empty())
                            .on_click(cx.listener(|v, _, w, cx| v.synchronize(w, cx))),
                    )
                    .child(self.presets(cx))
                    .child(div().flex_1())
                    .child(t!("sync-show"))
                    .child(toggle(
                        "show-right",
                        "→".into(),
                        t!("sync-show-right"),
                        show.to_right,
                        cx,
                        |s| &mut s.to_right,
                    ))
                    .child(toggle(
                        "show-equal",
                        "=".into(),
                        t!("sync-show-equal"),
                        show.equal,
                        cx,
                        |s| &mut s.equal,
                    ))
                    .child(toggle(
                        "show-different",
                        "≠".into(),
                        t!("sync-show-different"),
                        show.different,
                        cx,
                        |s| &mut s.different,
                    ))
                    .child(toggle(
                        "show-left",
                        "←".into(),
                        t!("sync-show-left"),
                        show.to_left,
                        cx,
                        |s| &mut s.to_left,
                    ))
                    .child(toggle(
                        "show-pairs",
                        t!("sync-pairs"),
                        t!("sync-show-pairs"),
                        show.pairs,
                        cx,
                        |s| &mut s.pairs,
                    ))
                    .child(toggle(
                        "show-singles",
                        t!("sync-singles"),
                        t!("sync-show-singles"),
                        show.singles,
                        cx,
                        |s| &mut s.singles,
                    )),
            )
            .child(
                div()
                    .id("items")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .bg(c.panel)
                    .border_1()
                    .border_color(c.border)
                    .track_focus(&self.focus)
                    .child(
                        uniform_list(
                            "rows",
                            self.shown.len(),
                            cx.processor(|v, r, w, cx| v.rows(r, w, cx)),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll)
                    .context_menu(move |menu, _, cx| this.read(cx).row_menu(menu, &this)),
            )
            .child(div().id("sync-status").truncate().text_sm().child(status))
    }
}
