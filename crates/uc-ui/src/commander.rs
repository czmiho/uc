//! The main window: state, navigation and the command dispatcher.

use crate::{
    connect::Connections,
    dialogs, form,
    form::Form,
    icons::FileIcons,
    jobs::{Show, Watch},
    keys,
    lister::Lister,
    marks,
    menus::OpenMenu,
    prelude::*,
    transfers,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};
use uc_archive::{ArchiveKind, ArchiveOptions, ArchiveVfs, OemCodepage};
use uc_core::{
    config::{
        self, Config, DateChoice, MarkButton, QuickSearch, SideState, State, TabState, ThemeChoice,
    },
    keymap::{Command, Keymap, Os, Profile},
    mask::Mask,
    panel::{DirSize, Panel, Rules, Sort, SortKey, Tabs},
    path::{behind_links, resolve},
    *,
};
use uc_io::{LocalVfs, Volume, launch};
use uc_ops::{JobManager, walk};

/// What the window starts with.
pub struct Start {
    /// Directory of the settings.
    pub dir: PathBuf,
    pub config: Config,
    pub config_problem: Option<String>,
    pub state: State,
    /// Left and right directory from the command line.
    pub paths: Vec<PathBuf>,
}

pub struct Side {
    pub tabs: Tabs,
    pub scroll: UniformListScrollHandle,
    /// The row of tabs, and the tab that was brought into sight last.
    pub tab_scroll: ScrollHandle,
    pub tab_shown: std::cell::Cell<(usize, usize)>,
    pub focus: FocusHandle,
    /// Number of the newest directory request; older answers are ignored.
    request: u64,
    /// The same for what takes several steps, such as opening an archive.
    /// Looking at the current directory again does not disturb it.
    pub journey: u64,
    /// Ends when the user goes elsewhere.
    pub opening: Work,
    /// Reading the list. A branch may take long.
    list: Work,
    pub loading: bool,
    /// On the way to another place; a refresh must not cancel that.
    navigating: bool,
    /// Where it goes along with the other side, until it is there.
    along: Option<VfsPath>,
    pub quick: String,
    pub filter: Option<Entity<InputState>>,
    pub path_edit: Option<Entity<InputState>>,
    pub rename: Option<(VfsPath, Entity<InputState>)>,
    pub space: Option<SpaceInfo>,
    pub watched: Option<crate::watch::Watched>,
    /// A directory is being read, also one that was changed by others.
    reading: bool,
    /// Start of a Shift+click range.
    /// From where to where a click with Shift has marked files.
    pub anchor: Option<(usize, usize)>,
    /// Room for the files, and the first column shown in the brief view.
    pub area: Size<Pixels>,
    pub first_column: usize,
    pub wheel: Pixels,
    /// Size of the font against the usual one.
    pub scale: f32,
    /// How many of the columns date and attributes are shown.
    pub room: u8,
    /// From the settings: size of the icons and width of a brief column.
    pub icon: Pixels,
    pub brief_width: Pixels,
}

/// Selecting with the right button.
pub struct RightDrag {
    pub side: usize,
    pub from: usize,
    pub on: bool,
    pub moved: bool,
}

/// The file that the user has in mind.
type Seen = Arc<parking_lot::Mutex<FileMetadata>>;

/// State of a file on this computer: time, size and which file it is. The time
/// alone does not tell about a file put there with an old one.
#[derive(Clone, Copy, PartialEq)]
struct Stamp(Option<std::time::SystemTime>, u64, Option<uc_core::FileId>);

impl Stamp {
    fn of(p: &Path) -> VfsResult<Self> {
        let m = LocalVfs.metadata(&VfsPath::local(p))?;
        Ok(Self(m.modified, m.size, m.id))
    }
}

/// A file opened from a server or an archive in an external program.
struct EditedCopy {
    copy: PathBuf,
    /// The version that the user was last asked about, and the one that is on
    /// the server.
    seen: Option<Stamp>,
    uploaded: Option<Stamp>,
    /// `None` where nothing can be stored back.
    origin: Option<Origin>,
    path: VfsPath,
    /// The version on the server that the copy was made from.
    base: Option<FileMetadata>,
    asking: bool,
}

/// Where a changed copy goes.
#[derive(Clone)]
enum Origin {
    Server(VfsRef),
    /// Opened again for storing: an archive that stays open would keep its
    /// unpacked content on the disk.
    Zip {
        file: (VfsRef, VfsPath),
        password: Option<String>,
        label: String,
        oem: OemCodepage,
    },
}

impl Origin {
    fn label(&self) -> String {
        match self {
            Self::Server(v) => v.label(),
            Self::Zip { label, .. } => label.clone(),
        }
    }
}

/// The version of a file that an upload would replace.
fn version_of(vfs: &dyn Vfs, path: &VfsPath) -> VfsResult<FileMetadata> {
    vfs.symlink_metadata(&behind_links(vfs, path)?)
}

impl EditedCopy {
    /// There are changes that exist only here.
    fn changed(&self) -> bool {
        match Stamp::of(&self.copy) {
            Ok(now) => Some(now) != self.uploaded,
            // What cannot be told is kept.
            Err(e) => e.kind != VfsErrorKind::NotFound,
        }
    }
}

pub struct Commander {
    pub window: AnyWindowHandle,
    pub dir: PathBuf,
    pub config: Config,
    config_writable: bool,
    stored: config::Shared<Config>,
    pub keymap: Keymap,
    pub sides: [Side; 2],
    pub active: usize,
    pub jobs: JobManager,
    pub watches: Vec<Watch>,
    pub ticking: bool,
    pub volumes: Vec<Volume>,
    pub volumes_asked: u64,
    /// The side whose list of volumes is open, as long as there is a menu.
    pub volume_menu: Option<usize>,
    pub menu: Option<OpenMenu>,
    pub icons: FileIcons,
    /// Where the items of the menu bar are.
    pub menu_at: Vec<Point<Pixels>>,
    /// Visited directories, the last one first.
    pub recent: Vec<(VfsRef, VfsPath)>,
    /// What was typed into the fields of dialogs, the last one first.
    fields: BTreeMap<String, Vec<String>>,
    pub right: Option<RightDrag>,
    pub held: Option<crate::pane::RightHold>,
    pub command_line: Entity<InputState>,
    history: Vec<String>,
    history_at: Option<usize>,
    /// Share of the left panel, and whether the line between is being moved.
    pub split: f32,
    pub splitting: bool,
    /// Both panels change their directories in the same way.
    pub together: bool,
    /// Widths of the columns, 0 for the usual one, and the one being changed
    /// with the place of the mouse.
    pub columns: [f32; 4],
    pub sizing: Option<(usize, Pixels)>,
    pub thumbs: crate::thumbs::Thumbs,
    /// The tree next to the panels.
    pub tree: Option<Entity<crate::tree::Tree>>,
    pub quick_view: Option<Entity<Lister>>,
    quick_view_request: u64,
    /// Only to find them; they belong to the panels and the history. An archive
    /// that has changed may be open in several versions.
    archives: Vec<(String, Weak<ArchiveVfs>)>,
    /// Those that were changed and could not be opened again yet.
    pub stale_archives: HashSet<String>,
    /// Chosen by the user for the names in an archive.
    pub encodings: HashMap<String, OemCodepage>,
    pub trashcan: Arc<dyn uc_io::trashcan::Trashcan>,
    pub net: Connections,
    /// Colours of files by name, from the settings.
    pub type_colors: Vec<(Mask, Hsla)>,
    /// What panels show and in which order.
    rules: Arc<Rules>,
    pub settings: Option<(AnyWindowHandle, WeakEntity<crate::settings::SettingsView>)>,
    edited: Vec<EditedCopy>,
    pub clip: Option<crate::clip::Clip>,
    pub copies: crate::clip::Copies,
    left_background: bool,
    quitting: bool,
    pub updates_checked: i64,
    _subscriptions: Vec<Subscription>,
}

/// The field with masks that the user has kept.
pub const KEPT_MASKS: &str = "masks";

/// How a directory was reached.
#[derive(Clone, PartialEq)]
pub enum Goto {
    Normal(Option<OsString>),
    History {
        forward: bool,
    },
    Refresh(Option<OsString>),
    /// Other programs have changed something; the user has asked for nothing.
    Quiet,
    /// The other panel went this way.
    Along,
    /// The directory of the panel is gone: here or further up.
    Nearest,
}

impl Side {
    pub fn is_read(&self) -> bool {
        !self.reading
    }

    /// Rows and columns of the brief view that fit in.
    pub fn grid(&self) -> (usize, usize) {
        let n = |a: Pixels, b: Pixels| ((a / b) as usize).max(1);
        let width = if self.pictures() { px(130.) } else { self.brief_width };
        (n(self.area.height, self.row()), n(self.area.width, width * self.scale))
    }

    /// Height of one file.
    pub fn row(&self) -> Pixels {
        let row = crate::pane::ROW.max(self.icon + px(4.));
        let one = if self.pictures() { crate::thumbs::SIDE + row + px(8.) } else { row };
        (one * self.scale).round()
    }

    /// Thumbnails are shown.
    pub fn pictures(&self) -> bool {
        let p = self.tabs.current();
        p.brief && p.thumbs
    }

    /// The list is not scrolled away from the cursor.
    pub fn sees_cursor(&self) -> bool {
        let p = self.tabs.current();
        if p.brief {
            let (rows, columns) = self.grid();
            return (self.first_column..self.first_column + columns).contains(&(p.cursor() / rows));
        }
        let scroll = &self.scroll.0.borrow().base_handle;
        let (top, height) = (-scroll.offset().y, scroll.bounds().size.height);
        let at = self.row() * p.cursor() as f32;
        // Nothing has been drawn yet.
        height <= px(0.) || at + self.row() > top && at < top + height
    }

    pub fn show_cursor(&mut self) {
        let p = self.tabs.current();
        if !p.brief {
            return self.scroll.scroll_to_item(p.cursor(), ScrollStrategy::Nearest);
        }
        let (rows, columns) = self.grid();
        let at = p.cursor() / rows;
        self.first_column = self.first_column.clamp((at + 1).saturating_sub(columns), at);
    }
}

