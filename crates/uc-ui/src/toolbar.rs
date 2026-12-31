//! The buttons of the tool bar: commands, programs and directories.

use crate::{
    Commander,
    commander::command_name,
    form::{self, Form},
    menus::{TOOLS, command_icon, for_tools, item},
    prelude::*,
};
use std::path::{Path, PathBuf};
use uc_core::{
    config::{Config, ToolButton, ToolProgram},
    keymap::Command,
};
use uc_io::{
    icons::Kind,
    launch::{self, Files, Missing},
};

#[derive(Clone, PartialEq)]
pub enum Tool {
    Line,
    Command(Command),
    Program(ToolProgram),
}

/// For programs whose own picture is not known, or that share one.
const PICTURES: [(&str, IconName); 24] = [
    ("app-window", IconName::AppWindow),
    ("terminal", IconName::Terminal),
    ("folder", IconName::Folder),
    ("pencil", IconName::Pencil),
    ("notebook", IconName::NotebookPen),
    ("code", IconName::Code),
    ("bug", IconName::Bug),
    ("database", IconName::Database),
    ("globe", IconName::Globe),
    ("mail", IconName::Mail),
    ("message", IconName::MessageCircle),
    ("calculator", IconName::Calculator),
    ("chart", IconName::ChartColumn),
    ("image", IconName::Image),
    ("camera", IconName::Camera),
    ("music", IconName::Music),
    ("film", IconName::Film),
    ("archive", IconName::Archive),
    ("printer", IconName::Printer),
    ("wrench", IconName::Wrench),
    ("rocket", IconName::Rocket),
    ("game", IconName::Gamepad2),
    ("heart", IconName::Heart),
    ("flag", IconName::Flag),
];

/// The directory of a `cd`. More than that is for the shell.
pub fn goes_to(command: &str) -> Option<&str> {
    directory_of(command, cfg!(windows))
}

/// In Windows also `CD`, `cd..`, `cd\` and `cd /d D:\`.
pub fn directory_of(command: &str, windows: bool) -> Option<&str> {
    let (cd, mut to) = command.trim().split_at_checked(2)?;
    if cd != "cd" && !(windows && cd == "CD") {
        return None;
    }
    let near = windows && to.starts_with(['.', '\\']);
    if windows
        && let Some((" /d" | " /D", rest)) = to.split_at_checked(3)
        && rest.starts_with([' ', '\t'])
    {
        to = rest;
    }
    match to.trim() {
        "" => Some("~"),
        _ if !near && !to.starts_with([' ', '\t']) => None,
        t => {
            let whole = |q| t.starts_with(q) && t.ends_with(q) && !t.contains(&format!("{q} &&"));
            (!t.contains("&&") || whole('\'') || whole('"')).then_some(t)
        }
    }
}

pub fn title(p: &ToolProgram) -> String {
    if p.name.trim().is_empty() { p.command.clone() } else { p.name.clone() }
}

/// The usual buttons.
fn usual() -> Vec<Tool> {
    let groups = TOOLS.iter().map(|g| g.iter().copied().map(Tool::Command).collect::<Vec<_>>());
    groups.collect::<Vec<_>>().join(&Tool::Line)
}

fn stored(list: &[Tool]) -> Option<Vec<ToolButton>> {
    (list != usual()).then(|| {
        let button = |t: &Tool| match t {
            Tool::Line => ToolButton::Command(ToolButton::LINE.into()),
            Tool::Command(c) => ToolButton::Command(c.id().into()),
            Tool::Program(p) => ToolButton::Program(p.clone()),
        };
        list.iter().map(button).collect()
    })
}

fn tools_of(c: &Config) -> Vec<Tool> {
    let Some(list) = &c.bars.buttons else { return usual() };
    let tool = |b: &ToolButton| match b {
        ToolButton::Command(c) if c == ToolButton::LINE => Some(Tool::Line),
        // Another version of the program may have more commands.
        ToolButton::Command(c) => c.parse().ok().map(Tool::Command),
        ToolButton::Program(p) => Some(Tool::Program(p.clone())),
    };
    list.iter().filter_map(tool).collect()
}

