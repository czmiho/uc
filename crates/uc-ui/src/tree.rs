//! Alt+F10: the directory tree. Directories are read when they are opened;
//! typed letters look for a name in the whole tree.

use crate::{
    commander::{Commander, Goto},
    prelude::*,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::Range,
    rc::Rc,
    time::Duration,
};
use uc_core::{FileEntry, VfsPath, VfsRef, VfsResult, natural::NaturalKey, text::fold};

const LINE: Pixels = px(20.);
const PAGE: usize = 18;
const MAX_HITS: usize = 500;

type Pick = Rc<dyn Fn(VfsPath, &mut Window, &mut App)>;

#[derive(Clone, PartialEq)]
struct Dir {
    path: VfsPath,
    name: String,
}

pub struct Tree {
    vfs: VfsRef,
    root: Dir,
    /// Where the user was; the search begins there.
    start: VfsPath,
    hidden: bool,
    children: HashMap<VfsPath, Vec<Dir>>,
    open: HashSet<VfsPath>,
    /// What is on the screen, with the depth.
    rows: Vec<(usize, Dir)>,
    cursor: usize,
    filter: String,
    hits: Vec<Dir>,
    work: Work,
    searching: bool,
    /// Number of the search: the same text may be typed twice.
    search: u64,
    /// Directories are being read, how many times over.
    loading: u32,
    error: Option<String>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    dialog: Option<component::dialog::DialogId>,
    pick: Pick,
    /// It stays next to the panels: a click is enough and nothing is closed.
    beside: bool,
}

/// The directories in `p`, sorted. Links are left out, they may lead in circles.
/// `way` is where the user already is, even when that is hidden.
fn read(vfs: &VfsRef, p: &VfsPath, hidden: bool, way: &[VfsPath]) -> VfsResult<Vec<Dir>> {
    let mut all = vfs.read_dir(p)?;
    // It may be written in another way than on the disk: `c:\windows`, `PROGRA~1`.
    let next = way.iter().find(|w| w.parent().as_ref() == Some(p));
    if let Some(next) = next.filter(|n| all.iter().all(|e| e.path != **n)) {
        let id = |p: &VfsPath| vfs.symlink_metadata(p).ok()?.id;
        if let Some(wanted) = id(next)
            && let Some(e) = all.iter_mut().find(|e| e.meta.is_dir() && id(&e.path) == Some(wanted))
        {
            e.path = next.clone();
        }
    }
    Ok(known(&all, hidden, way))
}

/// Those who may only pass through a directory still see their way.
fn read_or_pass(vfs: &VfsRef, p: &VfsPath, hidden: bool, way: &[VfsPath]) -> VfsResult<Vec<Dir>> {
    read(vfs, p, hidden, way).or_else(|e| {
        let next = way.iter().find(|w| w.parent().as_ref() == Some(p));
        next.and_then(step).map(|d| vec![d]).ok_or(e)
    })
}

fn step(p: &VfsPath) -> Option<Dir> {
    Some(Dir { name: p.file_name()?.to_string_lossy().into_owned(), path: p.clone() })
}

/// From a list that somebody else has read.
fn known(list: &[FileEntry], hidden: bool, way: &[VfsPath]) -> Vec<Dir> {
    let shown =
        |e: &&FileEntry| way.contains(&e.path) || (e.meta.is_dir() && (hidden || !e.meta.hidden));
    let dir = |e: &FileEntry| Dir { name: e.display_name(), path: e.path.clone() };
    let mut l: Vec<_> = list.iter().filter(shown).map(dir).collect();
    l.sort_by_cached_key(|d| NaturalKey::new(&d.name));
    l
}

/// Endless or meaningless places of the running system.
fn is_virtual(vfs: &VfsRef, p: &VfsPath) -> bool {
    let system = |p: &str| ["/proc", "/sys", "/dev"].contains(&p);
    match vfs.local_path(p) {
        Some(p) => cfg!(target_os = "linux") && p.to_str().is_some_and(system),
        // Most servers run Linux.
        None => vfs.capabilities().remote && system(&p.to_string()),
    }
}

