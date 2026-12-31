//! Pop-up menus: main menu, volumes, favourites, context menu of files.

use crate::{
    commander::{Commander, Goto, command_name},
    hotlist, keys,
    pane::MENU_BAR,
    prelude::*,
};
use std::{ops::Range, rc::Rc};
use uc_archive::ArchiveKind;
use uc_core::{
    FileEntry, VfsCapabilities,
    config::HotDir,
    keymap::{Command, Command::*, Os},
    panel::SortKey,
};
use uc_io::hash::Algorithm;

pub struct OpenMenu {
    pub at: Point<Pixels>,
    pub menu: Entity<PopupMenu>,
    /// Which one of the menu bar it is.
    pub main: Option<usize>,
    _dismissed: Subscription,
}

type Run = Rc<dyn Fn(&mut Commander, &mut Window, &mut Context<Commander>)>;

/// An icon and its colour.
pub type Picture = (IconName, Hsla);

#[derive(Clone)]
pub enum Entry {
    Item { label: String, hint: String, checked: bool, icon: Option<Picture>, run: Run },
    Sub(String, Vec<Entry>),
    Separator,
}

pub fn item(
    label: impl Into<String>,
    hint: impl Into<String>,
    checked: bool,
    run: impl Fn(&mut Commander, &mut Window, &mut Context<Commander>) + 'static,
) -> Entry {
    Entry::Item { label: label.into(), hint: hint.into(), checked, icon: None, run: Rc::new(run) }
}

/// Commands by menu; `None` is a separator. The last menu is on the right.
const MAIN: &[(&str, &[Option<Command>])] = &[
    (
        "menu-files",
        &[
            Some(View),
            Some(Edit),
            Some(Copy),
            Some(Move),
            Some(RenameInline),
            Some(MakeDir),
            Some(NewFile),
            Some(Delete),
            Some(DeletePermanent),
            None,
            Some(ClipCopy),
            Some(ClipCut),
            Some(ClipPaste),
            Some(CopyHere),
            Some(CreateLink),
            None,
            Some(ViewExternal),
            Some(OpenWith),
            Some(Permissions),
            Some(Properties),
            Some(MultiRename),
            Some(CompareContent),
            None,
            Some(Pack),
            Some(Unpack),
            Some(TestArchive),
            Some(ArchiveNames),
            None,
            Some(SplitFile),
            Some(CombineFiles),
            Some(Checksum),
            Some(VerifyChecksum),
            Some(OccupiedSpace),
            None,
            Some(Quit),
        ],
    ),
    (
        "menu-mark",
        &[
            Some(SelectMask),
            Some(UnselectMask),
            Some(SelectAll),
            Some(UnselectAll),
            Some(InvertSelection),
            Some(SelectSameExt),
            Some(UnselectSameExt),
            Some(SelectSameName),
            Some(SelectFiles),
            Some(SelectDirs),
            None,
            Some(NextMarked),
            Some(PrevMarked),
            None,
            Some(SaveSelection),
            Some(RestoreSelection),
            Some(SelectionToFile),
            Some(SelectionFromFile),
            Some(SelectionFromClip),
            Some(CompareDirs),
            None,
            Some(CopyNames),
            Some(CopyPaths),
        ],
    ),
    (
        "menu-commands",
        &[
            Some(Search),
            Some(SyncDirs),
            Some(DirSizes),
            Some(Transfers),
            Some(Terminal),
            None,
            Some(DirTree),
            Some(Hotlist),
            Some(DirHistory),
            Some(HistoryBack),
            Some(HistoryForward),
            Some(EditPath),
            Some(TrashCan),
            None,
            Some(SwapPanels),
            Some(SamePath),
            Some(SyncBrowsing),
        ],
    ),
    (
        "menu-net",
        &[Some(Connections), Some(Disconnect), Some(ServerCommand), Some(MapDrive), Some(Import)],
    ),
    (
        "menu-show",
        &[
            Some(ViewBrief),
            Some(ViewFull),
            Some(ViewThumbs),
            Some(TreePanel),
            Some(QuickView),
            Some(BranchView),
            Some(BranchMarked),
            None,
            Some(ToggleHidden),
            Some(OnlyMarked),
            Some(QuickFilter),
            None,
            Some(SortName),
            Some(SortExt),
            Some(SortDate),
            Some(SortSize),
            Some(SortNone),
            Some(SortReverse),
            None,
            Some(NewTab),
            Some(CloseTab),
            Some(CloseAllTabs),
            Some(TabList),
            None,
            Some(Refresh),
        ],
    ),
    ("menu-options", &[Some(Settings), Some(ToolBar), Some(ToggleTheme)]),
    ("menu-help", &[Some(Manual), Some(Help), None, Some(CheckUpdates), Some(About)]),
];