fn picture_of(p: &ToolProgram) -> Option<IconName> {
    PICTURES.iter().find(|(n, _)| *n == p.icon).map(|(_, i)| *i)
}

impl Commander {
    pub fn tools(&self) -> Vec<Tool> {
        tools_of(&self.config)
    }

    pub fn tool_bar_height(&self) -> Pixels {
        px(self.config.bars.tool_size as f32 + 12.)
    }

    pub fn tool_icon(&self, t: &Tool, size: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let icon = |i: IconName, color| Icon::from(i).size(size).text_color(color);
        match t {
            Tool::Line => div().into_any_element(),
            Tool::Command(c) => match command_icon(*c, cx) {
                Some(i) => i.size(size).into_any_element(),
                None => div().size(size).into_any_element(),
            },
            Tool::Program(p) => {
                if let Some(i) = picture_of(p) {
                    return icon(i, c.blue).into_any_element();
                }
                let dir = goes_to(&p.command).is_some();
                let (kind, plain, color) = match dir {
                    true => (Kind::Directory, IconName::Folder, c.gold),
                    false => {
                        let program = launch::program_of(&p.command).into();
                        (Kind::Program(program), IconName::AppWindow, c.blue)
                    }
                };
                let plain = || icon(plain, color).into_any_element();
                self.system_icon(kind, size, plain, cx)
            }
        }
    }

    pub fn run_tool(&mut self, p: &ToolProgram, window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        self.focus_side(side, window, cx);
        if let Some(to) = goes_to(&p.command) {
            let to = launch::unquote(to);
            // Such buttons are made from directories of this computer, whatever
            // the panel shows now.
            if crate::commander::expand_home(&to).is_absolute() {
                return self.go_local(side, &to, window, cx);
            }
            return self.go_text(side, &to, window, cx);
        }
        let local = |e: &uc_core::FileEntry| self.place(side).0.local_path(&e.path);
        let marked: Option<Vec<PathBuf>> = self.here().targets().iter().map(local).collect();
        let files = Files {
            here: self.local_dir(side),
            there: self.local_dir(1 - side),
            current: self.here().current().and_then(local),
            marked: marked.unwrap_or_default(),
        };
        let start = launch::unquote(p.dir.trim());
        let home = || std::env::home_dir().unwrap_or_default();
        let dir = match start.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
                home().join(rest.trim_start_matches(['/', '\\']))
            }
            _ if !start.is_empty() => start.into(),
            // From a server only what needs none of its files.
            _ => files.here.clone().unwrap_or_else(home),
        };
        match launch::button(&p.command, &files, &dir) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => notify_error(uc_core::VfsError::from(e).at(dir.display()), window, cx),
            Err(Missing::Place) => info(t!("tool-not-here"), window, cx),
            Err(Missing::File) => info(t!("nothing-chosen"), window, cx),
            Err(Missing::Name) => info(t!("not-for-shell"), window, cx),
        }
    }

    fn set_tools(&mut self, list: &[Tool], window: &mut Window, cx: &mut Context<Self>) {
        self.config.bars.buttons = stored(list);
        self.save_config(window, cx);
        cx.notify();
    }

    /// Files dropped on the bar.
    pub fn add_tools(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let work = blocking(move || {
            let tool = |p: PathBuf| {
                let command = launch::command_for(&p)?;
                let name = p.file_stem().unwrap_or(p.as_os_str()).to_string_lossy().into_owned();
                Some(Tool::Program(ToolProgram { name, command, ..Default::default() }))
            };
            Ok(paths.into_iter().map(tool).collect::<Vec<_>>())
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await.unwrap_or_default();
            let _ = this.update_here(cx, |a, window, cx| {
                if found.is_empty() {
                    return info(t!("tool-not-here"), window, cx);
                }
                if found.contains(&None) {
                    info(t!("not-for-shell"), window, cx);
                }
                let mut list = a.tools();
                list.extend(found.into_iter().flatten());
                a.set_tools(&list, window, cx);
            });
        })
        .detach();
    }

    pub fn tool_menu(
        &mut self,
        on: Option<usize>,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hint = self.shortcut(Command::ToolBar);
        let change =
            item(command_name(Command::ToolBar), hint, false, move |a, w, cx| edit(a, on, w, cx));
        let mut entries = vec![change];
        if let Some(i) = on {
            entries.push(item(t!("tool-remove"), "", false, move |a, w, cx| {
                let mut list = a.tools();
                if i < list.len() {
                    list.remove(i);
                    a.set_tools(&list, w, cx);
                }
            }));
        }
        self.show_menu(at, entries, window, cx);
    }
}

