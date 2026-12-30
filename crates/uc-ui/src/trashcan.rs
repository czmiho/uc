//! What was deleted, and the way back.

use crate::{
    Commander,
    commander::in_main,
    form::{self, Form},
    prelude::*,
    tool_window,
    widgets::date_width,
};
use std::{collections::HashSet, ffi::OsString, ops::Range, sync::Arc};
use uc_core::{
    VfsError, VfsResult,
    format::{date_time, human_size},
    text::fold,
};
use uc_io::trashcan::{Trashcan, Trashed};

pub fn open(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    if cfg!(target_os = "macos") {
        // Nobody else may look into it.
        let r = std::env::home_dir()
            .map_or(Ok(()), |h| uc_io::launch::open(&h.join(".Trash")).map_err(VfsError::from));
        if let Err(e) = r {
            notify_error(e, window, cx);
        }
        return;
    }
    let (app, can) = (cx.entity(), a.trashcan.clone());
    tool_window(&t!("cmd-trash-can"), 860., 520., cx, move |window, cx| {
        cx.new(|cx| View::new(app, can, window, cx))
    });
}

struct View {
    app: Entity<Commander>,
    can: Arc<dyn Trashcan>,
    filter: Entity<InputState>,
    all: Vec<Trashed>,
    /// Indexes of those that the filter lets through.
    shown: Vec<usize>,
    marked: HashSet<OsString>,
    /// Where a range starts, and the row that the keys move from.
    anchor: usize,
    at: usize,
    busy: bool,
    error: Option<String>,
    scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

impl View {
    fn new(
        app: Entity<Commander>,
        can: Arc<dyn Trashcan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("filter")));
        filter.read(cx).focus_handle(cx).focus(window, cx);
        let subs = vec![cx.listen(&filter, window, |v, _, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::Change) {
                v.sift(cx);
            }
        })];
        let mut v = Self {
            app,
            can,
            filter,
            all: Vec::new(),
            shown: Vec::new(),
            marked: HashSet::new(),
            anchor: 0,
            at: 0,
            busy: false,
            error: None,
            scroll: UniformListScrollHandle::new(),
            _subs: subs,
        };
        v.act(Vec::new(), |_, _| Ok(()), window, cx);
        v
    }

    fn sift(&mut self, cx: &mut Context<Self>) {
        let wanted = fold(&self.filter.read(cx).value());
        self.shown = (0..self.all.len())
            .filter(|i| {
                let t = &self.all[*i];
                fold(&t.from.join(&t.name).to_string_lossy()).contains(&wanted)
            })
            .collect();
        // Nothing may happen to what is not seen.
        let seen: HashSet<_> = self.shown.iter().map(|i| &self.all[*i].id).collect();
        self.marked.retain(|id| seen.contains(id));
        self.at = self.at.min(self.shown.len().saturating_sub(1));
        self.anchor = self.at;
        cx.notify();
    }

    fn chosen(&self) -> Vec<Trashed> {
        let all = self.shown.iter().map(|i| &self.all[*i]);
        all.filter(|t| self.marked.contains(&t.id)).cloned().collect()
    }

    fn go(&mut self, to: usize, m: Modifiers, cx: &mut Context<Self>) {
        let Some(id) = self.shown.get(to).map(|i| self.all[*i].id.clone()) else { return };
        if m.shift {
            let r = self.anchor.min(to)..=self.anchor.max(to);
            self.marked = self.shown[r].iter().map(|i| self.all[*i].id.clone()).collect();
        } else if m.secondary(cx) {
            if !self.marked.remove(&id) {
                self.marked.insert(id);
            }
            self.anchor = to;
        } else {
            self.marked = HashSet::from([id]);
            self.anchor = to;
        }
        self.at = to;
        self.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// One after another, so that a problem with one does not stop the others.
    fn act(
        &mut self,
        items: Vec<Trashed>,
        f: impl Fn(&dyn Trashcan, &Trashed) -> VfsResult<()> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        (self.error, self.marked) = (None, HashSet::new());
        let (can, changed) = (self.can.clone(), !items.is_empty());
        let work = blocking(move || {
            let bad: Vec<_> = items.iter().filter_map(|t| f(&*can, t).err()).collect();
            Ok((bad, can.list()))
        });
        cx.spawn_in(window, async move |this, cx| {
            let r: VfsResult<(Vec<VfsError>, VfsResult<Vec<Trashed>>)> = work.await;
            let _ = this.update_here(cx, |v, _, cx| {
                v.busy = false;
                let (bad, list) = r.unwrap_or_else(|e| (Vec::new(), Err(e)));
                let mut texts: Vec<_> = bad.into_iter().map(|e| e.to_string()).collect();
                match list {
                    Ok(l) => v.all = l,
                    Err(e) => texts.push(e.to_string()),
                }
                let more = texts.len().saturating_sub(3);
                texts.truncate(3);
                if more > 0 {
                    texts.push(t!("trash-more-errors", count = more as i64));
                }
                v.error = (!texts.is_empty()).then(|| texts.join("\n"));
                v.sift(cx);
                if changed {
                    in_main(&v.app, cx, |a, w, cx| a.refresh_all(w, cx));
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.chosen();
        if !items.is_empty() {
            self.act(items, |c, t| c.restore(t), window, cx);
        }
    }

    fn purge(&mut self, everything: bool, window: &mut Window, cx: &mut Context<Self>) {
        let items = if everything { self.all.clone() } else { self.chosen() };
        let what = match &items[..] {
            [] => return,
            [one] => one.name.clone(),
            _ => t!("trash-items", count = items.len() as i64),
        };
        let this = cx.entity();
        Form::new(t!("cmd-delete-permanent"))
            .field(form::note(t!("delete-forever", what = what)))
            .danger("ok", t!("delete"))
            .open(window, cx, move |_, _, window, cx| {
                let items = items.clone();
                this.update(cx, |v, cx| v.act(items, |c, t| c.purge(t), window, cx));
                Ok(())
            });
    }

    fn rows(&self, r: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = colors(cx);
        r.filter_map(|n| {
            let t = &self.all[*self.shown.get(n)?];
            let on = self.marked.contains(&t.id);
            let dim = if on { c.cursor_text } else { c.dim };
            let icon = if t.size.is_some() { IconName::File } else { IconName::Folder };
            let cell = |w: Pixels, s: String| div().w(w).flex_none().text_right().child(s);
            let row = h_flex()
                .id(("trashed", n))
                .role(Role::ListItem)
                .aria_label(t.name.clone())
                .test_support()
                .w_full()
                .h(px(24.))
                .px_2()
                .gap_2()
                .when(on, |d| d.bg(c.cursor).text_color(c.cursor_text))
                .child(Icon::from(icon).size(px(14.)))
                .child(div().flex_1().min_w_0().truncate().child(t.name.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(dim)
                        .child(t.from.display().to_string()),
                )
                .child(cell(px(90.), t.size.map(human_size).unwrap_or_default()))
                .child(cell(date_width(), t.deleted.map(date_time).unwrap_or_default()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, e: &MouseDownEvent, _, cx| v.go(n, e.modifiers, cx)),
                );
            Some(row.into_any_element())
        })
        .collect()
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (k, m) = (&e.keystroke.key[..], e.keystroke.modifiers);
        match k {
            "escape" => return window.remove_window(),
            "down" => self.go(if self.marked.is_empty() { self.at } else { self.at + 1 }, m, cx),
            "up" => self.go(self.at.saturating_sub(1), m, cx),
            "f8" => self.purge(false, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let has = !self.marked.is_empty() && !self.busy;
        let empty = self.shown.is_empty() && !self.busy;
        v_flex()
            .id("trash-can")
            .size_full()
            .p_2()
            .gap_2()
            .bg(c.bar)
            .text_color(c.text)
            .capture_key_down(cx.listener(|v, e, w, cx| v.key(e, w, cx)))
            .child(Input::new(&self.filter).id("filter").small())
            .when_some(self.error.clone(), |d, e| {
                d.child(
                    div()
                        .id("trash-error")
                        .role(Role::Status)
                        .aria_label(e.clone())
                        .test_support()
                        .text_color(c.error)
                        .child(e),
                )
            })
            .child(
                h_flex()
                    .px_2()
                    .gap_2()
                    .text_sm()
                    .text_color(c.dim)
                    .child(div().w(px(14.)))
                    .child(div().flex_1().child(t!("column-name")))
                    .child(div().flex_1().child(t!("trash-from")))
                    .child(div().w(px(90.)).text_right().child(t!("column-size")))
                    .child(div().w(date_width()).text_right().child(t!("trash-when"))),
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
                    .when(empty, |d| {
                        d.child(div().p_4().text_color(c.dim).child(t!("trash-empty")))
                    })
                    .child(
                        uniform_list(
                            "items",
                            self.shown.len(),
                            cx.processor(|v, r, _, cx| v.rows(r, cx)),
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
                        Button::new("restore")
                            .small()
                            .primary()
                            .label(t!("trash-restore"))
                            .disabled(!has)
                            .on_click(cx.listener(|v, _, w, cx| v.restore(w, cx))),
                    )
                    .child(
                        Button::new("purge")
                            .small()
                            .label(t!("cmd-delete-permanent"))
                            .disabled(!has)
                            .on_click(cx.listener(|v, _, w, cx| v.purge(false, w, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("purge-all")
                            .small()
                            .label(t!("trash-purge-all"))
                            .disabled(self.all.is_empty() || self.busy)
                            .on_click(cx.listener(|v, _, w, cx| v.purge(true, w, cx))),
                    ),
            )
    }
}