const CONTEXT: &[Option<Command>] = &[
    Some(Open),
    Some(OpenWith),
    Some(PackageContents),
    Some(OpenInNewTab),
    Some(View),
    Some(Edit),
    Some(CompareContent),
    None,
    Some(ClipCopy),
    Some(ClipCut),
    Some(ClipPaste),
    None,
    Some(Copy),
    Some(Move),
    Some(RenameInline),
    Some(MultiRename),
    Some(CreateLink),
    Some(Delete),
    None,
    Some(Pack),
    Some(Unpack),
    Some(TestArchive),
    Some(CombineFiles),
    Some(Checksum),
    Some(VerifyChecksum),
    None,
    Some(OccupiedSpace),
    Some(CopyNames),
    Some(CopyPaths),
    Some(Permissions),
    Some(Properties),
];

const EMPTY_CONTEXT: &[Option<Command>] = &[
    Some(ClipPaste),
    Some(MakeDir),
    Some(NewFile),
    Some(Refresh),
    None,
    Some(SelectAll),
    Some(DirSizes),
    None,
    Some(Terminal),
    Some(EditPath),
];

/// What the panels can do.
struct Place {
    here: VfsCapabilities,
    there: VfsCapabilities,
    local: bool,
    /// A ZIP, where files can be deleted and renamed.
    zip: bool,
}

fn makes_sense(c: Command, items: &[FileEntry], at: &Place) -> bool {
    let file = |e: &FileEntry| !e.meta.kind.is_dir_like() && !e.meta.kind.is_special();
    let one = match items {
        [e] => Some(e),
        _ => None,
    };
    let name = |e: &FileEntry| e.name.to_string_lossy().into_owned();
    match c {
        Open => one.is_some(),
        PackageContents => {
            let package = |e: &FileEntry| e.path.as_local().is_some_and(uc_io::is_package);
            at.local && one.is_some_and(|e| e.meta.kind.is_dir_like() && package(e))
        }
        View | ViewExternal | Edit => one.is_some_and(file),
        CompareContent => items.len() == 2 && items.iter().all(file),
        Copy => at.there.write || at.here.write,
        Move => at.here.write && (at.there.write || at.here.rename),
        ClipCut => at.here.write,
        ClipPaste => at.here.write && !at.here.virtual_list || at.zip,
        OpenWith => one.is_some_and(file),
        OpenInNewTab => one.is_some_and(|e| e.meta.kind.is_dir_like()),
        CreateLink => one.is_some() && at.local,
        RenameInline => (at.here.rename || at.zip) && one.is_some(),
        MultiRename => at.here.rename && items.len() > 1,
        Delete => at.here.write || at.zip,
        MakeDir | NewFile => at.here.write && !at.here.virtual_list || at.zip,
        Pack => at.here.write || at.there.write,
        CombineFiles => one.is_some_and(|e| file(e) && uc_ops::split::is_first(&name(e))),
        Unpack | TestArchive => {
            items.iter().all(|e| file(e) && ArchiveKind::from_name(&name(e)).is_some())
        }
        Checksum => items.iter().any(|e| file(e) || e.meta.is_dir()),
        VerifyChecksum => {
            one.is_some_and(|e| file(e) && Algorithm::from_extension(&e.split_name().1).is_some())
        }
        Permissions => {
            let known = |e: &FileEntry| e.meta.mode.is_some() || e.meta.attributes.is_some();
            items.iter().any(known) && (at.here.chmod || at.here.chown || at.local)
        }
        Properties => at.local && cfg!(windows),
        Terminal => at.local,
        _ => true,
    }
}

