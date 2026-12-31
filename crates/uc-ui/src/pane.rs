//! Drawing of the main window and mouse handling.

use crate::{
    commander::{Commander, Goto, RightDrag, command_name},
    dialogs,
    menus::{Entry, command_icon, item},
    prelude::*,
    toolbar::{self, Tool},
};
use component::tooltip::Tooltip;
use std::{cell::OnceCell, ops::Range, path::PathBuf, rc::Rc, time::Duration};
use uc_core::{
    FileEntry, FileKind, VfsPath, VfsRef,
    config::{DirStyle, IconChoice},
    format,
    keymap::{Chord, Command},
    panel::{Panel, Row, SortKey},
};

pub const ROW: Pixels = px(20.);
pub const MENU_BAR: Pixels = px(24.);
/// Between the panels; it can be moved.
pub const DIVIDER: Pixels = px(4.);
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
    /// What it was when the mouse took it. The marks may change on the way, and
    /// the panel may go elsewhere.
    pub taken: Rc<OnceCell<Taken>>,
}

#[derive(Clone)]
pub struct Taken {
    pub src: VfsRef,
    pub base: VfsPath,
    pub items: Vec<FileEntry>,
    /// From many directories.
    pub far: bool,
}

/// A tab on its way to another place in the row, or to the other panel.
struct DraggedTab {
    side: usize,
    index: usize,
}

/// Files held with the right button, where that does not mark them.
pub struct RightHold {
    side: usize,
    from: Point<Pixels>,
    /// Where the mouse is, once it has moved.
    at: Option<Point<Pixels>>,
    files: DraggedFiles,
}

/// Where something was dropped.
type Place = (VfsRef, VfsPath);

impl DraggedFiles {
    fn new(side: usize, label: String, single: Option<VfsPath>) -> Self {
        Self { side, label, single, taken: Rc::default() }
    }

    pub fn taken(&self, a: &Commander) -> &Taken {
        self.taken.get_or_init(|| {
            let p = a.panel(self.side);
            let items = match &self.single {
                Some(one) => p.visible().filter(|e| e.path == *one).cloned().collect(),
                None => p.targets(),
            };
            let (src, base) = a.place(self.side);
            Taken { src, base, items, far: p.is_far() }
        })
    }

    /// Of the file that the mouse has taken.
    #[cfg(windows)]
    fn show_picture(&self, a: &Commander) {
        use uc_io::icons::{Icons, show_while_dragging};
        let t = self.taken(a);
        let current = a.panel(self.side).current();
        let e = t.items.iter().find(|e| current.is_some_and(|c| c.path == e.path));
        if let Some(e) = e.or(t.items.first()) {
            let local = t.src.local_path(&e.path);
            show_while_dragging(&Icons::load(false, 16).kind(e, local.as_deref()));
        }
    }

