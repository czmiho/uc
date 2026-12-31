//! Alt+F7: search window with live results and "feed to listbox".

use crate::{
    commander::{Commander, Goto, in_main, parse_path},
    jobs::Show,
    prelude::*,
};
use component::menu::ContextMenuExt as _;
use parking_lot::Mutex;
use std::{cell::Cell, ops::Range, rc::Rc, sync::Arc, time::SystemTime};
use uc_archive::{ArchiveKind, ArchiveVfs};
use uc_core::{FileEntry, FileKind, VfsPath, VfsRef, config, format, text::TextEncoding};
use uc_ops::{Job, JobState, Start};
use uc_search::{
    Age, Archives, AttrFilter, DateFilter, Duplicates, Hit, ListVfs, Presets, Query, Scope,
    SearchStats, SizeCmp, SizeFilter, TextMode, TextQuery, TimeUnit, find_duplicates, search,
};

/// A search that may outlive its window.
#[derive(Clone)]
pub struct Session {
    query: Query,
    vfs: VfsRef,
    origin: VfsPath,
    /// Where the question was asked, so that asking again means the same.
    cwd: VfsPath,
    marked: Vec<VfsPath>,
    only_marked: bool,
    among: Option<Vec<Hit>>,
    hits: Arc<Mutex<Vec<Hit>>>,
    stats: Arc<SearchStats>,
    job: Arc<Job>,
    background: Rc<Cell<bool>>,
}

const UNITS: [TimeUnit; 6] = [
    TimeUnit::Minutes,
    TimeUnit::Hours,
    TimeUnit::Days,
    TimeUnit::Weeks,
    TimeUnit::Months,
    TimeUnit::Years,
];
/// Kinds of text to look for; both kinds of UTF-16 are one choice.
const ENCODINGS: [(&str, &[TextEncoding]); 5] = [
    ("UTF-8", &[TextEncoding::Utf8]),
    ("UTF-16", &[TextEncoding::Utf16Le, TextEncoding::Utf16Be]),
    ("Windows-1250", &[TextEncoding::Windows1250]),
    ("ISO-8859-2", &[TextEncoding::Iso8859_2]),
    ("Windows-1252", &[TextEncoding::Windows1252]),
];
const SIZE_UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
const SIZE_SIGNS: [&str; 3] = ["=", ">", "<"];
/// The list of depths offers so many levels.
const LEVELS: u32 = 9;

#[derive(PartialEq, Clone, Copy)]
enum Page {
    General,
    Advanced,
    Presets,
}

/// Which kind of date filter is chosen.
#[derive(PartialEq, Clone, Copy)]
enum Date {
    Any,
    Between,
    Newer,
}

type Pick = fn(&mut SearchView, usize);

struct SearchView {
    app: Entity<Commander>,
    vfs: VfsRef,
    cwd: VfsPath,
    /// Marked directories, for "only in selected".
    marked: Vec<VfsPath>,
    page: Page,
    name: Entity<InputState>,
    roots: Entity<InputState>,
    text: Entity<InputState>,
    from: Entity<InputState>,
    to: Entity<InputState>,
    age: Entity<InputState>,
    older: Entity<InputState>,
    size: Entity<InputState>,
    preset: Entity<InputState>,
    /// Everything that is not a text field.
    q: Query,
    t: TextQuery,
    with_text: bool,
    date: Date,
    unit: usize,
    with_older: bool,
    older_unit: usize,
    with_size: bool,
    size_sign: usize,
    size_unit: usize,
    /// Search only in what was found before.
    among: Option<Vec<Hit>>,
    only_marked: bool,
    presets: Presets,
    stored: config::Shared<Presets>,
    session: Option<Session>,
    shown: Vec<Hit>,
    /// The session has ended and `shown` is all there is.
    complete: bool,
    cursor: usize,
    error: Option<String>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// Height of the window once it shows results.
const FULL: f32 = 760.;

pub fn open(app: Entity<Commander>, session: Option<Session>, cx: &mut App) {
    // The main window is being updated right now; look at it afterwards.
    cx.defer(move |cx| {
        let height = if session.is_some() { FULL } else { 420. };
        crate::tool_window(&t!("cmd-search"), 900., height, cx, move |window, cx| {
            cx.new(|cx| SearchView::new(app, session, window, cx))
        });
    });
}

/// Counterpart of `parse_date`, which adds the seconds that are not shown.
fn date_text(t: Option<i64>, end: bool) -> String {
    let whole = t.is_some_and(|t| t.rem_euclid(60) == if end { 59 } else { 0 });
    let format = if whole { "%Y-%m-%d %H:%M" } else { "%Y-%m-%d %H:%M:%S" };
    let t = t.and_then(|t| jiff::Timestamp::from_second(t).ok()?.try_into().ok());
    t.map_or(String::new(), |t| uc_core::format::local_time(t, format))
}

/// Sign, value and unit of the size filter.
fn size_parts(s: SizeFilter) -> (usize, String, usize) {
    let sign = match s.cmp {
        SizeCmp::Equal => 0,
        SizeCmp::Greater => 1,
        SizeCmp::Less => 2,
    };
    (sign, s.value.to_string(), (s.unit.max(1).ilog2() / 10).min(4) as usize)
}

fn unit_index(unit: TimeUnit) -> usize {
    UNITS.iter().position(|u| *u == unit).unwrap_or(2)
}

impl SearchView {
    fn new(
        app: Entity<Commander>,
        session: Option<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (place, marked, file) = {
            let a = app.read(cx);
            let marked = a
                .here()
                .targets()
                .into_iter()
                .filter(|e| e.meta.is_dir())
                .map(|e| e.path)
                .collect();
            (a.place(a.active), marked, a.dir.join("search-presets.toml"))
        };
        let before = session.as_ref();
        let (vfs, cwd) = before.map_or(place, |s| (s.vfs.clone(), s.cwd.clone()));
        let marked = before.map_or(marked, |s| s.marked.clone());
        let only_marked = before.is_some_and(|s| s.only_marked);
        let among = before.and_then(|s| s.among.clone());
        let mut subs = vec![cx.observe(&app, |this: &mut Self, _, cx| this.poll(cx))];
        let mut input = |preset: bool, cx: &mut Context<Self>| {
            let i = cx.new(|cx| InputState::new(window, cx));
            subs.push(cx.listen(&i, window, move |this, _, e: &InputEvent, window, cx| match e {
                InputEvent::PressEnter { .. } if preset => this.save_preset(window, cx),
                InputEvent::PressEnter { .. } => this.start(window, cx),
                _ => {}
            }));
            i
        };
        let [name, roots, text, from, to, age, older, size, preset] =
            std::array::from_fn(|i| input(i == 8, cx));
        name.read(cx).focus_handle(cx).focus(window, cx);
        let (stored, presets, problem) = config::Shared::load(file);
        if let Some(e) = problem {
            notify_error(e, window, cx);
        }
        let query = session.as_ref().map(|s| s.query.clone()).unwrap_or_default();
        let mut this = Self {
            app,
            vfs,
            cwd,
            marked,
            page: Page::General,
            name,
            roots,
            text,
            from,
            to,
            age,
            older,
            size,
            preset,
            q: Query::default(),
            t: TextQuery::default(),
            with_text: false,
            date: Date::Any,
            unit: 2,
            with_older: false,
            older_unit: 2,
            with_size: false,
            size_sign: 1,
            size_unit: 1,
            among,
            only_marked,
            presets,
            stored,
            session,
            shown: Vec::new(),
            complete: false,
            cursor: 0,
            error: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _subs: subs,
        };
        this.set_query(query, window, cx);
        this.poll(cx);
        // Without its window, a search nobody sent to the background ends.
        cx.on_release(|this, _| {
            if let Some(s) = this.session.as_ref().filter(|s| !s.background.get()) {
                s.job.cancel();
            }
        })
        .detach();
        this
    }