/// Has this system the command?
pub fn is_here(c: &Command) -> bool {
    match c {
        Properties | MapDrive => cfg!(windows),
        PackageContents => cfg!(target_os = "macos"),
        CheckUpdates => crate::updates::available(),
        _ => true,
    }
}

/// What the tool bar can have, in the order of the menus: commands with a
/// picture, without those that only work with something just chosen.
pub fn for_tools(cx: &App) -> Vec<Command> {
    let menus = MAIN.iter().flat_map(|(_, list)| list.iter().copied().flatten());
    let all = [GoUp, GoRoot].into_iter().chain(menus);
    all.filter(|c| is_here(c) && picture(*c, cx).is_some()).collect()
}

/// Lines only between groups, none at the ends and no two together.
fn without_loose_lines(list: &[Option<Command>]) -> Vec<Option<Command>> {
    let mut out: Vec<Option<Command>> = Vec::new();
    for c in list {
        if c.is_some() || out.last().is_some_and(Option::is_some) {
            out.push(*c);
        }
    }
    if out.last().is_some_and(Option::is_none) {
        out.pop();
    }
    out
}

/// The buttons of the tool bar, in groups.
pub const TOOLS: &[&[Command]] = &[
    &[Refresh],
    &[ViewBrief, ViewFull, ViewThumbs, QuickView, BranchView],
    &[HistoryBack, HistoryForward, Hotlist],
    &[Pack, Unpack],
    &[Connections],
    &[Search, MultiRename, SyncDirs, CompareContent],
    &[Terminal],
    &[ToggleTheme, Settings],
];

