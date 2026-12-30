//! Drawing of the main window and mouse handling.

use crate::{
    commander::{Commander, Goto, RightDrag, command_name},
    dialogs,
    menus::{TOOLS, command_icon},
    prelude::*,
};
use std::{ops::Range, path::PathBuf, time::Duration};
use uc_core::{
    FileEntry, FileKind, VfsPath, format,
    keymap::{Chord, Command},
    panel::{Panel, Row, SortKey},
};

pub const ROW: Pixels = px(20.);
pub const MENU_BAR: Pixels = px(24.);
pub const TOOL_BAR: Pixels = px(32.);
/// The lines with the volumes, tabs and the path.
pub const LINE: Pixels = px(24.);
const EXT: Pixels = px(64.);
const SIZE: Pixels = px(104.);
const ATTR: Pixels = px(88.);
/// Holding the right button this long opens the context menu.
const HOLD: Duration = Duration::from_millis(500);

/// Files being dragged to the other panel or to another program.
pub struct DraggedFiles {
    pub side: usize,
    pub label: String,
    /// The one under the mouse when it is not among the marked ones.
    pub single: Option<VfsPath>,
}

impl DraggedFiles {
    fn items(&self, p: &Panel) -> Vec<FileEntry> {
        match &self.single {
            Some(one) => p.visible().filter(|e| e.path == *one).cloned().collect(),
            None => p.targets(),
        }
    }

    /// Of the file that the mouse has taken.
    #[cfg(windows)]
    fn show_picture(&self, a: &Commander) {
        use uc_io::icons::{Icons, show_while_dragging};
        let p = a.panel(self.side);
        let e = match &self.single {
            Some(one) => p.visible().find(|e| e.path == *one),
            None => p.current(),
        };
        if let Some(e) = e {
            let local = a.place(self.side).0.local_path(&e.path);
            show_while_dragging(&Icons::load(false).kind(e, local.as_deref()));
        }
    }

    /// For other programs, which take only files that are on a disk. The other
    /// value tells directories.
    pub fn local(&self, a: &Commander) -> Option<Vec<(PathBuf, bool)>> {
        let vfs = a.place(self.side).0;
        let one = |e: FileEntry| Some((vfs.local_path(&e.path)?, e.meta.kind.is_dir_like()));
        let all: Option<Vec<_>> = self.items(a.panel(self.side)).into_iter().map(one).collect();
        all.filter(|l| !l.is_empty())
    }
}

/// The directory that something dropped on a row goes to.
fn drop_target(p: &Panel, row: usize) -> Option<VfsPath> {
    match p.row(row)? {
        Row::Parent => p.path.parent(),
        Row::Entry(e) => e.meta.kind.is_dir_like().then(|| e.path.clone()),
    }
}

struct DragLabel(String);
impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(c.active)
            .text_color(c.active_text)
            .child(self.0.clone())
    }
}

pub fn attributes(e: &FileEntry) -> String {
    match e.meta.mode {
        Some(m) => format::permissions(kind_char(e.meta.kind), m),
        None => {
            let on = |b, c| if b { c } else { '-' };
            let dir = on(e.meta.kind.is_dir_like(), 'd');
            let Some(a) = e.meta.attributes else {
                return [dir, on(e.meta.readonly, 'r'), on(e.meta.hidden, 'h')].iter().collect();
            };
            // As Total Commander writes them, and what else NTFS knows.
            let mut out = String::from(dir);
            out.extend(
                [(1, 'r'), (32, 'a'), (2, 'h'), (4, 's')].map(|(bit, c)| on(a & bit != 0, c)),
            );
            out.extend([(0x800, 'c'), (0x4000, 'e')].iter().filter(|x| a & x.0 != 0).map(|x| x.1));
            out
        }
    }
}

fn kind_char(k: FileKind) -> char {
    match k {
        FileKind::Dir => 'd',
        FileKind::Symlink { .. } => 'l',
        FileKind::Fifo => 'p',
        FileKind::Socket => 's',
        FileKind::BlockDevice => 'b',
        FileKind::CharDevice => 'c',
        _ => '-',
    }
}

impl Commander {
    // --- mouse ----------------------------------------------------------------

