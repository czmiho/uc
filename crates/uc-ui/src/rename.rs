//! Ctrl+M: Multi-Rename Tool with a live preview.

use crate::{
    commander::{Commander, in_main},
    form::{self, Form},
    prelude::*,
};
use component::menu::DropdownMenu as _;
use parking_lot::Mutex;
use std::{collections::HashMap, ops::Range, path::PathBuf, sync::Arc, time::Duration};
use uc_core::{FileEntry, VfsErrorKind, VfsPath, VfsRef, VfsResult, config, format};
use uc_io::launch;
use uc_mrt::{
    CaseMode, Data, Field, History, Item, Presets, Preview, Spec, Status, exchanged,
    is_case_insensitive, plan, preview,
};

const CASES: [CaseMode; 5] = [
    CaseMode::Unchanged,
    CaseMode::Lower,
    CaseMode::Upper,
    CaseMode::FirstUpper,
    CaseMode::EachWord,
];
const IN_NAME: [&str; 7] = ["[N]", "[N1-3]", "[E]", "[C]", "[P]", "[Y][M][D]", "[h][m]"];

struct DragRow(usize);
struct DragView(String);
impl Render for DragView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        div().px_2().bg(c.active).text_color(c.active_text).child(self.0.clone())
    }
}

struct Renamer {
    app: Entity<Commander>,
    vfs: VfsRef,
    entries: Vec<FileEntry>,
    case_insensitive: bool,
    name: Entity<InputState>,
    ext: Entity<InputState>,
    search: Entity<InputState>,
    replace: Entity<InputState>,
    start: Entity<InputState>,
    step: Entity<InputState>,
    digits: Entity<InputState>,
    /// Name of the preset that was loaded or saved last.
    preset: String,
    spec: Spec,
    presets: Presets,
    stored: config::Shared<Presets>,
    /// What was found inside of the files.
    data: Arc<Mutex<HashMap<VfsPath, Data>>>,
    /// Reading of that; it ends with the window.
    work: Work,
    /// Names typed in an external editor, instead of the masks.
    manual: Option<Vec<String>>,
    list: Vec<Preview>,
    /// Counts changes of anything the names depend on.
    request: u64,
    /// The request that `list` belongs to.
    checked: u64,
    checking: bool,
    error: Option<String>,
    cursor: usize,
    busy: bool,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

pub fn open(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let vfs = a.place(a.active).0;
    let entries = a.here().targets();
    if entries.is_empty() {
        return;
    }
    if !vfs.capabilities().rename {
        return info(t!("cannot-rename-here"), window, cx);
    }
    let (app, file) = (cx.entity(), a.dir.join("rename-presets.toml"));
    crate::tool_window(&t!("cmd-multi-rename"), 960., 660., cx, move |window, cx| {
        cx.new(|cx| Renamer::new(app, vfs, entries, file, window, cx))
    });
}

/// Panels and lists of search results follow the files.
fn in_panels(app: &Entity<Commander>, cx: &mut App, id: String, names: HashMap<VfsPath, VfsPath>) {
    in_main(app, cx, move |a, window, cx| {
        a.files_renamed(&id, &names);
        for p in a.sides.iter_mut().flat_map(|s| &mut s.tabs.items) {
            let vfs = p.vfs.underlying().unwrap_or_else(|| p.vfs.clone());
            let ours = |e: &FileEntry| p.is_selected(e) && names.contains_key(&e.path);
            if vfs.id() == id && p.visible().any(ours) {
                p.clear_selection();
            }
        }
        a.refresh_all(window, cx);
    });
}

impl Renamer {
    fn new(
        app: Entity<Commander>,
        vfs: VfsRef,
        entries: Vec<FileEntry>,
        presets: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (stored, presets, problem) = config::Shared::load(presets);
        if let Some(e) = problem {
            notify_error(e, window, cx);
        }
        let mut subs = Vec::new();
        let spec = Spec::default();
        let mut input = |value: String, cx: &mut Context<Self>| {
            let i = cx.new(|cx| {
                let mut s = InputState::new(window, cx);
                s.set_value(value, window, cx);
                s
            });
            subs.push(cx.listen(&i, window, |r, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::Change) {
                    r.manual = None;
                    r.update(window, cx);
                }
            }));
            i
        };
        let c = spec.counter;
        let r = Self {
            name: input(spec.name.clone(), cx),
            ext: input(spec.ext.clone(), cx),
            search: input(String::new(), cx),
            replace: input(String::new(), cx),
            start: input(c.start.to_string(), cx),
            step: input(c.step.to_string(), cx),
            digits: input(c.digits.to_string(), cx),
            preset: String::new(),
            app,
            vfs,
            entries,
            case_insensitive: false,
            spec,
            presets,
            stored,
            data: Arc::default(),
            work: Work::default(),
            manual: None,
            list: Vec::new(),
            request: 0,
            checked: 0,
            checking: false,
            error: None,
            cursor: 0,
            busy: false,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _subs: subs,
        };
        r.name.read(cx).focus_handle(cx).focus(window, cx);
        // Names equal but for case are a problem only on some disks.
        let (vfs, sample) = (r.vfs.clone(), r.entries[0].clone());
        let work = blocking(move || Ok(is_case_insensitive(&*vfs, &sample)));
        cx.spawn_in(window, async move |this, cx| {
            let on = work.await.unwrap_or(false);
            let _ = this.update_here(cx, |r, window, cx| {
                r.case_insensitive = on;
                r.update(window, cx);
            });
        })
        .detach();
        r
    }

    fn read_spec(&self, cx: &App) -> Result<Spec, String> {
        let get = |i: &Entity<InputState>| i.read(cx).value().to_string();
        let number = |i: &Entity<InputState>| {
            get(i).trim().parse::<i64>().map_err(|_| t!("invalid-counter"))
        };
        let mut s = self.spec.clone();
        (s.name, s.ext, s.search, s.replace) =
            (get(&self.name), get(&self.ext), get(&self.search), get(&self.replace));
        s.counter.start = number(&self.start)?;
        s.counter.step = number(&self.step)?;
        s.counter.digits = number(&self.digits)?.clamp(1, 20) as usize;
        Ok(s)
    }

    /// New names for all files and what is wrong with them.
    fn update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request += 1;
        self.work = Work::default();
        self.error = None;
        cx.notify();
        // Each check reads the directories again. One at a time is enough, and
        // it need not be done for every key.
        if std::mem::replace(&mut self.checking, true) {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(80)).await;
                let Ok((request, work)) = this.update(cx, |r, cx| (r.request, r.check(cx))) else {
                    return;
                };
                let result = match work {
                    Ok(w) => w.await.map_err(|e| e.to_string()).flatten(),
                    Err(e) => Err(e),
                };
                let more = this.update(cx, |r, cx| {
                    if r.request != request {
                        return true;
                    }
                    (r.checked, r.checking) = (request, false);
                    match result {
                        Ok(l) => r.list = l,
                        Err(e) => r.error = Some(e),
                    }
                    cx.notify();
                    false
                });
                if !more.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    fn check(
        &self,
        cx: &App,
    ) -> Result<impl Future<Output = VfsResult<Result<Vec<Preview>, String>>> + use<>, String> {
        let spec = match &self.manual {
            Some(n) => Err(n.clone()),
            None => Ok(self.read_spec(cx)?),
        };
        let (vfs, entries, ci) = (self.vfs.clone(), self.entries.clone(), self.case_insensitive);
        let (known, ctx) = (self.data.clone(), self.work.ctx());
        Ok(blocking(move || {
            let names = match spec {
                Ok(s) => {
                    let mut items: Vec<_> = entries.iter().map(Item::new).collect();
                    if s.needs_data() {
                        use VfsErrorKind::*;
                        let lost =
                            |e: &uc_core::VfsError| matches!(e.kind, Connection | Auth | NoDevice);
                        for (i, e) in items.iter_mut().zip(&entries) {
                            ctx.check()?;
                            // Not for long: the window waits for it as well.
                            let old = known.lock().get(&e.path).cloned();
                            i.data = match old.map_or_else(|| Data::read(&*vfs, e), Ok) {
                                Ok(d) => {
                                    known.lock().insert(e.path.clone(), d.clone());
                                    d
                                }
                                // The others can be renamed nevertheless.
                                Err(e) if e.is_cancelled() || lost(&e) => return Err(e),
                                Err(_) => Data::default(),
                            };
                        }
                    }
                    s.names(&items)
                }
                Err(names) => Ok(names),
            };
            Ok(match names {
                Ok(n) => Ok(preview(&*vfs, &entries, n, ci)?),
                Err(e) => Err(e),
            })
        }))
    }

    /// The names on the screen are the ones that were asked for.
    fn is_current(&self) -> bool {
        self.checked == self.request && self.error.is_none() && !self.busy
    }

    /// Follow the files here.
    fn moved(&mut self, names: &HashMap<VfsPath, VfsPath>) {
        // Somebody may still write into the old one.
        self.data = Arc::default();
        for e in &mut self.entries {
            if let Some(to) = e.path.renamed(names) {
                *e = FileEntry::new(to, e.meta.clone());
            }
        }
    }

    fn move_row(&mut self, from: usize, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        if from == to || from >= self.entries.len() || to >= self.entries.len() {
            return;
        }
        let e = self.entries.remove(from);
        self.entries.insert(to, e);
        if let Some(m) = &mut self.manual {
            let n = m.remove(from);
            m.insert(to, n);
        }
        self.cursor = to;
        self.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        self.update(window, cx);
    }

    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_current() {
            return;
        }
        let steps = match plan(&self.list, self.case_insensitive) {
            Ok(s) if s.is_empty() => return info(t!("nothing-to-rename"), window, cx),
            Ok(s) => s,
            Err(e) => return notify_error(e, window, cx),
        };
        self.busy = true;
        cx.notify();
        let file = self.app.read(cx).dir.join("rename-history.json");
        let vfs = self.vfs.clone();
        let (entries, list) = (self.entries.clone(), self.list.clone());
        let work = blocking(move || {
            let other = exchanged(&*vfs, &entries, &list)?;
            if !other.is_empty() {
                return Ok(Err(other));
            }
            let mut h = History::open(file)?;
            Ok(Ok(h.run(&*vfs, &steps, &|| Ok(()))))
        });
        let renamed: HashMap<_, _> = self
            .list
            .iter()
            .filter(|p| p.status == Status::Ok)
            .filter_map(|p| Some((p.path.clone(), p.path.parent()?.join(&p.new))))
            .collect();
        let renamed = uc_mrt::final_names(&renamed);
        let (app, id) = (self.app.clone(), self.vfs.id());
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            // Also when this window has been closed meanwhile.
            if let Ok(Ok(Ok(()))) = &r {
                let names = renamed.clone();
                AsyncApp::update(cx, |cx| in_panels(&app, cx, id, names));
            }
            let _ = this.update_here(cx, |r_, window, cx| {
                r_.busy = false;
                match r {
                    Ok(Err(other)) => {
                        let mut text = t!("error-replaced");
                        for e in other {
                            text += &format!("\n{}", e.path);
                            // Once more is a consent.
                            if let Some(o) = r_.entries.iter_mut().find(|o| o.path == e.path) {
                                *o = e;
                            }
                        }
                        form::message(t!("cmd-multi-rename"), text, window, cx);
                    }
                    Ok(Ok(Ok(()))) => {
                        r_.manual = None;
                        info(t!("renamed-all"), window, cx);
                        r_.moved(&renamed);
                    }
                    Ok(Ok(Err(f))) => {
                        let mut text = f.error.to_string();
                        if f.stuck.is_empty() {
                            text += &format!("\n{}", t!("rename-rolled-back"));
                        } else {
                            text += &format!("\n{}", t!("rename-stuck"));
                            for s in &f.stuck {
                                text += &format!("\n{} → {}", s.from, s.to);
                            }
                        }
                        form::message(t!("cmd-multi-rename"), text, window, cx);
                    }
                    Err(e) => notify_error(e, window, cx),
                }
                r_.update(window, cx);
            });
        })
        .detach();
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let file = self.app.read(cx).dir.join("rename-history.json");
        let vfs = self.vfs.clone();
        let work = blocking(move || History::open(file)?.undo_last(&*vfs));
        let (app, id) = (self.app.clone(), self.vfs.id());
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            if let Ok(done) = &r {
                let names = done.moved.clone();
                AsyncApp::update(cx, |cx| in_panels(&app, cx, id, names));
            }
            let _ = this.update_here(cx, |r_, window, cx| {
                r_.busy = false;
                match r {
                    Ok(uc_mrt::Undone { failed, moved }) => {
                        r_.moved(&moved);
                        if failed.is_empty() {
                            info(t!("rename-undone"), window, cx);
                        } else {
                            let l: Vec<_> = failed
                                .iter()
                                .map(|(s, e)| format!("{} → {}: {e}", s.to, s.from))
                                .collect();
                            form::message(
                                t!("undo"),
                                format!("{}\n{}", t!("rename-stuck"), l.join("\n")),
                                window,
                                cx,
                            );
                        }
                    }
                    Err(e) if e.kind == uc_core::VfsErrorKind::NotFound => {
                        info(t!("nothing-to-undo"), window, cx)
                    }
                    Err(e) => notify_error(e, window, cx),
                }
                r_.update(window, cx);
            });
        })
        .detach();
    }

    /// The list of new names in a text editor, one per line.
    fn edit_names(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<_> = self.list.iter().map(|p| p.new.clone()).collect();
        let config = &self.app.read(cx).config;
        let (editor, terminal) = (config.editor.clone(), config.terminal.clone());
        let file = match temp_slot().map(|d| d.join("names.txt")) {
            Ok(f) => f,
            Err(e) => return notify_error(e, window, cx),
        };
        if let Err(e) = std::fs::write(&file, names.join("\n"))
            .and_then(|()| launch::edit(&file, &editor, &terminal))
        {
            return notify_error(e, window, cx);
        }
        let this = cx.entity();
        Form::new(t!("edit-names"))
            .field(form::note(t!("edit-names-help")))
            .button("ok", t!("edit-names-load"))
            .open(window, cx, move |_, _, window, cx| {
                let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
                let new: Vec<String> = text.lines().map(Into::into).collect();
                let wanted = names.len();
                if new.len() != wanted {
                    return Err(t!(
                        "edit-names-count",
                        wanted = wanted as i64,
                        found = new.len() as i64
                    ));
                }
                this.update(cx, |r, cx| {
                    r.manual = Some(new);
                    r.update(window, cx);
                });
                Ok(())
            });
    }

    fn set_spec(&mut self, s: Spec, window: &mut Window, cx: &mut Context<Self>) {
        let c = s.counter;
        let values = [
            (&self.name, s.name.clone()),
            (&self.ext, s.ext.clone()),
            (&self.search, s.search.clone()),
            (&self.replace, s.replace.clone()),
            (&self.start, c.start.to_string()),
            (&self.step, c.step.to_string()),
            (&self.digits, c.digits.to_string()),
        ];
        for (i, v) in values {
            i.update(cx, |i, cx| i.set_value(v, window, cx));
        }
        self.spec = s;
        self.manual = None;
        self.update(window, cx);
    }

    fn store_presets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.stored.save(&mut self.presets) {
            notify_error(e, window, cx);
        }
    }

    fn rows(
        &mut self,
        r: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let c = colors(cx);
        r.filter_map(|i| {
            let p = self.list.get(i)?;
            let (status, color) = match &p.status {
                Status::Ok => (String::new(), c.exec),
                Status::Unchanged => (t!("rename-unchanged"), c.dim),
                Status::Duplicate => (t!("rename-duplicate"), c.error),
                Status::Exists => (t!("rename-exists"), c.error),
                Status::Invalid(why) => (format!("{}: {why}", t!("rename-invalid")), c.error),
            };
            let old = p.old.clone();
            let (size, date) = self.entries.get(i).map_or_else(Default::default, |e| {
                let size = match e.meta.is_dir() {
                    true => t!("dir-mark"),
                    false => size_text(e.meta.size, "", px(90.), false, window),
                };
                (size, e.meta.modified.map(format::date_time).unwrap_or_default())
            });
            Some(
                h_flex()
                    .id(("file", i))
                    .w_full()
                    .h(px(20.))
                    .px_2()
                    .gap_2()
                    .when(i % 2 == 1, |d| d.bg(c.stripe))
                    .when(i == self.cursor, |d| d.bg(c.cursor))
                    .child(div().flex_1().min_w_0().truncate().child(p.old.clone()))
                    .child(
                        div().flex_1().min_w_0().truncate().text_color(color).child(p.new.clone()),
                    )
                    .child(div().w(px(90.)).flex_none().text_right().child(size))
                    .child(div().w(date_width()).text_right().text_color(c.dim).child(date))
                    .child(div().w(px(170.)).truncate().text_color(color).child(status))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |r, _, window, cx| {
                            r.cursor = i;
                            r.focus.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    .on_drag(DragRow(i), move |_, _, _, cx| {
                        let l = old.clone();
                        cx.new(|_| DragView(l))
                    })
                    .on_drop(
                        cx.listener(move |r, d: &DragRow, window, cx| {
                            r.move_row(d.0, i, window, cx)
                        }),
                    )
                    .into_any_element(),
            )
        })
        .collect()
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (k, shift) = (&e.keystroke.key, e.keystroke.modifiers.shift);
        let in_list = self.focus.is_focused(window);
        let to = match k.as_str() {
            "escape" => return window.remove_window(),
            "down" if in_list => (self.cursor + 1).min(self.entries.len() - 1),
            "up" if in_list => self.cursor.saturating_sub(1),
            _ => return,
        };
        if shift {
            return self.move_row(self.cursor, to, window, cx);
        }
        self.cursor = to;
        self.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn flag(
        &self,
        id: &'static str,
        label: String,
        on: bool,
        cx: &mut Context<Self>,
        set: fn(&mut Spec, bool),
    ) -> Checkbox {
        Checkbox::new(id).label(label).checked(on).on_click(cx.listener(
            move |r, on: &bool, window, cx| {
                set(&mut r.spec, *on);
                r.manual = None;
                r.update(window, cx);
            },
        ))
    }
}

/// Controls that belong together, in a box with a heading.
fn group(title: String, c: &Colors) -> Div {
    v_flex()
        .gap_1p5()
        .p_2()
        .border_1()
        .border_color(c.border)
        .rounded(px(3.))
        .child(div().text_xs().text_color(c.dim).child(title))
}

impl Renamer {
    /// Buttons that put a placeholder where the caret is.
    fn placeholders(
        &self,
        id: &'static str,
        list: &[&'static str],
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex().gap_1().flex_wrap().children(list.iter().map(|p| {
            let (p, input) = (*p, input.clone());
            Button::new(SharedString::from(format!("{id}{p}")))
                .xsmall()
                .outline()
                .label(p)
                .tooltip(meaning(p))
                .on_click(cx.listener(move |r, _, window, cx| {
                    input.update(cx, |i, cx| {
                        i.insert(p, window, cx);
                        i.focus(window, cx);
                    });
                    r.manual = None;
                    r.update(window, cx);
                }))
        }))
    }

    /// Placeholders with what is inside of the files.
    fn data_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (this, input) = (cx.entity(), self.name.clone());
        Button::new("data")
            .xsmall()
            .outline()
            .label("[=…]")
            .tooltip(t!("place-data"))
            .dropdown_menu(move |mut menu, _, _| {
                for (name, field) in Field::ALL {
                    let (this, input) = (this.clone(), input.clone());
                    let item = PopupMenuItem::new(about(field));
                    menu = menu.item(item.on_click(move |_, window, cx| {
                        input.update(cx, |i, cx| {
                            i.insert(format!("[={name}]"), window, cx);
                            i.focus(window, cx);
                        });
                        this.update(cx, |r, cx| {
                            r.manual = None;
                            r.update(window, cx);
                        });
                    }));
                }
                menu
            })
    }

    fn save_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let spec = match self.read_spec(cx) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(e);
                return cx.notify();
            }
        };
        let (this, names) = (cx.entity(), self.presets.items.keys().cloned().collect());
        Form::new(t!("preset-save"))
            .field(form::combo("preset", t!("preset-name"), self.preset.clone(), names))
            .button("save-preset", t!("save"))
            .open(window, cx, move |_, v, window, cx| {
                let name = v.text("preset").trim().to_string();
                if name.is_empty() {
                    return Err(t!("preset-name-missing"));
                }
                this.update(cx, |r, cx| {
                    r.presets.items.insert(name.clone(), spec.clone());
                    r.preset = name;
                    r.store_presets(window, cx);
                    cx.notify();
                });
                Ok(())
            });
    }

    fn preset_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (this, names) = (cx.entity(), self.presets.items.keys().cloned().collect::<Vec<_>>());
        let (now, label) = match self.preset.is_empty() {
            true => (String::new(), t!("presets")),
            false => (self.preset.clone(), self.preset.clone()),
        };
        Button::new("presets").small().outline().label(label).dropdown_caret(true).dropdown_menu(
            move |mut menu, _, _| {
                type Do = Box<dyn Fn(&mut Renamer, &mut Window, &mut Context<Renamer>)>;
                let entry = |label: String, run: Do| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .on_click(move |_, w, cx| this.update(cx, |r, cx| run(r, w, cx)))
                };
                for n in &names {
                    let name = n.clone();
                    let load = entry(
                        n.clone(),
                        Box::new(move |r, w, cx| {
                            if let Some(s) = r.presets.items.get(&name).cloned() {
                                r.preset = name.clone();
                                r.set_spec(s, w, cx);
                            }
                        }),
                    );
                    menu = menu.item(load.checked(*n == now));
                }
                if !names.is_empty() {
                    menu = menu.separator();
                }
                let save = Box::new(|r: &mut Renamer, w: &mut Window, cx: &mut Context<_>| {
                    r.save_dialog(w, cx)
                });
                menu = menu.item(entry(t!("preset-save"), save));
                if !now.is_empty() {
                    let name = now.clone();
                    let delete = Box::new(
                        move |r: &mut Renamer, w: &mut Window, cx: &mut Context<Renamer>| {
                            r.presets.items.remove(&name);
                            r.preset.clear();
                            r.store_presets(w, cx);
                            cx.notify();
                        },
                    );
                    menu = menu.item(entry(t!("preset-delete", name = now.clone()), delete));
                }
                menu.scrollable(true)
            },
        )
    }
}