/// Picture of a command. The colour tells what kind of command it is.
pub fn picture(command: Command, cx: &App) -> Option<Picture> {
    let c = colors(cx);
    Some(match command {
        Refresh => (IconName::RefreshCw, c.blue),
        HistoryBack => (IconName::ArrowLeft, c.blue),
        HistoryForward => (IconName::ArrowRight, c.blue),
        DirHistory => (IconName::RotateCcwClock, c.blue),
        ViewBrief => (IconName::Columns3, c.blue),
        ViewFull => (IconName::TableProperties, c.blue),
        QuickView => (IconName::PanelRight, c.blue),
        BranchView => (IconName::ListTree, c.blue),
        ViewThumbs => (IconName::Images, c.blue),
        SwapPanels => (IconName::ArrowLeftRight, c.blue),
        NewTab => (IconName::Plus, c.blue),
        CloseTab => (IconName::X, c.blue),
        TabList => (IconName::Layers, c.blue),
        GoUp => (IconName::FolderUp, c.gold),
        GoRoot => (IconName::FolderRoot, c.gold),
        EditPath => (IconName::FolderPen, c.gold),
        SamePath => (IconName::Equal, c.blue),
        SyncBrowsing => (IconName::Link2, c.blue),
        TreePanel => (IconName::PanelLeft, c.gold),
        ToggleHidden => (IconName::EyeOff, c.blue),
        SortName => (IconName::ArrowDownAZ, c.blue),
        SortExt => (IconName::FileType, c.blue),
        SortDate => (IconName::CalendarArrowDown, c.blue),
        SortSize => (IconName::ArrowDownWideNarrow, c.blue),
        DirSizes => (IconName::Sigma, c.blue),
        TrashCan => (IconName::Recycle, c.exec),
        ViewExternal => (IconName::ScanEye, c.blue),
        ToolBar => (IconName::Wrench, c.dim),
        Open | PackageContents => (IconName::FolderOpen, c.gold),
        MakeDir => (IconName::FolderPlus, c.gold),
        Hotlist => (IconName::Star, c.gold),
        View => (IconName::Eye, c.blue),
        Edit => (IconName::Pencil, c.gold),
        Copy => (IconName::Copy, c.blue),
        Move => (IconName::FolderInput, c.blue),
        RenameInline | MultiRename => (IconName::TextCursorInput, c.archive),
        Delete | DeletePermanent => (IconName::Trash, c.error),
        Permissions => (IconName::KeyRound, c.gold),
        Properties => (IconName::Info, c.blue),
        MapDrive => (IconName::Network, c.blue),
        CompareContent => (IconName::FileDiff, c.archive),
        Pack => (IconName::PackagePlus, c.gold),
        Unpack => (IconName::PackageOpen, c.gold),
        Checksum => (IconName::Hash, c.dim),
        VerifyChecksum => (IconName::ShieldCheck, c.exec),
        SelectMask | SelectAll => (IconName::SquareCheck, c.error),
        UnselectMask | UnselectAll => (IconName::Square, c.error),
        InvertSelection => (IconName::SquareDashed, c.error),
        CopyNames | CopyPaths => (IconName::Clipboard, c.dim),
        ClipCopy => (IconName::ClipboardCopy, c.blue),
        ClipCut => (IconName::Scissors, c.blue),
        ClipPaste => (IconName::ClipboardPaste, c.blue),
        CopyHere => (IconName::CopyPlus, c.blue),
        NewFile => (IconName::FilePlus, c.gold),
        CreateLink => (IconName::Link, c.link),
        OpenWith => (IconName::AppWindow, c.gold),
        OpenInNewTab => (IconName::Plus, c.blue),
        CompareDirs => (IconName::Columns2, c.archive),
        SaveSelection => (IconName::Bookmark, c.error),
        RestoreSelection => (IconName::Undo2, c.error),
        OnlyMarked => (IconName::ListChecks, c.error),
        TestArchive => (IconName::PackageCheck, c.gold),
        OccupiedSpace => (IconName::ChartPie, c.blue),
        DirTree => (IconName::FolderTree, c.gold),
        SplitFile => (IconName::Scissors, c.dim),
        CombineFiles => (IconName::Combine, c.dim),
        Search => (IconName::Search, c.blue),
        SyncDirs => (IconName::FolderSync, c.exec),
        Transfers => (IconName::ListTodo, c.blue),
        Terminal => (IconName::Terminal, c.dim),
        Connections => (IconName::Server, c.link),
        Disconnect => (IconName::Unplug, c.link),
        Import => (IconName::Import, c.link),
        QuickFilter => (IconName::ListFilter, c.blue),
        ToggleTheme => (IconName::SunMoon, c.gold),
        Settings => (IconName::Settings, c.dim),
        Manual => (IconName::BookOpen, c.blue),
        Help => (IconName::Keyboard, c.dim),
        CheckUpdates => (IconName::Download, c.blue),
        About => (IconName::Info, c.blue),
        Quit => (IconName::LogOut, c.dim),
        _ => return None,
    })
}

pub fn command_icon(command: Command, cx: &App) -> Option<Icon> {
    picture(command, cx).map(|(icon, color)| Icon::from(icon).text_color(color))
}

/// Name of a menu and the place of the letter that opens it with Alt.
fn menu_title(i: usize) -> (String, Option<Range<usize>>) {
    let s = title(MAIN[i].0);
    match s.split_once('&') {
        Some((a, b)) => {
            let letter = b.chars().next().map(|c| a.len()..a.len() + c.len_utf8());
            (format!("{a}{b}"), letter)
        }
        None => (s, None),
    }
}

/// `t!` wants literal keys; this keeps them where the test can see them.
fn title(key: &str) -> String {
    uc_i18n::translate(key, &[])
}