    fn row_down(
        &mut self,
        side: usize,
        i: usize,
        e: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sides[side].rename.is_some() {
            return;
        }
        let left = self.marks_with_left();
        let s = &mut self.sides[side];
        s.quick.clear();
        let p = s.tabs.current_mut();
        p.set_cursor(i);
        if e.modifiers.shift {
            p.select_range(s.anchor, i, true);
        } else if e.modifiers.secondary(cx) {
            p.toggle_row(i);
            s.anchor = i;
        } else {
            s.anchor = i;
            // All marked files may be about to be dragged.
            let marked = matches!(p.row(i), Some(Row::Entry(e)) if p.is_selected(e));
            if left && e.click_count == 1 && !marked {
                p.clear_selection();
            }
        }
        self.focus_side(side, window, cx);
        if e.click_count == 2 {
            self.open_current(false, window, cx);
        }
    }

    /// The button is up again and nothing was dragged.
    fn row_click(&mut self, side: usize, e: &ClickEvent, cx: &mut Context<Self>) {
        let m = e.modifiers();
        if self.marks_with_left()
            && !m.shift
            && !m.secondary(cx)
            && self.sides[side].rename.is_none()
        {
            self.panel_mut(side).clear_selection();
            cx.notify();
        }
    }

    fn row_right_down(
        &mut self,
        side: usize,
        i: usize,
        e: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.panel_mut(side).set_cursor(i);
        self.focus_side(side, window, cx);
        let at = e.position;
        if self.marks_with_left() {
            return self.context_menu(false, at, window, cx);
        }
        let p = self.panel_mut(side);
        let on = matches!(p.row(i), Some(Row::Entry(e)) if !p.is_selected(e));
        p.set_selected_row(i, on);
        self.right = Some(RightDrag { side, from: i, on, moved: false });
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD).await;
            let _ = this.update_here(cx, |this, window, cx| {
                if this.right.as_ref().is_some_and(|r| r.side == side && r.from == i && !r.moved) {
                    this.right = None;
                    // It was a menu, not a selection.
                    this.panel_mut(side).set_selected_row(i, !on);
                    this.context_menu(false, at, window, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn row_hover(&mut self, side: usize, i: usize, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        if e.pressed_button != Some(MouseButton::Right) {
            return;
        }
        if let Some(r) = &mut self.right
            && r.side == side
            && (r.moved || r.from != i)
        {
            r.moved = true;
            let (from, on) = (r.from, r.on);
            let p = self.panel_mut(side);
            p.select_range(from, i, on);
            p.set_cursor(i);
            cx.notify();
        }
    }

    // --- one side -------------------------------------------------------------

    /// Esc in the name or path being edited: keep the old one.
    fn leave_editor(
        &self,
        side: usize,
        cx: &mut Context<Self>,
    ) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + use<> {
        let this = cx.weak_entity();
        move |e, w, cx| {
            if e.keystroke.key == "escape" {
                cx.stop_propagation();
                let _ = this.update(cx, |a, cx| {
                    a.sides[side].rename = None;
                    a.sides[side].path_edit = None;
                    a.focus_side(side, w, cx);
                });
            }
        }
    }

    /// The colours of the settings come before the usual ones.
    fn color_of(&self, e: &FileEntry, c: &Colors) -> Hsla {
        let own = || {
            let name = e.name.to_string_lossy();
            self.type_colors.iter().find(|(m, _)| m.matches(&name)).map(|(_, c)| *c)
        };
        let own =
            if e.meta.kind.is_dir_like() || self.type_colors.is_empty() { None } else { own() };
        match own {
            Some(o) if e.meta.hidden => o.opacity(0.6),
            Some(o) => o,
            None => c.of_entry(e),
        }
    }

    /// The font of the file lists.
    fn list_font<E: Styled>(&self, e: E) -> E {
        let v = &self.config.view;
        let e = e.text_size(px(v.font_size as f32));
        if v.font.is_empty() { e } else { e.font_family(v.font.clone()) }
    }

    fn rows(
        &mut self,
        side: usize,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        range.filter_map(|i| Some(self.row(side, i, cx)?.into_any_element())).collect()
    }

    fn row(&self, side: usize, i: usize, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let c = colors(cx);
        let s = &self.sides[side];
        let p = s.tabs.current();
        let active = self.active == side;
        let parent = Icon::from(IconName::CornerLeftUp).size(self.scaled(px(14.))).flex_none();
        let (name, ext, size, date, attr, color, icon, selected, edited);
        match p.row(i)? {
            Row::Parent => {
                (name, ext, size) = ("..".to_string(), String::new(), String::new());
                (date, attr, color) = (String::new(), String::new(), c.text);
                (icon, selected, edited) = (parent.into_any_element(), false, None);
            }
            Row::Entry(e) => {
                (name, ext) =
                    if p.brief { (e.display_name(), String::new()) } else { e.split_name() };
                size = match p.size_of(e) {
                    Some(n) if p.is_partial(e) => format!("≥ {}", format::file_size(n)),
                    Some(n) => format::file_size(n),
                    None if e.meta.kind.is_dir_like() => t!("dir-mark"),
                    None => String::new(),
                };
                date = e.meta.modified.map(format::date_time).unwrap_or_default();
                attr = attributes(e);
                selected = p.is_selected(e);
                color = if selected { c.selected } else { self.color_of(e, &c) };
                icon = self.file_icon(&p.vfs, e, cx);
                edited =
                    s.rename.as_ref().filter(|(path, _)| *path == e.path).map(|(_, i)| i.clone());
            }
        }
        let cursor = i == p.cursor();
        let single = p.row(i).and_then(|r| match r {
            Row::Entry(e) if !p.is_selected(e) => Some(e.path.clone()),
            _ => None,
        });
        let drag_label = match single {
            Some(_) => name.clone(),
            None => t!("files", count = p.selected_count() as i64),
        };
        let into = drop_target(p, i).filter(|_| i != 0 || !p.vfs.capabilities().virtual_list);
        let cell = |w: Pixels, right: bool, text: String| {
            div()
                .w(self.scaled(w))
                .flex_none()
                .px_1()
                .truncate()
                .when(right, |d| d.text_right())
                .child(text)
        };
        let dim = if selected { c.selected } else { c.dim };
        let this = cx.weak_entity();
        Some(
            h_flex()
                .id(("row", i))
                .h(s.row())
                .w_full()
                .px_1()
                .border_1()
                .border_color(if cursor && !active { c.border } else { transparent_black() })
                .when(i % 2 == 1, |d| d.bg(c.stripe))
                .when(cursor && active, |d| d.bg(c.cursor))
                .text_color(if cursor && active && !selected { c.cursor_text } else { color })
                .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                .child(icon)
                .child(match edited {
                    Some(input) => div()
                        .flex_1()
                        .on_key_down(self.leave_editor(side, cx))
                        .child(Input::new(&input).xsmall().appearance(false)),
                    None => div().flex_1().min_w_0().px_1().truncate().child(name),
                })
                .when(!p.brief, |d| {
                    d.child(cell(EXT, false, ext))
                        .child(cell(SIZE, true, size))
                        .when(s.room >= 1, |d| {
                            d.child(cell(date_width(), true, date).text_color(dim))
                        })
                        .when(s.room >= 2, |d| d.child(cell(ATTR, true, attr).text_color(dim)))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |a, e: &MouseDownEvent, w, cx| a.row_down(side, i, e, w, cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |a, e: &MouseDownEvent, w, cx| {
                        a.row_right_down(side, i, e, w, cx)
                    }),
                )
                .on_mouse_move(
                    cx.listener(move |a, e: &MouseMoveEvent, _, cx| a.row_hover(side, i, e, cx)),
                )
                .on_drag(DraggedFiles { side, label: drag_label, single }, |d, _, _, cx| {
                    let l = d.label.clone();
                    cx.new(|_| DragLabel(l))
                })
                .external_drag_payload(move |d: &DraggedFiles, _, cx| {
                    let files = this.read_with(cx, |a, _| d.local(a)).ok()??;
                    #[cfg(windows)]
                    let _ = this.read_with(cx, |a, _| d.show_picture(a));
                    Some(ExternalDragPayload::Files(FileDragPaths::new(files)))
                })
                .on_click(cx.listener(move |a, e, _, cx| a.row_click(side, e, cx)))
                .when_some(into, |d, to| {
                    let into = to.clone();
                    d.drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(c.active))
                        .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(c.active))
                        .on_drop(cx.listener(move |a, d: &DraggedFiles, w, cx| {
                            let mut items = d.items(a.panel(d.side));
                            // Let go where it was taken.
                            items.retain(|e| d.side != side || e.path != into);
                            let to = (a.place(side).0, into.clone());
                            dialogs::transfer_to(a, d.side, items, to, false, w, cx);
                        }))
                        .on_drop(cx.listener(move |a, d: &ExternalPaths, w, cx| {
                            let place = (a.place(side).0, to.clone());
                            dialogs::drop_files(a, place, d.paths().to_vec(), w, cx);
                        }))
                }),
        )
    }

    /// Only names, from top to bottom and then to the right.
    fn brief(&self, side: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let s = &self.sides[side];
        let ((rows, columns), n) = (s.grid(), s.tabs.current().len());
        let first = s.first_column.min(n.div_ceil(rows).saturating_sub(columns));
        let width = relative(1. / columns as f32);
        let this = cx.weak_entity();
        h_flex()
            .id("brief")
            .size_full()
            .items_start()
            .children((first..first + columns).map(|k| {
                let range = k * rows..((k + 1) * rows).min(n);
                v_flex()
                    .w(width)
                    .h_full()
                    .min_w_0()
                    .overflow_hidden()
                    .children(range.filter_map(|i| self.row(side, i, cx)).collect::<Vec<_>>())
            }))
            .on_scroll(cx.listener(move |a, e: &ScrollEvent, _, cx| {
                let s = &mut a.sides[side];
                let row = s.row();
                s.wheel += e.delta.pixel_delta(row).y;
                let steps = (s.wheel / (row * 3.)) as isize;
                s.wheel -= row * 3. * steps as f32;
                let (rows, columns) = s.grid();
                let last = s.tabs.current().len().div_ceil(rows).saturating_sub(columns);
                s.first_column = s.first_column.min(last).saturating_add_signed(-steps).min(last);
                cx.notify();
            }))
            .child(
                canvas(
                    move |b, _, cx| {
                        let _ = this.update(cx, |a, cx| {
                            let s = &mut a.sides[side];
                            if s.area != b.size {
                                s.area = b.size;
                                s.show_cursor();
                                cx.notify();
                            }
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
    }

    fn header(&self, side: usize, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let (sort, room) = (self.panel(side).sort, self.sides[side].room);
        let col = |key: SortKey, id: &'static str, label: String, cx: &mut Context<Self>| {
            let mark = if sort.key != key {
                ""
            } else if sort.descending {
                " ▼"
            } else {
                " ▲"
            };
            div()
                .id(id)
                .px_1()
                .truncate()
                .cursor_pointer()
                .hover(|d| d.bg(c.stripe))
                .child(format!("{label}{mark}"))
                .on_click(cx.listener(move |a, _, w, cx| a.sort(side, key, w, cx)))
        };
        h_flex()
            .h(self.scaled(px(22.)))
            .px_1()
            .border_b_1()
            .border_color(c.border)
            .bg(c.bar)
            .child(col(SortKey::Name, "by-name", t!("column-name"), cx).flex_1())
            .child(col(SortKey::Ext, "by-ext", t!("column-ext"), cx).w(self.scaled(EXT)))
            .child(
                col(SortKey::Size, "by-size", t!("column-size"), cx)
                    .w(self.scaled(SIZE))
                    .text_right(),
            )
            .when(room >= 1, |d| {
                let date = col(SortKey::Date, "by-date", t!("column-date"), cx);
                d.child(date.w(self.scaled(date_width())).text_right())
            })
            .when(room >= 2, |d| {
                let attr = col(SortKey::Attr, "by-attr", t!("column-attr"), cx);
                d.child(attr.w(self.scaled(ATTR)).text_right())
            })
    }

    fn volume_bar(&self, side: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let space = self.sides[side].space.map(|s| {
            t!("free-of", free = format::human_size(s.free), total = format::human_size(s.total))
        });
        let buttons = self.volume_buttons(side, cx);
        h_flex()
            .h(LINE)
            .px_1()
            .gap_1()
            .bg(c.bar)
            .child(h_flex().flex_1().min_w_0().overflow_hidden().children(buttons))
            .children(space.map(|s| div().flex_none().text_sm().text_color(c.dim).child(s)))
            .children([("root", "/", Command::GoRoot), ("up", "..", Command::GoUp)].map(
                |(id, text, command)| {
                    let text = if cfg!(windows) && text == "/" { "\\" } else { text };
                    Button::new(id)
                        .ghost()
                        .xsmall()
                        .label(text)
                        .tooltip(self.tip(command))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            a.focus_side(side, w, cx);
                            a.run(command, w, cx);
                        }))
                },
            ))
    }

    fn tab_bar(&self, side: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let tabs = &self.sides[side].tabs;
        h_flex()
            .h(LINE)
            .bg(c.bar)
            .overflow_hidden()
            .children(tabs.items.iter().enumerate().map(|(i, p)| {
                let on = i == tabs.active;
                h_flex()
                    .id(("tab", i))
                    .h_full()
                    .px_2()
                    .gap_1()
                    .max_w(px(200.))
                    .border_r_1()
                    .border_color(c.border)
                    .cursor_pointer()
                    .when(on, |d| d.bg(c.panel).font_weight(FontWeight::SEMIBOLD))
                    .when(p.locked, |d| d.child(Icon::from(IconName::Lock).size(px(11.))))
                    .child(div().truncate().child(tab_title(p)))
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.sides[side].tabs.active = i;
                        a.focus_side(side, w, cx);
                        a.tab_changed(side, w, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |a, _, w, cx| a.close_tab(side, i, w, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |a, e: &MouseDownEvent, w, cx| {
                            a.tab_menu(side, i, e.position, w, cx)
                        }),
                    )
            }))
            .child(icon_button("new-tab", IconName::Plus, command_name(Command::NewTab)).on_click(
                cx.listener(move |a, _, w, cx| {
                    a.focus_side(side, w, cx);
                    a.run(Command::NewTab, w, cx);
                }),
            ))
    }

    fn path_bar(&self, side: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let s = &self.sides[side];
        let p = s.tabs.current();
        let active = self.active == side;
        let (bg, fg) = if active { (c.active, c.active_text) } else { (c.bar, c.text) };
        let bar = h_flex().id("path").h(LINE).px_1().bg(bg).text_color(fg).overflow_hidden();
        if let Some(i) = &s.path_edit {
            return bar.child(
                div()
                    .flex_1()
                    .bg(c.panel)
                    .text_color(c.text)
                    .on_key_down(self.leave_editor(side, cx))
                    .child(Input::new(i).xsmall()),
            );
        }
        let list = p.vfs.capabilities().virtual_list;
        let label = p.vfs.label();
        let crumbs = if list { Vec::new() } else { p.path.breadcrumbs() };
        let sep = if cfg!(windows) && p.path.as_local().is_some() { "\\" } else { "/" };
        // "/" and "C:\" bring their own separator, "\\server" does not.
        let own = crumbs.first().is_some_and(|(n, _)| n.ends_with(sep));
        bar.when(!label.is_empty(), |d| {
            d.child(div().px_1().flex_none().font_weight(FontWeight::BOLD).child(label))
        })
        .children(crumbs.into_iter().enumerate().map(|(i, (name, path))| {
            let text = if i > own as usize { format!("{sep}{name}") } else { name };
            div().id(("crumb", i)).cursor_pointer().hover(|d| d.underline()).child(text).on_click(
                cx.listener(move |a, _, w, cx| {
                    let v = a.panel(side).vfs.clone();
                    a.focus_side(side, w, cx);
                    a.go(side, v, path.clone(), Goto::Normal(None), w, cx);
                }),
            )
        }))
        .when(p.branch, |d| d.child(div().px_1().child(t!("branch-mark"))))
        .when(!p.filter().is_empty(), |d| d.child(div().px_1().child(format!("[{}]", p.filter()))))
        // The rest of the bar starts editing.
        .child(
            div()
                .id("edit-path")
                .flex_1()
                .h_full()
                .on_click(cx.listener(move |a, _, w, cx| a.edit_path(side, w, cx))),
        )
        .when(s.loading, |d| d.child(div().px_1().child(t!("loading"))))
        .children([("hot", Command::Hotlist), ("recent", Command::DirHistory)].map(
            |(id, command)| {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .children(
                        command_icon(command, cx)
                            .map(|i| i.size(px(14.)).when(active, |i| i.text_color(c.active_text))),
                    )
                    .accessibility_label(command_name(command))
                    .tooltip(self.tip(command))
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.focus_side(side, w, cx);
                        a.run(command, w, cx);
                    }))
            },
        ))
    }

    fn status_line(&self, side: usize, cx: &App) -> impl IntoElement + use<> {
        let s = &self.sides[side];
        let p = s.tabs.current();
        let (all, sel) = (p.totals(false), p.totals(true));
        let size = |t: &uc_core::panel::Totals| {
            let more = if t.partial { "≥ " } else { "" };
            format!("{more}{}", format::human_size(t.bytes))
        };
        let text = if s.quick.is_empty() {
            t!(
                "status-line",
                bytes = size(&sel),
                all = size(&all),
                files = sel.files as i64,
                allfiles = all.files as i64,
                dirs = sel.dirs as i64,
                alldirs = all.dirs as i64
            )
        } else {
            t!("quick-search", text = s.quick.clone())
        };
        div().h(px(20.)).px_2().truncate().text_sm().bg(colors(cx).bar).child(text)
    }

    fn side(&self, side: usize, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let s = &self.sides[side];
        let names = ["left", "right"];
        let bars = &self.config.bars;
        let quick_view = self.quick_view.as_ref().filter(|_| side != self.active);
        let frame =
            v_flex().id(names[side]).flex_1().min_w_0().h_full().border_1().border_color(c.border);
        if let Some(q) = quick_view {
            return frame.child(q.clone()).into_any_element();
        }
        frame
            .when(bars.volumes, |d| d.child(self.volume_bar(side, cx)))
            .when(bars.tabs, |d| d.child(self.tab_bar(side, cx)))
            .child(self.path_bar(side, cx))
            .when(!s.tabs.current().brief, |d| d.child(self.list_font(self.header(side, cx))))
            .child(
                self.list_font(div())
                    .id("files")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .bg(c.panel)
                    .key_context("UcPanel")
                    .track_focus(&s.focus)
                    .on_key_down(cx.listener(|a, e: &KeyDownEvent, w, cx| a.key(e, w, cx)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |a, _, w, cx| a.focus_side(side, w, cx)),
                    )
                    // Rows keep the button for themselves.
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |a, e: &MouseDownEvent, w, cx| {
                            a.focus_side(side, w, cx);
                            a.context_menu(true, e.position, w, cx);
                        }),
                    )
                    .on_mouse_up(MouseButton::Right, cx.listener(|a, _, _, _| a.right = None))
                    .on_mouse_up_out(MouseButton::Right, cx.listener(|a, _, _, _| a.right = None))
                    .on_drop(cx.listener(move |a, d: &DraggedFiles, w, cx| {
                        if d.side != side {
                            let (items, to) = (d.items(a.panel(d.side)), a.place(side));
                            dialogs::transfer_to(a, d.side, items, to, false, w, cx);
                        }
                    }))
                    .on_drop(cx.listener(move |a, d: &ExternalPaths, w, cx| {
                        let to = a.place(side);
                        dialogs::drop_files(a, to, d.paths().to_vec(), w, cx);
                    }))
                    .map(|d| {
                        if s.tabs.current().brief {
                            return d.child(self.brief(side, cx));
                        }
                        d.child(
                            uniform_list(
                                names[side],
                                s.tabs.current().len(),
                                cx.processor(move |a, r, _, cx| a.rows(side, r, cx)),
                            )
                            .track_scroll(&s.scroll)
                            .size_full(),
                        )
                        .vertical_scrollbar(&s.scroll)
                    }),
            )
            .children(s.filter.as_ref().map(|i| {
                h_flex()
                    .p_1()
                    .gap_2()
                    .bg(c.bar)
                    .child(t!("filter"))
                    .child(div().flex_1().child(Input::new(i).id("filter").xsmall()))
                    .on_key_down(cx.listener(move |a, e: &KeyDownEvent, w, cx| {
                        if e.keystroke.key == "escape" {
                            a.panel_mut(side).set_filter("");
                            a.sides[side].filter = None;
                            a.focus_side(side, w, cx);
                        }
                    }))
            }))
            .child(self.status_line(side, cx))
            .into_any_element()
    }

    // --- the rest ---------------------------------------------------------------

    /// Name of a command with its shortcut.
    fn tip(&self, c: Command) -> String {
        match self.shortcut(c) {
            key if key.is_empty() => command_name(c),
            key => format!("{} ({key})", command_name(c)),
        }
    }

    fn tool_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let active = self.jobs.active();
        let mut bar = h_flex().h(TOOL_BAR).px_1().bg(c.bar).border_b_1().border_color(c.border);
        for (i, group) in TOOLS.iter().enumerate() {
            if i > 0 {
                bar = bar.child(div().mx_1().w(px(1.)).h(px(20.)).bg(c.border));
            }
            for command in group.iter().copied() {
                let tip = self.tip(command);
                bar = bar.child(
                    Button::new(command.id())
                        .ghost()
                        .small()
                        .children(command_icon(command, cx).map(|i| i.size(px(19.))))
                        .accessibility_label(tip.clone())
                        .tooltip(tip)
                        .selected(self.is_on(command))
                        .on_click(cx.listener(move |a, _, w, cx| a.run(command, w, cx))),
                );
            }
        }
        bar.child(div().flex_1()).when(active > 0, |d| {
            d.child(
                Button::new("active-jobs")
                    .xsmall()
                    .primary()
                    .label(t!("jobs-running", count = active as i64))
                    .on_click(cx.listener(|a, _, w, cx| a.run(Command::Transfers, w, cx))),
            )
        })
    }

    /// F3 to F8, or what the held modifiers make of the function keys.
    fn key_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        // Keys released in another window are not seen here.
        let active = window.is_window_active();
        let m = if active { window.modifiers() } else { Modifiers::default() };
        let keys = if m.modified() { 1..=12 } else { 3..=8 };
        let shown: Vec<_> = keys
            .filter_map(|n| {
                let chord = Chord {
                    ctrl: m.control,
                    alt: m.alt,
                    shift: m.shift,
                    cmd: m.platform,
                    key: format!("f{n}"),
                };
                Some((n, self.keymap.get(&chord)?))
            })
            .collect();
        h_flex().id("keys").h(px(26.)).bg(c.bar).border_t_1().border_color(c.border).children(
            shown.into_iter().map(|(n, cmd)| {
                div()
                    .id(("f", n as usize))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(c.border)
                    .cursor_pointer()
                    .hover(|d| d.bg(c.stripe))
                    .child(div().truncate().child(format!("F{n} {}", command_name(cmd))))
                    .on_click(cx.listener(move |a, _, w, cx| a.run(cmd, w, cx)))
            }),
        )
    }
}