    fn set_query(&mut self, q: Query, window: &mut Window, cx: &mut Context<Self>) {
        let (mut from, mut to, mut age) = (None, None, String::new());
        self.date = match q.date {
            DateFilter::Any => Date::Any,
            DateFilter::Between { from: f, to: t } => {
                (from, to) = (f, t);
                Date::Between
            }
            DateFilter::NotOlderThan { count, unit } => {
                age = count.to_string();
                self.unit = unit_index(unit);
                Date::Newer
            }
        };
        self.t = q.text.clone().unwrap_or_default();
        self.with_text = q.text.is_some();
        self.with_older = q.older.is_some();
        self.older_unit = q.older.map_or(2, |a| unit_index(a.unit));
        let older = q.older.map_or(String::new(), |a| a.count.to_string());
        self.with_size = q.size.is_some();
        let (sign, size, unit) = q.size.map_or((1, String::new(), 1), size_parts);
        (self.size_sign, self.size_unit) = (sign, unit);
        let roots = if q.roots.is_empty() { self.cwd.to_string() } else { q.roots.clone() };
        let set =
            |i: &Entity<InputState>, s: String, window: &mut Window, cx: &mut Context<Self>| {
                i.update(cx, |i, cx| i.set_value(s, window, cx));
            };
        set(&self.name, q.name.clone(), window, cx);
        set(&self.roots, roots, window, cx);
        set(&self.text, self.t.pattern.clone(), window, cx);
        set(&self.from, date_text(from, false), window, cx);
        set(&self.to, date_text(to, true), window, cx);
        set(&self.age, age, window, cx);
        set(&self.older, older, window, cx);
        set(&self.size, size, window, cx);
        self.q = q;
        cx.notify();
    }