impl Commander {
    pub fn new(start: Start, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let Start { dir, config, config_problem, state, paths } = start;
        let config = config.limited();
        let command_line = cx.new(|cx| InputState::new(window, cx));
        let mut subscriptions = vec![
            cx.listen(&command_line, window, |this, _, e: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { secondary: false, .. } = e {
                    this.run_command_line(window, cx);
                }
            }),
            // Files change while the user works in other programs.
            cx.observe_window_activation(window, |this, window, cx| {
                cx.notify();
                if window.is_window_active() {
                    this.load_volumes(window, cx);
                    for side in 0..2 {
                        let p = this.sides[side].tabs.current();
                        let vfs = &p.vfs;
                        let caps = vfs.capabilities();
                        // In a list of results each file would be asked for, and
                        // in a branch all directories.
                        let disk = caps.trash && !p.is_far() && !caps.remote;
                        if disk || this.archive(vfs).is_some() {
                            this.refresh(side, window, cx);
                        }
                    }
                }
            }),
        ];
        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.config.theme == ThemeChoice::System {
                this.apply_look(window, cx);
            }
        }));
        subscriptions.push(cx.on_app_quit(|this, cx| {
            this.save_state(None, cx);
            clean_temp(&this.unsaved_copies());
            #[cfg(target_os = "linux")]
            uc_io::clipboard::detach();
            crate::connect::finish_keychain();
            async {}
        }));
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let rules = Arc::new(Rules::of(&config));
        let side = |s: &SideState, fixed: &str, arg: Option<&PathBuf>| {
            let vfs: VfsRef = Arc::new(LocalVfs);
            let saved: &[TabState] = if config.startup.fixed { &[] } else { &s.tabs };
            let mut tabs: Vec<Panel> = saved
                .iter()
                .filter_map(|t| {
                    let mut p = Panel::new(vfs.clone(), VfsPath::decode(&t.path)?);
                    (p.sort, p.locked) = (t.sort, t.locked);
                    (p.brief, p.thumbs) = (t.brief, t.thumbs);
                    let home = t.home.as_deref().and_then(VfsPath::decode);
                    p.home = home.map(|h| (vfs.clone(), h));
                    Some(p)
                })
                .collect();
            let mut active = s.active;
            if let Some(a) = arg {
                let full = std::path::absolute(a).unwrap_or(a.clone());
                active = tabs.len();
                tabs.push(Panel::new(vfs.clone(), VfsPath::local(full)));
            }
            if tabs.is_empty() {
                let dir = match config.startup.fixed && !fixed.trim().is_empty() {
                    true => home.join(expand_home(fixed.trim())),
                    false => home.clone(),
                };
                let mut p = Panel::new(vfs, VfsPath::local(dir));
                // The look of the list stays as it was left.
                if let Some(t) = s.tabs.get(s.active) {
                    (p.sort, p.brief, p.thumbs) = (t.sort, t.brief, t.thumbs);
                }
                tabs.push(p);
            }
            for p in &mut tabs {
                p.show_hidden = config.show_hidden;
                p.set_rules(&rules);
            }
            Side {
                tabs: Tabs { active: active.min(tabs.len() - 1), items: tabs },
                scroll: UniformListScrollHandle::new(),
                tab_scroll: ScrollHandle::new(),
                tab_shown: Default::default(),
                focus: cx.focus_handle(),
                request: 0,
                journey: 0,
                loading: false,
                navigating: false,
                opening: Work::default(),
                list: Work::default(),
                along: None,
                quick: String::new(),
                filter: None,
                path_edit: None,
                rename: None,
                space: None,
                watched: None,
                reading: false,
                anchor: None,
                area: Size::default(),
                first_column: 0,
                wheel: px(0.),
                scale: 1.,
                room: 2,
                icon: px(16.),
                brief_width: px(210.),
            }
        };
        let sides = [
            side(&state.left, &config.startup.left, paths.first()),
            side(&state.right, &config.startup.right, paths.get(1)),
        ];
        let active = state.right_active as usize;
        for (i, s) in sides.iter().enumerate() {
            subscriptions.push(cx.on_focus_in(&s.focus, window, move |this, _, cx| {
                this.active = i;
                cx.notify();
            }));
        }
        sides[active].focus.focus(window, cx);
        #[cfg(target_os = "macos")]
        {
            crate::mac::init(&cx.entity(), cx);
            crate::mac::set_menu(cx);
        }
        window.on_window_should_close(cx, {
            let this = cx.weak_entity();
            move |window, cx| {
                this.update(cx, |this, cx| {
                    this.quit(window, cx);
                    false
                })
                .unwrap_or(true)
            }
        });

        let recent = state.recent_dirs.iter().filter_map(|p| VfsPath::decode(p));
        let recent = recent.map(|p| (Arc::new(LocalVfs) as VfsRef, p)).collect();
        let net = Connections::new(&dir, &config);
        let mut this = Self {
            encodings: HashMap::new(),
            trashcan: Arc::new(uc_io::trashcan::System),
            stored: config::Shared::new(dir.join("config.toml"), &config),
            window: window.window_handle(),
            keymap: Keymap::build(Profile::TotalCommander, Os::CURRENT, false, &Default::default())
                .0,
            dir,
            config_writable: config_problem.is_none(),
            config,
            sides,
            active,
            jobs: JobManager::default(),
            watches: Vec::new(),
            ticking: false,
            volumes: Vec::new(),
            volumes_asked: 0,
            volume_menu: None,
            menu: None,
            icons: FileIcons::default(),
            menu_at: Vec::new(),
            recent,
            fields: state.fields,
            right: None,
            held: None,
            command_line,
            history: state.command_history,
            history_at: None,
            split: state.split.filter(|s| (0.05..=0.95).contains(s)).unwrap_or(0.5),
            splitting: false,
            together: false,
            columns: state.columns.map(|w| if (20. ..2000.).contains(&w) { w } else { 0. }),
            sizing: None,
            thumbs: Default::default(),
            tree: None,
            quick_view: None,
            quick_view_request: 0,
            archives: Vec::new(),
            stale_archives: HashSet::new(),
            net,
            type_colors: Vec::new(),
            rules,
            settings: None,
            edited: Vec::new(),
            clip: None,
            copies: Default::default(),
            left_background: false,
            quitting: false,
            updates_checked: state.updates_checked,
            _subscriptions: subscriptions,
        };
        if let Some(e) = config_problem {
            let text = t!("config-broken", error = e);
            cx.later(window, move |_, window, cx| {
                form::message(t!("cmd-settings"), text, window, cx)
            });
        }
        this.apply_config(window, cx);
        this.tree = state.tree.then(|| this.new_tree(cx));
        #[cfg(target_os = "linux")]
        crate::clip::attach(window);
        this.watch_volumes(window, cx);
        this.watch_updates(window, cx);
        for i in 0..2 {
            this.refresh(i, window, cx);
        }
        this
    }

    /// Bring everything in line with `self.config`.
    pub fn apply_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let c = &self.config;
        uc_i18n::set_language(&c.language);
        let dates = match c.view.dates {
            DateChoice::Iso => format::DateStyle::Iso,
            DateChoice::System => format::DateStyle::of_locale(&uc_i18n::date_locale()),
        };
        format::set_styles(dates, c.view.seconds, c.view.sizes, c.view.units);
        self.type_colors = c
            .view
            .colors
            .iter()
            .filter_map(|t| Some((Mask::parse(&t.mask), rgb(t.rgb()?).into())))
            .collect();
        uc_archive::set_plugins(&c.plugins, &uc_core::config::data_dir().join("plugins"));
        self.net.vault.timeout = crate::connect::timeout(c.vault_lock_minutes);
        self.net.options.timeout = std::time::Duration::from_secs(c.net.timeout_seconds);
        self.recent.truncate(c.history.directories);
        self.fields
            .iter_mut()
            .filter(|(k, _)| *k != KEPT_MASKS)
            .for_each(|(_, l)| l.truncate(c.history.fields));
        let (hidden, scale) = (c.show_hidden, c.view.font_size as f32 / 13.);
        self.rules = Arc::new(Rules::of(c));
        for s in &mut self.sides {
            s.scale = scale;
            s.icon = px(c.view.icon_size as f32);
            s.brief_width = px(c.view.brief_width as f32);
            for p in &mut s.tabs.items {
                p.set_show_hidden(hidden);
                p.set_rules(&self.rules);
            }
        }
        self.watch_dirs(window, cx);
        self.tree_follows(cx);
        self.apply_look(window, cx);
        self.rebuild_keymap(window, cx);
        #[cfg(target_os = "macos")]
        crate::mac::set_menu(cx);
        cx.notify();
    }

    fn apply_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::theme::apply(self.config.theme, window.appearance(), cx);
        self.load_icons(cx);
        cx.notify();
    }

    /// Colours of the file lists.
    pub fn list_colors(&self, cx: &App) -> crate::theme::Colors {
        let v = &self.config.view;
        colors(cx).with(if cx.theme().is_dark() { &v.dark } else { &v.light })
    }

    /// A length in the file lists, which grow with their font.
    pub fn scaled(&self, p: Pixels) -> Pixels {
        (p * self.sides[0].scale).round()
    }

    /// Files are marked with the left button, the right one opens the menu.
    pub fn marks_with_left(&self) -> bool {
        match self.config.mark_with {
            MarkButton::Profile => self.config.keys.profile == Profile::Native,
            MarkButton::Left => true,
            MarkButton::Right => false,
        }
    }

    pub fn transfer_options(&self) -> uc_ops::TransferOptions {
        uc_ops::TransferOptions {
            io: self.config.io.clone(),
            retries: self.config.net.retries,
            ..Default::default()
        }
    }

    /// Visited directories, commands and values of fields. Masks that the user
    /// has kept on purpose stay.
    pub fn clear_history(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.recent.clear();
        self.history.clear();
        self.history_at = None;
        self.fields.retain(|k, _| k == KEPT_MASKS);
        self.save_state(Some(window), cx);
        cx.notify();
    }

    pub fn rebuild_keymap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let k = &self.config.keys;
        let (map, conflicts, errors) =
            Keymap::build(k.profile, Os::CURRENT, k.strict_ctrl, &k.overrides);
        self.keymap = map;
        let problems: Vec<String> = conflicts
            .iter()
            .map(|c| {
                t!(
                    "shortcut-conflict",
                    keys = keys::label(&c.chord),
                    kept = command_name(c.kept),
                    ignored = command_name(c.ignored)
                )
            })
            .chain(errors)
            .collect();
        if !problems.is_empty() {
            cx.later(window, move |_, window, cx| notify_error(problems.join("\n"), window, cx));
        }
    }

    // --- panels -------------------------------------------------------------

    pub fn panel(&self, side: usize) -> &Panel {
        self.sides[side].tabs.current()
    }
    pub fn panel_mut(&mut self, side: usize) -> &mut Panel {
        self.sides[side].tabs.current_mut()
    }
    pub fn here(&self) -> &Panel {
        self.panel(self.active)
    }
    pub fn here_mut(&mut self) -> &mut Panel {
        self.panel_mut(self.active)
    }

    /// File system and directory that operations on this side work with.
    pub fn place(&self, side: usize) -> (VfsRef, VfsPath) {
        let p = self.panel(side);
        match p.vfs.underlying() {
            Some(real) => (real, p.vfs.leave().map_or_else(|| p.path.clone(), |l| l.1)),
            None => (p.vfs.clone(), p.path.clone()),
        }
    }

    pub fn local_dir(&self, side: usize) -> Option<PathBuf> {
        let (v, p) = self.place(side);
        v.local_path(&p)
    }

    pub fn focus_side(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = side;
        self.sides[side].focus.focus(window, cx);
        self.tree_follows(cx);
        self.cursor_moved(window, cx);
    }

    /// Where a side is, or will be in a moment.
    pub fn going_to(&self, side: usize) -> (VfsRef, VfsPath) {
        let (vfs, path) = self.place(side);
        (vfs, self.sides[side].along.clone().unwrap_or(path))
    }

    /// Keep the cursor of the active side in view and the quick view up to date.
    pub fn cursor_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sides[self.active].show_cursor();
        self.show_current(window, cx);
    }

    fn show_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_view.is_some() {
            self.update_quick_view(window, cx);
        }
        cx.notify();
    }

    fn page(&self) -> isize {
        let s = &self.sides[self.active];
        if s.tabs.current().brief {
            let (rows, columns) = s.grid();
            return (rows * columns) as isize - 1;
        }
        let row = s.row();
        let s = s.scroll.0.borrow();
        ((s.base_handle.bounds().size.height / row) as isize - 1).max(1)
    }

    /// Something slow starts that will lead to another directory. Pass the
    /// number to [`Self::arrived`].
    pub fn begin(&mut self, side: usize) -> u64 {
        let s = &mut self.sides[side];
        (s.journey, s.loading) = (next_request(), true);
        s.opening = Work::default();
        s.journey
    }

    /// False when the user has gone elsewhere meanwhile.
    pub fn arrived(&mut self, side: usize, journey: u64) -> bool {
        let s = &mut self.sides[side];
        if s.journey == journey {
            s.loading = false;
        }
        s.journey == journey
    }

    pub fn go(
        &mut self,
        side: usize,
        vfs: VfsRef,
        path: VfsPath,
        how: Goto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let quiet = matches!(how, Goto::Quiet);
        let refresh = quiet || matches!(how, Goto::Refresh(_));
        let s = &mut self.sides[side];
        if refresh && s.navigating {
            return;
        }
        s.navigating = !refresh;
        s.along = matches!(how, Goto::Along).then(|| path.clone());
        if !refresh {
            s.journey = next_request();
            s.opening = Work::default();
        }
        let fixed = s.tabs.current().locked && s.tabs.current().home.is_none();
        s.request = next_request();
        s.list = Work::default();
        let ctx = s.list.ctx();
        (s.loading, s.reading) = (!quiet, true);
        let request = s.request;
        let flat = refresh && s.tabs.current().branch;
        let only = s.tabs.current().branch_of.clone();
        let archive = self.archive(&vfs);
        let marked = archive.is_some() && self.stale_archives.contains(&vfs.id());
        let (v, p) = (vfs.clone(), path.clone());
        let work = blocking(move || {
            let list = if flat {
                walk::flat(&*v, &p, only.as_deref(), &|| ctx.check())?
            } else {
                v.read_dir(&p)?
            };
            let stale = marked || archive.is_some_and(|a| !a.is_current());
            Ok((list, v.space(&p).ok().flatten(), stale))
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |this, window, cx| {
                let s = &mut this.sides[side];
                if s.request != request {
                    return;
                }
                (s.loading, s.navigating, s.reading) = (false, false, false);
                s.along = None;
                match r {
                    Ok((list, space, stale)) => {
                        this.net.is_open_again(&vfs);
                        let id = stale.then(|| vfs.id());
                        s.space = space;
                        // The list must not run away from under the hands.
                        let show = match how {
                            Goto::Quiet => false,
                            Goto::Refresh(None) => s.sees_cursor(),
                            _ => true,
                        };
                        // Only now it is sure that it can be opened.
                        if fixed && !refresh {
                            let mut p = s.tabs.current().branch_off();
                            p.locked = false;
                            s.tabs.open(p, this.config.tabs.at_end);
                        }
                        let show_hidden = this.config.show_hidden;
                        let p = s.tabs.current_mut();
                        let along = matches!(how, Goto::Normal(_) | Goto::History { .. });
                        let from = (along && p.vfs.id() == vfs.id()).then(|| p.path.clone());
                        match how {
                            Goto::Quiet => p.refreshed(vfs.clone(), list, None),
                            Goto::Refresh(focus) => p.refreshed(vfs.clone(), list, focus),
                            Goto::History { forward } => p.navigate_history(forward, list),
                            Goto::Nearest | Goto::Along => {
                                p.navigate(vfs.clone(), path.clone(), list)
                            }
                            Goto::Normal(focus) => {
                                p.navigate(vfs.clone(), path.clone(), list);
                                if let Some(f) = focus {
                                    p.focus_name(&f);
                                }
                            }
                        }
                        p.set_show_hidden(show_hidden);
                        p.set_rules(&this.rules);
                        if !refresh {
                            this.remember(vfs, path);
                            let s = &mut this.sides[side];
                            s.quick.clear();
                            s.filter = None;
                            s.rename = None;
                            s.anchor = None;
                            this.save_state(Some(window), cx);
                        }
                        this.watch_dirs(window, cx);
                        this.tree_follows(cx);
                        this.tree_learns(side, cx);
                        if let Some(from) = from.filter(|_| this.together) {
                            this.go_along(side, &from, window, cx);
                        }
                        if show {
                            this.sides[side].show_cursor();
                        }
                        if !quiet {
                            this.show_current(window, cx);
                        } else if side == this.active && this.quick_view.is_some() {
                            this.update_quick_view(window, cx);
                        }
                        if let Some(id) = id {
                            this.reopen_archive(id, None, window, cx);
                        }
                    }
                    Err(e) => this.go_failed(side, vfs, path, how, e, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Earlier values of a field.
    pub fn earlier(&self, field: &str) -> Vec<String> {
        self.fields.get(field).cloned().unwrap_or_default()
    }

    pub fn keep_value(&mut self, field: &str, value: &str) {
        if value.trim().is_empty() {
            return;
        }
        let list = self.fields.entry(field.into()).or_default();
        list.retain(|v| v != value);
        list.insert(0, value.into());
        list.truncate(self.config.history.fields);
    }

    /// Keep a value, or forget it when it is kept already.
    pub fn toggle_value(&mut self, field: &str, value: &str) -> bool {
        let list = self.fields.entry(field.into()).or_default();
        let before = list.len();
        list.retain(|v| v != value);
        let new = list.len() == before && !value.is_empty();
        if new {
            list.insert(0, value.into());
        }
        new
    }

    fn remember(&mut self, vfs: VfsRef, path: VfsPath) {
        self.recent.retain(|(v, p)| *p != path || v.id() != vfs.id());
        self.recent.insert(0, (vfs, path));
        self.recent.truncate(self.config.history.directories);
        self.close_archives();
    }

    /// Files changed here that are nowhere else.
    pub fn unsaved_copies(&self) -> Vec<&Path> {
        self.edited.iter().filter(|c| c.changed()).map(|c| c.copy.as_path()).collect()
    }

    /// The archive behind this file system. Exactly this one: what the user has
    /// seen in it decides about deleting.
    pub fn archive(&self, vfs: &VfsRef) -> Option<Arc<ArchiveVfs>> {
        let same =
            |a: &&(String, Weak<ArchiveVfs>)| std::ptr::addr_eq(a.1.as_ptr(), Arc::as_ptr(vfs));
        self.archives.iter().find(same)?.1.upgrade()
    }

    pub fn add_archive(&mut self, a: impl Into<Arc<ArchiveVfs>>) -> Arc<ArchiveVfs> {
        let a = a.into();
        self.stale_archives.remove(&a.id());
        self.archives.push((a.id(), Arc::downgrade(&a)));
        // Every one may take gigabytes, so the older ones of the same file go.
        let new: VfsRef = a.clone();
        for p in self.sides.iter_mut().flat_map(|s| &mut s.tabs.items) {
            p.renew(&new);
        }
        for (v, _) in self.recent.iter_mut().filter(|(v, _)| v.id() == new.id()) {
            *v = new.clone();
        }
        a
    }

    /// Open archives may take gigabytes on the disk, so the history holds only
    /// the last few that no tab shows.
    fn close_archives(&mut self) {
        const IDLE: usize = 5;
        self.archives.retain(|(_, a)| a.strong_count() > 0);
        // Each one by itself: a file may be open several times.
        let one = |v: &VfsRef| Arc::as_ptr(v).cast::<()>();
        let open: HashSet<_> = self.archives.iter().map(|a| a.1.as_ptr().cast::<()>()).collect();
        let tabs = self.sides.iter().flat_map(|s| &s.tabs.items);
        let mut keep: HashSet<_> = tabs
            .flat_map(|p| {
                let home = p.home.as_ref().map(|h| h.0.clone());
                [Some(p.vfs.clone()), p.vfs.underlying(), Some(p.newest().clone()), home]
            })
            .flatten()
            .map(|v| one(&v))
            .collect();
        let shown = keep.len();
        for (v, _) in &self.recent {
            if keep.len() < shown + IDLE && open.contains(&one(v)) {
                keep.insert(one(v));
            }
        }
        let gone = |v: &VfsRef| open.contains(&one(v)) && !keep.contains(&one(v));
        self.recent.retain(|(v, _)| !gone(v));
        for p in self.sides.iter_mut().flat_map(|s| &mut s.tabs.items) {
            p.forget_places(&gone);
        }
        self.archives.retain(|(_, a)| a.strong_count() > 0);
    }

    fn go_failed(
        &mut self,
        side: usize,
        vfs: VfsRef,
        path: VfsPath,
        how: Goto,
        e: VfsError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use VfsErrorKind::*;
        if matches!(how, Goto::Along) {
            return self.part(window, cx);
        }
        let refresh = matches!(how, Goto::Refresh(_) | Goto::Quiet | Goto::Nearest);
        // On to the one before that. The last one tells why.
        if let Goto::History { forward } = how
            && matches!(e.kind, NotFound | NotADirectory | NoDevice | PermissionDenied)
        {
            let p = self.panel_mut(side);
            p.forget_target(forward);
            if let Some((v, p)) = p.history_target(forward) {
                return self.go(side, v, p, how, window, cx);
            }
        }
        if refresh && e.kind == NoDevice {
            info(t!("disk-gone", path = path.to_string()), window, cx);
            return self.go_home(side, window, cx);
        }
        // The directory of this panel is gone: go to the nearest one left.
        if refresh && matches!(e.kind, NotFound | NotADirectory) {
            if let Some(up) = path.parent() {
                return self.go(side, vfs, up, Goto::Nearest, window, cx);
            }
            if let Some((v, d, n)) = vfs.leave() {
                return self.go(side, v, d, Goto::Normal(n), window, cx);
            }
            if path.as_local().is_some() {
                info(t!("disk-gone", path = path.to_string()), window, cx);
                return self.go_home(side, window, cx);
            }
        }
        #[cfg(windows)]
        if !refresh && let Some(p) = path.as_local() {
            // Samba only denies access to somebody it does not know.
            let is_server = uc_core::path::is_server;
            let share =
                is_server(p) || path.parent().is_some_and(|d| d.as_local().is_some_and(is_server));
            if e.kind == Auth || e.kind == PermissionDenied && share {
                self.log_in(side, path, window, cx);
            }
        }
        notify_error(e, window, cx);
    }

    pub fn refresh(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_to(side, None, window, cx);
    }

    pub fn refresh_to(
        &mut self,
        side: usize,
        focus: Option<OsString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (v, p) = (self.panel(side).newest().clone(), self.panel(side).path.clone());
        self.go(side, v, p, Goto::Refresh(focus), window, cx);
    }

    /// Something was changed, or the user wants to see it as it is.
    pub fn refresh_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for p in self.sides.iter_mut().flat_map(|s| &mut s.tabs.items) {
            p.forget_dir_sizes();
        }
        self.refresh(0, window, cx);
        self.refresh(1, window, cx);
    }

    fn go_up(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.panel(side);
        let (vfs, path) = (p.vfs.clone(), p.path.clone());
        if vfs.capabilities().virtual_list || path.parent().is_none() {
            if let Some((v, d, n)) = vfs.leave() {
                self.go(side, v, d, Goto::Normal(n), window, cx);
            }
        } else if let Some(up) = path.parent() {
            self.go(side, vfs, up, Goto::Normal(path.file_name()), window, cx);
        }
    }

    /// Enter and double click.
    pub fn open_current(
        &mut self,
        force_archive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let side = self.active;
        let Some(e) = self.here().current().cloned() else {
            if self.here().has_parent_row() {
                self.go_up(side, window, cx);
            }
            return;
        };
        let vfs = self.place(side).0;
        if e.meta.kind.is_dir_like() {
            if !self.config.packages_as_dirs && is_package(&vfs, &e) {
                return self.open_outside(vfs, e, window, cx);
            }
            return self.go(side, vfs, e.path, Goto::Normal(None), window, cx);
        }
        let archive = ArchiveKind::from_name(&e.name.to_string_lossy()).is_some();
        if archive && self.config.archives_as_dirs || force_archive {
            return self.open_archive(side, vfs, e, force_archive, None, window, cx);
        }
        self.open_outside(vfs, e, window, cx);
    }

    fn open_outside(
        &mut self,
        vfs: VfsRef,
        e: FileEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The other program may change it as well as an editor.
        self.with_local_copy(vfs, e, false, window, cx, |_, path, window, cx| {
            if let Err(e) = launch::open(path) {
                notify_error(VfsError::from(e).at(path.display()), window, cx);
            }
        });
    }

    pub fn archive_options(&self, password: Option<String>) -> ArchiveOptions {
        // Names in old ZIP files are in the code page of the author's DOS.
        let oem = OemCodepage::of_language(&uc_i18n::language());
        ArchiveOptions { password, oem, temp_dir: temp_dir() }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_archive(
        &mut self,
        side: usize,
        vfs: VfsRef,
        e: FileEntry,
        // Nothing else will do.
        only: bool,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = self.begin(side);
        let retry = password.is_some();
        let mut options = self.archive_options(password);
        if let Some(oem) = self.encodings.get(&ArchiveVfs::id_of(&vfs, &e.path)) {
            options.oem = *oem;
        }
        let (v, p) = (vfs.clone(), e.path.clone());
        let ctx = self.sides[side].opening.ctx();
        let work = blocking(move || {
            let a = ArchiveVfs::open(&v, &p, options, &|| ctx.check())?;
            a.check_password(&|| ctx.check())?;
            Ok(a)
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |this, window, cx| {
                cx.notify();
                if !this.arrived(side, request) {
                    return;
                }
                match r {
                    Ok(a) => {
                        for w in a.warnings() {
                            notify_error(w, window, cx);
                        }
                        let a = this.add_archive(a);
                        let root = a.root();
                        this.go(side, a, root, Goto::Normal(None), window, cx);
                    }
                    Err(err) if err.kind == VfsErrorKind::Auth => {
                        let this = cx.entity();
                        let name = e.name.to_string_lossy().into_owned();
                        Form::new(t!("archive-password"))
                            .field(form::note(if retry {
                                t!("wrong-password", name = name)
                            } else {
                                t!("archive-encrypted", name = name)
                            }))
                            .field(form::secret("password", t!("password")))
                            .button("ok", t!("ok"))
                            .open(window, cx, move |_, v, window, cx| {
                                let (vfs, e, p) = (vfs.clone(), e.clone(), v.text("password"));
                                this.update(cx, |this, cx| {
                                    this.open_archive(side, vfs, e, only, Some(p), window, cx)
                                });
                                Ok(())
                            });
                    }
                    // The extension lied.
                    Err(err) if err.kind == VfsErrorKind::Unsupported && !only => {
                        this.open_outside(vfs, e, window, cx);
                    }
                    Err(err) if err.is_cancelled() => {}
                    Err(err) => notify_error(err, window, cx),
                }
            });
        })
        .detach();
    }

    /// An archive has changed on the disk: read it again in every tab.
    pub fn reopen_archive(
        &mut self,
        id: String,
        focus: Option<(usize, OsString)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reopen_and(id, focus, window, cx, |_, _, _, _| {});
    }

    pub fn reopen_and(
        &mut self,
        id: String,
        focus: Option<(usize, OsString)>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, VfsRef, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let known = self.archives.iter().rev().filter(|a| a.0 == id);
        let Some(old) = known.filter_map(|a| a.1.upgrade()).next() else { return };
        let mut options = self.archive_options(old.password());
        options.oem = self.encodings.get(&id).copied().unwrap_or(old.oem());
        let work = blocking(move || {
            let (v, p) = old.file();
            ArchiveVfs::open(v, p, options, &|| Ok(()))
        });
        // Not twice at once.
        let marked = self.stale_archives.take(&id);
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |this, window, cx| match r {
                Ok(a) => {
                    let a = this.add_archive(a);
                    this.refresh_all(window, cx);
                    if let Some((side, name)) = focus {
                        this.refresh_to(side, Some(name), window, cx);
                    }
                    then(this, a, window, cx);
                }
                Err(e) => {
                    this.stale_archives.extend(marked);
                    notify_error(e, window, cx)
                }
            });
        })
        .detach();
    }

    /// Give `f` a file on the local disk. Files from servers and archives are
    /// copied to a temporary directory first, and a changed copy is offered for
    /// upload. To `edit` it, that has to be possible.
    pub fn with_local_copy(
        &mut self,
        vfs: VfsRef,
        e: FileEntry,
        edit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &Path, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if let Some(p) = vfs.local_path(&e.path) {
            return f(self, &p, window, cx);
        }
        // Also from the window of a viewer.
        self.net.is_open_again(&vfs);
        let name = e.name.to_string_lossy().replace(['/', '\\', ':'], "_");
        let slot = match temp_slot() {
            Ok(d) => d.join(name),
            Err(e) => return notify_error(e, window, cx),
        };
        let title = t!("job-fetch", name = e.display_name());
        let (v, p, to, total) = (vfs.clone(), e.path.clone(), slot.clone(), e.meta.size);
        let zip = self.archive(&vfs).is_some_and(|a| a.can_change());
        let base = Arc::new(parking_lot::Mutex::new(None));
        let found = base.clone();
        self.start_job(
            title,
            vfs.id(),
            uc_ops::Start::Now,
            Show::Dialog,
            window,
            cx,
            move |ctx| {
                ctx.add_total(1, total);
                let mut size = None;
                if zip {
                    *found.lock() = Some(version_of(&*v, &p)?);
                }
                if v.capabilities().remote {
                    let version = version_of(&*v, &p);
                    // Text from FTP may change its size on the way.
                    size = version.as_ref().ok().map(|m| m.size).filter(|_| !v.converts(&p));
                    if v.capabilities().write {
                        // Without it nobody could tell later whether somebody
                        // else has changed the file.
                        *found.lock() = if edit { Some(version?) } else { version.ok() };
                    }
                }
                let mut r = v.open_read(&p, 0)?;
                let mut w = std::fs::File::create(&to)?;
                let mut buf = vec![0; 256 << 10];
                let mut got = 0;
                loop {
                    ctx.check()?;
                    let n = match std::io::Read::read(&mut r, &mut buf) {
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        n => n?,
                    };
                    got += n as u64;
                    if n == 0 {
                        // Half a file must not be edited and stored back.
                        if size.is_some_and(|s| got < s) {
                            return Err(VfsError::io("incomplete transfer").at(&p));
                        }
                        ctx.file_done();
                        return Ok(());
                    }
                    std::io::Write::write_all(&mut w, &buf[..n])?;
                    ctx.advance(n as u64)?;
                }
            },
            move |this, ok, window, cx| {
                if ok {
                    let base = base.lock().take();
                    this.watch_copy(slot.clone(), vfs, e.path, base, window, cx);
                    f(this, &slot, window, cx);
                }
            },
        );
    }

    fn watch_copy(
        &mut self,
        copy: PathBuf,
        vfs: VfsRef,
        path: VfsPath,
        base: Option<FileMetadata>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let seen = Stamp::of(&copy).ok();
        let origin = match self.archive(&vfs) {
            Some(a) if a.can_change() => {
                let (file, password, label) = (a.file().clone(), a.password(), vfs.label());
                Some(Origin::Zip { file, password, label, oem: a.oem() })
            }
            _ => Some(Origin::Server(vfs)).filter(|o| match o {
                Origin::Server(v) => v.capabilities().write,
                Origin::Zip { .. } => true,
            }),
        };
        let origin = origin.filter(|_| base.is_some());
        let uploaded = seen;
        self.edited.push(EditedCopy { copy, seen, uploaded, origin, path, base, asking: false });
        if self.edited.len() > 1 {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                if this.update_here(cx, |this, window, cx| this.check_copies(window, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn check_copies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for i in 0..self.edited.len() {
            let c = &mut self.edited[i];
            let now = Stamp::of(&c.copy).ok();
            if c.asking || now.is_none() || now == c.seen {
                continue;
            }
            (c.seen, c.asking) = (now, true);
            let Some(origin) = c.origin.clone() else {
                // Said once; the copy stays there also after the end.
                let text = t!("edit-read-only", copy = c.copy.display().to_string());
                form::message(t!("upload-changed-title"), text, window, cx);
                continue;
            };
            let (this, copy) = (cx.entity(), c.copy.clone());
            let cancelled = {
                let (this, copy) = (this.clone(), copy.clone());
                move |cx: &mut App| {
                    this.update(cx, |this, _| {
                        if let Some(c) = this.edited.iter_mut().find(|c| c.copy == copy) {
                            c.asking = false;
                        }
                    })
                }
            };
            let path = c.path.clone();
            Form::new(t!("upload-changed-title"))
                .field(form::note(t!("upload-changed", path = format!("{}{path}", origin.label()))))
                .button("ok", t!("upload"))
                .on_cancel(move |_, cx| cancelled(cx))
                .open(window, cx, move |_, _, window, cx| {
                    let (origin, path, copy) = (origin.clone(), path.clone(), copy.clone());
                    this.update(cx, |this, cx| this.upload(copy, origin, path, window, cx));
                    Ok(())
                });
        }
    }

    // --- commands -----------------------------------------------------------

    pub fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            return;
        }
        let k = &e.keystroke;
        let side = self.active;
        // Keys for the name being edited pass through the panel, too.
        if !self.sides[side].focus.is_focused(window) {
            return;
        }
        let quick = !self.sides[side].quick.is_empty();
        if quick {
            match k.key.as_str() {
                "escape" => self.sides[side].quick.clear(),
                "backspace" => {
                    self.sides[side].quick.pop();
                }
                _ => {}
            }
            if matches!(k.key.as_str(), "escape" | "backspace") {
                cx.stop_propagation();
                return cx.notify();
            }
        }
        let chord = keys::chord(k);
        let command = self.keymap.get(&chord);
        let mode = self.config.quick_search;
        let brief = self.sides[side].tabs.current().brief && !k.modifiers.modified();
        if brief && command.is_none() && matches!(chord.key.as_str(), "left" | "right") {
            let rows = self.sides[side].grid().0 as isize;
            self.here_mut().move_cursor(if chord.key == "left" { -rows } else { rows });
            cx.stop_propagation();
            return self.cursor_moved(window, cx);
        }
        // Letters search; while searching, so do digits, spaces and signs.
        let typed = keys::typed(k).filter(|_| mode == QuickSearch::Letters || quick);
        let text = typed.or_else(|| keys::letter_with(k, mode));
        if let Some(text) = text
            && (command.is_none() || quick)
        {
            let inside = self.config.search_inside;
            let s = &mut self.sides[side];
            let wanted = format!("{}{text}", s.quick);
            // Letters that lead nowhere are refused, as in Total Commander.
            if s.tabs.current_mut().quick_search(&wanted, inside) {
                s.quick = wanted;
            }
            cx.stop_propagation();
            return self.cursor_moved(window, cx);
        }
        if let Some(c) = command {
            cx.stop_propagation();
            self.run(c, window, cx);
        } else if let Some(text) = keys::typed(k) {
            cx.stop_propagation();
            self.type_command(text, window, cx);
        } else if chord.key == "escape" {
            self.sides[side].opening = Work::default();
            self.panel_mut(side).set_filter("");
            self.sides[side].filter = None;
            cx.notify();
        }
    }

    pub fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        use Command::*;
        let side = self.active;
        self.sides[side].quick.clear();
        let without = match command {
            View | ViewExternal | Edit | RenameInline | InsertName | InsertPath | OpenWith
            | CreateLink => self.here().current().is_none(),
            // The others say for themselves what they need.
            Copy | Move | Delete | DeletePermanent | MultiRename | Pack | Unpack | Checksum
            | CopyNames | CopyPaths | ClipCopy | ClipCut | CopyHere | Permissions | Properties => {
                self.here().targets().is_empty()
            }
            _ => false,
        };
        if without {
            return info(t!("nothing-chosen"), window, cx);
        }
        match command {
            SwitchPanel => self.focus_side(1 - side, window, cx),
            Open => self.open_current(false, window, cx),
            GoUp => self.go_up(side, window, cx),
            GoRoot => {
                let v = self.here().vfs.clone();
                // On Windows the root of this drive.
                let p = &self.here().path;
                let root = p.breadcrumbs().first().map_or_else(|| v.root(), |b| b.1.clone());
                self.go(side, v, root, Goto::Normal(None), window, cx)
            }
            HistoryBack | HistoryForward => {
                let forward = command == HistoryForward;
                if let Some((v, p)) = self.here().history_target(forward) {
                    self.go(side, v, p, Goto::History { forward }, window, cx);
                }
            }
            OpenInLeft => self.open_beside(0, window, cx),
            OpenInRight => self.open_beside(1, window, cx),
            VolumesLeft => self.volume_menu(0, window, cx),
            VolumesRight => self.volume_menu(1, window, cx),
            CursorUp | CursorDown | PageUp | PageDown | CursorHome | CursorEnd => {
                let (page, p) = (self.page(), self.here_mut());
                match command {
                    CursorUp => p.move_cursor(-1),
                    CursorDown => p.move_cursor(1),
                    PageUp => p.move_cursor(-page),
                    PageDown => p.move_cursor(page),
                    CursorHome => p.set_cursor(0),
                    _ => p.set_cursor(usize::MAX),
                }
                self.cursor_moved(window, cx);
            }
            ToggleSelect | SelectDown | SelectUp => {
                let p = self.here_mut();
                p.toggle_row(p.cursor());
                p.move_cursor(if command == SelectUp { -1 } else { 1 });
                self.cursor_moved(window, cx);
            }
            SelectPageUp | SelectPageDown | SelectHome | SelectEnd => {
                let (page, p) = (self.page() as usize, self.here_mut());
                let (from, last) = (p.cursor(), p.len().saturating_sub(1));
                // The file that the cursor stops at stays as it is, so that the
                // next step can take it.
                let (to, a, b) = match command {
                    SelectHome => (0, 0, from),
                    SelectEnd => (last, from, last),
                    SelectPageUp => {
                        let to = from.saturating_sub(page);
                        (to, (to + 1).min(from), from)
                    }
                    _ => {
                        let to = (from + page).min(last);
                        (to, from, to.max(from + 1) - 1)
                    }
                };
                let on = match p.row(from) {
                    Some(uc_core::panel::Row::Entry(e)) => !p.is_selected(e),
                    _ => true,
                };
                p.select_range(a, b, on);
                p.set_cursor(to);
                self.cursor_moved(window, cx);
            }
            ToggleSelectSize => {
                let p = self.here_mut();
                p.toggle_row(p.cursor());
                let e = p.current().cloned();
                if let Some(e) = e.filter(|e| {
                    e.meta.is_dir()
                        && p.is_selected(e)
                        && (p.size_of(e).is_none() || p.is_partial(e))
                }) {
                    self.measure(vec![e], window, cx);
                }
                self.cursor_moved(window, cx);
            }
            SelectMask | UnselectMask => {
                dialogs::select_mask(self, command == SelectMask, window, cx)
            }
            InvertSelection => self.select(cx, |p| p.invert_selection()),
            SelectSameExt | UnselectSameExt => {
                self.select(cx, |p| p.select_same_extension(command == SelectSameExt))
            }
            SelectSameName => self.select(cx, |p| p.select_same_name()),
            SelectFiles | SelectDirs => {
                self.select(cx, |p| p.select_kind(command == SelectDirs));
            }
            NextMarked | PrevMarked => {
                if self.here_mut().to_marked(command == NextMarked) {
                    self.cursor_moved(window, cx);
                }
            }
            SelectionToFile => marks::to_file(self, window, cx),
            SelectionFromFile => marks::from_file(self, window, cx),
            SelectionFromClip => marks::from_clipboard(self, window, cx),
            SelectAll => self.select(cx, |p| p.select_mask(&Mask::parse("*"), true, true)),
            UnselectAll => self.select(cx, |p| p.clear_selection()),
            View => self.view(window, cx),
            ViewExternal => self.view_external(window, cx),
            Edit => self.edit(window, cx),
            NewFile => dialogs::new_file(self, window, cx),
            Copy => dialogs::transfer(self, side, false, window, cx),
            CopyHere => dialogs::copy_here(self, window, cx),
            ClipCopy | ClipCut => crate::clip::copy(self, command == ClipCut, window, cx),
            ClipPaste => crate::clip::paste(self, window, cx),
            CreateLink => dialogs::create_link(self, window, cx),
            OpenWith => crate::open_with::menu(self, window, cx),
            ContextMenu => {
                let at = self.at_cursor(side, window);
                self.context_menu(self.here().targets().is_empty(), at, window, cx);
            }
            Move => dialogs::transfer(self, side, true, window, cx),
            RenameInline => self.start_rename(window, cx),
            MakeDir => dialogs::make_dir(self, window, cx),
            Delete => dialogs::delete(self, !self.config.delete_to_trash, window, cx),
            DeletePermanent => dialogs::delete(self, true, window, cx),
            Search => crate::search::open(cx.entity(), None, cx),
            MultiRename => crate::rename::open(self, window, cx),
            Connections => crate::connect::open(self, window, cx),
            Disconnect => self.disconnect(window, cx),
            Refresh => {
                self.load_volumes(window, cx);
                self.here_mut().forget_dir_sizes();
                self.refresh(side, window, cx);
            }
            QuickFilter => self.start_filter(window, cx),
            NewTab => {
                let p = self.here().duplicate();
                self.sides[side].tabs.open(p, self.config.tabs.at_end);
                self.tab_changed(side, window, cx);
            }
            OpenInNewTab => {
                let (vfs, p) = (self.place(side).0, self.here());
                let dir = match p.current() {
                    Some(e) if e.meta.kind.is_dir_like() => Some(e.path.clone()),
                    None if p.has_parent_row() => p.path.parent(),
                    _ => return,
                };
                self.run(NewTab, window, cx);
                if let Some(d) = dir {
                    self.go(side, vfs, d, Goto::Normal(None), window, cx);
                }
            }
            CloseTab => {
                let i = self.sides[side].tabs.active;
                self.close_tab(side, i, window, cx);
            }
            CloseAllTabs => {
                self.sides[side].tabs.close_all(None);
                self.tab_changed(side, window, cx);
            }
            TabList => self.tab_list(side, window, cx),
            SyncBrowsing => {
                self.together = !self.together;
                cx.notify();
            }
            NextTab | PrevTab => {
                self.sides[side].tabs.cycle(command == PrevTab);
                self.tab_changed(side, window, cx);
            }
            SwapPanels => {
                let [a, b] = &mut self.sides;
                std::mem::swap(&mut a.tabs, &mut b.tabs);
                std::mem::swap(&mut a.space, &mut b.space);
                // What is on the way would arrive in the wrong tab.
                for s in [a, b] {
                    (s.request, s.navigating) = (next_request(), false);
                    s.journey = next_request();
                    s.opening = Work::default();
                    (s.filter, s.rename, s.path_edit) = (None, None, None);
                    s.quick.clear();
                    s.anchor = None;
                    s.show_cursor();
                }
                self.focus_side(1 - side, window, cx);
                self.refresh_all(window, cx);
            }
            SamePath => {
                let (v, p) = (self.here().vfs.clone(), self.here().path.clone());
                self.go(1 - side, v, p, Goto::Normal(None), window, cx);
            }
            DirSizes => {
                let dirs = self.here().visible().filter(|e| e.meta.is_dir()).cloned().collect();
                self.measure(dirs, window, cx);
            }
            Hotlist => self.hotlist_menu(window, cx),
            ToggleHidden => {
                self.config.show_hidden = !self.config.show_hidden;
                for p in self.sides.iter_mut().flat_map(|s| &mut s.tabs.items) {
                    p.set_show_hidden(self.config.show_hidden);
                }
                self.tree_follows(cx);
                self.save_config(window, cx);
                self.cursor_moved(window, cx);
            }
            EditPath => self.edit_path(side, window, cx),
            CommandLine => self.command_line.read(cx).focus_handle(cx).focus(window, cx),
            InsertName | InsertPath => self.insert_name(command == InsertPath, window, cx),
            SortName => self.sort(side, SortKey::Name, window, cx),
            SortExt => self.sort(side, SortKey::Ext, window, cx),
            SortDate => self.sort(side, SortKey::Date, window, cx),
            SortSize => self.sort(side, SortKey::Size, window, cx),
            SortNone | SortReverse => {
                let p = self.here_mut();
                let mut sort = p.sort;
                match command {
                    SortReverse => sort.descending = !sort.descending,
                    _ => sort = Sort { key: SortKey::None, descending: false },
                }
                p.set_sort(sort);
                self.cursor_moved(window, cx);
                self.save_state(Some(window), cx);
            }
            ViewBrief | ViewFull | ViewThumbs => {
                let p = self.here_mut();
                (p.brief, p.thumbs) = (command != ViewFull, command == ViewThumbs);
                self.cursor_moved(window, cx);
                self.save_state(Some(window), cx);
            }
            DirHistory => self.history_menu(window, cx),
            MainMenu => self.open_main_menu(0, window, cx),
            About => {
                let version = crate::updates::INSTALLED;
                form::message(t!("cmd-about"), t!("about-text", version = version), window, cx)
            }
            QuickView => {
                self.quick_view = match self.quick_view.take() {
                    Some(_) => None,
                    None => Some(cx.new(|cx| Lister::empty(window, cx))),
                };
                self.cursor_moved(window, cx);
            }
            BranchView | BranchMarked => {
                // On the way elsewhere, nothing would read the list again.
                let leaving = self.sides[side].navigating;
                if !leaving && !self.here().vfs.capabilities().virtual_list {
                    let p = self.here_mut();
                    p.branch = !p.branch;
                    let marked = command == BranchMarked && p.branch;
                    p.branch_of = marked.then(|| p.targets().into_iter().map(|e| e.path).collect());
                    self.refresh(side, window, cx);
                }
            }
            CompareContent => crate::compare::open(self, window, cx),
            SyncDirs => crate::sync::open(self, cx),
            Pack => dialogs::pack(self, window, cx),
            Unpack => dialogs::unpack(self, window, cx),
            Checksum => dialogs::checksum(self, window, cx),
            VerifyChecksum => dialogs::verify_checksum(self, window, cx),
            Transfers => transfers::open(cx.entity(), cx),
            ToggleTheme => {
                self.config.theme = match cx.theme().is_dark() {
                    true => ThemeChoice::Light,
                    false => ThemeChoice::Dark,
                };
                self.apply_look(window, cx);
                self.save_config(window, cx);
            }
            CompareDirs if self.is_same_place() => info(t!("same-directories"), window, cx),
            CompareDirs => {
                let [a, b] = &mut self.sides;
                match a.tabs.current_mut().mark_differences(b.tabs.current_mut()) {
                    0 => info(t!("dirs-equal"), window, cx),
                    n => info(t!("dirs-differ", count = n as i64), window, cx),
                }
                cx.notify();
            }
            SaveSelection => self.select(cx, |p| p.remember_selection()),
            RestoreSelection => self.select(cx, |p| p.restore_selection()),
            OnlyMarked => self.select(cx, |p| p.toggle_only_marked()),
            TestArchive => dialogs::test_archives(self, window, cx),
            ArchiveNames => dialogs::archive_names(self, window, cx),
            TrashCan => crate::trashcan::open(self, window, cx),
            ServerCommand => dialogs::server_command(self, window, cx),
            OccupiedSpace => dialogs::occupied_space(self, window, cx),
            SplitFile => dialogs::split_file(self, window, cx),
            CombineFiles => dialogs::combine_files(self, window, cx),
            TreePanel => {
                self.tree = match self.tree.take() {
                    Some(_) => None,
                    None => Some(self.new_tree(cx)),
                };
                self.focus_side(side, window, cx);
                self.save_state(Some(window), cx);
            }
            DirTree => {
                let (vfs, at) = self.place(side);
                let this = cx.entity();
                let hidden = self.config.show_hidden;
                crate::tree::open(vfs.clone(), at, hidden, window, cx, move |p, window, cx| {
                    this.update(cx, |a, cx| {
                        a.go(side, vfs.clone(), p, Goto::Normal(None), window, cx)
                    })
                });
            }
            CopyNames | CopyPaths => {
                let label = self.place(side).0.label();
                let full = command == CopyPaths;
                let text = |e: &FileEntry| match full {
                    true => format!("{label}{}", e.path),
                    false => e.name.to_string_lossy().into_owned(),
                };
                let names: Vec<_> = self.here().targets().iter().map(text).collect();
                cx.write_to_clipboard(ClipboardItem::new_string(names.join("\n")));
            }
            Terminal => self.terminal(window, cx),
            Permissions => crate::attributes::open(self, window, cx),
            Properties => {
                let (vfs, items) = (self.place(side).0, self.here().targets());
                let paths: Vec<_> = items.iter().filter_map(|e| vfs.local_path(&e.path)).collect();
                if cfg!(windows) && !paths.is_empty() {
                    crate::volumes::show_properties(paths, false, window, cx);
                } else {
                    crate::attributes::open(self, window, cx);
                }
            }
            MapDrive => self.map_drive(window, cx),
            PackageContents => {
                // Everything else opens as usual.
                match self.here().current().cloned() {
                    Some(e) if e.meta.kind.is_dir_like() => {
                        let vfs = self.place(side).0;
                        self.go(side, vfs, e.path, Goto::Normal(None), window, cx);
                    }
                    // Also what Enter would open in its program, such as a
                    // document or an installer.
                    _ => self.open_current(true, window, cx),
                }
            }
            Import => crate::connect::import(self, window, cx),
            Settings => crate::settings::open(self, window, cx),
            ToolBar => crate::toolbar::edit(self, None, window, cx),
            Manual => open_manual("", window, cx),
            CheckUpdates => self.check_updates(true, window, cx),
            Help => crate::settings::shortcuts(cx.entity(), cx),
            Quit => self.quit(window, cx),
        }
    }

    /// Both panels show the same directory.
    fn is_same_place(&self) -> bool {
        let [(v, a), (w, b)] = [self.place(0), self.place(1)];
        let list = |i: usize| self.panel(i).vfs.capabilities().virtual_list;
        let view = |i: usize| (self.panel(i).branch, &self.panel(i).branch_of);
        let same_view = view(0) == view(1) && !list(0) && !list(1);
        v.id() == w.id() && a == b && same_view
    }

    fn select(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Panel)) {
        f(self.here_mut());
        cx.notify();
    }

    pub fn sort(&mut self, side: usize, key: SortKey, window: &mut Window, cx: &mut Context<Self>) {
        self.panel_mut(side).toggle_sort(key);
        self.sides[side].show_cursor();
        self.cursor_moved(window, cx);
        self.save_state(Some(window), cx);
    }

    /// Ctrl+Left/Right: the directory under the cursor on that side. For a
    /// file, the directory it is in.
    fn open_beside(&mut self, target: usize, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.active;
        let vfs = self.place(source).0;
        let p = self.here();
        let far = p.vfs.capabilities().virtual_list || p.branch;
        let (dir, focus) = match p.current() {
            Some(e) if e.meta.kind.is_dir_like() && !far => (Some(e.path.clone()), None),
            Some(e) if far => (e.path.parent(), Some(e.name.clone())),
            Some(e) => {
                if ArchiveKind::from_name(&e.name.to_string_lossy()).is_some() && target != source {
                    let e = e.clone();
                    return self.open_archive(target, vfs, e, false, None, window, cx);
                }
                (Some(p.path.clone()), None)
            }
            None => (p.path.parent(), p.path.file_name()),
        };
        if let Some(d) = dir {
            self.go(target, vfs, d, Goto::Normal(focus), window, cx);
        }
    }

    pub fn close_tab(
        &mut self,
        side: usize,
        i: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sides[side].tabs.close(i) {
            self.tab_changed(side, window, cx);
        }
    }

    pub fn tab_changed(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let s = &mut self.sides[side];
        s.filter = None;
        s.quick.clear();
        s.anchor = None;
        s.navigating = false;
        s.journey = next_request();
        s.opening = Work::default();
        // How far it is scrolled belongs to the side, not to the tab.
        s.show_cursor();
        self.save_state(Some(window), cx);
        self.refresh(side, window, cx);
    }

    /// A locked tab returns to its directory.
    pub fn tab_home(&mut self, side: usize, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((v, p)) = self.sides[side].tabs.items[i].home.clone() {
            self.sides[side].tabs.active = i;
            self.focus_side(side, window, cx);
            self.go(side, v, p, Goto::Normal(None), window, cx);
        }
    }

    /// Sizes of directories, one after another in the background.
    fn measure(&mut self, dirs: Vec<FileEntry>, window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        let vfs = self.place(side).0;
        let asked = self.panel(side).measure;
        let (tx, rx) = async_channel::unbounded();
        let work = blocking(move || {
            let mut found = Vec::new();
            let mut last = std::time::Instant::now();
            // Nobody waits any more.
            let check = || if tx.is_closed() { Err(VfsError::cancelled()) } else { Ok(()) };
            for d in dirs {
                check()?;
                let size = vfs
                    .read_dir(&d.path)
                    .and_then(|l| walk::totals(&*vfs, l, false, &mut |_| check()));
                found.extend(
                    size.ok()
                        .map(|t| (d.path, DirSize { bytes: t.bytes, partial: t.unreadable > 0 })),
                );
                // Thousands of small ones must not keep the window busy.
                if last.elapsed().as_millis() >= 100 {
                    let _ = tx.send_blocking(std::mem::take(&mut found));
                    last = std::time::Instant::now();
                }
            }
            let _ = tx.send_blocking(found);
            Ok(())
        });
        cx.spawn_in(window, async move |this, cx| {
            // The user may have gone elsewhere, or something has changed.
            let here = |a: &Self| a.panel(side).measure == asked;
            while let Ok(sizes) = rx.recv().await {
                let go_on = this.update(cx, |this, cx| {
                    let here = here(this);
                    if here {
                        this.panel_mut(side).set_dir_sizes(sizes);
                        cx.notify();
                    }
                    here
                });
                if !go_on.unwrap_or(false) {
                    return;
                }
            }
            let _ = work.await;
            let _ = this.update(cx, |this, cx| {
                if here(this) && this.panel(side).sort.key == SortKey::Size {
                    this.panel_mut(side).resort();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vfs = self.place(self.active).0;
        let p = self.here();
        let Some(e) = p.current().cloned() else { return };
        if e.meta.kind.is_dir_like() {
            return self.measure(vec![e], window, cx);
        }
        let files: Vec<_> = p.visible().filter(|e| !e.meta.kind.is_dir_like()).cloned().collect();
        crate::lister::open(cx.entity(), vfs, files, e, cx);
    }

    fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vfs = self.place(self.active).0;
        let Some(e) = self.here().current().filter(|e| !e.meta.kind.is_dir_like()).cloned() else {
            return;
        };
        self.edit_file(vfs, e, window, cx);
    }

    fn view_external(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vfs = self.place(self.active).0;
        let e = self.here().current().filter(|e| !e.meta.kind.is_dir_like()).cloned();
        let Some(e) = e else { return };
        self.with_local_copy(vfs, e, false, window, cx, |this, path, window, cx| {
            if let Err(e) = launch::view(path, &this.config.viewer, &this.config.terminal) {
                notify_error(VfsError::from(e).at(path.display()), window, cx);
            }
        });
    }

    pub fn edit_file(
        &mut self,
        vfs: VfsRef,
        e: FileEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_local_copy(vfs, e, true, window, cx, |this, path, window, cx| {
            if let Err(e) = launch::edit(path, &this.config.editor, &this.config.terminal) {
                notify_error(VfsError::from(e).at(path.display()), window, cx);
            }
        });
    }

    fn update_quick_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_view_request += 1;
        let request = self.quick_view_request;
        cx.spawn_in(window, async move |this, cx| {
            // Not for every file the cursor flies over.
            cx.background_executor().timer(std::time::Duration::from_millis(80)).await;
            let _ = this.update_here(cx, |this, window, cx| {
                if this.quick_view_request != request {
                    return;
                }
                let vfs = this.place(this.active).0;
                let e = this
                    .here()
                    .current()
                    .filter(|e| {
                        e.meta.kind == FileKind::File
                            || e.meta.kind == FileKind::Symlink { to_dir: false }
                    })
                    .cloned();
                if let Some(q) = this.quick_view.clone() {
                    q.update(cx, |q, cx| q.show(e.map(|e| (vfs, e)), window, cx));
                }
            });
        })
        .detach();
    }

    /// Store a changed copy back where it came from.
    fn upload(
        &mut self,
        copy: PathBuf,
        origin: Origin,
        path: VfsPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vfs = match origin {
            Origin::Server(v) => v,
            Origin::Zip { file, password, oem, .. } => {
                return self.store_in_zip(copy, file, (password, oem), path, window, cx);
            }
        };
        let from = VfsPath::local(&copy);
        let sent = Arc::new(parking_lot::Mutex::new(None));
        let version = sent.clone();
        let Some(name) = path.file_name() else { return };
        // No question about newer changes until the end of this.
        let c = self.edited.iter_mut().find(|c| c.copy == copy);
        let base = c.and_then(|c| {
            c.asking = true;
            c.base.clone()
        });
        let stored = Arc::new(parking_lot::Mutex::new(None));
        let options = uc_ops::TransferOptions {
            conflict: uc_ops::ConflictPolicy::Overwrite,
            based_on: base.clone(),
            stored: Some(stored.clone()),
            ..self.transfer_options()
        };
        let title = t!("job-upload", name = name.to_string_lossy().into_owned());
        self.start_job(
            title,
            vfs.id(),
            uc_ops::Start::Now,
            Show::Dialog,
            window,
            cx,
            move |ctx| {
                let stamp = from.as_local().and_then(|p| Stamp::of(p).ok());
                let mut meta = LocalVfs.symlink_metadata(&from)?;
                // The link stays, and so do the permissions; those of the copy
                // here mean nothing.
                let path = behind_links(&*vfs, &path)?;
                meta.mode = match vfs.symlink_metadata(&path) {
                    Ok(m) => m.mode,
                    Err(e) if e.kind == VfsErrorKind::NotFound => None,
                    // A file that was private would become one for everybody.
                    Err(e) => return Err(e),
                };
                let Some((dir, name)) = path.parent().zip(path.file_name()) else { return Ok(()) };
                uc_ops::Transfer {
                    src: Arc::new(LocalVfs),
                    items: vec![FileEntry::new(from, meta)],
                    dst: vfs.clone(),
                    dst_dir: dir,
                    rename_to: Some(name.to_string_lossy().into_owned()),
                    keep_structure_from: None,
                    remove_source: false,
                    options,
                }
                .run(ctx)?;
                if ctx.job.skipped() == 0 {
                    // Stored under another name, the original is still theirs,
                    // in whatever version. Unknown: the old one makes the next
                    // upload ask.
                    let here = stored.lock().as_ref() == Some(&path);
                    let now = if here { vfs.symlink_metadata(&path).ok() } else { None };
                    let base = now.or(base);
                    *version.lock() = stamp.map(|s| (s, base));
                }
                Ok(())
            },
            move |a, _, w, cx| {
                if let Some(c) = a.edited.iter_mut().find(|c| c.copy == copy) {
                    c.asking = false;
                    if let Some((t, base)) = sent.lock().take() {
                        (c.uploaded, c.base) = (Some(t), base);
                    }
                }
                a.refresh_all(w, cx)
            },
        );
    }

    /// The same for a file of a ZIP.
    fn store_in_zip(
        &mut self,
        copy: PathBuf,
        (vfs, file): (VfsRef, VfsPath),
        (password, oem): (Option<String>, OemCodepage),
        path: VfsPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = path.file_name() else { return };
        let c = self.edited.iter_mut().find(|c| c.copy == copy);
        let base = c.and_then(|c| {
            c.asking = true;
            c.base.clone()
        });
        let options = ArchiveOptions { oem, ..self.archive_options(password.clone()) };
        let pack = uc_archive::PackOptions {
            password,
            temp_dir: temp_dir(),
            verify: self.config.io.verify_after_copy,
            ..Default::default()
        };
        let (from, sent) = (copy.clone(), Arc::new(parking_lot::Mutex::new(None)));
        let done = sent.clone();
        let title = t!("job-upload", name = name.to_string_lossy().into_owned());
        let queue = uc_ops::queue_name(&[&vfs]);
        self.start_job(
            title,
            queue,
            uc_ops::Start::Now,
            Show::Dialog,
            window,
            cx,
            move |ctx| {
                let open = || ArchiveVfs::open(&vfs, &file, options.clone(), &|| ctx.check());
                let (ar, stamp) = (open()?, Stamp::of(&from).ok());
                let local = VfsPath::local(&from);
                let mut new = LocalVfs.symlink_metadata(&local)?;
                let path = ar.stored(&behind_links(&ar, &path)?);
                let old = match ar.symlink_metadata(&path) {
                    Ok(m) => Some(m),
                    Err(e) if e.kind == VfsErrorKind::NotFound => None,
                    Err(e) => return Err(e),
                };
                // The copy knows nothing about the permissions.
                new.mode = old.as_ref().and_then(|m| m.mode);
                let same = |m: &FileMetadata| base.as_ref().is_some_and(|b| m.is_same_version(b));
                if let Some(m) = old.as_ref().filter(|m| !same(m)) {
                    let info = |path: &VfsPath, m: &FileMetadata| uc_ops::job::FileInfo {
                        place: None,
                        path: path.clone(),
                        size: m.size,
                        modified: m.modified,
                    };
                    let q = uc_ops::Question::Conflict {
                        source: info(&local, &new),
                        target: info(&path, m),
                        suggested_name: String::new(),
                        can_append: false,
                        changed: true,
                    };
                    use uc_ops::Answer::{Overwrite, OverwriteAll};
                    if !matches!(ctx.ask(q), Overwrite | OverwriteAll) {
                        return Ok(());
                    }
                }
                let old = old.map(|m| (FileEntry::new(path.clone(), m), path.clone()));
                let name = path.relative_to(&VfsPath::posix("/")).unwrap_or_default();
                let here: VfsRef = Arc::new(LocalVfs);
                let changes = uc_archive::Changes {
                    replace: old.as_slice(),
                    put: Some((&here, vec![(FileEntry::new(local, new), name)])),
                    ..Default::default()
                };
                let missed = uc_archive::change(ctx, &vfs, &file, changes, options.oem, &pack)?;
                let now = open()?;
                let version = now.symlink_metadata(&path).ok();
                // Only what is in the archive now may be deleted here.
                let stored = stamp.filter(|_| missed == 0).map(|s| (s, version));
                *done.lock() = Some((stored, now.id()));
                Ok(())
            },
            move |a, _, w, cx| {
                let sent = sent.lock().take();
                if let Some(c) = a.edited.iter_mut().find(|c| c.copy == copy) {
                    c.asking = false;
                    if let Some((Some((stamp, base)), _)) = &sent {
                        (c.uploaded, c.base) = (Some(*stamp), base.clone());
                    }
                }
                if let Some((_, id)) = sent {
                    a.reopen_archive(id, None, w, cx);
                }
                a.refresh_all(w, cx)
            },
        );
    }

    // --- text fields inside the window ---------------------------------------

    /// Input that ends with Enter or by losing the focus.
    fn line_input(
        &mut self,
        value: String,
        select: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on: impl Fn(&mut Self, &InputEvent, String, &mut Window, &mut Context<Self>) + 'static,
    ) -> Entity<InputState> {
        let input = cx.new(|cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(value, window, cx);
            s.set_selected_range(select, cx);
            s
        });
        let sub = cx.listen(&input, window, move |this, i, e: &InputEvent, window, cx| {
            let v = i.read(cx).value().to_string();
            on(this, e, v, window, cx);
        });
        input.update(cx, |_, cx| cx.on_release(move |_, _| drop(sub)).detach());
        input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
        input
    }

    fn start_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        let old = self.here().filter().to_string();
        let all = 0..old.len();
        let input = self.line_input(old, all, window, cx, move |this, e, v, window, cx| match e {
            InputEvent::Change => {
                this.panel_mut(side).set_filter(v);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.focus_side(side, window, cx),
            _ => {}
        });
        self.sides[side].filter = Some(input);
    }

    pub fn edit_path(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.panel(side);
        let text =
            if p.vfs.capabilities().virtual_list { String::new() } else { p.path.to_string() };
        let all = 0..text.len();
        let input = self.line_input(text, all, window, cx, move |this, e, v, window, cx| match e {
            InputEvent::PressEnter { .. } => {
                this.focus_side(side, window, cx);
                this.go_text(side, &v, window, cx);
            }
            InputEvent::Blur => {
                this.sides[side].path_edit = None;
                cx.notify();
            }
            _ => {}
        });
        self.sides[side].path_edit = Some(input);
    }

    /// Go where typed text points: a directory, or a file to put the cursor on.
    pub fn go_text(
        &mut self,
        side: usize,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mut vfs, cwd) = self.place(side);
        let mut path = parse_path(text, &*vfs, &cwd);
        if text.trim() == cwd.to_string() {
            // Not every name survives being shown as text.
            path = cwd.clone();
        }
        // A local path also works while an archive is shown. On a server it
        // would be dangerous to land somewhere else without noticing.
        let local = expand_home(text.trim());
        if vfs.local_path(&cwd).is_none()
            && !vfs.capabilities().remote
            && local.is_absolute()
            && !vfs.exists(&path).unwrap_or(false)
            && local.exists()
        {
            vfs = Arc::new(LocalVfs);
            path = VfsPath::local(local);
        }
        self.go_path(side, vfs, path, window, cx);
    }

    /// The same for a path that is on this computer whatever the panel shows.
    pub fn go_local(
        &mut self,
        side: usize,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let home = std::env::home_dir().unwrap_or_default();
        let path = parse_path(path, &LocalVfs, &VfsPath::local(home));
        self.go_to_local(side, path, window, cx);
    }

    pub fn go_to_local(
        &mut self,
        side: usize,
        path: VfsPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_path(side, Arc::new(LocalVfs), path, window, cx);
    }

    pub fn go_path(
        &mut self,
        side: usize,
        vfs: VfsRef,
        path: VfsPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (v, p) = (vfs.clone(), path.clone());
        let work = blocking(move || Ok(v.metadata(&p)?.is_dir()));
        let request = self.begin(side);
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |this, window, cx| {
                cx.notify();
                if !this.arrived(side, request) {
                    return;
                }
                match (r, path.parent()) {
                    (Ok(false), Some(dir)) => {
                        this.go(side, vfs, dir, Goto::Normal(path.file_name()), window, cx)
                    }
                    (Ok(_), _) => this.go(side, vfs, path, Goto::Normal(None), window, cx),
                    (Err(e), _) => notify_error(e, window, cx),
                }
            });
        })
        .detach();
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        let Some(e) = self.here().current().cloned() else { return };
        let vfs = &self.here().vfs;
        let archive = self.archive(vfs);
        if archive.as_ref().is_some_and(|a| !a.can_change()) {
            return info(t!("archive-read-only"), window, cx);
        }
        if archive.is_none() && !vfs.capabilities().rename {
            return info(t!("cannot-rename-here"), window, cx);
        }
        let name = e.name.to_string_lossy().into_owned();
        let seen = self.identify(&e);
        let stem = 0..if e.meta.kind.is_dir_like() {
            name.len()
        } else {
            uc_core::vfs::split_extension(&name).0.len()
        };
        let from = e.path.clone();
        // Not the name itself, which may have signs that cannot be typed.
        let old = name.clone();
        let input =
            self.line_input(name, stem, window, cx, move |this, ev, v, window, cx| match ev {
                InputEvent::PressEnter { .. } if this.sides[side].rename.take().is_some() => {
                    this.focus_side(side, window, cx);
                    if old != v && !v.is_empty() {
                        this.rename_file(side, from.clone(), seen.clone(), v, window, cx);
                    }
                }
                InputEvent::Blur => {
                    this.sides[side].rename = None;
                    cx.notify();
                }
                _ => {}
            });
        self.sides[side].rename = Some((e.path, input));
    }

    /// Listings on Windows do not say which file it is, so ask now.
    fn identify(&self, e: &FileEntry) -> Seen {
        let known = e.meta.id.is_some() || self.place(self.active).0.capabilities().remote;
        let seen = Arc::new(parking_lot::Mutex::new(e.meta.clone()));
        if !known {
            let (vfs, path, out) = (self.place(self.active).0, e.path.clone(), seen.clone());
            drop(blocking(move || {
                *out.lock() = vfs.symlink_metadata(&path)?;
                Ok(())
            }));
        }
        seen
    }

    fn rename_file(
        &mut self,
        side: usize,
        from: VfsPath,
        seen: Seen,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = uc_ops::transfer::check_name(&name) {
            return notify_error(e, window, cx);
        }
        let vfs = self.place(side).0;
        if let Some(ar) = self.archive(&vfs) {
            let change = dialogs::ZipChange {
                rename: Some((from, name.clone())),
                focus: Some((side, name.into())),
                ..Default::default()
            };
            let title = t!("cmd-rename-inline");
            return dialogs::alter_zip(self, title, ar, change, uc_ops::Start::Now, window, cx);
        }
        let Some(to) = from.parent().map(|d| d.join(&name)) else { return };
        let (f, t, id) = (from.clone(), to.clone(), vfs.id());
        // The file system knows best when `foo` and `Foo` are one file.
        let expected = seen.lock().clone();
        let work = blocking(move || {
            // Typing took a while.
            let now = vfs.symlink_metadata(&f)?;
            if !now.is_same_file(&expected) {
                return Ok(Some(now));
            }
            vfs.rename(&f, &t, false).map(|()| None)
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            let _ = this.update_here(cx, |this, window, cx| {
                match r {
                    Err(e) => return notify_error(e, window, cx),
                    Ok(Some(now)) => {
                        *seen.lock() = now;
                        let this = cx.entity();
                        let why = VfsError::io(t!("error-replaced")).at(&from).to_string();
                        Form::new(t!("cmd-rename-inline"))
                            .field(form::note(why))
                            .button("retry", t!("retry"))
                            .open(window, cx, move |_, _, window, cx| {
                                let (from, seen, name) = (from.clone(), seen.clone(), name.clone());
                                this.update(cx, |this, cx| {
                                    this.rename_file(side, from, seen, name, window, cx)
                                });
                                Ok(())
                            });
                        return;
                    }
                    Ok(None) => {}
                }
                this.files_renamed(&id, &HashMap::from([(from, to)]));
                this.refresh_to(side, Some(name.into()), window, cx);
                this.refresh(1 - side, window, cx);
            });
        })
        .detach();
    }

    /// Search result lists follow the files that we rename.
    pub fn files_renamed(&mut self, vfs: &str, names: &HashMap<VfsPath, VfsPath>) {
        for list in self.net.lists.iter().filter_map(|l| l.upgrade()) {
            if list.underlying().is_some_and(|v| v.id() == vfs) {
                list.renamed(names);
            }
        }
    }

    // --- command line --------------------------------------------------------

    fn insert_name(&mut self, full: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.here().current() else { return };
        // There a command gets a letter for the share, which goes away before a
        // program that runs already opens the file.
        let dir = e.path.as_local().and_then(|p| p.parent());
        let full = full || dir.is_some_and(launch::on_network);
        let s = if full { e.path.to_string() } else { e.name.to_string_lossy().into_owned() };
        // Another name than the real one would lead nowhere, or elsewhere.
        let odd = match e.path.as_local() {
            Some(p) if full => p.to_str().is_none(),
            _ => e.name.to_str().is_none(),
        };
        let Some(s) = launch::quote(&s).filter(|_| !odd) else {
            return info(t!("not-for-shell"), window, cx);
        };
        let line = self.command_line.read(cx).value();
        let space = if line.is_empty() || line.ends_with(' ') { "" } else { " " };
        self.add_to_line(&format!("{space}{s}"), window, cx);
    }

    fn add_to_line(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.command_line.update(cx, |i, cx| {
            let v = format!("{}{text}", i.value());
            let end = v.len();
            i.set_value(v, window, cx);
            i.set_selected_range(end..end, cx);
        });
    }

    /// Letters that do not search begin a command.
    fn type_command(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::CommandLine, window, cx);
        self.add_to_line(text, window, cx);
    }

    pub fn command_line_key(
        &mut self,
        e: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let step: isize = match e.keystroke.key.as_str() {
            "up" => -1,
            "down" => 1,
            "escape" => {
                self.command_line.update(cx, |i, cx| i.set_value("", window, cx));
                self.focus_side(self.active, window, cx);
                return cx.stop_propagation();
            }
            _ => return,
        };
        cx.stop_propagation();
        let n = self.history.len();
        let at = self.history_at.unwrap_or(n).saturating_add_signed(step).min(n);
        self.history_at = (at < n).then_some(at);
        let v = self.history.get(at).cloned().unwrap_or_default();
        self.command_line.update(cx, |i, cx| {
            let end = v.len();
            i.set_value(v, window, cx);
            i.set_selected_range(end..end, cx);
        });
    }

    pub fn run_command_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.command_line.read(cx).value().trim().to_string();
        let side = self.active;
        let dir = self.local_dir(side);
        let to = crate::toolbar::goes_to(&line);
        if !line.is_empty() && to.is_none() && dir.is_none() {
            // Somewhere else, the same words could do harm.
            return info(t!("no-commands-here"), window, cx);
        }
        self.command_line.update(cx, |i, cx| i.set_value("", window, cx));
        self.focus_side(side, window, cx);
        if line.is_empty() {
            return self.open_current(false, window, cx);
        }
        self.history.retain(|h| *h != line);
        self.history.push(line.clone());
        if self.history.len() > 100 {
            self.history.remove(0);
        }
        self.history_at = None;
        if let Some(to) = to {
            return self.go_text(side, &launch::unquote(to), window, cx);
        }
        if let Err(e) = launch::shell(&line, &dir.unwrap_or_default()) {
            notify_error(e, window, cx);
        }
    }

    fn terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (vfs, path) = self.place(self.active);
        let r = match (vfs.local_path(&path), self.net.connected.get(&vfs.id())) {
            (Some(d), _) => launch::terminal(&d, &self.config.terminal),
            (None, Some(c)) if c.protocol.is_ssh() && c.proxy.is_some() => {
                return info(t!("terminal-proxy"), window, cx);
            }
            (None, Some(c)) if c.protocol.is_ssh() => {
                let line = uc_net::ssh_command(c, &path.to_string());
                launch::terminal_run(&line[0], &line[1..], &self.config.terminal)
            }
            _ => return info(t!("no-terminal-here"), window, cx),
        };
        if let Err(e) = r {
            notify_error(e, window, cx);
        }
    }

    // --- persistence ----------------------------------------------------------

    /// The user wants these settings, even in place of a file that we could not
    /// read. That one is kept aside.
    pub fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.stored.set_aside() {
            return notify_error(e, window, cx);
        }
        self.config_writable = true;
        self.save_config(window, cx);
    }

    /// Whether it is stored; the user learns when it is not.
    pub fn save_config(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.config_writable && self.share_config(config::Shared::save, window, cx).is_ok()
    }

    /// Another running copy may have changed something meanwhile.
    pub fn update_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.config_writable {
            let _ = self.share_config(config::Shared::update, window, cx);
        }
    }

    fn share_config(
        &mut self,
        f: fn(&mut config::Shared<Config>, &mut Config) -> std::io::Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), ()> {
        let before = self.config.clone();
        let r = f(&mut self.stored, &mut self.config).map_err(|e| notify_error(e, window, cx));
        if self.config != before {
            self.config = std::mem::take(&mut self.config).limited();
            self.apply_config(window, cx);
        }
        r
    }

    pub fn save_state(&self, window: Option<&Window>, _: &App) {
        let side = |s: &Side| {
            let mut out = SideState { active: 0, tabs: Vec::new() };
            for (i, p) in s.tabs.items.iter().enumerate() {
                // Servers and archives are not opened again by themselves;
                // the tab returns to the directory it was opened from.
                let (mut vfs, mut path) = (p.vfs.clone(), p.path.clone());
                while let Some((v, d, _)) = vfs.leave() {
                    (vfs, path) = (v, d);
                }
                if vfs.local_path(&path).is_none() {
                    continue;
                }
                if i <= s.tabs.active {
                    out.active = out.tabs.len();
                }
                out.tabs.push(TabState {
                    path: path.encode(),
                    sort: p.sort,
                    locked: p.locked,
                    brief: p.brief,
                    thumbs: p.thumbs,
                    home: p
                        .home
                        .as_ref()
                        .filter(|(v, p)| v.local_path(p).is_some())
                        .map(|h| h.1.encode()),
                });
            }
            out
        };
        let bounds = window.map(|w| w.window_bounds().get_bounds());
        let old = config::load::<State>(&self.dir.join("state.toml")).unwrap_or_default();
        let st = State {
            left: side(&self.sides[0]),
            right: side(&self.sides[1]),
            right_active: self.active == 1,
            split: Some(self.split).filter(|s| *s != 0.5),
            columns: self.columns,
            tree: self.tree.is_some(),
            command_history: self.history.clone(),
            fields: self.fields.clone(),
            recent_dirs: self
                .recent
                .iter()
                .filter(|(v, p)| v.local_path(p).is_some())
                .map(|(_, p)| p.encode())
                .collect(),
            window: bounds
                .map(|b| [b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from))
                .or(old.window),
            updates_checked: self.updates_checked.max(old.updates_checked),
        };
        // Losing the last position is not worth a message.
        let _ = config::save_soon(&self.dir.join("state.toml"), &st);
    }
    pub fn quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_state(Some(window), cx);
        let n = self.jobs.active();
        let edited: Vec<_> = self
            .edited
            .iter()
            .filter(|c| c.changed())
            .filter_map(|c| Some((c.copy.clone(), c.origin.clone()?, c.path.clone())))
            .collect();
        let compared = crate::compare::unsaved(cx);
        if n == 0 && edited.is_empty() && compared.is_empty() || self.left_background {
            return cx.quit();
        }
        // One question is enough.
        if std::mem::replace(&mut self.quitting, true) {
            return;
        }
        let this = cx.entity();
        let stays = this.clone();
        let mut f = Form::new(t!("quit-title"));
        if n > 0 {
            f = f.field(form::note(t!("quit-running", count = n as i64)));
        }
        if !edited.is_empty() {
            let names = edited.iter().map(|(_, v, p)| format!("{}{p}", v.label()));
            let names = names.collect::<Vec<_>>().join("\n");
            f = f.field(form::note(format!("{}\n{names}", t!("quit-edited"))));
            f = f.button("upload", t!("upload"));
        }
        if !compared.is_empty() {
            let names = compared.join("\n");
            f = f.field(form::note(format!("{}\n{names}", t!("compare-unsaved"))));
        }
        let quit = if n > 0 { t!("quit-cancel-jobs") } else { t!("quit-title") };
        f.danger("quit", quit)
            .on_cancel(move |_, cx| stays.update(cx, |this, _| this.quitting = false))
            .open(window, cx, move |id, _, window, cx| {
                this.update(cx, |this, cx| {
                    if id == "upload" {
                        this.quitting = false;
                        for (copy, origin, path) in edited.clone() {
                            this.upload(copy, origin, path, window, cx);
                        }
                        return;
                    }
                    this.left_background = true;
                    let jobs = this.jobs.jobs();
                    jobs.iter().for_each(|j| j.cancel());
                    // Give them a moment to delete their unfinished files.
                    cx.spawn(async move |_, cx| {
                        for _ in 0..50 {
                            if jobs.iter().all(|j| j.state().is_finished()) {
                                break;
                            }
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(100))
                                .await;
                        }
                        cx.update(|cx| cx.quit());
                    })
                    .detach();
                });
                Ok(())
            });
    }
}

