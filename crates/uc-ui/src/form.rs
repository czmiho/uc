//! One dialog for everything that asks a few questions. Callers list fields
//! and buttons; keyboard, focus, validation and layout live here.

use crate::prelude::*;
use std::{collections::HashMap, ops::Range, rc::Rc};
use uc_core::{VfsPath, VfsRef};

/// The button that helps to fill in a field.
#[derive(Clone)]
pub enum Find {
    Nothing,
    /// The tree of directories.
    Directory(VfsRef),
    /// The dialog of the system for a file.
    File,
    /// The same for a directory.
    Folder,
    Folders,
}

pub enum Field {
    Text {
        key: &'static str,
        label: String,
        value: String,
        secret: bool,
        /// Earlier values, the last one first.
        earlier: Vec<String>,
        find: Find,
    },
    Check {
        key: &'static str,
        label: String,
        value: bool,
    },
    Choice {
        key: &'static str,
        label: String,
        options: Vec<String>,
        selected: usize,
        /// As a list that opens, for many options.
        list: bool,
    },
    Note(String),
    Link(String, Follow),
    /// Something of its own among the fields.
    View(AnyView),
}

type Follow = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn text(key: &'static str, label: String, value: impl Into<String>) -> Field {
    let value = value.into();
    Field::Text { key, label, value, secret: false, earlier: Vec::new(), find: Find::Nothing }
}
/// An existing file on this computer.
pub fn file(key: &'static str, label: String, value: impl Into<String>) -> Field {
    let value = value.into();
    Field::Text { key, label, value, secret: false, earlier: Vec::new(), find: Find::File }
}
/// A directory on this computer.
pub fn folder(key: &'static str, label: String, value: impl Into<String>) -> Field {
    let value = value.into();
    Field::Text { key, label, value, secret: false, earlier: Vec::new(), find: Find::Folder }
}
/// Several of them, with `;` between.
pub fn folders(key: &'static str, label: String) -> Field {
    let value = String::new();
    Field::Text { key, label, value, secret: false, earlier: Vec::new(), find: Find::Folders }
}
/// Text with a list of earlier values.
pub fn combo(
    key: &'static str,
    label: String,
    value: impl Into<String>,
    earlier: Vec<String>,
) -> Field {
    Field::Text { key, label, value: value.into(), secret: false, earlier, find: Find::Nothing }
}
/// Like `combo`, with a button for the tree of directories.
pub fn directory(
    key: &'static str,
    label: String,
    value: impl Into<String>,
    earlier: Vec<String>,
    vfs: VfsRef,
) -> Field {
    Field::Text {
        key,
        label,
        value: value.into(),
        secret: false,
        earlier,
        find: Find::Directory(vfs),
    }
}
pub fn secret(key: &'static str, label: String) -> Field {
    let (value, earlier) = (String::new(), Vec::new());
    Field::Text { key, label, value, secret: true, earlier, find: Find::Nothing }
}
pub fn check(key: &'static str, label: String, value: bool) -> Field {
    Field::Check { key, label, value }
}
pub fn choice(key: &'static str, label: String, options: Vec<String>, selected: usize) -> Field {
    Field::Choice { key, label, options, selected, list: false }
}
pub fn list(key: &'static str, label: String, options: Vec<String>, selected: usize) -> Field {
    Field::Choice { key, label, options, selected, list: true }
}
pub fn note(text: impl Into<String>) -> Field {
    Field::Note(text.into())
}

/// Text that leads somewhere, e.g. to the manual.
pub fn link(label: String, follow: impl Fn(&mut Window, &mut App) + 'static) -> Field {
    Field::Link(label, Rc::new(follow))
}

pub fn view(view: impl Into<AnyView>) -> Field {
    Field::View(view.into())
}

#[derive(Default, Clone)]
pub struct Values {
    text: HashMap<&'static str, String>,
    flag: HashMap<&'static str, bool>,
    pub(crate) index: HashMap<&'static str, usize>,
}