/// All directories from the root to this one.
fn way_to(at: &VfsPath) -> Vec<VfsPath> {
    let mut way = vec![at.clone()];
    while let Some(up) = way.last().and_then(VfsPath::parent) {
        way.push(up);
    }
    way.reverse();
    way
}

fn new(
    vfs: VfsRef,
    at: &VfsPath,
    hidden: bool,
    cx: &mut App,
    pick: impl Fn(VfsPath, &mut Window, &mut App) + 'static,
) -> Entity<Tree> {
    let first = way_to(at).remove(0);
    let root = Dir { name: format!("{}{first}", vfs.label()), path: first };
    cx.new(|cx| Tree {
        vfs,
        rows: vec![(0, root.clone())],
        root,
        start: at.clone(),
        hidden,
        children: HashMap::new(),
        open: HashSet::new(),
        cursor: 0,
        filter: String::new(),
        hits: Vec::new(),
        work: Work::default(),
        searching: false,
        search: 0,
        loading: 0,
        error: None,
        scroll: UniformListScrollHandle::new(),
        focus: cx.focus_handle(),
        dialog: None,
        pick: Rc::new(pick),
        beside: false,
    })
}

#[cfg(test)]
impl Tree {
    pub fn line_of(&self, p: &VfsPath) -> Option<usize> {
        self.rows.iter().position(|(_, d)| d.path == *p)
    }
    pub fn shows(&self, p: &VfsPath) -> bool {
        self.line_of(p).is_some()
    }
}

impl Commander {
    pub fn new_tree(&self, cx: &mut Context<Self>) -> Entity<Tree> {
        let (vfs, at) = self.place(self.active);
        let this = cx.weak_entity();
        let tree = new(vfs, &at, self.config.show_hidden, cx, move |p, window, cx| {
            let _ = this.update(cx, |a, cx| {
                // An archive may have been opened again meanwhile.
                let Some(vfs) = a.tree.as_ref().map(|t| t.read(cx).vfs.clone()) else { return };
                let side = a.active;
                a.focus_side(side, window, cx);
                a.go(side, vfs, p, Goto::Normal(None), window, cx);
            });
        });
        tree.update(cx, |t, cx| {
            t.beside = true;
            t.load(way_to(&at), Some(at), cx);
        });
        tree
    }

    /// What a panel has just read.
    pub fn tree_learns(&mut self, side: usize, cx: &mut Context<Self>) {
        let p = self.panel(side);
        let Some(tree) = self.tree.clone().filter(|_| !p.is_far()) else { return };
        tree.update(cx, |t, cx| {
            if t.vfs.id() != p.vfs.id() {
                return;
            }
            t.vfs = p.vfs.clone();
            let new = known(p.entries(), t.hidden, &way_to(&t.start));
            if t.children.get(&p.path).is_some_and(|old| *old != new) {
                t.children.insert(p.path.clone(), new);
                t.rebuild(None);
                cx.notify();
            }
        });
    }

    /// The tree shows where the active panel is.
    pub fn tree_follows(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let ((vfs, at), hidden) = (self.place(self.active), self.config.show_hidden);
        if self.panel(self.active).vfs.capabilities().virtual_list {
            return;
        }
        let first = way_to(&at).remove(0);
        let t = tree.read(cx);
        if t.vfs.id() != vfs.id() || t.root.path != first || t.hidden != hidden {
            self.tree = Some(self.new_tree(cx));
        } else if t.start != at {
            tree.update(cx, |t, cx| {
                t.start = at.clone();
                let way: Vec<_> = way_to(&at);
                let known = |d: &&VfsPath| !t.children.contains_key(*d);
                let new: Vec<_> = way.iter().filter(known).cloned().collect();
                for next in &way {
                    let up = next.parent().and_then(|p| t.children.get_mut(&p));
                    if let Some(l) = up.filter(|l| l.iter().all(|d| d.path != *next)) {
                        let any_case = uc_core::panel::ignores_case(next, next);
                        // It may be there in another spelling.
                        let new = step(next).filter(|_| any_case).map(|d| fold(&d.name));
                        if let Some(d) = l.iter_mut().find(|d| Some(fold(&d.name)) == new) {
                            d.path = next.clone();
                            continue;
                        }
                        l.extend(step(next));
                        l.sort_by_cached_key(|d| NaturalKey::new(&d.name));
                    }
                }
                t.open.extend(way);
                t.filter.clear();
                match new.is_empty() {
                    true => t.rebuild(Some(at)),
                    false => t.load(new, Some(at), cx),
                }
                cx.notify();
            });
        }
    }
}