/// What there is on the left, what is on the bar on the right.
struct Editor {
    app: WeakEntity<Commander>,
    offered: Vec<Command>,
    list: Vec<Tool>,
    /// Chosen in the two lists.
    from: usize,
    at: usize,
    size: u32,
    filter: Entity<InputState>,
    name: Entity<InputState>,
    command: Entity<InputState>,
    dir: Entity<InputState>,
    /// The one on the bar is to be seen.
    scroll: ScrollHandle,
    _typed: Subscription,
}

impl Editor {
    fn found(&self, cx: &App) -> Vec<Command> {
        let text = self.filter.read(cx).value().trim().to_lowercase();
        let fits = |c: &Command| command_name(*c).to_lowercase().contains(&text);
        self.offered.iter().copied().filter(fits).collect()
    }

    /// What was typed belongs to the button that was shown.
    fn keep(&mut self, cx: &App) {
        if let Some(Tool::Program(p)) = self.list.get_mut(self.at) {
            let text = |i: &Entity<InputState>| i.read(cx).value().trim().to_string();
            (p.name, p.command, p.dir) = (text(&self.name), text(&self.command), text(&self.dir));
        }
    }

    fn show(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.at = at.min(self.list.len().saturating_sub(1));
        self.scroll.scroll_to_item(self.at);
        let p = match self.list.get(self.at) {
            Some(Tool::Program(p)) => p.clone(),
            _ => ToolProgram::default(),
        };
        for (i, v) in [(&self.name, p.name), (&self.command, p.command), (&self.dir, p.dir)] {
            i.update(cx, |i, cx| i.set_value(v, window, cx));
        }
        cx.notify();
    }