    fn query(&self, cx: &App) -> Result<Query, String> {
        let get = |i: &Entity<InputState>| i.read(cx).value().trim().to_string();
        let mut q = self.q.clone();
        (q.name, q.roots) = (get(&self.name), get(&self.roots));
        // Blanks belong to the searched text.
        let pattern = self.text.read(cx).value().to_string();
        let by_encoding = self.with_text && !pattern.is_empty() && self.t.mode != TextMode::Hex;
        if by_encoding && self.t.encodings.is_empty() {
            return Err(t!("encoding-missing"));
        }
        q.text = (self.with_text && !pattern.is_empty())
            .then(|| TextQuery { pattern, ..self.t.clone() });
        q.date = match self.date {
            Date::Any => DateFilter::Any,
            Date::Between => DateFilter::Between {
                from: parse_date(&get(&self.from), false)?,
                to: parse_date(&get(&self.to), true)?,
            },
            Date::Newer => DateFilter::NotOlderThan {
                count: get(&self.age).parse().map_err(|_| t!("invalid-value"))?,
                unit: UNITS[self.unit],
            },
        };
        q.older = match self.with_older {
            false => None,
            true => Some(Age {
                count: get(&self.older).parse().map_err(|_| t!("invalid-value"))?,
                unit: UNITS[self.older_unit],
            }),
        };
        q.size = match self.with_size {
            false => None,
            true => {
                let (sign, unit) = (SIZE_SIGNS[self.size_sign], SIZE_UNITS[self.size_unit]);
                let n: u64 = get(&self.size).parse().map_err(|_| t!("invalid-value"))?;
                SizeFilter::parse(&format!("{sign}{n}{unit}"))
            }
        };
        Ok(q)
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop();
        self.error = None;
        cx.notify();
        let ready = self.query(cx).and_then(|q| Ok((q.compile(SystemTime::now())?, q)));
        let (compiled, query) = match ready {
            Ok(r) => r,
            Err(e) => return self.error = Some(e),
        };
        let roots: Vec<_> = if self.only_marked {
            self.marked.clone()
        } else if query.roots == self.cwd.to_string().trim() {
            // Exactly, although its name may have a semicolon, or something
            // that text cannot express.
            vec![self.cwd.clone()]
        } else {
            let list = query.roots.split(';').map(str::trim).filter(|s| !s.is_empty());
            list.map(|s| parse_path(s, &*self.vfs, &self.cwd)).collect()
        };
        if roots.is_empty() && self.among.is_none() {
            return self.error = Some(t!("search-nowhere"));
        }
        let origin = match &roots[..] {
            [one] => one.clone(),
            _ => self.cwd.clone(),
        };
        self.app.update(cx, |a, _| {
            a.keep_value("search-name", &query.name);
            if !self.only_marked && self.among.is_none() {
                a.keep_value("search-in", &query.roots);
            }
            if let Some(t) = &query.text {
                a.keep_value("search-text", &t.pattern);
            }
        });
        let now = window.viewport_size();
        if now.height < px(FULL - 60.) {
            window.resize(size(now.width, px(FULL)));
        }
        let among = self.among.as_ref().map(|found| {
            found.iter().map(|h| (h.entry.clone(), h.archive.clone())).collect::<Vec<_>>()
        });
        let hits: Arc<Mutex<Vec<Hit>>> = Arc::default();
        let stats: Arc<SearchStats> = Arc::default();
        let background = Rc::new(Cell::new(false));
        let title = t!(
            "job-search",
            what = if query.name.is_empty() { "*".to_string() } else { query.name.clone() }
        );
        let (vfs, out, st, q) = (self.vfs.clone(), hits.clone(), stats.clone(), query.clone());
        let options = self.app.read(cx).archive_options(None);
        let work = move |ctx: &uc_ops::JobCtx| {
            let open = |v: &VfsRef,
                        e: &FileEntry,
                        check: &(dyn Fn() -> uc_core::VfsResult<()> + Sync)|
             -> Option<(VfsRef, bool)> {
                let a = ArchiveVfs::open(v, &e.path, options.clone(), &|| check()).ok()?;
                let whole = a.damage().is_empty();
                Some((Arc::new(a), whole))
            };
            let archives =
                Archives { is_archive: |n| ArchiveKind::from_name(n).is_some(), open: &open };
            let scope = Scope {
                vfs,
                roots,
                depth: q.depth,
                follow_links: q.follow_links,
                archives: (q.archives || among.is_some()).then_some(archives),
                among,
            };
            // An open archive may hold gigabytes of unpacked data, so a result
            // only remembers where it is. Comparing contents needs them open.
            let (base, twins) = (scope.vfs.clone(), q.duplicates.is_some_and(|d| d.same_content));
            let close = |mut h: Hit| {
                if h.archive.is_some() {
                    h.vfs = base.clone();
                }
                h
            };
            let found = search(scope, &compiled, &st, &|| ctx.check(), &|h| {
                let h = if twins { h } else { close(h) };
                out.lock().push(h)
            });
            let r = found.and_then(|()| {
                let Some(d) = q.duplicates else { return Ok(()) };
                let found = std::mem::take(&mut *out.lock());
                let twins = find_duplicates(found, d, &st, &|| ctx.check())?;
                *out.lock() = twins;
                Ok(())
            });
            // Also when it was cancelled.
            let mut out = out.lock();
            *out = std::mem::take(&mut *out).into_iter().map(close).collect();
            r
        };
        let app = self.app.clone();
        let (vfs, cwd, marked) = (self.vfs.clone(), self.cwd.clone(), self.marked.clone());
        let (among, only_marked) = (self.among.clone(), self.only_marked);
        // The job must exist before this window can watch it, so it is started
        // from the main window right away.
        let session = app.update(cx, |a, cx| {
            let job = a.jobs.submit(title, "search", Start::Now, work);
            let session = Session {
                query,
                vfs,
                origin,
                cwd,
                marked,
                only_marked,
                among,
                hits,
                stats,
                job: job.clone(),
                background,
            };
            let started = session.clone();
            a.watch(job, Show::Nothing, cx, move |_, done, window, cx| {
                if !session.background.get() {
                    return;
                }
                let n = session.hits.lock().len() as i64;
                let app = cx.entity();
                let note = if done {
                    Notification::success(t!("search-finished", count = n))
                } else {
                    Notification::warning(t!("search-stopped", count = n))
                };
                window.push_notification(
                    note.autohide(false)
                        .on_click(move |_, _, cx| open(app.clone(), Some(session.clone()), cx)),
                    cx,
                );
            });
            started
        });
        self.shown.clear();
        self.complete = false;
        self.cursor = 0;
        self.session = Some(session);
    }

    fn stop(&mut self) {
        if let Some(s) = &self.session {
            s.job.cancel();
        }
    }

    /// Until everything found is also in the list: the job itself may have ended
    /// since the last look, and the list would be used without its last files.
    fn running(&self) -> bool {
        self.session.is_some() && !self.complete
    }

