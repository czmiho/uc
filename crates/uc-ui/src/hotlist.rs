//! The favourite directories: adding, going there and keeping them in order.

use crate::{
    Commander, connect,
    form::{self, Form},
    prelude::*,
};
use uc_core::{VfsPath, VfsRef, config::HotDir};

impl Commander {
    /// The place that the panel shows, if it can be found again: on this
    /// computer or on a server from the list of connections.
    pub fn hot_place(&self, side: usize) -> Option<HotDir> {
        let (vfs, path) = self.place(side);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        if let Some(d) = vfs.local_path(&path) {
            let name = name.unwrap_or_else(|| d.display().to_string());
            return Some(HotDir { name, path: HotDir::text(&d), server: None });
        }
        let (folder, server) = self.net.connection_of(&vfs)?.key();
        let name = name.map_or_else(|| server.clone(), |n| format!("{n} ({server})"));
        // A slash would make a submenu.
        let name = name.replace('/', "-");
        Some(HotDir { name, path: path.to_string(), server: Some([folder, server]) })
    }

    pub fn go_hot(&mut self, side: usize, h: &HotDir, window: &mut Window, cx: &mut Context<Self>) {
        let Some([folder, name]) = h.server.clone() else {
            return match h.exact() {
                Some(p) => self.go_to_local(side, p, window, cx),
                None => self.go_local(side, &h.path, window, cx),
            };
        };
        let path = VfsPath::posix(&h.path);
        if let Some(vfs) = self.net.open_for(&folder, &name) {
            return self.go_path(side, vfs, path, window, cx);
        }
        connect::with_vault(self, window, cx, move |a, window, cx| {
            let all = a.net.vault.connections().unwrap_or_default();
            let Some(c) = all.iter().find(|c| (&c.folder, &c.name) == (&folder, &name)) else {
                let text = t!("hotlist-no-server", name = name.clone());
                return form::message(t!("cmd-hotlist"), text, window, cx);
            };
            let mut c = c.clone();
            c.remote_dir = path.to_string();
            // Only this panel is meant.
            c.local_dir.clear();
            a.focus_side(side, window, cx);
            a.connect(c, window, cx);
        });
    }
}

pub fn add(h: HotDir, window: &mut Window, cx: &mut Context<Commander>) {
    let this = cx.entity();
    Form::new(t!("hotlist-add"))
        .field(form::text("name", t!("hotlist-name"), h.name.clone()))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, window, cx| {
            let h = HotDir { name: v.text("name"), ..h.clone() };
            this.update(cx, |a, cx| {
                a.config.hotlist.push(h);
                a.save_config(window, cx);
            });
            Ok(())
        });
}

/// The list with the buttons for its order.
struct Editor {
    list: Vec<HotDir>,
    at: usize,
    name: Entity<InputState>,
    path: Entity<InputState>,
}

impl Editor {
    /// What was typed belongs to the entry that was shown.
    fn keep(&mut self, cx: &App) {
        if let Some(h) = self.list.get_mut(self.at) {
            let name = self.name.read(cx).value().trim().to_string();
            if !name.is_empty() {
                h.name = name;
            }
            let path = self.path.read(cx).value().to_string();
            if !path.trim().is_empty() {
                h.path = path;
            }
        }
    }

    fn show(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.at = at.min(self.list.len().saturating_sub(1));
        let h = self.list.get(self.at).cloned().unwrap_or_default();
        self.name.update(cx, |i, cx| i.set_value(h.name, window, cx));
        self.path.update(cx, |i, cx| i.set_value(h.path, window, cx));
        cx.notify();
    }

    fn shift(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.keep(cx);
        let to = if up { self.at.checked_sub(1) } else { Some(self.at + 1) };
        if let Some(to) = to.filter(|t| *t < self.list.len()) {
            self.list.swap(self.at, to);
            self.show(to, window, cx);
        }
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.at < self.list.len() {
            self.list.remove(self.at);
            self.show(self.at, window, cx);
        }
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let rows = self.list.iter().enumerate().map(|(i, h)| {
            let server = h.server.as_ref().map(|s| format!("{}: ", s[1])).unwrap_or_default();
            h_flex()
                .id(("hot", i))
                .px_2()
                .gap_2()
                .cursor_pointer()
                .when(i == self.at, |d| d.bg(c.cursor).text_color(c.cursor_text))
                .child(div().flex_1().min_w_0().truncate().child(h.name.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(if i == self.at { c.cursor_text } else { c.dim })
                        .child(format!("{server}{}", h.path)),
                )
                .on_click(cx.listener(move |e, _, w, cx| {
                    e.keep(cx);
                    e.show(i, w, cx);
                }))
        });
        let list = div()
            .id("hot-list")
            .h(px(260.))
            .border_1()
            .border_color(c.border)
            .bg(c.panel)
            .overflow_y_scroll()
            .children(rows);
        let field = |label: String, id: &'static str, i: &Entity<InputState>| {
            h_flex()
                .gap_2()
                .child(div().w(px(120.)).flex_none().child(label))
                .child(div().flex_1().child(Input::new(i).id(id).small()))
        };
        let (last, any) = (self.list.len().saturating_sub(1), !self.list.is_empty());
        v_flex()
            .gap_2()
            .child(list)
            .child(field(t!("hotlist-name"), "hot-name", &self.name))
            .child(field(t!("hotlist-path"), "hot-path", &self.path))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("hot-up")
                            .small()
                            .label(t!("move-up"))
                            .disabled(self.at == 0)
                            .on_click(cx.listener(|e, _, w, cx| e.shift(true, w, cx))),
                    )
                    .child(
                        Button::new("hot-down")
                            .small()
                            .label(t!("move-down"))
                            .disabled(self.at >= last)
                            .on_click(cx.listener(|e, _, w, cx| e.shift(false, w, cx))),
                    )
                    .child(
                        Button::new("hot-remove")
                            .small()
                            .label(t!("remove"))
                            .disabled(!any)
                            .on_click(cx.listener(|e, _, w, cx| e.remove(w, cx))),
                    ),
            )
    }
}

pub fn edit(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let this = cx.entity();
    let list = a.config.hotlist.clone();
    let editor = cx.new(|cx| {
        let mut input = || cx.new(|cx| InputState::new(window, cx));
        let (name, path) = (input(), input());
        let mut e = Editor { list, at: 0, name, path };
        e.show(0, window, cx);
        e
    });
    Form::new(t!("cmd-hotlist"))
        .width(680.)
        .field(form::view(editor.clone()))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, _, window, cx| {
            let list = editor.update(cx, |e, cx| {
                e.keep(cx);
                e.list.clone()
            });
            this.update(cx, |a, cx| {
                a.config.hotlist = list;
                a.save_config(window, cx);
            });
            Ok(())
        });
}

/// Where a menu entry leads, to be shown next to it.
pub fn shown(h: &HotDir) -> String {
    match (&h.server, h.exact()) {
        (Some([_, server]), _) => format!("{server}: {}", h.path),
        (None, Some(p)) => p.to_string(),
        (None, None) => h.path.clone(),
    }
}

impl connect::Connections {
    fn connection_of(&self, vfs: &VfsRef) -> Option<&uc_vault::Connection> {
        self.connected.get(&vfs.id()).filter(|c| !c.name.is_empty())
    }

    pub fn open_for(&self, folder: &str, name: &str) -> Option<VfsRef> {
        let mut all = self.connected.iter();
        let (id, _) = all.find(|(_, c)| c.folder == folder && c.name == name)?;
        Some(self.open.get(id)?.0.clone())
    }
}