/// How many of the columns date and attributes fit into a panel, so that
/// enough is left for the names. The width is that for the usual font.
fn room(width: Pixels) -> u8 {
    let left = width - EXT - SIZE - px(120.);
    if left >= date_width() + ATTR { 2 } else { (left >= date_width()) as u8 }
}

fn tab_title(p: &Panel) -> String {
    if p.vfs.capabilities().virtual_list {
        return p.vfs.label();
    }
    match p.path.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => match p.vfs.leave() {
            Some((_, _, Some(archive))) => archive.to_string_lossy().into_owned(),
            _ => format!("{}{}", p.vfs.label(), p.path),
        },
    }
}

impl Render for Commander {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let (vfs, dir) = self.place(self.active);
        window.set_window_title(&format!("{}{dir} – Ultimate Commander", vfs.label()));
        let width = window.viewport_size().width / 2.;
        for s in &mut self.sides {
            s.room = room(width / s.scale);
        }
        let prompt = format!("{dir}>");
        let bars = self.config.bars.clone();
        // Hidden, it still comes when it is asked for.
        let line = self.command_line.read(cx);
        let command_line = bars.command_line
            || line.focus_handle(cx).is_focused(window)
            || !line.value().is_empty();
        v_flex()
            .id("commander")
            .size_full()
            .bg(c.bar)
            .text_color(c.text)
            .text_size(px(13.))
            .on_modifiers_changed(cx.listener(|_, _, _, cx| cx.notify()))
            .on_key_down(cx.listener(|a, e: &KeyDownEvent, w, cx| a.menu_key(e, w, cx)))
            .child(self.menu_bar(cx))
            .when(bars.tools, |d| d.child(self.tool_bar(cx)))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap_1()
                    .child(self.side(0, cx))
                    .child(self.side(1, cx)),
            )
            .when(command_line, |d| {
                d.child(
                    h_flex()
                        .h(px(26.))
                        .px_2()
                        .gap_2()
                        .child(div().max_w(relative(0.4)).truncate().child(prompt))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.command_line).id("command-line").xsmall()),
                        )
                        .on_key_down(
                            cx.listener(|a, e: &KeyDownEvent, w, cx| a.command_line_key(e, w, cx)),
                        ),
                )
            })
            .when(bars.keys, |d| d.child(self.key_bar(window, cx)))
            .children(self.menu.as_ref().map(|m| {
                deferred(
                    anchored()
                        .position(m.at)
                        .snap_to_window_with_margin(px(4.))
                        .child(m.menu.clone()),
                )
                .with_priority(1)
            }))
    }
}