pub fn open(
    vfs: VfsRef,
    at: VfsPath,
    hidden: bool,
    window: &mut Window,
    cx: &mut App,
    pick: impl Fn(VfsPath, &mut Window, &mut App) + 'static,
) {
    let way = way_to(&at);
    let view = new(vfs, &at, hidden, cx, pick);
    let v = view.clone();
    let id = window.open_dialog(cx, move |d, _, _| {
        let (ok, cancel) = (v.clone(), v.clone());
        d.title(t!("cmd-dir-tree"))
            .w(px(560.))
            .child(v.clone())
            .on_ok(move |_, window, cx| {
                ok.update(cx, |t, cx| t.choose(window, cx));
                false
            })
            .on_cancel(move |_, window, cx| {
                cancel.update(cx, |t, cx| t.close(window, cx));
                false
            })
    });
    view.update(cx, |t, cx| {
        t.dialog = Some(id);
        t.focus.focus(window, cx);
        t.load(way, Some(at), cx);
    });
}

impl Tree {
    /// Read directories that are not known yet, and open them.
    fn load(&mut self, dirs: Vec<VfsPath>, then: Option<VfsPath>, cx: &mut Context<Self>) {
        self.loading += 1;
        let (vfs, hidden) = (self.vfs.clone(), self.hidden);
        let work = blocking(move || {
            let read = |d: &VfsPath| (read_or_pass(&vfs, d, hidden, &dirs), d.clone());
            Ok(dirs.iter().map(read).collect::<Vec<_>>())
        });
        cx.spawn(async move |this, cx| {
            let list = work.await.unwrap_or_default();
            let _ = this.update(cx, |t, cx| {
                t.loading -= 1;
                for (r, d) in list {
                    match r {
                        Ok(l) => {
                            t.children.insert(d.clone(), l);
                            t.open.insert(d);
                        }
                        Err(e) => t.error = Some(e.to_string()),
                    }
                }
                t.rebuild(then);
                cx.notify();
            });
        })
        .detach();
    }

    /// The cursor goes to `at`, or stays where it is.
    fn rebuild(&mut self, at: Option<VfsPath>) {
        let at = at.or_else(|| self.current().map(|d| d.path.clone()));
        self.rows.clear();
        if self.filter.is_empty() {
            let mut stack = vec![(0, self.root.clone())];
            while let Some((depth, d)) = stack.pop() {
                if self.open.contains(&d.path) {
                    let below = self.children.get(&d.path).into_iter().flatten();
                    stack.extend(below.rev().map(|c| (depth + 1, c.clone())));
                }
                self.rows.push((depth, d));
            }
        } else {
            self.rows.extend(self.hits.iter().map(|d| (0, d.clone())));
        }
        let found = at.and_then(|p| self.rows.iter().position(|(_, d)| d.path == p));
        self.cursor = found.unwrap_or(self.cursor).min(self.rows.len().saturating_sub(1));
        self.scroll.scroll_to_item(self.cursor, ScrollStrategy::Center);
    }

    #[cfg(test)]
    pub fn here(&self) -> Option<VfsPath> {
        Some(self.current()?.path.clone())
    }

    fn current(&self) -> Option<&Dir> {
        self.rows.get(self.cursor).map(|(_, d)| d)
    }