    /// Behind the chosen one.
    fn add(&mut self, t: Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.keep(cx);
        let there = |x: &Tool| matches!(t, Tool::Command(_)) && *x == t;
        if let Some(i) = self.list.iter().position(there) {
            return self.show(i, window, cx);
        }
        let to = (self.at + 1).min(self.list.len());
        let program = matches!(t, Tool::Program(_));
        self.list.insert(to, t);
        self.show(to, window, cx);
        if program {
            self.command.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    fn add_chosen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.found(cx).get(self.from) {
            self.add(Tool::Command(*c), window, cx);
        }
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

    /// Let the user find the program.
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let what =
            PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
        let paths = cx.prompt_for_paths(what);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |e, window, cx| e.use_program(&path, window, cx));
        })
        .detach();
    }

    fn use_program(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = launch::command_for(path) else {
            return info(t!("not-for-shell"), window, cx);
        };
        self.command.update(cx, |i, cx| i.set_value(command, window, cx));
        if self.name.read(cx).value().trim().is_empty() {
            let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            self.name.update(cx, |i, cx| i.set_value(name, window, cx));
        }
        cx.notify();
    }

    /// Name, command and picture of a program.
    fn program(&self, p: &ToolProgram, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let field = |label: String, id: &'static str, i: &Entity<InputState>, find: Button| {
            h_flex()
                .gap_2()
                .child(div().w(px(200.)).flex_none().child(label))
                .child(div().flex_1().child(Input::new(i).id(id).small()))
                .child(find)
        };
        let find = icon_button("tool-find", IconName::FolderOpen, t!("choose-file"))
            .on_click(cx.listener(|e, _, w, cx| e.choose(w, cx)));
        let own = Button::new("tool-own")
            .ghost()
            .xsmall()
            .label(t!("tool-icon-own"))
            .selected(p.icon.is_empty())
            .on_click(cx.listener(|e, _, _, cx| e.set_icon("", cx)));
        let pictures = PICTURES.iter().enumerate().map(|(i, (name, icon))| {
            Button::new(("tool-picture", i))
                .ghost()
                .xsmall()
                .icon(Icon::from(*icon).text_color(c.blue))
                .accessibility_label(name.to_string())
                .selected(p.icon == *name)
                .on_click(cx.listener(move |e, _, _, cx| e.set_icon(name, cx)))
        });
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(200.)).flex_none().child(t!("tool-name")))
                    .child(div().flex_1().child(Input::new(&self.name).id("tool-name").small())),
            )
            .child(field(t!("tool-command"), "tool-command", &self.command, find))
            .child(field(
                t!("tool-dir"),
                "tool-dir",
                &self.dir,
                folder_button("tool-find-dir", &self.dir, false),
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(div().w(px(200.)).flex_none().child(t!("tool-icon")))
                    .child(h_flex().flex_1().flex_wrap().child(own).children(pictures)),
            )
            .child(div().text_sm().text_color(c.dim).child(t!("tool-help")))
    }

    fn set_icon(&mut self, name: &str, cx: &mut Context<Self>) {
        self.keep(cx);
        if let Some(Tool::Program(p)) = self.list.get_mut(self.at) {
            p.icon = name.into();
        }
        cx.notify();
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let row = |id: (&'static str, usize), on: bool, icon: AnyElement, text: String| {
            h_flex()
                .id(id)
                .h(px(24.))
                .flex_none()
                .px_2()
                .gap_2()
                .cursor_pointer()
                .when(on, |d| d.bg(c.cursor).text_color(c.cursor_text))
                .child(icon)
                .child(div().flex_1().min_w_0().truncate().child(text))
        };
        let list = |id: &'static str| {
            v_flex()
                .id(id)
                .test_support()
                .h(px(260.))
                .border_1()
                .border_color(c.border)
                .bg(c.panel)
                .overflow_y_scroll()
        };
        let mut offered = Vec::new();
        for (i, command) in self.found(cx).into_iter().enumerate() {
            let icon = command_icon(command, cx).map(|i| i.size(px(16.)).into_any_element());
            let icon = icon.unwrap_or_else(|| div().into_any_element());
            let r = row(("offered", i), i == self.from, icon, command_name(command));
            offered.push(r.on_click(cx.listener(move |e, click: &ClickEvent, w, cx| {
                e.from = i;
                if click.click_count() == 2 {
                    e.add_chosen(w, cx);
                }
                cx.notify();
            })));
        }
        let app = self.app.clone();
        let mut used = Vec::new();
        for (i, t) in self.list.iter().enumerate() {
            let icon = app.update(cx, |a, cx| a.tool_icon(t, px(16.), cx));
            let text = match t {
                Tool::Line => "────────".to_string(),
                Tool::Command(c) => command_name(*c),
                Tool::Program(p) => title(p),
            };
            let icon = icon.unwrap_or_else(|_| div().into_any_element());
            let r = row(("used", i), i == self.at, icon, text);
            used.push(r.on_click(cx.listener(move |e, _, w, cx| {
                e.keep(cx);
                e.show(i, w, cx);
            })));
        }
        let program = match self.list.get(self.at) {
            Some(Tool::Program(p)) => Some(p.clone()),
            _ => None,
        };
        let button = |id: &'static str, label: String| Button::new(id).small().label(label);
        let (last, any) = (self.list.len().saturating_sub(1), !self.list.is_empty());
        let this = cx.weak_entity();
        let sizes = Config::ICON_SIZES;
        let size = dropdown(
            "tool-size",
            sizes.iter().map(|s| s.to_string()).collect(),
            sizes.iter().position(|s| *s == self.size).unwrap_or(1),
            move |i, _, cx| {
                let _ = this.update(cx, |e, cx| {
                    e.size = sizes[i];
                    cx.notify();
                });
            },
        );
        let half = || v_flex().flex_1().min_w_0().gap_2();
        let left = half()
            .child(h_flex().h(px(26.)).child(Input::new(&self.filter).id("tool-filter").small()))
            .child(list("tool-offered").children(offered))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        button("tool-add", t!("add"))
                            .on_click(cx.listener(|e, _, w, cx| e.add_chosen(w, cx))),
                    )
                    .child(
                        button("tool-line", t!("tool-line"))
                            .on_click(cx.listener(|e, _, w, cx| e.add(Tool::Line, w, cx))),
                    )
                    .child(button("tool-program", t!("tool-program")).on_click(cx.listener(
                        |e, _, w, cx| e.add(Tool::Program(ToolProgram::default()), w, cx),
                    ))),
            );
        let right = half()
            .child(h_flex().h(px(26.)).child(t!("tool-used")))
            .child(list("tool-used").track_scroll(&self.scroll).children(used))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        button("tool-up", t!("move-up"))
                            .disabled(self.at == 0)
                            .on_click(cx.listener(|e, _, w, cx| e.shift(true, w, cx))),
                    )
                    .child(
                        button("tool-down", t!("move-down"))
                            .disabled(self.at >= last)
                            .on_click(cx.listener(|e, _, w, cx| e.shift(false, w, cx))),
                    )
                    .child(
                        button("tool-away", t!("remove"))
                            .disabled(!any)
                            .on_click(cx.listener(|e, _, w, cx| e.remove(w, cx))),
                    ),
            );
        v_flex()
            .gap_3()
            .child(h_flex().items_start().gap_3().child(left).child(right))
            .children(program.map(|p| self.program(&p, cx)))
            .child(h_flex().gap_2().child(t!("icon-size")).child(size).child(div().flex_1()).child(
                button("tool-usual", t!("tool-usual")).on_click(cx.listener(|e, _, w, cx| {
                    e.list = usual();
                    e.size = uc_core::config::Bars::default().tool_size;
                    e.show(0, w, cx);
                })),
            ))
    }
}