/// Run something in the main window, from any other window.
pub fn in_main(
    app: &Entity<Commander>,
    cx: &mut App,
    f: impl FnOnce(&mut Commander, &mut Window, &mut Context<Commander>) + 'static,
) {
    let (app, handle) = (app.clone(), app.read(cx).window);
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, window, cx| app.update(cx, |a, cx| f(a, window, cx)));
    });
}

/// The Finder opens it as a whole, so do we.
pub fn is_package(vfs: &VfsRef, e: &FileEntry) -> bool {
    e.meta.kind.is_dir_like() && vfs.local_path(&e.path).is_some_and(|p| uc_io::is_package(&p))
}

/// Unique also across the panels, which can be swapped.
fn next_request() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The file installed with the program, in the default browser. `place` is a
/// part of it, one of those that `uc-manual` knows.
pub fn open_manual(place: &str, window: &mut Window, cx: &mut App) {
    let program = std::env::current_exe().unwrap_or_default();
    let dir = program.parent().unwrap_or(Path::new(""));
    let file = manual(dir, &uc_i18n::language(), place);
    if let Err(e) = file.metadata().and_then(|_| launch::open(&file)) {
        notify_error(VfsError::from(e).at(file.display()), window, cx);
    }
}

/// The manual in this language or in English. Next to the program, or where
/// packages for macOS and Linux put it.
pub fn manual(program_dir: &Path, language: &str, place: &str) -> PathBuf {
    let next_to = program_dir.join("manual");
    let above = program_dir.parent().unwrap_or(program_dir);
    let mac = above.join("Resources/manual");
    let linux = above.join("share/doc/ultimatecommander/manual");
    let page = |tag: &str| {
        let dot = if place.is_empty() { "" } else { "." };
        let name = format!("{tag}{dot}{place}.html");
        [&next_to, &mac, &linux].map(|d| d.join(&name)).into_iter().find(|f| f.is_file())
    };
    let english = || page(uc_i18n::DEFAULT);
    page(language).or_else(english).unwrap_or(next_to)
}