impl Values {
    #[cfg(test)]
    pub fn of(text: &[(&'static str, &str)]) -> Self {
        let text = text.iter().map(|(k, v)| (*k, v.to_string())).collect();
        Self { text, ..Self::default() }
    }
    pub fn text(&self, k: &str) -> String {
        self.text.get(k).cloned().unwrap_or_default()
    }
    pub fn flag(&self, k: &str) -> bool {
        self.flag.get(k).copied().unwrap_or_default()
    }
    pub fn index(&self, k: &str) -> usize {
        self.index.get(k).copied().unwrap_or_default()
    }
}

struct FormButton {
    id: &'static str,
    label: String,
    key: Option<&'static str>,
    danger: bool,
}

type Submit = Rc<dyn Fn(&str, &Values, &mut Window, &mut App) -> Result<(), String>>;
type Shown = Rc<dyn Fn(&Values) -> bool>;
/// The button that Enter in a field stands for.
type OnEnter = Rc<dyn Fn(&Values) -> &'static str>;
type OnCancel = Box<dyn FnOnce(&mut Window, &mut App)>;

pub struct Form {
    title: String,
    width: f32,
    fields: Vec<Field>,
    buttons: Vec<FormButton>,
    cancel_label: Option<String>,
    on_cancel: Option<OnCancel>,
    select_stem: bool,
    /// The fields from here on are hidden until the user wants them.
    more_from: Option<usize>,
    /// Fields that make sense only with some values of the others.
    conditions: Vec<(Range<usize>, Shown)>,
    columns: Option<u16>,
    enter: Option<OnEnter>,
}

impl Form {
    pub fn new(title: String) -> Self {
        Self {
            title,
            width: 480.,
            fields: Vec::new(),
            buttons: Vec::new(),
            cancel_label: Some(t!("cancel")),
            on_cancel: None,
            select_stem: false,
            more_from: None,
            conditions: Vec::new(),
            columns: None,
            enter: None,
        }
    }
    /// Another default button than the first one, depending on the values.
    pub fn enter(mut self, f: impl Fn(&Values) -> &'static str + 'static) -> Self {
        self.enter = Some(Rc::new(f));
        self
    }
    pub fn field(mut self, f: Field) -> Self {
        self.fields.push(f);
        self
    }
    pub fn fields(mut self, f: impl IntoIterator<Item = Field>) -> Self {
        self.fields.extend(f);
        self
    }
    /// Hide all fields that follow behind a button "Options".
    /// These are hidden, but keep their values, unless `shown`.
    pub fn when(
        mut self,
        shown: impl Fn(&Values) -> bool + 'static,
        f: impl IntoIterator<Item = Field>,
    ) -> Self {
        let from = self.fields.len();
        self.fields.extend(f);
        self.conditions.push((from..self.fields.len(), Rc::new(shown)));
        self
    }
    pub fn more(mut self) -> Self {
        self.more_from = Some(self.fields.len());
        self
    }
    /// Buttons of the same width in so many columns.
    pub fn columns(mut self, n: u16) -> Self {
        self.columns = Some(n);
        self
    }
    /// The first button is the default one.
    pub fn button(mut self, id: &'static str, label: String) -> Self {
        self.buttons.push(FormButton { id, label, key: None, danger: false });
        self
    }
    /// Button with its own function key.
    pub fn key_button(mut self, id: &'static str, label: String, key: &'static str) -> Self {
        self.buttons.push(FormButton { id, label, key: Some(key), danger: false });
        self
    }
    pub fn danger(mut self, id: &'static str, label: String) -> Self {
        self.buttons.push(FormButton { id, label, key: None, danger: true });
        self
    }
    pub fn width(mut self, w: f32) -> Self {
        self.width = w;
        self
    }
    pub fn cancel_label(mut self, label: String) -> Self {
        self.cancel_label = Some(label);
        self
    }
    pub fn no_cancel(mut self) -> Self {
        self.cancel_label = None;
        self
    }
    pub fn on_cancel(mut self, f: impl FnOnce(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Box::new(f));
        self
    }
    /// Select only the name without the extension in the first field.
    pub fn select_stem(mut self) -> Self {
        self.select_stem = true;
        self
    }

    /// `submit` gets the id of the button. An error stays visible in the
    /// dialog and keeps it open; an empty one only keeps it open.
    pub fn open(
        self,
        window: &mut Window,
        cx: &mut App,
        submit: impl Fn(&str, &Values, &mut Window, &mut App) -> Result<(), String> + 'static,
    ) -> Entity<FormView> {
        let (title, width) = (SharedString::from(self.title.clone()), self.width);
        let view = cx.new(|cx| FormView::new(self, Rc::new(submit), window, cx));
        let v = view.clone();
        let id = window.open_dialog(cx, move |d, _, _| {
            let (ok, cancel) = (v.clone(), v.clone());
            d.title(title.clone())
                .w(px(width))
                .overlay_closable(false)
                .child(v.clone())
                .on_ok(move |_, window, cx| {
                    ok.update(cx, |f, cx| f.submit(f.default_button(cx), window, cx));
                    false
                })
                .on_cancel(move |_, window, cx| {
                    cancel.update(cx, |f, cx| f.cancel(window, cx));
                    false
                })
        });
        view.update(cx, |f, cx| {
            f.dialog = Some(id);
            f.focus_first(window, cx);
        });
        view
    }
}

enum RowState {
    Text {
        key: &'static str,
        label: String,
        input: Entity<InputState>,
        secret: bool,
        earlier: Vec<String>,
        find: Find,
    },
    Check {
        key: &'static str,
        label: String,
        value: bool,
    },
    Choice {
        key: &'static str,
        label: String,
        options: Vec<String>,
        selected: usize,
        list: bool,
    },
    Note(String),
    Link(String, Follow),
    View(AnyView),
}

pub struct FormView {
    rows: Vec<RowState>,
    buttons: Vec<FormButton>,
    cancel_label: Option<String>,
    on_cancel: Option<OnCancel>,
    submit: Submit,
    error: Option<String>,
    dialog: Option<component::dialog::DialogId>,
    focus: FocusHandle,
    closed: bool,
    /// How many times the tree has been asked for.
    trees: u32,
    more_from: Option<usize>,
    conditions: Vec<(Range<usize>, Shown)>,
    more: bool,
    columns: Option<u16>,
    enter: Option<OnEnter>,
    scroll: ScrollHandle,
    /// Row with the cursor that the form has scrolled to.
    reached: Option<usize>,
}

impl FormView {
    fn new(form: Form, submit: Submit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut stem = form.select_stem;
        let rows = form
            .fields
            .into_iter()
            .map(|f| match f {
                Field::Text { key, label, value, secret, earlier, find } => {
                    let input = cx.new(|cx| {
                        let mut s = InputState::new(window, cx).masked(secret);
                        s.set_value(value.clone(), window, cx);
                        s
                    });
                    if !secret && !value.is_empty() {
                        let end = match std::mem::take(&mut stem) {
                            true => uc_core::vfs::split_extension(&value).0.len(),
                            false => value.len(),
                        };
                        input.update(cx, |s, cx| s.set_selected_range(0..end, cx));
                    }
                    RowState::Text { key, label, input, secret, earlier, find }
                }
                Field::Check { key, label, value } => RowState::Check { key, label, value },
                Field::Choice { key, label, options, selected, list } => {
                    RowState::Choice { key, label, options, selected, list }
                }
                Field::Note(s) => RowState::Note(s),
                Field::Link(s, f) => RowState::Link(s, f),
                Field::View(v) => RowState::View(v),
            })
            .collect();
        Self {
            rows,
            buttons: form.buttons,
            cancel_label: form.cancel_label,
            on_cancel: form.on_cancel,
            submit,
            error: None,
            dialog: None,
            focus: cx.focus_handle(),
            closed: false,
            trees: 0,
            more_from: form.more_from,
            conditions: form.conditions,
            more: false,
            columns: form.columns,
            enter: form.enter,
            scroll: ScrollHandle::new(),
            reached: None,
        }
    }

    fn focus_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.rows.iter().find_map(|r| match r {
            RowState::Text { input, .. } => Some(input.read(cx).focus_handle(cx)),
            _ => None,
        });
        first.unwrap_or_else(|| self.focus.clone()).focus(window, cx);
    }

    pub fn values(&self, cx: &App) -> Values {
        let mut v = Values::default();
        for r in &self.rows {
            match r {
                RowState::Text { key, input, .. } => {
                    v.text.insert(key, input.read(cx).value().to_string());
                }
                RowState::Check { key, value, .. } => {
                    v.flag.insert(key, *value);
                }
                RowState::Choice { key, selected, .. } => {
                    v.index.insert(key, *selected);
                }
                RowState::Note(_) | RowState::Link(..) | RowState::View(_) => {}
            }
        }
        v
    }

    fn default_button(&self, cx: &App) -> usize {
        let id = self.enter.as_ref().map(|f| f(&self.values(cx)));
        id.and_then(|id| self.buttons.iter().position(|b| b.id == id)).unwrap_or(0)
    }

    fn submit(&mut self, button: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.buttons.get(button).map(|b| b.id) else { return };
        if self.closed {
            return;
        }
        let (f, v) = (self.submit.clone(), self.values(cx));
        self.closed = true;
        // The callback may read this form or open another dialog.
        cx.later(window, move |this, window, cx| match f(id, &v, window, cx) {
            Ok(()) => this.close(window, cx),
            Err(e) => {
                this.closed = false;
                this.error = Some(e).filter(|e| !e.is_empty());
                cx.notify();
            }
        });
    }

    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.close(window, cx);
        if let Some(f) = self.on_cancel.take() {
            // This form may be gone by then.
            window.defer(cx, f);
        }
    }