/// `at` is the button that the mouse has chosen.
pub fn edit(
    a: &mut Commander,
    at: Option<usize>,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    let this = cx.entity();
    let (list, size) = (a.tools(), a.config.bars.tool_size);
    let editor = cx.new(|cx| {
        let mut input = || cx.new(|cx| InputState::new(window, cx));
        let (name, command, dir) = (input(), input(), input());
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("filter")));
        let typed = cx.subscribe(&filter, |e: &mut Editor, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                e.from = 0;
                cx.notify();
            }
        });
        let mut e = Editor {
            app: this.downgrade(),
            offered: for_tools(cx),
            at: list.len(),
            list,
            from: 0,
            size,
            filter,
            name,
            command,
            dir,
            scroll: ScrollHandle::new(),
            _typed: typed,
        };
        e.show(at.unwrap_or(usize::MAX), window, cx);
        e
    });
    Form::new(t!("bar-tools"))
        .width(760.)
        .field(form::view(editor.clone()))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, _, window, cx| {
            let (list, size) = editor.update(cx, |e, cx| {
                e.keep(cx);
                // A button without a command would do nothing.
                let empty = |t: &Tool| matches!(t, Tool::Program(p) if p.command.is_empty());
                let list = e.list.iter().filter(|t| !empty(t)).cloned().collect::<Vec<_>>();
                (list, e.size)
            });
            this.update(cx, |a, cx| {
                a.config.bars.tool_size = size;
                a.set_tools(&list, window, cx);
            });
            Ok(())
        });
}