pub fn command_name(c: Command) -> String {
    // Windows has no permissions of the Unix kind to change.
    if cfg!(windows) && c == Command::Permissions {
        return t!("cmd-attributes");
    }
    uc_i18n::translate(&format!("cmd-{}", c.id()), &[])
}

pub fn expand_home(s: &str) -> PathBuf {
    match (s.strip_prefix('~'), std::env::home_dir()) {
        (Some(rest), Some(h)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            h.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(s),
    }
}

/// Typed path on `vfs`; relative ones start at `cwd`.
pub fn parse_path(s: &str, vfs: &dyn Vfs, cwd: &VfsPath) -> VfsPath {
    let s = s.trim();
    match vfs.local_path(cwd) {
        Some(_) => resolve(&expand_home(s), vfs, cwd),
        None => resolve(Path::new(s), vfs, cwd),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn upload_goes_behind_the_link() {
        use std::os::unix::fs::symlink;
        let d = tempfile::tempdir().unwrap();
        // No links in the path of the temporary directory itself.
        let root = d.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("versions/deep")).unwrap();
        std::fs::write(root.join("versions/a"), "x").unwrap();
        symlink("versions/a", root.join("one")).unwrap();
        symlink("./one", root.join("two")).unwrap();
        symlink("nowhere", root.join("broken")).unwrap();
        let to = |n: &str| behind_links(&LocalVfs, &VfsPath::local(root.join(n)));
        // Not typed by anybody: blanks and `~` are parts of the name.
        std::fs::write(root.join("versions/ ~ "), "x").unwrap();
        symlink("versions/ ~ ", root.join("odd")).unwrap();
        symlink("~", root.join("tilde")).unwrap();
        symlink("versions/a", root.join("~")).unwrap();
        assert_eq!(to("odd").unwrap(), VfsPath::local(root.join("versions/ ~ ")));
        for n in ["versions/a", "one", "two", "tilde"] {
            assert_eq!(to(n).unwrap(), VfsPath::local(root.join("versions/a")), "{n}");
        }
        assert!(to("broken").is_err());
        assert!(to("deleted").is_ok());
        // `deep/..` is not where the text says.
        symlink("versions/deep", root.join("deep")).unwrap();
        std::fs::write(root.join("a"), "another").unwrap();
        symlink("deep/../a", root.join("tricky")).unwrap();
        assert!(to("tricky").is_err());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn servers_can_be_typed() {
        let cwd = VfsPath::local(r"C:\dir");
        let to = |s: &str| parse_path(s, &LocalVfs, &cwd).to_string();
        assert_eq!(to(r"\\server"), r"\\server");
        assert_eq!(to(r"\\server\share\a\..\b"), r"\\server\share\b");
        assert_eq!(to(r"\top"), r"C:\top");
        assert_eq!(to("sub"), r"C:\dir\sub");
    }
}