    /// For other programs, which take only files that are on a disk. The other
    /// value tells directories.
    pub fn local(&self, a: &Commander) -> Option<Vec<(PathBuf, bool)>> {
        let Taken { src, items, .. } = self.taken(a);
        // From archives and servers there may be copies.
        let copy = |e: &FileEntry| a.copies.of(src, e);
        let one = |e: &FileEntry| {
            Some((src.local_path(&e.path).or_else(|| copy(e))?, e.meta.kind.is_dir_like()))
        };
        let all: Option<Vec<_>> = items.iter().map(one).collect();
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

    /// Files dropped on `el` go to the place that `to` tells.
    pub fn accept(
        &self,
        el: Stateful<Div>,
        to: impl Fn(&Self) -> Option<Place> + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let c = colors(cx);
        let (one, two, three) = (to.clone(), to.clone(), to);
        el.drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(c.active))
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(c.active))
            .on_drop(cx.listener(move |a, d: &DraggedFiles, w, cx| {
                if let Some(to) = one(a) {
                    a.dropped(d, to, w, cx);
                }
            }))
            .on_drop(cx.listener(move |a, d: &ExternalPaths, w, cx| {
                if let Some(to) = two(a) {
                    let moving = w.modifiers().shift;
                    dialogs::drop_files(a, to, d.paths().to_vec(), moving, w, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |a, e: &MouseUpEvent, w, cx| {
                    if let Some(to) = three(a) {
                        a.right_dropped(to, e, w, cx);
                    }
                }),
            )
    }

    fn dropped(
        &mut self,
        d: &DraggedFiles,
        to: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = self.for_place(d, &to);
        let m = window.modifiers();
        if m.shift && m.secondary(cx) {
            return dialogs::link_to(self, t.src, t.items, to, window, cx);
        }
        dialogs::transfer_taken(self, d.side, t, to, m.shift, window, cx);
    }

    /// Without what was let go where it was taken.
    fn for_place(&mut self, d: &DraggedFiles, to: &Place) -> Taken {
        self.copies.not_needed();
        let mut t = d.taken(self).clone();
        if t.src.id() == to.0.id() {
            t.items.retain(|e| e.path != to.1 && e.path.parent().as_ref() != Some(&to.1));
        }
        t
    }

    /// As everywhere, the right button asks what to do.
    fn right_dropped(
        &mut self,
        to: Place,
        e: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(h) = self.held.take_if(|h| h.at.is_some()) else { return };
        cx.stop_propagation();
        cx.notify();
        let t = self.for_place(&h.files, &to);
        if t.items.is_empty() {
            return;
        }
        let src = t.src.clone();
        let entry = |command: Command, moving: Option<bool>| {
            let (t, to) = (t.clone(), to.clone());
            item(command_name(command), "", false, move |a, w, cx| {
                let (t, to) = (t.clone(), to.clone());
                match moving {
                    Some(m) => dialogs::transfer_taken(a, h.side, t, to, m, w, cx),
                    None => dialogs::link_to(a, t.src, t.items, to, w, cx),
                }
            })
        };
        let mut entries = vec![entry(Command::Copy, Some(false)), entry(Command::Move, Some(true))];
        if src.id() == to.0.id() {
            entries.push(entry(Command::CreateLink, None));
        }
        entries.push(Entry::Separator);
        entries.push(item(t!("cancel"), "", false, |_, _, _| {}));
        self.show_menu(e.position, entries, window, cx);
    }

    /// The right button is up, but not over a place for files.
    fn right_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.right = None;
        if let Some(h) = self.held.take() {
            if h.at.is_none() {
                self.context_menu(false, h.from, window, cx);
            }
            cx.notify();
        }
    }

    fn right_moved(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(h) = &mut self.held else { return };
        if e.pressed_button != Some(MouseButton::Right) {
            self.held = None;
        } else if h.at.is_some() || (e.position - h.from).magnitude() > 4. {
            h.at = Some(e.position);
        }
        cx.notify();
    }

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
        let before = p.cursor();
        p.set_cursor(i);
        let anchor = s.anchor.take();
        if e.modifiers.shift {
            // From the cursor, or again from where the last range began.
            let from = anchor.filter(|a| a.1 == before).map_or(before, |a| a.0);
            p.select_range(from, i, true);
            s.anchor = Some((from, i));
        } else if e.modifiers.secondary(cx) {
            p.toggle_row(i);
        } else {
            // All marked files may be about to be dragged.
            let marked = matches!(p.row(i), Some(Row::Entry(e)) if p.is_selected(e));
            if left && e.click_count == 1 && !marked {
                p.clear_selection();
            }
        }
        self.focus_side(side, window, cx);
        if e.click_count == 2 && !self.config.single_click {
            self.open_current(false, window, cx);
        }
    }