    /// Take over what was found since the last look.
    fn poll(&mut self, cx: &mut Context<Self>) {
        // Every move in the main window gets here.
        if self.complete {
            return;
        }
        if let Some(s) = &self.session {
            let state = s.job.state();
            self.complete = state.is_finished();
            let hits = s.hits.lock();
            if self.complete && s.query.duplicates.is_some() {
                // Groups of twins in place of everything that was looked at.
                self.shown = hits.clone();
            } else if let Some(new) = hits.get(self.shown.len()..) {
                self.shown.extend_from_slice(new);
            }
            if let JobState::Failed(e) = state {
                self.error = Some(e.to_string());
            }
        }
        cx.notify();
    }

    /// Until twins are found, the list has files without any. Somebody could
    /// delete them as duplicates.
    fn can_feed(&self) -> bool {
        !self.shown.is_empty()
            && self.session.as_ref().is_some_and(|s| {
                s.query.duplicates.is_none() || (self.complete && s.job.state() == JobState::Done)
            })
    }

    fn send_to_background(&mut self, window: &mut Window) {
        if let Some(s) = &self.session {
            s.background.set(true);
            window.remove_window();
        }
    }

    fn feed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session.as_ref().filter(|_| self.can_feed()) else { return };
        let list = Arc::new(ListVfs::from_hits(
            s.vfs.clone(),
            s.job.title.clone(),
            s.origin.clone(),
            self.shown.clone(),
        ));
        in_main(&self.app, cx, move |a, window, cx| {
            window.activate_window();
            a.net.lists.retain(|l| l.strong_count() > 0);
            a.net.lists.push(Arc::downgrade(&list));
            let side = a.active;
            let mut p = a.here().duplicate();
            p.locked = false;
            let at_end = a.config.tabs.at_end;
            a.sides[side].tabs.open(p, at_end);
            a.go(side, list, VfsPath::posix("/"), Goto::Normal(None), window, cx);
        });
        window.remove_window();
    }

    fn go_to(&mut self, cx: &mut Context<Self>) {
        let Some(h) = self.shown.get(self.cursor).cloned() else { return };
        let vfs = self.vfs.clone();
        // A file inside an archive: go to the archive.
        let e = h.archive.map_or(h.entry, |a| *a);
        in_main(&self.app, cx, move |a, window, cx| {
            if let Some(d) = e.path.parent() {
                window.activate_window();
                a.go(a.active, vfs, d, Goto::Normal(e.path.file_name()), window, cx);
            }
        });
    }