    /// It is not needed any more, whatever the user has done with it.
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closed = true;
        self.close(window, cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }
}

impl Render for FormView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Long forms scroll, their buttons stay.
        let room = (window.viewport_size().height * 0.85 - px(110.)).max(px(120.));
        let error = colors(cx).error;
        let values = self.values(cx);
        let hidden: Vec<_> =
            self.conditions.iter().filter(|c| !c.1(&values)).map(|c| c.0.clone()).collect();
        let hidden = move |i: &usize| hidden.iter().any(|r| r.contains(i));
        let shown = self.more_from.filter(|_| !self.more).unwrap_or(self.rows.len());
        // Tab leads to fields that are out of sight, too.
        let current = self.rows.iter().position(|r| match r {
            RowState::Text { input, .. } => input.read(cx).focus_handle(cx).is_focused(window),
            _ => false,
        });
        if current != self.reached {
            self.reached = current;
            if let Some(i) = current {
                self.scroll.scroll_to_item((0..i).filter(|i| !hidden(i)).count());
            }
        }
        let default = self.default_button(cx);
        let buttons: Vec<_> = self
            .buttons
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let label = match b.key {
                    Some(k) => format!("{} {}", k.to_uppercase(), b.label),
                    None => b.label.clone(),
                };
                Button::new(b.id)
                    .small()
                    .label(label)
                    .when(i == default && !b.danger, |x| x.primary())
                    .when(b.danger, |x| x.danger())
                    .on_click(cx.listener(move |this, _, window, cx| this.submit(i, window, cx)))
            })
            .chain(self.cancel_label.clone().map(|l| {
                let cancel = cx.listener(|this, _, window, cx| this.cancel(window, cx));
                Button::new("cancel").small().label(l).on_click(cancel)
            }))
            .collect();
        let bar = match self.columns {
            Some(n) => div().grid().grid_cols(n),
            None => h_flex().justify_end().flex_wrap(),
        };
        v_flex()
            .id("form")
            .gap_2()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                if !k.modifiers.modified()
                    && let Some(i) = this.buttons.iter().position(|b| b.key == Some(k.key.as_str()))
                {
                    this.submit(i, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                v_flex()
                    .id("fields")
                    .gap_2()
                    .p_0p5()
                    .max_h(room)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(
                        self.rows.iter().enumerate().take(shown).filter(|(i, _)| !hidden(i)).map(
                            |(i, r)| match r {
                                RowState::Text { key, label, input, secret, earlier, find } => {
                                    let field = match secret {
                                        true => div().child(
                                            Input::new(input).id(*key).small().mask_toggle(),
                                        ),
                                        false => crate::widgets::combo(key, input, earlier.clone()),
                                    };
                                    let find_id = SharedString::from(format!("find-{key}"));
                                    v_flex()
                                        .gap_1()
                                        .child(div().text_sm().child(label.clone()))
                                        .child(match find.clone() {
                                            Find::Nothing => field,
                                            Find::Directory(vfs) => field.child(tree_button(
                                                vfs,
                                                input,
                                                cx.weak_entity(),
                                            )),
                                            Find::File => field.child(file_button(find_id, input)),
                                            Find::Folder | Find::Folders => {
                                                let many = matches!(find, Find::Folders);
                                                field.child(folder_button(find_id, input, many))
                                            }
                                        })
                                        .into_any_element()
                                }
                                RowState::Check { key, label, value } => Checkbox::new(*key)
                                    .label(label.clone())
                                    .checked(*value)
                                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                        if let RowState::Check { value, .. } = &mut this.rows[i] {
                                            *value = *on;
                                        }
                                        cx.notify();
                                    }))
                                    .into_any_element(),
                                RowState::Choice { key, label, options, selected, list: true } => {
                                    let this = cx.entity();
                                    let pick = move |n: usize, _: &mut Window, cx: &mut App| {
                                        this.update(cx, |this, cx| {
                                            if let RowState::Choice { selected, .. } =
                                                &mut this.rows[i]
                                            {
                                                *selected = n;
                                            }
                                            cx.notify();
                                        })
                                    };
                                    h_flex()
                                        .gap_3()
                                        .child(div().text_sm().child(label.clone()))
                                        .child(dropdown(key, options.clone(), *selected, pick))
                                        .into_any_element()
                                }
                                RowState::Choice { key, label, options, selected, .. } => h_flex()
                                    .id(*key)
                                    .gap_3()
                                    .flex_wrap()
                                    .child(div().text_sm().child(label.clone()))
                                    .children(options.iter().enumerate().map(|(n, o)| {
                                        Radio::new((*key, n))
                                            .label(o.clone())
                                            .checked(n == *selected)
                                            .on_click(cx.listener(move |this, _: &bool, _, cx| {
                                                if let RowState::Choice { selected, .. } =
                                                    &mut this.rows[i]
                                                {
                                                    *selected = n;
                                                }
                                                cx.notify();
                                            }))
                                    }))
                                    .into_any_element(),
                                RowState::Note(s) => div()
                                    .id(("note", i))
                                    .role(Role::Paragraph)
                                    .aria_label(s.clone())
                                    .test_support()
                                    .text_sm()
                                    .child(s.clone())
                                    .into_any_element(),
                                RowState::Link(s, follow) => {
                                    let follow = follow.clone();
                                    h_flex()
                                        .child(
                                            Button::new(("link", i))
                                                .small()
                                                .link()
                                                .label(s.clone())
                                                .on_click(move |_, window, cx| follow(window, cx)),
                                        )
                                        .into_any_element()
                                }
                                RowState::View(v) => v.clone().into_any_element(),
                            },
                        ),
                    ),
            )
            .when_some(self.error.clone(), |d, e| {
                d.child(div().id("form-error").text_sm().text_color(error).child(e))
            })
            .child(
                h_flex()
                    .pt_2()
                    .gap_2()
                    .when(self.more_from.is_some(), |d| {
                        d.child(
                            Button::new("more")
                                .small()
                                .ghost()
                                .label(t!("options"))
                                .icon(Icon::from(match self.more {
                                    true => IconName::ChevronDown,
                                    false => IconName::ChevronRight,
                                }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.more = !this.more;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(bar.flex_1().gap_2().children(buttons)),
            )
    }
}

fn tree_button(vfs: VfsRef, input: &Entity<InputState>, form: WeakEntity<FormView>) -> Button {
    let input = input.clone();
    icon_button("tree", IconName::FolderTree, t!("cmd-dir-tree")).on_click(move |_, window, cx| {
        let text = input.read(cx).value();
        let root = vfs.root();
        let at = crate::commander::parse_path(&text, &*vfs, &root);
        let v = vfs.clone();
        // The name of a new file or directory may stand at the end.
        let work = blocking(move || {
            let is_dir = |p: &VfsPath| v.metadata(p).is_ok_and(|m| m.is_dir());
            Ok(if is_dir(&at) { at } else { at.parent().filter(is_dir).unwrap_or(root) })
        });
        let (vfs, input, form) = (vfs.clone(), input.clone(), form.clone());
        let mine = form.update(cx, |f, _| {
            f.trees += 1;
            f.trees
        });
        let opened = window.spawn(cx, async move |cx| {
            let Ok(at) = work.await else { return };
            // Another click may have come, or the form is gone.
            let wanted = |f: &mut FormView, _: &mut Context<FormView>| {
                !f.closed && mine.is_ok_and(|n| n == f.trees)
            };
            let _ = cx.update(|window, cx| {
                if !form.update(cx, wanted).unwrap_or(false) {
                    return;
                }
                crate::tree::open(vfs, at, false, window, cx, move |p, window, cx| {
                    input.update(cx, |i, cx| {
                        i.set_value(crate::dialogs::dir_text(&p), window, cx);
                        i.focus(window, cx);
                    })
                })
            });
        });
        opened.detach();
    })
}

/// Text with one button.
pub fn message(title: String, body: impl Into<String>, window: &mut Window, cx: &mut App) {
    Form::new(title).field(note(body)).button("ok", t!("ok")).no_cancel().open(
        window,
        cx,
        |_, _, _, _| Ok(()),
    );
}