    /// The button is up again and nothing was dragged.
    fn row_click(
        &mut self,
        side: usize,
        e: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = e.modifiers();
        if m.shift || m.secondary(cx) || self.sides[side].rename.is_some() {
            return;
        }
        if self.marks_with_left() {
            self.panel_mut(side).clear_selection();
            cx.notify();
        }
        // The second half of a double click would open what is there now.
        if self.config.single_click && e.click_count() == 1 {
            self.open_current(false, window, cx);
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
            let p = self.panel(side);
            let single = p.current().filter(|e| !p.is_selected(e));
            let label = match single {
                Some(e) => e.display_name(),
                None => t!("files", count = p.selected_count() as i64),
            };
            let files = DraggedFiles::new(side, label, single.map(|e| e.path.clone()));
            files.taken(self);
            self.held = Some(RightHold { side, from: at, at: None, files });
            return;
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
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        range.filter_map(|i| Some(self.row(side, i, window, cx)?.into_any_element())).collect()
    }

    fn row(
        &self,
        side: usize,
        i: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let c = self.list_colors(cx);
        let v = &self.config.view;
        let s = &self.sides[side];
        let p = s.tabs.current();
        let active = self.active == side;
        let pictures = s.pictures();
        let picture = self.scaled(crate::thumbs::SIDE);
        let parent = Icon::from(IconName::CornerLeftUp).size(self.scaled(s.icon - px(2.)));
        let parent = parent.flex_none();
        let whole = p.brief || v.joined_extension;
        let (name, ext, size, date, attr, color, icon, selected, edited);
        match p.row(i)? {
            Row::Parent => {
                let up = if v.directories == DirStyle::Brackets { "[..]" } else { ".." };
                (name, ext, size) = (up.to_string(), String::new(), String::new());
                (date, attr, color) = (String::new(), String::new(), c.text);
                (icon, selected, edited) = (parent.into_any_element(), false, None);
            }
            Row::Entry(e) => {
                (name, ext) = match v.directories {
                    _ if !e.meta.kind.is_dir_like() && !whole => e.split_name(),
                    DirStyle::Brackets if e.meta.kind.is_dir_like() => {
                        (format!("[{}]", e.display_name()), String::new())
                    }
                    DirStyle::Slash if e.meta.kind.is_dir_like() => {
                        (e.display_name() + std::path::MAIN_SEPARATOR_STR, String::new())
                    }
                    _ => (e.display_name(), String::new()),
                };
                selected = p.is_selected(e);
                size = match p.size_of(e) {
                    // It is not shown.
                    Some(_) if p.brief => String::new(),
                    Some(n) => {
                        // With the space at both sides.
                        let room = self.scaled(self.columns()[1]) - window.rem_size() * 0.5;
                        let before = if p.is_partial(e) { "≥ " } else { "" };
                        size_text(n, before, room, selected, window)
                    }
                    None if e.meta.kind.is_dir_like() => t!("dir-mark"),
                    None => String::new(),
                };
                date = e.meta.modified.map(format::date_time).unwrap_or_default();
                attr = attributes(e);
                color = if selected { c.selected } else { self.color_of(e, &c) };
                icon = match pictures.then(|| self.thumb(&p.vfs, e, picture, cx)).flatten() {
                    Some(i) => i,
                    None => self.file_icon(&p.vfs, e, cx),
                };
                edited =
                    s.rename.as_ref().filter(|(path, _)| *path == e.path).map(|(_, i)| i.clone());
            }
        }
        let cursor = i == p.cursor();
        let one = p.row(i).and_then(|r| match r {
            Row::Entry(e) if !p.is_selected(e) => Some(e),
            _ => None,
        });
        let single = one.map(|e| e.path.clone());
        let drag_label = match one {
            Some(e) => e.display_name(),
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
        let dim = match (selected, cursor && active) {
            (true, _) => c.selected,
            (_, true) => c.cursor_text.opacity(0.75),
            _ => c.dim,
        };
        let this = cx.weak_entity();
        let far = this.clone();
        // Not while a name is being changed.
        let tip = (v.name_tips && i >= p.has_parent_row() as usize && edited.is_none())
            .then(|| (this.clone(), name.clone()));
        let row = h_flex()
            .id(("row", i))
            .h(s.row())
            .w_full()
            .px_1()
            .border_1()
            .border_color(if cursor && !active { c.border } else { transparent_black() })
            .when(i % 2 == 1 && !pictures, |d| d.bg(c.stripe))
            .when(cursor && active, |d| d.bg(c.cursor))
            .text_color(if cursor && active && !selected { c.cursor_text } else { color })
            .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
            .when(pictures, |d| d.flex_col().py_1())
            .child(match pictures {
                true => h_flex().size(picture).flex_none().justify_center().child(icon),
                false => div().flex_none().child(icon),
            })
            .child(match edited {
                Some(input) => div()
                    .flex_1()
                    .on_key_down(self.leave_editor(side, cx))
                    .child(Input::new(&input).xsmall().appearance(false)),
                None if pictures => div().w_full().text_center().truncate().child(name),
                None => div().flex_1().min_w_0().px_1().truncate().child(name),
            })
            .when(!p.brief, |d| {
                let [w_ext, w_size, w_date, w_attr] = self.columns();
                d.when(!whole, |d| d.child(cell(w_ext, false, ext)))
                    .child(cell(w_size, true, size))
                    .when(s.room >= 1, |d| d.child(cell(w_date, true, date).text_color(dim)))
                    .when(s.room >= 2, |d| d.child(cell(w_attr, true, attr).text_color(dim)))
            })
            .when_some(tip, |d, (this, name)| {
                d.tooltip(move |w, cx| {
                    let fits =
                        this.read_with(cx, |a, cx| a.name_fits(side, &name, selected, w, cx));
                    match fits {
                        Ok(false) => Tooltip::new(name.clone()).build(w, cx),
                        _ => cx.new(|_| gpui_kit::Empty).into(),
                    }
                })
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
            .on_drag(DraggedFiles::new(side, drag_label, single), move |d, _, w, cx| {
                let _ = far.update(cx, |a, cx| {
                    let t = d.taken(a).clone();
                    crate::clip::prepare(a, t.src, t.items, w, cx)
                });
                let l = d.label.clone();
                cx.new(|_| DragLabel(l))
            })
            .external_drag_payload(move |d: &DraggedFiles, w, cx| {
                let files = this.read_with(cx, |a, _| d.local(a)).ok()?;
                let Some(files) = files else {
                    let why = this.read_with(cx, |a, _| a.copies.problem());
                    info(why.unwrap_or_default(), w, cx);
                    return None;
                };
                #[cfg(windows)]
                let _ = this.read_with(cx, |a, _| d.show_picture(a));
                Some(ExternalDragPayload::Files(FileDragPaths::new(files)))
            })
            .on_click(cx.listener(move |a, e, w, cx| a.row_click(side, e, w, cx)));
        Some(match into {
            Some(to) => self.accept(row, move |a| Some((a.place(side).0, to.clone())), cx),
            None => row,
        })
    }

    /// Is the whole name of a file to be seen?
    fn name_fits(&self, side: usize, name: &str, marked: bool, window: &Window, cx: &App) -> bool {
        let s = &self.sides[side];
        // The lines around the panel and the row, and the space next to the name.
        let mut room = match s.tabs.current().brief {
            true => s.area.width / s.grid().1 as f32 - px(18.),
            false => {
                let [w_ext, w_size, w_date, w_attr] = self.columns().map(|w| self.scaled(w));
                let date = if s.room >= 1 { w_date } else { px(0.) };
                let attr = if s.room >= 2 { w_attr } else { px(0.) };
                self.panel_box(side, window).1 - px(20.) - w_ext - w_size - date - attr
            }
        };
        if !s.pictures() && self.config.icons != IconChoice::None {
            room -= self.scaled(s.icon);
        }
        let v = &self.config.view;
        let mut font = window.text_style();
        font.font_family = match v.font.is_empty() {
            true => cx.theme().font_family.clone(),
            false => v.font.clone().into(),
        };
        if marked {
            font.font_weight = FontWeight::SEMIBOLD;
        }
        let text = SharedString::from(name.replace(['\n', '\r'], " "));
        let runs = [font.to_run(text.len())];
        let size = px(v.font_size as f32);
        window.text_system().shape_line(text, size, &runs, None).width <= room
    }

    /// Only names, from top to bottom and then to the right.
    fn brief(
        &self,
        side: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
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
                v_flex().w(width).h_full().min_w_0().overflow_hidden().children(
                    range.filter_map(|i| self.row(side, i, window, cx)).collect::<Vec<_>>(),
                )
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
                    move |b, w, cx| {
                        let _ = this.update(cx, |a, cx| {
                            let s = &mut a.sides[side];
                            if s.area != b.size {
                                s.area = b.size;
                                s.show_cursor();
                                // This frame is being drawn already.
                                let me = cx.entity_id();
                                w.on_next_frame(move |_, cx| cx.notify(me));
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
        // The line in front of a column makes it wider or narrower.
        let line = |i: usize, id: &'static str, cx: &mut Context<Self>| {
            div()
                .id(id)
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .w(px(6.))
                .border_l_1()
                .border_color(c.border)
                .cursor_col_resize()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |a, e: &MouseDownEvent, w, cx| {
                        cx.stop_propagation();
                        a.sizing = Some((i, e.position.x));
                        if e.click_count == 2 {
                            a.columns = [0.; 4];
                            a.sizing = None;
                            a.save_state(Some(w), cx);
                        }
                        cx.notify();
                    }),
                )
                .on_click(|_, _, cx| cx.stop_propagation())
        };
        let [w_ext, w_size, w_date, w_attr] = self.columns().map(|w| self.scaled(w));
        h_flex()
            .h(self.scaled(px(22.)))
            .px_1()
            .border_b_1()
            .border_color(c.border)
            .bg(c.bar)
            .child(col(SortKey::Name, "by-name", t!("column-name"), cx).flex_1())
            .when(!self.config.view.joined_extension, |d| {
                let ext = col(SortKey::Ext, "by-ext", t!("column-ext"), cx);
                d.child(ext.relative().w(w_ext).child(line(0, "size-ext", cx)))
            })
            .child(
                col(SortKey::Size, "by-size", t!("column-size"), cx)
                    .relative()
                    .w(w_size)
                    .text_right()
                    .child(line(1, "size-size", cx)),
            )
            .when(room >= 1, |d| {
                let date = col(SortKey::Date, "by-date", t!("column-date"), cx);
                d.child(date.relative().w(w_date).text_right().child(line(2, "size-date", cx)))
            })
            .when(room >= 2, |d| {
                let attr = col(SortKey::Attr, "by-attr", t!("column-attr"), cx);
                d.child(attr.relative().w(w_attr).text_right().child(line(3, "size-attr", cx)))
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

    pub fn shows_tabs(&self, side: usize) -> bool {
        let several = self.config.tabs.show_single || self.sides[side].tabs.items.len() > 1;
        self.config.bars.tabs && several
    }

    fn tab_bar(&self, side: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let s = &self.sides[side];
        let tabs = &s.tabs;
        let now = (tabs.active, tabs.items.len());
        if s.tab_shown.replace(now) != now {
            s.tab_scroll.scroll_to_item(tabs.active);
        }
        let row = h_flex()
            .id("tabs")
            .h_full()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&s.tab_scroll)
            .children(tabs.items.iter().enumerate().map(|(i, p)| {
                let on = i == tabs.active;
                let title = tab_title(p);
                // It shows something else than it was locked at.
                let away =
                    p.home.as_ref().is_some_and(|(v, h)| v.id() != p.vfs.id() || *h != p.path);
                let tab = h_flex()
                    .id(("tab", i))
                    .h_full()
                    .flex_none()
                    .px_2()
                    .gap_1()
                    .max_w(px(200.))
                    .border_r_1()
                    .border_color(c.border)
                    .cursor_pointer()
                    .when(on, |d| d.bg(c.panel).font_weight(FontWeight::SEMIBOLD))
                    .when(p.locked, |d| d.child(Icon::from(IconName::Lock).size(px(11.))))
                    .when(away, |d| d.child("*"))
                    .child(div().truncate().child(title.clone()))
                    .on_click(cx.listener(move |a, e: &ClickEvent, w, cx| {
                        a.sides[side].tabs.active = i;
                        a.focus_side(side, w, cx);
                        a.tab_changed(side, w, cx);
                        if e.click_count() == 2 {
                            a.tab_home(side, i, w, cx);
                        }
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
                    .on_drag(DraggedTab { side, index: i }, move |_, _, _, cx| {
                        cx.new(|_| DragLabel(title.clone()))
                    })
                    .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(c.active))
                    .on_drop(
                        cx.listener(move |a, d: &DraggedTab, w, cx| a.move_tab(d, side, i, w, cx)),
                    );
                self.accept(tab, move |a| a.tab_place(side, i), cx)
            }));
        let bar = h_flex().id("tab-bar").h(LINE).bg(c.bar).overflow_hidden();
        // Behind the last one.
        let bar = bar.on_drop(
            cx.listener(move |a, d: &DraggedTab, w, cx| a.move_tab(d, side, usize::MAX, w, cx)),
        );
        bar.child(row).child(
            icon_button("new-tab", IconName::Plus, command_name(Command::NewTab))
                .flex_none()
                .on_click(cx.listener(move |a, _, w, cx| {
                    a.focus_side(side, w, cx);
                    a.run(Command::NewTab, w, cx);
                })),
        )
    }

    fn tab_place(&self, side: usize, i: usize) -> Option<Place> {
        let p = self.sides[side].tabs.items.get(i)?;
        let list = p.vfs.capabilities().virtual_list;
        (!list).then(|| (p.newest().clone(), p.path.clone()))
    }

    fn move_tab(
        &mut self,
        d: &DraggedTab,
        side: usize,
        to: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if d.side == side {
            self.sides[side].tabs.move_to(d.index, to);
        } else if let Some(p) = self.sides[d.side].tabs.take(d.index) {
            let tabs = &mut self.sides[side].tabs;
            tabs.active = to.min(tabs.items.len());
            tabs.items.insert(tabs.active, p);
            self.tab_changed(d.side, window, cx);
        }
        self.focus_side(side, window, cx);
        self.tab_changed(side, window, cx);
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
            let to = path.clone();
            let crumb = div().id(("crumb", i)).cursor_pointer().hover(|d| d.underline());
            let crumb = crumb.child(text).on_click(cx.listener(move |a, _, w, cx| {
                let v = a.panel(side).vfs.clone();
                a.focus_side(side, w, cx);
                a.go(side, v, path.clone(), Goto::Normal(None), w, cx);
            }));
            self.accept(crumb, move |a| Some((a.place(side).0, to.clone())), cx)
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

    fn side(&self, side: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let s = &self.sides[side];
        let names = ["left", "right"];
        let bars = &self.config.bars;
        let quick_view = self.quick_view.as_ref().filter(|_| side != self.active);
        let frame = v_flex().id(names[side]).size_full().border_1().border_color(c.border);
        if let Some(q) = quick_view {
            return frame.child(q.clone()).into_any_element();
        }
        frame
            .when(bars.volumes, |d| d.child(self.volume_bar(side, cx)))
            .when(self.shows_tabs(side), |d| d.child(self.tab_bar(side, cx)))
            .child(self.path_bar(side, cx))
            .when(!s.tabs.current().brief, |d| d.child(self.list_font(self.header(side, cx))))
            .child(
                self.list_font(div())
                    .id("files")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .bg(self.list_colors(cx).panel)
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
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |a, e: &MouseUpEvent, w, cx| {
                            let to = a.place(side);
                            a.right_dropped(to, e, w, cx);
                        }),
                    )
                    .on_drop(cx.listener(move |a, d: &DraggedFiles, w, cx| {
                        let to = a.place(side);
                        a.dropped(d, to, w, cx);
                    }))
                    .on_drop(cx.listener(move |a, d: &ExternalPaths, w, cx| {
                        let to = a.place(side);
                        dialogs::drop_files(a, to, d.paths().to_vec(), w.modifiers().shift, w, cx);
                    }))
                    .map(|d| {
                        if s.tabs.current().brief {
                            return d.child(self.brief(side, window, cx));
                        }
                        d.child(
                            uniform_list(
                                names[side],
                                s.tabs.current().len(),
                                cx.processor(move |a, r, w, cx| a.rows(side, r, w, cx)),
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

    /// As in Total Commander, a double click makes the panels equal and the
    /// right button offers a few other shares.
    fn divider(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .id("divider")
            .flex_none()
            .w(DIVIDER)
            .h_full()
            .cursor_col_resize()
            .hover(|d| d.bg(colors(cx).border))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|a, e: &MouseDownEvent, w, cx| {
                    a.splitting = true;
                    if e.click_count == 2 {
                        a.share(0.5, w, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|a, e: &MouseDownEvent, w, cx| {
                    let entry = |n: u8| {
                        let on = (a.split * 100.).round() == n as f32;
                        let text = format!("{n} % / {} %", 100 - n);
                        item(text, "", on, move |a, w, cx| a.share(n as f32 / 100., w, cx))
                    };
                    let entries = [20, 30, 40, 50, 60, 70, 80].map(entry).to_vec();
                    a.show_menu(e.position, entries, w, cx);
                }),
            )
    }

    fn share(&mut self, split: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.split = split.clamp(0.1, 0.9);
        self.splitting = false;
        self.save_state(Some(window), cx);
        cx.notify();
    }

    fn split_moved(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.column_moved(e, window, cx);
        if !self.splitting {
            return;
        }
        let tree = self.tree_width(window);
        let all = window.viewport_size().width - tree - DIVIDER;
        let split = (e.position.x - tree - DIVIDER / 2.) / all;
        match e.pressed_button {
            Some(MouseButton::Left) => self.split = split.clamp(0.1, 0.9),
            // Let go outside the window.
            _ => self.share(self.split, window, cx),
        }
        cx.notify();
    }

    /// Widths of extension, size, date and attributes, for the usual font.
    pub fn columns(&self) -> [Pixels; 4] {
        let usual = [EXT, SIZE, date_width(), ATTR];
        std::array::from_fn(|i| match self.columns[i] {
            // It stands with the name.
            _ if i == 0 && self.config.view.joined_extension => px(0.),
            0. => usual[i],
            w => px(w),
        })
    }

    /// The line between two columns moves; the name takes what is left.
    fn column_moved(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((i, from)) = self.sizing else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.sizing = None;
            return self.save_state(Some(window), cx);
        }
        const LEAST: f32 = 24.;
        let now = self.columns().map(f32::from);
        let mut by = f32::from((e.position.x - from) / self.sides[0].scale);
        by = by.min(now[i] - LEAST);
        if i > self.config.view.joined_extension as usize {
            by = by.max(LEAST - now[i - 1]);
            self.columns[i - 1] = now[i - 1] + by;
        } else {
            by = by.max(now[i] - 600.);
        }
        self.columns[i] = now[i] - by;
        self.sizing = Some((i, from + px(by * self.sides[0].scale)));
        cx.notify();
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
        let size = px(self.config.bars.tool_size as f32);
        let mut row = h_flex()
            .id("tools")
            .test_support()
            .flex_1()
            .min_w_0()
            .h_full()
            // More of them than there is room for are moved by the wheel.
            .overflow_x_scroll()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|a, e: &MouseDownEvent, w, cx| a.tool_menu(None, e.position, w, cx)),
            )
            .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(c.active))
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(c.active))
            .on_drop(cx.listener(|a, d: &DraggedFiles, w, cx| {
                let t = d.taken(a);
                let paths = t.items.iter().filter_map(|e| t.src.local_path(&e.path)).collect();
                a.add_tools(paths, w, cx);
            }))
            .on_drop(cx.listener(|a, d: &ExternalPaths, w, cx| {
                a.add_tools(d.paths().to_vec(), w, cx);
            }));
        for (i, b) in self.tools().into_iter().enumerate() {
            let menu = cx.listener(move |a, e: &MouseDownEvent, w, cx| {
                cx.stop_propagation();
                a.tool_menu(Some(i), e.position, w, cx);
            });
            let (id, tip, on): (ElementId, _, _) = match &b {
                Tool::Line => {
                    let line = div().w(px(1.)).h(size).bg(c.border);
                    let around = div().id(("line", i)).flex_none().px_1().child(line);
                    row = row.child(around.on_mouse_down(MouseButton::Right, menu));
                    continue;
                }
                Tool::Command(c) => (c.id().into(), self.tip(*c), self.is_on(*c)),
                Tool::Program(p) => (("program", i).into(), toolbar::title(p), false),
            };
            let icon = self.tool_icon(&b, size, cx);
            let button = Button::new(id)
                .ghost()
                .small()
                .h(size + px(8.))
                .child(icon)
                .accessibility_label(tip.clone())
                .tooltip(tip)
                .selected(on)
                .on_click(cx.listener(move |a, _, w, cx| match &b {
                    Tool::Command(c) => a.run(*c, w, cx),
                    Tool::Program(p) => a.run_tool(p, w, cx),
                    Tool::Line => {}
                }));
            row =
                row.child(div().flex_none().on_mouse_down(MouseButton::Right, menu).child(button));
        }
        let bar =
            h_flex().h(self.tool_bar_height()).px_1().bg(c.bar).border_b_1().border_color(c.border);
        bar.child(row).when(active > 0, |d| {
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
                    .when(matches!(cmd, Command::Delete | Command::DeletePermanent), |d| {
                        d.drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(c.active)).on_drop(
                            cx.listener(move |a, d: &DraggedFiles, w, cx| {
                                a.copies.not_needed();
                                let t = d.taken(a).clone();
                                let forever =
                                    cmd == Command::DeletePermanent || !a.config.delete_to_trash;
                                dialogs::delete_from(a, d.side, t.src, t.items, forever, w, cx);
                            }),
                        )
                    })
            }),
        )
    }
}

/// How many of the columns date and attributes fit into a panel, so that
/// enough is left for the names. The width is that for the usual font.
fn room(width: Pixels, [ext, size, date, attr]: [Pixels; 4]) -> u8 {
    let left = width - ext - size - px(120.);
    if left >= date + attr { 2 } else { (left >= date) as u8 }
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
        let widths = [0, 1].map(|side| self.panel_box(side, window).1);
        let columns = self.columns();
        for (s, width) in self.sides.iter_mut().zip(widths) {
            s.room = room(width / s.scale, columns);
        }
        self.thumbs.frame += 1;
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
            .on_mouse_up(MouseButton::Right, cx.listener(|a, _, w, cx| a.right_up(w, cx)))
            .on_mouse_move(cx.listener(|a, e: &MouseMoveEvent, w, cx| {
                a.right_moved(e, cx);
                a.split_moved(e, w, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|a, _, w, cx| {
                    if a.splitting {
                        a.share(a.split, w, cx);
                    }
                    if a.sizing.take().is_some() {
                        a.save_state(Some(w), cx);
                    }
                }),
            )
            .on_key_down(cx.listener(|a, e: &KeyDownEvent, w, cx| a.menu_key(e, w, cx)))
            .child(self.menu_bar(cx))
            .when(bars.tools, |d| d.child(self.tool_bar(cx)))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .children(
                        self.tree.clone().map(|t| {
                            div().flex_none().h_full().w(self.tree_width(window)).child(t)
                        }),
                    )
                    .child(div().flex_none().h_full().w(widths[0]).child(self.side(0, window, cx)))
                    .child(self.divider(cx))
                    .child(div().flex_none().h_full().w(widths[1]).child(self.side(1, window, cx))),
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
            .children(self.held.as_ref().and_then(|h| Some((h.at?, h.files.label.clone()))).map(
                |(at, label)| {
                    let label = cx.new(|_| DragLabel(label));
                    deferred(anchored().position(at + point(px(12.), px(8.))).child(label))
                },
            ))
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