    /// Do something with the current result, wherever it is.
    fn with_hit(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, VfsRef, FileEntry, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(h) = self.shown.get(self.cursor).filter(|h| {
            matches!(h.entry.meta.kind, FileKind::File | FileKind::Symlink { to_dir: false })
        }) else {
            return;
        };
        let (vfs, e) = (h.vfs.clone(), h.entry.clone());
        let options = self.app.read(cx).archive_options(None);
        // Still open while contents are being compared.
        let archive = h.archive.clone().filter(|_| h.vfs.id() == self.vfs.id());
        let work = blocking(move || match archive {
            Some(a) => {
                let v = ArchiveVfs::open(&vfs, &a.path, options, &|| Ok(()))?;
                Ok(Arc::new(v) as VfsRef)
            }
            None => Ok(vfs),
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |this, window, cx| match r {
                Ok(v) => {
                    // What is changed there goes back to the server.
                    this.app.update(cx, |a, _| a.net.is_open_again(&v));
                    f(this, v, e, window, cx)
                }
                Err(e) => notify_error(e, window, cx),
            });
        })
        .detach();
    }

    fn view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_hit(window, cx, |v, vfs, e, _, cx| {
            crate::lister::open(v.app.clone(), vfs, vec![e.clone()], e, cx)
        });
    }

    fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_hit(window, cx, |this, vfs, e, _, cx| {
            in_main(&this.app, cx, move |a, window, cx| a.edit_file(vfs, e, window, cx));
        });
    }

    fn copy_paths(&self, all: bool, cx: &mut Context<Self>) {
        let one = |i: usize| all || i == self.cursor;
        let list = self.shown.iter().enumerate().filter(|(i, _)| one(*i));
        let text = |h: &Hit| match &h.archive {
            // As a panel inside of the archive shows it.
            Some(a) => format!("{}{}{}", self.vfs.label(), a.path, h.entry.path),
            None => format!("{}{}", self.vfs.label(), h.entry.path),
        };
        let text: Vec<_> = list.map(|(_, h)| text(h)).collect();
        cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n")));
    }

    /// Back to an empty question, the results go away.
    fn renew(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop();
        (self.session, self.among, self.error) = (None, None, None);
        self.shown.clear();
        self.complete = false;
        self.set_query(Query::default(), window, cx);
        self.page = Page::General;
        self.name.read(cx).focus_handle(cx).focus(window, cx);
    }

    fn search_in_found(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown.is_empty() || self.running() {
            return;
        }
        self.among = Some(self.shown.clone());
        self.page = Page::General;
        self.name.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Under the name that was typed.
    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset.read(cx).value().trim().to_string();
        self.error = None;
        match self.query(cx) {
            Ok(q) if !name.is_empty() => {
                self.presets.items.insert(name, q);
                self.save_presets(window, cx);
            }
            Ok(_) => self.error = Some(t!("preset-name-missing")),
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    fn save_presets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.stored.save(&mut self.presets) {
            notify_error(e, window, cx);
        }
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let in_list = self.focus.is_focused(window);
        let step = |v: &mut Self, d: isize, cx: &mut Context<Self>| {
            v.cursor = v.cursor.saturating_add_signed(d).min(v.shown.len().saturating_sub(1));
            v.scroll.scroll_to_item(v.cursor, ScrollStrategy::Nearest);
            cx.notify();
        };
        match e.keystroke.key.as_str() {
            "escape" if self.running() => self.stop(),
            "escape" => window.remove_window(),
            "f2" => self.search_in_found(window, cx),
            "f3" => self.view(window, cx),
            "f4" => self.edit(window, cx),
            "enter" if in_list => self.go_to(cx),
            "down" if in_list => step(self, 1, cx),
            "up" if in_list => step(self, -1, cx),
            "pagedown" if in_list => step(self, 15, cx),
            "pageup" if in_list => step(self, -15, cx),
            _ => {}
        }
    }

    fn rows(
        &mut self,
        r: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let c = colors(cx);
        let origin = self.session.as_ref().map(|s| s.origin.clone());
        r.filter_map(|i| {
            let h = self.shown.get(i)?;
            let e = h.archive.as_deref().unwrap_or(&h.entry);
            let rel = origin.as_ref().and_then(|o| e.path.relative_to(o)).filter(|r| !r.is_empty());
            let mut name = rel.map_or_else(
                || e.path.to_string(),
                |r| r.iter().map(|n| n.to_string_lossy()).collect::<Vec<_>>().join("/"),
            );
            if h.archive.is_some() {
                name += &format!(" » {}", h.entry.path);
            }
            let on = i == self.cursor;
            Some(
                h_flex()
                    .id(("hit", i))
                    .w_full()
                    .h(px(20.))
                    .px_2()
                    .gap_2()
                    .when(h.group.is_some_and(|g| g % 2 == 0), |d| d.bg(c.stripe))
                    .when(on, |d| d.bg(c.cursor).text_color(c.cursor_text))
                    .children(
                        h.group.map(|g| div().w(px(44.)).text_color(c.dim).child(g.to_string())),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(div().w(px(100.)).flex_none().text_right().child(size_text(
                        h.entry.meta.size,
                        "",
                        px(100.),
                        false,
                        window,
                    )))
                    .child(
                        div().w(date_width()).text_right().child(
                            h.entry.meta.modified.map(format::date_time).unwrap_or_default(),
                        ),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, e: &MouseDownEvent, window, cx| {
                            v.cursor = i;
                            v.focus.focus(window, cx);
                            if e.click_count == 2 {
                                v.go_to(cx);
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |v, _, window, cx| {
                            v.cursor = i;
                            v.focus.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            )
        })
        .collect()
    }

    fn flag(
        &self,
        id: &'static str,
        label: String,
        on: bool,
        cx: &mut Context<Self>,
        set: fn(&mut Self, bool),
    ) -> Checkbox {
        Checkbox::new(id).label(label).checked(on).on_click(cx.listener(
            move |v, on: &bool, _, cx| {
                set(v, *on);
                cx.notify();
            },
        ))
    }

    /// Goes round "does not matter, yes, no".
    fn attr(
        &self,
        id: &'static str,
        label: String,
        now: Option<bool>,
        cx: &mut Context<Self>,
        slot: fn(&mut AttrFilter) -> &mut Option<bool>,
    ) -> Checkbox {
        Checkbox::new(id)
            .label(label)
            .checked(now == Some(true))
            .indeterminate(now.is_none())
            .on_click(cx.listener(move |v, _: &bool, _, cx| {
                let s = slot(&mut v.q.attrs);
                *s = match *s {
                    None => Some(true),
                    Some(true) => Some(false),
                    Some(false) => None,
                };
                cx.notify();
            }))
    }

    /// A list to choose from.
    fn list(
        &self,
        id: &'static str,
        options: Vec<String>,
        selected: usize,
        cx: &mut Context<Self>,
        pick: Pick,
    ) -> impl IntoElement + use<> {
        let this = cx.entity();
        dropdown(id, options, selected, move |n, _, cx| {
            this.update(cx, |v, cx| {
                pick(v, n);
                cx.notify();
            })
        })
    }

    fn general(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let a = self.app.read(cx);
        let (names, places, texts) =
            (a.earlier("search-name"), a.earlier("search-in"), a.earlier("search-text"));
        let volumes: Vec<String> = a.volumes.iter().map(|v| v.path.display().to_string()).collect();
        let local = self.vfs.local_path(&self.cwd).is_some();
        let label = |s: String| div().w(px(120.)).flex_none().child(s);
        let line = || h_flex().gap_2();
        let indent = || h_flex().pl(px(128.)).gap_6().flex_wrap();
        let place = match &self.among {
            Some(found) => line()
                .child(label(t!("search-in")))
                .child(div().flex_1().child(t!("search-among", count = found.len() as i64)))
                .child(Button::new("all-files").small().label(t!("search-everywhere")).on_click(
                    cx.listener(|v, _, _, cx| {
                        v.among = None;
                        cx.notify();
                    }),
                )),
            None => line()
                .child(label(t!("search-in")))
                .child(combo("roots", &self.roots, places))
                .when(local, |d| {
                    let roots = self.roots.clone();
                    let all = volumes.clone();
                    d.child(folder_button("pick", &self.roots, true)).child(menu_button(
                        "drives",
                        t!("drives"),
                        volumes.into_iter().chain([t!("all-drives")]).collect(),
                        None,
                        move |n, window, cx| {
                            let text = all.get(n).cloned().unwrap_or_else(|| all.join(";"));
                            roots.update(cx, |r, cx| r.set_value(text, window, cx));
                        },
                    ))
                }),
        };
        let mut depths = vec![t!("depth-all"), t!("depth-none")];
        let most = LEVELS.max(self.q.depth.unwrap_or(0));
        depths.extend((1..=most).map(|n| t!("depth-levels", count = n as i64)));
        let depth = self.q.depth.map_or(0, |d| d as usize + 1);
        let mode = self.t.mode;
        let find = v_flex()
            .gap_2()
            .child(
                line()
                    .child(
                        div().w(px(120.)).flex_none().child(
                            Checkbox::new("with-text")
                                .label(t!("search-text"))
                                .checked(self.with_text)
                                .on_click(cx.listener(|v, on: &bool, window, cx| {
                                    v.with_text = *on;
                                    if *on {
                                        v.text.read(cx).focus_handle(cx).focus(window, cx);
                                    }
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(if self.with_text {
                        combo("text", &self.text, texts).into_any_element()
                    } else {
                        Input::new(&self.text).id("text").small().disabled(true).into_any_element()
                    }),
            )
            .when(self.with_text, |d| {
                let options = v_flex()
                    .w(px(260.))
                    .gap_1p5()
                    .child(self.flag(
                        "words",
                        t!("whole-words"),
                        self.t.whole_words,
                        cx,
                        |v, on| v.t.whole_words = on,
                    ))
                    .child(self.flag(
                        "case",
                        t!("case-sensitive"),
                        self.t.case_sensitive,
                        cx,
                        |v, on| v.t.case_sensitive = on,
                    ))
                    .child(self.flag("regex", t!("regex"), mode == TextMode::Regex, cx, |v, on| {
                        v.t.mode = if on { TextMode::Regex } else { TextMode::Plain }
                    }))
                    .child(self.flag("hex", t!("text-hex"), mode == TextMode::Hex, cx, |v, on| {
                        v.t.mode = if on { TextMode::Hex } else { TextMode::Plain }
                    }))
                    .child(self.flag("negate", t!("search-negate"), self.t.negate, cx, |v, on| {
                        v.t.negate = on
                    }));
                let encodings = ENCODINGS.iter().enumerate().map(|(i, (name, list))| {
                    Checkbox::new(("encoding", i))
                        .label(*name)
                        .checked(list.iter().all(|e| self.t.encodings.contains(e)))
                        .disabled(mode == TextMode::Hex)
                        .on_click(cx.listener(move |v, on: &bool, _, cx| {
                            v.t.encodings.retain(|e| !list.contains(e));
                            if *on {
                                v.t.encodings.extend(*list);
                            }
                            cx.notify();
                        }))
                });
                d.child(
                    h_flex()
                        .pl(px(128.))
                        .gap_8()
                        .items_start()
                        .child(options)
                        .child(v_flex().gap_1p5().children(encodings)),
                )
            });
        v_flex()
            .gap_2()
            .child(line().child(label(t!("search-name"))).child(combo("name", &self.name, names)))
            .child(place)
            .child(
                indent()
                    .child(self.flag("name-regex", t!("regex"), self.q.name_regex, cx, |v, on| {
                        v.q.name_regex = on
                    }))
                    .child(self.flag(
                        "archives",
                        t!("search-archives"),
                        self.q.archives,
                        cx,
                        |v, on| v.q.archives = on,
                    ))
                    .child(self.flag(
                        "links",
                        t!("follow-links"),
                        self.q.follow_links,
                        cx,
                        |v, on| v.q.follow_links = on,
                    )),
            )
            .child(
                indent()
                    .child(line().child(t!("search-depth")).child(self.list(
                        "depth",
                        depths,
                        depth,
                        cx,
                        |v, n| v.q.depth = n.checked_sub(1).map(|d| d as u32),
                    )))
                    .when(!self.marked.is_empty() && self.among.is_none(), |d| {
                        d.child(self.flag(
                            "marked",
                            t!("search-marked"),
                            self.only_marked,
                            cx,
                            |v, on| v.only_marked = on,
                        ))
                    }),
            )
            .child(div().h(px(1.)).bg(c.border))
            .child(find)
    }

    fn advanced(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let a = self.q.attrs;
        let d = self.q.duplicates.unwrap_or_default();
        let units =
            || vec![t!("minutes"), t!("hours"), t!("days"), t!("weeks"), t!("months"), t!("years")];
        fn twins(v: &mut SearchView, f: impl FnOnce(&mut Duplicates)) {
            let mut d = v.q.duplicates.unwrap_or_default();
            f(&mut d);
            v.q.duplicates = (d != Duplicates::default()).then_some(d);
        }
        let small = |id: &'static str, i: &Entity<InputState>, w: f32, on: bool| {
            Input::new(i).id(id).small().w(px(w)).disabled(!on)
        };
        let line = || h_flex().gap_2();
        let label = |x: Checkbox| div().w(px(180.)).flex_none().child(x);
        let (between, newer) = (self.date == Date::Between, self.date == Date::Newer);
        let signs = SIZE_SIGNS.iter().map(|s| s.to_string()).collect();
        let sizes = SIZE_UNITS.iter().map(|s| s.to_string()).collect();
        v_flex()
            .gap_3()
            .child(
                line()
                    .child(label(self.flag("between", t!("date-between"), between, cx, |v, on| {
                        v.date = if on { Date::Between } else { Date::Any }
                    })))
                    .child(small("from", &self.from, 160., between))
                    .child("–")
                    .child(small("to", &self.to, 160., between))
                    .child(div().text_xs().text_color(c.dim).child(t!("date-format"))),
            )
            .child(
                line()
                    .child(label(self.flag("newer", t!("date-newer"), newer, cx, |v, on| {
                        v.date = if on { Date::Newer } else { Date::Any }
                    })))
                    .child(small("age", &self.age, 70., newer))
                    .child(self.list("age-unit", units(), self.unit, cx, |v, n| v.unit = n)),
            )
            .child(
                line()
                    .child(label(self.flag(
                        "older",
                        t!("date-older"),
                        self.with_older,
                        cx,
                        |v, on| v.with_older = on,
                    )))
                    .child(small("older-than", &self.older, 70., self.with_older))
                    .child(
                        self.list("older-unit", units(), self.older_unit, cx, |v, n| {
                            v.older_unit = n
                        }),
                    ),
            )
            .child(
                line()
                    .child(label(self.flag(
                        "with-size",
                        t!("search-size"),
                        self.with_size,
                        cx,
                        |v, on| v.with_size = on,
                    )))
                    .child(
                        self.list("size-sign", signs, self.size_sign, cx, |v, n| v.size_sign = n),
                    )
                    .child(small("size", &self.size, 100., self.with_size))
                    .child(
                        self.list("size-unit", sizes, self.size_unit, cx, |v, n| v.size_unit = n),
                    ),
            )
            .child(div().h(px(1.)).bg(c.border))
            .child(
                h_flex()
                    .gap_x_6()
                    .gap_y_2()
                    .flex_wrap()
                    .child(t!("search-attributes"))
                    .child(self.attr("directory", t!("attr-directory"), a.directory, cx, |a| {
                        &mut a.directory
                    }))
                    .child(
                        self.attr("symlink", t!("attr-symlink"), a.symlink, cx, |a| &mut a.symlink),
                    )
                    .child(self.attr("hidden", t!("attr-hidden"), a.hidden, cx, |a| &mut a.hidden))
                    .child(
                        self.attr("readonly", t!("attr-readonly"), a.readonly, cx, |a| {
                            &mut a.readonly
                        }),
                    )
                    .child(self.attr("executable", t!("attr-executable"), a.executable, cx, |a| {
                        &mut a.executable
                    }))
                    .child(
                        self.attr("setuid", "SUID/SGID".into(), a.setuid, cx, |a| &mut a.setuid),
                    ),
            )
            .child(div().h(px(1.)).bg(c.border))
            .child(
                h_flex()
                    .gap_6()
                    .child(t!("duplicates"))
                    .child(self.flag("same-name", t!("same-name"), d.same_name, cx, |v, on| {
                        twins(v, |d| d.same_name = on)
                    }))
                    .child(self.flag("same-size", t!("same-size"), d.same_size, cx, |v, on| {
                        twins(v, |d| d.same_size = on)
                    }))
                    .child(self.flag(
                        "same-content",
                        t!("same-content"),
                        d.same_content,
                        cx,
                        |v, on| twins(v, |d| d.same_content = on),
                    )),
            )
    }

    fn preset_page(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .gap_2()
            .child(
                h_flex().gap_2().child(Input::new(&self.preset).id("preset").small()).child(
                    Button::new("save-preset")
                        .small()
                        .label(t!("save"))
                        .on_click(cx.listener(|v, _, window, cx| v.save_preset(window, cx))),
                ),
            )
            .child(v_flex().id("presets").max_h(px(140.)).overflow_y_scroll().children(
                self.presets.items.keys().enumerate().map(|(i, k)| {
                    let (load, del) = (k.clone(), k.clone());
                    h_flex()
                        .gap_2()
                        .child(Button::new(("load", i)).ghost().small().label(k.clone()).on_click(
                            cx.listener(move |v, _, window, cx| {
                                if let Some(q) = v.presets.items.get(&load).cloned() {
                                    v.set_query(q, window, cx);
                                    v.page = Page::General;
                                }
                            }),
                        ))
                        .child(icon_button(("delete", i), IconName::X, t!("delete")).on_click(
                            cx.listener(move |v, _, window, cx| {
                                v.presets.items.remove(&del);
                                v.save_presets(window, cx);
                                cx.notify();
                            }),
                        ))
                }),
            ))
    }
}

impl Render for SearchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use std::sync::atomic::Ordering::Relaxed;
        let c = colors(cx);
        let running = self.running();
        let page = match self.page {
            Page::General => self.general(cx),
            Page::Advanced => self.advanced(cx),
            Page::Presets => self.preset_page(cx),
        };
        let tab = |id: &'static str, label: String, p: Page, now: Page, cx: &mut Context<Self>| {
            Button::new(id).ghost().small().label(label).selected(p == now).on_click(cx.listener(
                move |v, _, _, cx| {
                    v.page = p;
                    cx.notify();
                },
            ))
        };
        let status = self.session.as_ref().map(|s| {
            let n = |a: &std::sync::atomic::AtomicU64| a.load(Relaxed) as i64;
            let text = t!(
                "search-status",
                found = self.shown.len() as i64,
                files = n(&s.stats.files),
                dirs = n(&s.stats.dirs),
                errors = n(&s.stats.errors)
            );
            match s.job.state() {
                _ if running => format!("{text} …"),
                JobState::Cancelled => format!("{text} – {}", t!("state-cancelled")),
                _ => text,
            }
        });
        let some = !self.shown.is_empty();
        let side = |id: &'static str, label: String| Button::new(id).small().w_full().label(label);
        let buttons = v_flex()
            .w(px(150.))
            .flex_none()
            .gap_2()
            .child(if running {
                side("stop", t!("stop")).danger().on_click(cx.listener(|v, _, _, _| v.stop()))
            } else {
                side("start", t!("search-start"))
                    .primary()
                    .on_click(cx.listener(|v, _, w, cx| v.start(w, cx)))
            })
            .child(side("close", t!("close")).on_click(cx.listener(|_, _, w, _| w.remove_window())))
            .child(
                side("background", t!("background"))
                    .disabled(!running)
                    .on_click(cx.listener(|v, _, w, _| v.send_to_background(w))),
            )
            .child(side("help", uc_i18n::without_letter(&t!("menu-help"))).on_click(|_, w, cx| {
                crate::form::message(t!("cmd-search"), t!("search-help"), w, cx)
            }));
        let below = |id: &'static str, label: String| Button::new(id).small().label(label);
        let results = self.session.is_some().then(|| {
            let this = cx.entity();
            v_flex()
                .flex_1()
                .min_h_0()
                .gap_2()
                .children(status.map(|s| div().text_sm().child(s)))
                .child(
                    div()
                        .id("results")
                        .flex_1()
                        .min_h_0()
                        .relative()
                        .bg(c.panel)
                        .border_1()
                        .border_color(c.border)
                        .track_focus(&self.focus)
                        .child(
                            uniform_list(
                                "hits",
                                self.shown.len(),
                                cx.processor(|v, r, w, cx| v.rows(r, w, cx)),
                            )
                            .track_scroll(&self.scroll)
                            .size_full(),
                        )
                        .vertical_scrollbar(&self.scroll)
                        .context_menu(move |menu, _, cx| this.read(cx).hit_menu(menu, &this)),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            below("view", format!("F3 {}", t!("cmd-view")))
                                .disabled(!some)
                                .on_click(cx.listener(|v, _, w, cx| v.view(w, cx))),
                        )
                        .child(
                            below("edit", format!("F4 {}", t!("cmd-edit")))
                                .disabled(!some)
                                .on_click(cx.listener(|v, _, w, cx| v.edit(w, cx))),
                        )
                        .child(
                            below("again", format!("F2 {}", t!("search-in-found")))
                                .disabled(!some || running)
                                .on_click(cx.listener(|v, _, w, cx| v.search_in_found(w, cx))),
                        )
                        .child(
                            below("renew", t!("search-new"))
                                .on_click(cx.listener(|v, _, w, cx| v.renew(w, cx))),
                        )
                        .child(div().flex_1())
                        .child(
                            below("go-to", t!("go-to-file"))
                                .disabled(!some)
                                .on_click(cx.listener(|v, _, _, cx| v.go_to(cx))),
                        )
                        .child(
                            below("feed", t!("feed-to-listbox"))
                                .disabled(!self.can_feed())
                                .on_click(cx.listener(|v, _, w, cx| v.feed(w, cx))),
                        ),
                )
        });
        v_flex()
            .id("search")
            .size_full()
            .p_3()
            .gap_2()
            .bg(c.bar)
            .text_color(c.text)
            .text_sm()
            .on_key_down(cx.listener(|v, e, window, cx| v.key(e, window, cx)))
            .child(
                h_flex()
                    .gap_1()
                    .child(tab("general", t!("search-general"), Page::General, self.page, cx))
                    .child(tab("advanced", t!("search-advanced"), Page::Advanced, self.page, cx))
                    .child(tab("presets", t!("presets"), Page::Presets, self.page, cx)),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_start()
                    .gap_4()
                    .child(page.flex_1().min_w_0().min_h(px(150.)))
                    .child(buttons),
            )
            .when_some(self.error.clone(), |d, e| {
                d.child(div().id("search-error").text_color(c.error).child(e))
            })
            .children(results)
    }
}

impl SearchView {
    fn hit_menu(&self, menu: PopupMenu, this: &Entity<Self>) -> PopupMenu {
        let Some(h) = self.shown.get(self.cursor) else { return menu };
        type Act = fn(&mut SearchView, &mut Window, &mut Context<SearchView>);
        let item = |label: String, act: Act| {
            let this = this.clone();
            PopupMenuItem::new(label)
                .on_click(move |_, window, cx| this.update(cx, |v, cx| act(v, window, cx)))
        };
        let file =
            matches!(h.entry.meta.kind, FileKind::File | FileKind::Symlink { to_dir: false });
        menu.when(file, |m| {
            m.item(item(t!("cmd-view"), |v, w, cx| v.view(w, cx)))
                .item(item(t!("cmd-edit"), |v, w, cx| v.edit(w, cx)))
                .item(PopupMenuItem::separator())
        })
        .item(item(t!("go-to-file"), |v, _, cx| v.go_to(cx)))
        .item(PopupMenuItem::separator())
        .item(item(t!("copy-path"), |v, _, cx| v.copy_paths(false, cx)))
        .item(item(t!("copy-all-paths"), |v, _, cx| v.copy_paths(true, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn dates_and_sizes_survive_presets() {
        let t = parse_date("2026-12-24 18:30", false).unwrap();
        assert_eq!(date_text(t, false), "2026-12-24 18:30");
        for s in ["2026-12-24 18:30", "2026-12-24 18:30:00", "2026-12-24 18:30:59"] {
            for end in [false, true] {
                let t = parse_date(s, end).unwrap();
                assert_eq!(parse_date(&date_text(t, end), end), Ok(t), "{s} {end}");
            }
        }
        let (a, b) =
            (parse_date("2026-12-24", false).unwrap(), parse_date("2026-12-24", true).unwrap());
        assert_eq!(b.unwrap() - a.unwrap(), 86399);
        assert_eq!(parse_date(" ", true), Ok(None));
        assert!(parse_date("24.12.2026", true).is_err());
        for s in ["> 10 MB", "= 0 B", "< 5 KB", "> 3 TB"] {
            let (sign, value, unit) = size_parts(SizeFilter::parse(s).unwrap());
            assert_eq!(format!("{} {value} {}", SIZE_SIGNS[sign], SIZE_UNITS[unit]), s);
        }
    }
}