    fn toggle(&mut self, p: VfsPath, cx: &mut Context<Self>) {
        self.error = None;
        if self.open.remove(&p) {
            self.rebuild(Some(p));
        } else if self.children.contains_key(&p) {
            self.open.insert(p.clone());
            self.rebuild(Some(p.clone()));
            if self.beside {
                // It has been there for long.
                self.load(vec![p], None, cx);
            }
        } else {
            self.load(vec![p.clone()], Some(p), cx);
        }
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.current().map(|d| d.path.clone()) else { return };
        let pick = self.pick.clone();
        if !self.beside {
            self.close(window, cx);
        }
        window.defer(cx, move |window, cx| pick(p, window, cx));
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.work = Work::default();
        if let Some(id) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }

    fn set_filter(&mut self, text: String, cx: &mut Context<Self>) {
        self.filter = text;
        self.search += 1;
        self.hits.clear();
        self.work = Work::default();
        self.searching = !self.filter.is_empty();
        self.rebuild(None);
        cx.notify();
        if !self.searching {
            return;
        }
        // First what is below the current directory, then what is near the
        // root, so deep trees do not delay it.
        let ctx = self.work.ctx();
        let (vfs, root, hidden) = (self.vfs.clone(), self.root.path.clone(), self.hidden);
        let (start, text) = (self.start.clone(), fold(&self.filter));
        let (tx, rx) = async_channel::unbounded();
        let work = blocking(move || {
            // The next key usually comes soon.
            std::thread::sleep(Duration::from_millis(150));
            let mut queue = VecDeque::from([start.clone()]);
            let (mut n, mut near) = (0, true);
            loop {
                ctx.check()?;
                let Some(d) = queue.pop_front() else {
                    if !std::mem::take(&mut near) || start == root {
                        return Ok(());
                    }
                    queue.push_back(root.clone());
                    continue;
                };
                if !near && d == start {
                    continue;
                }
                let list = read(&vfs, &d, hidden, &[]).unwrap_or_default();
                // It may have taken long.
                ctx.check()?;
                for c in list {
                    if fold(&c.name).contains(&text) {
                        let _ = tx.send_blocking(c.clone());
                        n += 1;
                        if n == MAX_HITS {
                            return Ok(());
                        }
                    }
                    if !is_virtual(&vfs, &c.path) {
                        queue.push_back(c.path);
                    }
                }
            }
        });
        let search = self.search;
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let mut new = vec![first];
                while let Ok(d) = rx.try_recv() {
                    new.push(d);
                }
                let go_on = this.update(cx, |t, cx| {
                    if t.search != search {
                        return false;
                    }
                    t.hits.append(&mut new);
                    t.rebuild(None);
                    cx.notify();
                    true
                });
                if !go_on.unwrap_or(false) {
                    return;
                }
            }
            let _ = work.await;
            let _ = this.update(cx, |t, cx| {
                if t.search == search {
                    t.searching = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        let tree = self.filter.is_empty();
        let here = self.current().map(|d| d.path.clone());
        match e.keystroke.key.as_str() {
            // A dialog has its own answer to it.
            "enter" if self.beside => self.choose(window, cx),
            "down" => self.cursor = (self.cursor + 1).min(last),
            "up" => self.cursor = self.cursor.saturating_sub(1),
            "pagedown" => self.cursor = (self.cursor + PAGE).min(last),
            "pageup" => self.cursor = self.cursor.saturating_sub(PAGE),
            "home" => self.cursor = 0,
            "end" => self.cursor = last,
            "right" if tree => match here {
                Some(p) if !self.open.contains(&p) => self.toggle(p, cx),
                _ => self.cursor = (self.cursor + 1).min(last),
            },
            "left" if tree => match here {
                Some(p) if self.open.contains(&p) => self.toggle(p, cx),
                Some(p) => {
                    let up = p.parent();
                    let up = up.and_then(|u| self.rows.iter().position(|(_, d)| d.path == u));
                    self.cursor = up.unwrap_or(self.cursor);
                }
                None => {}
            },
            "backspace" => {
                let mut s = self.filter.clone();
                s.pop();
                self.set_filter(s, cx);
            }
            _ => match crate::keys::typed(&e.keystroke) {
                Some(s) => self.set_filter(format!("{}{s}", self.filter), cx),
                None => return,
            },
        }
        self.scroll.scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        cx.stop_propagation();
        cx.notify();
    }

    fn lines(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = colors(cx);
        let tree = self.filter.is_empty();
        range
            .filter_map(|i| {
                let (depth, d) = self.rows.get(i)?;
                let on = i == self.cursor;
                let open = self.open.contains(&d.path);
                let empty = self.children.get(&d.path).is_some_and(Vec::is_empty);
                let path = d.path.clone();
                let arrow = match open {
                    true => IconName::ChevronDown,
                    false => IconName::ChevronRight,
                };
                let icon = if open { IconName::FolderOpen } else { IconName::Folder };
                let label = if tree { d.name.clone() } else { d.path.to_string() };
                Some(
                    h_flex()
                        .id(("dir", i))
                        .w_full()
                        .h(LINE)
                        .pl(px(4. + 16. * *depth as f32))
                        .gap_1()
                        .when(on, |x| x.bg(c.cursor).text_color(c.cursor_text))
                        .when(tree, |x| {
                            x.child(
                                div()
                                    .id(("arrow", i))
                                    .test_support()
                                    .w(px(14.))
                                    .when(!empty, |x| x.child(Icon::from(arrow).size(px(12.))))
                                    // Not for the line, which would go there.
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(
                                        cx.listener(move |t, _, _, cx| t.toggle(path.clone(), cx)),
                                    ),
                            )
                        })
                        .child(Icon::from(icon).size(px(14.)).text_color(c.gold))
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |t, e: &MouseDownEvent, window, cx| {
                                t.cursor = i;
                                t.focus.focus(window, cx);
                                if e.click_count == 2 || t.beside && e.click_count == 1 {
                                    t.choose(window, cx);
                                }
                                cx.notify();
                            }),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }
}

impl Render for Tree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let status = match (&self.error, self.filter.is_empty()) {
            (Some(e), _) => e.clone(),
            _ if self.loading > 0 => t!("loading"),
            (_, true) => t!("tree-help"),
            _ => {
                let s = t!("quick-search", text = self.filter.clone());
                let n = self.hits.len() as i64;
                match self.searching {
                    true => format!("{s}   {} …", t!("directories", count = n)),
                    false => format!("{s}   {}", t!("directories", count = n)),
                }
            }
        };
        let list =
            uniform_list("dirs", self.rows.len(), cx.processor(|t, r, _, cx| t.lines(r, cx)))
                .track_scroll(&self.scroll)
                .size_full();
        if self.beside {
            return v_flex()
                .id("tree-panel")
                .test_support()
                .size_full()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|t, e, w, cx| t.key(e, w, cx)))
                .bg(c.panel)
                .border_1()
                .border_color(c.border)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .relative()
                        .child(list)
                        .vertical_scrollbar(&self.scroll),
                )
                .when(!self.filter.is_empty() || self.error.is_some(), |d| {
                    d.child(div().px_1().text_xs().truncate().bg(c.bar).child(status))
                })
                .into_any_element();
        }
        v_flex()
            .id("tree")
            .gap_2()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|t, e, w, cx| t.key(e, w, cx)))
            .child(
                div()
                    .id("tree-list")
                    .test_support()
                    .h(LINE * PAGE as f32)
                    .relative()
                    .bg(c.panel)
                    .border_1()
                    .border_color(c.border)
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
            .child(
                div()
                    .text_sm()
                    .truncate()
                    .child(self.current().map(|d| d.path.to_string()).unwrap_or_default()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .id(if self.loading > 0 { "tree-loading" } else { "tree-status" })
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if self.error.is_some() { c.error } else { c.dim })
                            .child(status),
                    )
                    .child(
                        Button::new("ok")
                            .small()
                            .primary()
                            .label(t!("ok"))
                            .on_click(cx.listener(|t, _, w, cx| t.choose(w, cx))),
                    )
                    .child(
                        Button::new("cancel")
                            .small()
                            .label(t!("cancel"))
                            .on_click(cx.listener(|t, _, w, cx| t.close(w, cx))),
                    ),
            )
            .into_any_element()
    }
}