fn fill(
    mut menu: PopupMenu,
    entries: Rc<Vec<Entry>>,
    app: Entity<Commander>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    // The library would scroll long menus although there is room for them.
    menu = menu.max_h(window.viewport_size().height - MENU_BAR - px(8.));
    for e in entries.iter() {
        menu = match e {
            Entry::Separator => menu.separator(),
            Entry::Item { label, hint, checked, icon, run } => {
                let (l, h, run, app) = (label.clone(), hint.clone(), run.clone(), app.clone());
                menu.item(
                    PopupMenuItem::element(move |_, cx| {
                        h_flex()
                            .w_full()
                            .gap_6()
                            .justify_between()
                            .child(l.clone())
                            .child(div().text_color(colors(cx).dim).child(h.clone()))
                    })
                    .accessibility_label(label.clone())
                    .when_some(*icon, |m, (i, color)| m.icon(Icon::from(i).text_color(color)))
                    .checked(*checked)
                    .on_click(move |_, window, cx| {
                        let (run, app) = (run.clone(), app.clone());
                        window.defer(cx, move |window, cx| {
                            app.update(cx, |a, cx| {
                                // A dialog gives the focus back to where it
                                // was: that must not be the menu.
                                a.menu_closed(window, cx);
                                run(a, window, cx)
                            })
                        });
                    }),
                )
            }
            Entry::Sub(label, inner) => {
                let (inner, app) = (Rc::new(inner.clone()), app.clone());
                menu.submenu(label.clone(), window, cx, move |m, w, cx| {
                    fill(m, inner.clone(), app.clone(), w, cx)
                })
            }
        };
    }
    menu
}

fn is_function_key(k: &str) -> bool {
    k.strip_prefix('f').is_some_and(|n| n.parse::<u8>().is_ok())
}

impl Commander {
    pub fn shortcut(&self, c: Command) -> String {
        // Function keys are what the users of such programs look for.
        self.keymap
            .chords(c)
            .min_by_key(|k| !is_function_key(&k.key))
            .map(keys::label)
            .unwrap_or_default()
    }

    /// Commands that switch something and are on now.
    pub fn is_on(&self, c: Command) -> bool {
        let sort = self.here().sort;
        match c {
            QuickView => self.quick_view.is_some(),
            BranchView => self.here().branch && self.here().branch_of.is_none(),
            BranchMarked => self.here().branch_of.is_some(),
            SyncBrowsing => self.together,
            ToggleHidden => self.config.show_hidden,
            OnlyMarked => self.here().only_marked(),
            ViewBrief => self.here().brief && !self.here().thumbs,
            ViewThumbs => self.here().brief && self.here().thumbs,
            TreePanel => self.tree.is_some(),
            ViewFull => !self.here().brief,
            SortName => sort.key == SortKey::Name,
            SortExt => sort.key == SortKey::Ext,
            SortDate => sort.key == SortKey::Date,
            SortSize => sort.key == SortKey::Size,
            SortNone => sort.key == SortKey::None,
            SortReverse => sort.descending,
            _ => false,
        }
    }

    fn command_entry(&self, c: Command, cx: &App) -> Entry {
        let on = self.is_on(c);
        // Of what is switched on, the menu shows the check mark.
        let icon = picture(c, cx).filter(|_| !on);
        let run: Run = Rc::new(move |a, w, cx| a.run(c, w, cx));
        Entry::Item { label: command_name(c), hint: self.shortcut(c), checked: on, icon, run }
    }

    fn command_entries(&self, list: &[Option<Command>], cx: &App) -> Vec<Entry> {
        list.iter()
            .filter(|c| c.as_ref().is_none_or(is_here))
            .map(|c| c.map_or(Entry::Separator, |c| self.command_entry(c, cx)))
            .collect()
    }