fn about(f: Field) -> String {
    match f {
        Field::Taken => t!("place-taken"),
        Field::Camera => t!("place-camera"),
        Field::Width => t!("place-width"),
        Field::Height => t!("place-height"),
        Field::Artist => t!("place-artist"),
        Field::Title => t!("place-title"),
        Field::Album => t!("place-album"),
        Field::Track => t!("place-track"),
        Field::Year => t!("place-year"),
    }
}

fn meaning(placeholder: &str) -> String {
    match placeholder {
        "[N]" => t!("place-name"),
        "[N1-3]" => t!("place-name-part"),
        "[E]" => t!("place-ext"),
        "[C]" => t!("place-counter"),
        "[P]" => t!("place-parent"),
        "[Y][M][D]" => t!("place-date"),
        _ => t!("place-time"),
    }
}

impl Render for Renamer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let input = |id: &'static str, i: &Entity<InputState>| Input::new(i).id(id).small();
        let field = |s: String, i: Input| {
            h_flex().gap_2().child(div().w(px(84.)).flex_none().text_sm().child(s)).child(i)
        };
        let small = |s: String, i: Input| {
            v_flex().flex_1().min_w_0().child(div().text_xs().text_color(c.dim).child(s)).child(i)
        };
        let s = &self.spec;
        let flags = [
            self.flag("regex", t!("regex"), s.regex, cx, |s, on| s.regex = on),
            self.flag("case", t!("case-sensitive"), s.case_sensitive, cx, |s, on| {
                s.case_sensitive = on
            }),
            self.flag("first", t!("rename-first-only"), s.first_only, cx, |s, on| {
                s.first_only = on
            }),
            self.flag("in-ext", t!("rename-in-ext"), s.in_ext, cx, |s, on| s.in_ext = on),
        ];
        let cases = [
            t!("case-unchanged"),
            t!("case-lower"),
            t!("case-upper"),
            t!("case-first"),
            t!("case-words"),
        ];
        let this = cx.entity();
        let at = CASES.iter().position(|c| *c == self.spec.case).unwrap_or(0);
        let letters = dropdown("letters", cases.to_vec(), at, move |n, window, cx| {
            this.update(cx, |r, cx| {
                r.spec.case = CASES[n];
                r.manual = None;
                r.update(window, cx);
            })
        });
        let errors = self.list.iter().filter(|p| p.status.is_error()).count();
        let changes = self.list.iter().filter(|p| p.status == Status::Ok).count();
        let ready = errors == 0 && changes > 0 && self.is_current();
        v_flex()
            .id("rename")
            .size_full()
            .p_2()
            .gap_2()
            .bg(c.bar)
            .text_color(c.text)
            .on_key_down(cx.listener(|r, e, window, cx| r.key(e, window, cx)))
            .child(
                h_flex()
                    .gap_2()
                    .items_stretch()
                    .child(
                        group(t!("rename-name-mask"), &c)
                            .flex_1()
                            .min_w_0()
                            .child(input("name", &self.name))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .flex_wrap()
                                    .child(self.placeholders("n", &IN_NAME, &self.name, cx))
                                    .child(self.data_menu(cx)),
                            ),
                    )
                    .child(
                        group(t!("rename-ext-mask"), &c)
                            .w(px(120.))
                            .child(input("ext", &self.ext))
                            .child(self.placeholders("e", &["[E]", "[C]"], &self.ext, cx)),
                    )
                    .child(
                        group(t!("rename-search-replace"), &c)
                            .w(px(300.))
                            .child(field(t!("rename-search"), input("search", &self.search)))
                            .child(field(t!("rename-replace"), input("replace", &self.replace)))
                            .child(
                                h_flex().gap_x_3().gap_y_1().flex_wrap().text_sm().children(flags),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(220.))
                            .gap_2()
                            .child(group(t!("rename-case"), &c).child(letters))
                            .child(
                                group(t!("rename-counter"), &c).flex_1().child(
                                    h_flex()
                                        .gap_1()
                                        .child(small(
                                            t!("rename-start-at"),
                                            input("start", &self.start),
                                        ))
                                        .child(small(t!("rename-step"), input("step", &self.step)))
                                        .child(small(
                                            t!("rename-digits"),
                                            input("digits", &self.digits),
                                        )),
                                ),
                            ),
                    ),
            )
            .when_some(self.error.clone(), |d, e| {
                d.child(div().id("rename-error").text_color(c.error).child(e))
            })
            .child(
                h_flex()
                    .px_2()
                    .gap_2()
                    .text_sm()
                    .text_color(c.dim)
                    .child(div().flex_1().child(t!("rename-old")))
                    .child(div().flex_1().child(t!("rename-new")))
                    .child(div().w(px(90.)).text_right().child(t!("column-size")))
                    .child(div().w(date_width()).text_right().child(t!("column-date")))
                    .child(div().w(px(170.)).child(t!("rename-note"))),
            )
            .child(
                div()
                    .id("list")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .bg(c.panel)
                    .border_1()
                    .border_color(c.border)
                    .track_focus(&self.focus)
                    .child(
                        uniform_list(
                            "files",
                            self.list.len(),
                            cx.processor(|r, range, w, cx| r.rows(range, w, cx)),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("rename")
                            .small()
                            .primary()
                            .label(t!("rename-start"))
                            .disabled(!ready)
                            .on_click(cx.listener(|r, _, w, cx| r.rename(w, cx))),
                    )
                    .child(
                        Button::new("undo")
                            .small()
                            .label(t!("undo"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|r, _, w, cx| r.undo(w, cx))),
                    )
                    .child(self.preset_menu(cx))
                    .child(
                        Button::new("edit-names")
                            .small()
                            .label(t!("edit-names"))
                            // Names in another order would go to other files.
                            .disabled(!self.is_current())
                            .on_click(cx.listener(|r, _, w, cx| r.edit_names(w, cx))),
                    )
                    .child(div().flex_1())
                    .child(t!("rename-status", changes = changes as i64, errors = errors as i64)),
            )
    }
}