    pub fn show_menu(
        &mut self,
        at: Point<Pixels>,
        entries: Vec<Entry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (app, entries) = (cx.entity(), Rc::new(entries));
        let menu =
            PopupMenu::build(window, cx, move |m, w, cx| fill(m, entries.clone(), app, w, cx));
        let sub = cx.listen(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.menu_closed(window, cx);
        });
        menu.read(cx).focus_handle(cx).focus(window, cx);
        self.volume_menu = None;
        self.menu = Some(OpenMenu { at, menu, main: None, _dismissed: sub });
        cx.notify();
    }

    fn menu_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_some() && !window.has_active_dialog(cx) {
            self.sides[self.active].focus.focus(window, cx);
        }
        cx.notify();
    }

    fn menu_button(&self, i: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (name, letter) = menu_title(i);
        let open = self.menu.as_ref().is_some_and(|m| m.main == Some(i));
        let line = UnderlineStyle { thickness: px(1.), ..Default::default() };
        let underline = HighlightStyle { underline: Some(line), ..Default::default() };
        // macOS has no such letters.
        let letter = letter.filter(|_| Os::CURRENT != Os::Mac);
        let this = cx.weak_entity();
        div()
            .relative()
            .child(
                Button::new(("menu", i))
                    .ghost()
                    .xsmall()
                    .selected(open)
                    .child(StyledText::new(name).with_highlights(letter.map(|r| (r, underline))))
                    .on_click(cx.listener(move |a, _, w, cx| a.open_main_menu(i, w, cx))),
            )
            // With one menu open, pointing at another one opens that.
            .on_mouse_move(cx.listener(move |a, _, w, cx| {
                if a.menu.as_ref().is_some_and(|m| m.main.is_some_and(|n| n != i)) {
                    a.open_main_menu(i, w, cx);
                }
            }))
            .child(
                canvas(
                    move |b, _, cx| {
                        let _ = this.update(cx, |a, _| {
                            a.menu_at.resize(MAIN.len(), Point::default());
                            a.menu_at[i] = b.bottom_left();
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
    }

    pub fn menu_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let last = MAIN.len() - 1;
        h_flex()
            .h(MENU_BAR)
            .px_1()
            .bg(colors(cx).bar)
            .children((0..last).map(|i| self.menu_button(i, cx).into_any_element()))
            .child(div().flex_1())
            .child(self.menu_button(last, cx))
    }

    /// Alt with a letter opens a menu; arrows go from one to the next.
    pub fn menu_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = keys::chord(&e.keystroke);
        if let Some(side) = self.volume_menu.filter(|_| self.menu.is_some())
            && let Some(letter) = keys::typed(&e.keystroke)
            && let Some(v) = self.volume_by_letter(letter)
        {
            cx.stop_propagation();
            self.menu_closed(window, cx);
            return self.go_volume(side, &v, window, cx);
        }
        let open = self.menu.as_ref().and_then(|m| m.main);
        let n = MAIN.len();
        let i = match (k.key.as_str(), open) {
            ("left", Some(i)) => Some((i + n - 1) % n),
            ("right", Some(i)) => Some((i + 1) % n),
            (key, _) if k.alt && !(k.ctrl || k.shift || k.cmd) && Os::CURRENT != Os::Mac => (0..n)
                .find(|i| {
                    let (name, letter) = menu_title(*i);
                    letter.is_some_and(|r| name[r].to_lowercase() == key)
                }),
            _ => None,
        };
        if let Some(i) = i {
            cx.stop_propagation();
            self.open_main_menu(i, window, cx);
        }
    }

    pub fn open_main_menu(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.command_entries(MAIN[i].1, cx);
        let at = self.menu_at.get(i).copied().unwrap_or_default();
        self.show_menu(at, entries, window, cx);
        if let Some(m) = &mut self.menu {
            m.main = Some(i);
        }
    }

    /// Only what can be done with the marked files, or with the directory when
    /// nothing is under the cursor.
    pub fn context_menu(
        &mut self,
        empty: bool,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vfs = &self.here().vfs;
        let place = Place {
            here: vfs.capabilities(),
            there: self.panel(1 - self.active).vfs.capabilities(),
            local: vfs.local_path(&self.here().path).is_some(),
            zip: self.archive(vfs).is_some_and(|a| a.can_change()),
        };
        let items = if empty { Vec::new() } else { self.here().targets() };
        let list = if items.is_empty() { EMPTY_CONTEXT } else { CONTEXT };
        let list: Vec<_> = list
            .iter()
            .copied()
            .filter(|c| c.is_none_or(|c| makes_sense(c, &items, &place)))
            .collect();
        let mut entries = self.command_entries(&without_loose_lines(&list), cx);
        let paths: Option<Vec<_>> = if items.is_empty() {
            self.local_dir(self.active).map(|d| vec![d])
        } else {
            items.iter().map(|e| self.here().vfs.local_path(&e.path)).collect()
        };
        if let Some(paths) = paths.filter(|_| cfg!(windows)) {
            entries.push(Entry::Separator);
            entries.push(item(t!("system-menu"), "", false, move |_, w, cx| {
                crate::volumes::system_menu(paths.clone(), at, w, cx)
            }));
        }
        self.show_menu(at, entries, window, cx);
    }

    pub fn history_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        let (id, path) = (self.here().vfs.id(), self.here().path.clone());
        let mut entries: Vec<Entry> = self
            .recent
            .iter()
            .filter(|(v, p)| *p != path || v.id() != id)
            .map(|(v, p)| {
                let (vfs, path) = (v.clone(), p.clone());
                item(format!("{}{p}", v.label()), "", false, move |a, w, cx| {
                    a.go(side, vfs.clone(), path.clone(), Goto::Normal(None), w, cx)
                })
            })
            .collect();
        if entries.is_empty() {
            entries.push(item(t!("history-empty"), "", false, |_, _, _| {}));
        }
        let at = self.below_header(side, window);
        self.show_menu(at, entries, window, cx);
    }

    pub fn hotlist_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_config(window, cx);
        let side = self.active;
        fn insert(level: &mut Vec<Entry>, name: &str, e: Entry) {
            match name.split_once('/') {
                Some((group, rest)) if !group.is_empty() && !rest.is_empty() => {
                    let i = level.iter().position(|x| matches!(x, Entry::Sub(l, _) if l == group));
                    let i = i.unwrap_or_else(|| {
                        level.push(Entry::Sub(group.into(), Vec::new()));
                        level.len() - 1
                    });
                    if let Entry::Sub(_, inner) = &mut level[i] {
                        insert(inner, rest, e);
                    }
                }
                _ => level.push(e),
            }
        }
        let mut entries = Vec::new();
        for h in &self.config.hotlist {
            let to = h.clone();
            let last = h.name.rsplit('/').find(|n| !n.is_empty()).unwrap_or(&h.name).to_string();
            let e =
                item(last, hotlist::shown(h), false, move |a, w, cx| a.go_hot(side, &to, w, cx));
            insert(&mut entries, &h.name, e);
        }
        if !entries.is_empty() {
            entries.push(Entry::Separator);
        }
        if let Some(place) = self.hot_place(side) {
            let same = |h: &HotDir| h.path == place.path && h.server == place.server;
            if self.config.hotlist.iter().any(same) {
                entries.push(item(t!("hotlist-remove"), "", false, move |a, w, cx| {
                    let p = &place;
                    a.config.hotlist.retain(|h| (&h.path, &h.server) != (&p.path, &p.server));
                    a.save_config(w, cx);
                }));
            } else {
                entries.push(item(t!("hotlist-add"), "", false, move |_, w, cx| {
                    hotlist::add(place.clone(), w, cx)
                }));
            }
        }
        if !self.config.hotlist.is_empty() {
            entries.push(item(t!("hotlist-edit"), "", false, hotlist::edit));
        }
        let at = self.below_header(side, window);
        self.show_menu(at, entries, window, cx);
    }

    pub fn tab_menu(
        &mut self,
        side: usize,
        i: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = &self.sides[side].tabs.items[i];
        let (locked, roams) = (tab.locked, tab.home.is_some());
        let set = move |on: bool, roams: bool| {
            move |a: &mut Commander, w: &mut Window, cx: &mut Context<Commander>| {
                let p = &mut a.sides[side].tabs.items[i];
                p.locked = on;
                p.home = (on && roams).then(|| (p.vfs.clone(), p.path.clone()));
                a.save_state(Some(w), cx);
                cx.notify();
            }
        };
        let fixed = locked && !roams;
        let mut entries = vec![
            item(t!("tab-lock"), "", fixed, set(!fixed, false)),
            item(t!("tab-lock-roams"), "", roams, set(!roams, true)),
            item(command_name(NewTab), self.shortcut(NewTab), false, move |a, w, cx| {
                a.focus_side(side, w, cx);
                a.run(NewTab, w, cx);
            }),
            item(command_name(CloseTab), self.shortcut(CloseTab), false, move |a, w, cx| {
                a.close_tab(side, i, w, cx)
            }),
            item(t!("tab-close-others"), "", false, move |a, w, cx| {
                a.sides[side].tabs.close_all(Some(i));
                a.tab_changed(side, w, cx);
            }),
        ];
        if roams {
            let back = item(t!("tab-home"), "", false, move |a, w, cx| a.tab_home(side, i, w, cx));
            entries.insert(2, back);
        }
        self.show_menu(at, entries, window, cx);
    }

    /// All tabs of the panel, for when there are too many to see.
    pub fn tab_list(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = &self.sides[side].tabs;
        let entry = |(i, p): (usize, &uc_core::panel::Panel)| {
            let text = format!("{}{}", p.vfs.label(), p.path);
            item(text, "", i == tabs.active, move |a, w, cx| {
                a.sides[side].tabs.active = i;
                a.focus_side(side, w, cx);
                a.tab_changed(side, w, cx);
            })
        };
        let entries = tabs.items.iter().enumerate().map(entry).collect();
        let at = self.below_header(side, window);
        self.show_menu(at, entries, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use uc_core::{FileKind, FileMetadata};

    #[test]
    fn the_context_menu_offers_what_makes_sense() {
        let e = |name: &str, kind| {
            let mut m = FileMetadata::new(kind, 1);
            m.mode = Some(0o644);
            FileEntry::new(uc_core::VfsPath::posix("/").join(name), m)
        };
        let all = VfsCapabilities {
            write: true,
            rename: true,
            chmod: true,
            ..VfsCapabilities::READ_ONLY
        };
        let at = |here, there| Place { here, there, local: true, zip: false };
        let offered = |items: &[FileEntry], at: &Place| -> Vec<Command> {
            CONTEXT.iter().flatten().copied().filter(|c| makes_sense(*c, items, at)).collect()
        };
        let here = at(all, all);
        let dir = offered(&[e("dir", FileKind::Dir)], &here);
        assert!(
            !dir.iter().any(|c| matches!(c, View | Edit | Unpack | VerifyChecksum | MultiRename))
        );
        assert!(dir.contains(&Open) && dir.contains(&Pack) && dir.contains(&Permissions));
        let text = offered(&[e("a.txt", FileKind::File)], &here);
        assert!(text.contains(&Edit) && !text.contains(&Unpack) && !text.contains(&CompareContent));
        assert!(offered(&[e("a.zip", FileKind::File)], &here).contains(&Unpack));
        assert!(offered(&[e("a.sha256", FileKind::File)], &here).contains(&VerifyChecksum));
        let two = offered(&[e("a", FileKind::File), e("b", FileKind::File)], &here);
        assert!(
            two.contains(&CompareContent) && two.contains(&MultiRename) && !two.contains(&Edit)
        );
        // Out of something that can only be read.
        let fixed = offered(&[e("a", FileKind::File)], &at(VfsCapabilities::READ_ONLY, all));
        assert!(fixed.contains(&Copy) && !fixed.iter().any(|c| matches!(c, Move | Delete)));
        assert_eq!(without_loose_lines(&[None, Some(Copy), None, None, Some(Move), None]).len(), 3);
    }
}
