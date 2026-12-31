//! The settings window and the list of all commands with their shortcuts.

use crate::{
    commander::{Commander, command_name, in_main},
    keys,
    prelude::*,
};
use component::{
    IndexPath,
    color_picker::{ColorPickerState, ColorSelect},
    searchable_list::SearchableVec,
    select::{Select, SelectState},
};
use std::{ops::RangeInclusive, str::FromStr};
use uc_core::{
    config::{
        Config, Confirm, DateChoice, DirStyle, IconChoice, ListColors, MarkButton, OnConflict,
        PluginConfig, QuickSearch, ThemeChoice, TypeColor, rgb_of,
    },
    format::{SizeStyle, SizeUnits},
    keymap::{Chord, Command, Os, Profile},
};

const PAGES: [(&str, IconName); 8] = [
    ("page-look", IconName::Palette),
    ("page-files", IconName::File),
    ("page-control", IconName::Keyboard),
    ("page-operations", IconName::Copy),
    ("page-system", IconName::HardDrive),
    ("page-history", IconName::RotateCcwClock),
    ("page-connections", IconName::Server),
    ("page-plugins", IconName::Package),
];

// Where a wrong number is.
const LOOK: usize = 0;
const FILES: usize = 1;
const SYSTEM: usize = 4;
const HISTORY: usize = 5;
const CONNECTIONS: usize = 6;

type Fonts = SelectState<SearchableVec<SharedString>>;

/// Text fields; the other values are in the draft.
struct Fields {
    font_size: Entity<InputState>,
    editor: Entity<InputState>,
    viewer: Entity<InputState>,
    terminal: Entity<InputState>,
    ignore: Entity<InputState>,
    brief: Entity<InputState>,
    buffer: Entity<InputState>,
    direct: Entity<InputState>,
    left: Entity<InputState>,
    right: Entity<InputState>,
    directories: Entity<InputState>,
    values: Entity<InputState>,
    lock: Entity<InputState>,
    timeout: Entity<InputState>,
    retries: Entity<InputState>,
}

struct PluginRow {
    file: String,
    extensions: Entity<InputState>,
    enabled: bool,
    /// Why it does not work here.
    error: Option<String>,
}

pub struct SettingsView {
    app: Entity<Commander>,
    /// What the user has chosen so far.
    draft: Config,
    /// What the window started from. Only what differs from it was changed here;
    /// the rest may have been changed elsewhere since.
    base: Config,
    page: usize,
    fields: Fields,
    fonts: Entity<Fonts>,
    colors: Vec<(Entity<InputState>, Entity<ColorPickerState>)>,
    /// Those of the lists, for the dark theme or for the light one.
    list: ([Entity<ColorPickerState>; ListColors::COUNT], bool),
    plugins: Vec<PluginRow>,
    shortcuts: Entity<Shortcuts>,
    cleared: bool,
    error: Option<String>,
    focus: FocusHandle,
}

pub fn open(a: &mut Commander, _: &mut Window, cx: &mut Context<Commander>) {
    // Two of them would undo what the other one has changed.
    if let Some((window, view)) = &a.settings
        && view.upgrade().is_some()
        && window.update(cx, |_, w, _| w.activate_window()).is_ok()
    {
        return;
    }
    let (app, config) = (cx.entity(), a.config.clone());
    crate::tool_window(&t!("cmd-settings"), 780., 560., cx, move |window, cx| {
        let view = cx.new(|cx| SettingsView::new(app.clone(), config, window, cx));
        let opened = (window.window_handle(), view.downgrade());
        app.update(cx, |a, _| a.settings = Some(opened));
        view
    });
}

fn number<T: FromStr + PartialOrd + std::fmt::Display>(
    text: &str,
    label: &str,
    range: RangeInclusive<T>,
) -> Result<T, String> {
    text.trim().parse().ok().filter(|n| range.contains(n)).ok_or_else(|| {
        t!(
            "number-between",
            name = label.trim_end_matches(':').to_string(),
            from = range.start().to_string(),
            to = range.end().to_string()
        )
    })
}

fn to_hsla(rgb_value: u32) -> Hsla {
    rgb(rgb_value).into()
}

fn to_hex(c: Hsla) -> String {
    let c = c.to_rgb();
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
}

impl SettingsView {
    fn new(
        app: Entity<Commander>,
        draft: Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut names: Vec<SharedString> = vec![t!("font-default").into()];
        names.extend(cx.text_system().all_font_names().into_iter().map(SharedString::from));
        let at = match draft.view.font.as_str() {
            "" => 0,
            f => names.iter().position(|n| n == f).unwrap_or_else(|| {
                // Not installed here, but still what the user wants.
                names.insert(1, f.to_string().into());
                1
            }),
        };
        let fonts = cx.new(|cx| {
            SelectState::new(SearchableVec::new(names), Some(IndexPath::new(at)), window, cx)
                .searchable(true)
        });
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut text = |v: String| cx.new(|cx| InputState::new(window, cx).default_value(v));
        let c = &draft;
        let fields = Fields {
            font_size: text(c.view.font_size.to_string()),
            editor: text(c.editor.clone()),
            viewer: text(c.viewer.clone()),
            terminal: text(c.terminal.clone()),
            ignore: text(c.view.ignore.clone()),
            brief: text(c.view.brief_width.to_string()),
            buffer: text((c.io.buffer_size >> 10).to_string()),
            direct: text((c.io.direct_io_threshold >> 20).to_string()),
            left: text(c.startup.left.clone()),
            right: text(c.startup.right.clone()),
            directories: text(c.history.directories.to_string()),
            values: text(c.history.fields.to_string()),
            lock: text(c.vault_lock_minutes.to_string()),
            timeout: text(c.net.timeout_seconds.to_string()),
            retries: text(c.net.retries.to_string()),
        };
        let shortcuts = cx.new(|cx| Shortcuts::new(app.clone(), window, cx));
        let colors = draft.view.colors.clone();
        let list = list_pickers(&draft, window, cx);
        let plugins = draft.plugins.clone();
        let mut this = Self {
            app,
            base: draft.clone(),
            draft,
            page: 0,
            fields,
            fonts,
            colors: Vec::new(),
            list,
            plugins: Vec::new(),
            shortcuts,
            cleared: false,
            error: None,
            focus,
        };
        for t in colors {
            this.add_color(&t.mask, t.rgb().map_or(gpui_kit::black(), to_hsla), window, cx);
        }
        for p in plugins {
            this.add_plugin(p, window, cx);
        }
        this
    }

    fn add_plugin(&mut self, p: PluginConfig, window: &mut Window, cx: &mut Context<Self>) {
        let extensions = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(p.extensions)
                .placeholder(t!("plugin-extensions"))
        });
        self.plugins.push(PluginRow { file: p.file, extensions, enabled: p.enabled, error: None });
    }

    /// Let the user find plugins, and try right away whether they work.
    fn choose_plugin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let what =
            PathPromptOptions { files: true, directories: false, multiple: true, prompt: None };
        let paths = cx.prompt_for_paths(what);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            for path in paths {
                let file = path.display().to_string();
                let extensions = default_extensions(&path).unwrap_or_default();
                let new = PluginConfig { file: file.clone(), extensions, enabled: true };
                let added = this.update_in(cx, |s, window, cx| {
                    if s.plugins.iter().any(|p| p.file == new.file) {
                        return false;
                    }
                    s.add_plugin(new, window, cx);
                    cx.notify();
                    true
                });
                if !added.unwrap_or(false) {
                    continue;
                }
                let tried = file.clone();
                let r = blocking(move || uc_archive::try_plugin(&tried)).await;
                let _ = this.update(cx, |s, cx| {
                    if let Some(p) = s.plugins.iter_mut().find(|p| p.file == file) {
                        p.error = r.err().map(|e| e.to_string());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn add_color(&mut self, mask: &str, c: Hsla, window: &mut Window, cx: &mut Context<Self>) {
        let mask = cx.new(|cx| {
            InputState::new(window, cx).default_value(mask.to_string()).placeholder("*.zip;*.7z")
        });
        self.colors.push((mask, cx.new(|cx| ColorPickerState::new(window, cx).default_value(c))));
    }

    /// What is chosen now goes to the theme that it was chosen for.
    fn keep_list_colors(&self, c: &mut Config, cx: &App) {
        let (pickers, dark) = &self.list;
        let chosen = ListColors::of(
            pickers.each_ref().map(|p| p.read(cx).value().map(to_hex).unwrap_or_default()),
        );
        *if *dark { &mut c.view.dark } else { &mut c.view.light } = chosen;
    }

    /// The draft with the text fields, or the page and the message.
    fn collect(&self, cx: &App) -> Result<Config, (usize, String)> {
        let f = &self.fields;
        let text = |i: &Entity<InputState>| i.read(cx).value().trim().to_string();
        let mut c = self.draft.clone();
        self.keep_list_colors(&mut c, cx);
        let look = |e| (LOOK, e);
        c.view.font_size =
            number(&text(&f.font_size), &t!("font-size"), Config::FONT_SIZES).map_err(look)?;
        let fonts = self.fonts.read(cx);
        c.view.font = match fonts.selected_index(cx).map(|i| i.row) {
            Some(0) | None => String::new(),
            _ => fonts.selected_value().map(|v| v.to_string()).unwrap_or_default(),
        };
        c.view.colors = self
            .colors
            .iter()
            .filter(|(m, _)| !text(m).is_empty())
            .map(|(m, p)| TypeColor {
                mask: text(m),
                color: to_hex(p.read(cx).value().unwrap_or_default()),
            })
            .collect();
        c.plugins = self
            .plugins
            .iter()
            .map(|p| PluginConfig {
                file: p.file.clone(),
                extensions: text(&p.extensions),
                enabled: p.enabled,
            })
            .collect();
        (c.editor, c.viewer) = (text(&f.editor), text(&f.viewer));
        (c.terminal, c.view.ignore) = (text(&f.terminal), text(&f.ignore));
        c.view.brief_width = number(&text(&f.brief), &t!("brief-width"), Config::BRIEF_WIDTHS)
            .map_err(|e| (FILES, e))?;
        let system = |e| (SYSTEM, e);
        let buffers = Config::BUFFERS.start() >> 10..=Config::BUFFERS.end() >> 10;
        c.io.buffer_size =
            number(&text(&f.buffer), &t!("buffer-size"), buffers).map_err(system)? << 10;
        c.io.direct_io_threshold =
            number(&text(&f.direct), &t!("direct-io-from"), 0..=1 << 20).map_err(system)? << 20;
        (c.startup.left, c.startup.right) = (text(&f.left), text(&f.right));
        let history = |e| (HISTORY, e);
        c.history.directories =
            number(&text(&f.directories), &t!("history-directories"), Config::HISTORY)
                .map_err(history)?;
        c.history.fields =
            number(&text(&f.values), &t!("history-fields"), Config::HISTORY).map_err(history)?;
        let connections = |e| (CONNECTIONS, e);
        c.vault_lock_minutes =
            number(&text(&f.lock), &t!("vault-lock-minutes"), 0..=10_000).map_err(connections)?;
        c.net.timeout_seconds =
            number(&text(&f.timeout), &t!("net-timeout"), Config::TIMEOUTS).map_err(connections)?;
        c.net.retries =
            number(&text(&f.retries), &t!("net-retries"), Config::RETRIES).map_err(connections)?;
        Ok(c)
    }

    fn apply(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let new = match self.collect(cx) {
            Ok(c) => c,
            Err((page, e)) => {
                (self.page, self.error) = (page, Some(e));
                return;
            }
        };
        self.error = None;
        let base = std::mem::replace(&mut self.base, new.clone());
        in_main(&self.app, cx, move |a, window, cx| {
            // Something else may have been changed elsewhere since.
            a.config = uc_core::config::merged(&base, &new, &a.config).unwrap_or(new);
            a.apply_config(window, cx);
            a.save_settings(window, cx);
        });
        if close {
            window.remove_window();
        } else {
            // In the language that was just chosen.
            window.defer(cx, |window, _| window.set_window_title(&t!("cmd-settings")));
        }
    }

    fn show(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        let n = PAGES.len();
        match e.keystroke.key.as_str() {
            "escape" => window.remove_window(),
            "tab" if m.control && m.shift => self.show((self.page + n - 1) % n, window, cx),
            "tab" if m.control => self.show((self.page + 1) % n, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    // --- controls -------------------------------------------------------------

    fn check(
        &self,
        id: &'static str,
        label: String,
        field: fn(&mut Config) -> &mut bool,
        cx: &mut Context<Self>,
    ) -> Checkbox {
        let on = *field(&mut self.draft.clone());
        Checkbox::new(id).label(label).checked(on).on_click(cx.listener(
            move |s, on: &bool, _, cx| {
                *field(&mut s.draft) = *on;
                cx.notify();
            },
        ))
    }

    fn list(
        &self,
        id: &'static str,
        options: Vec<String>,
        selected: usize,
        set: impl Fn(&mut Config, usize) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.weak_entity();
        dropdown(id, options, selected, move |i, _, cx| {
            let _ = this.update(cx, |s, cx| {
                set(&mut s.draft, i);
                cx.notify();
            });
        })
        .into_any_element()
    }

    // --- pages ----------------------------------------------------------------

    fn list_colors(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let (pickers, dark) = &self.list;
        let names = [
            t!("color-text"),
            t!("color-background"),
            t!("color-stripe"),
            t!("color-marked"),
            t!("color-cursor"),
        ];
        let which = if *dark { t!("list-colors-dark") } else { t!("list-colors-light") };
        let mut out = vec![title(t!("list-colors"), cx), note(which, cx)];
        out.extend(names.into_iter().zip(pickers).enumerate().map(|(i, (name, p))| {
            let own = p.read(cx).value().is_some();
            let select = ColorSelect::new(p).small().placeholder(t!("color-default"));
            let reset = icon_button(("no-color", i), IconName::RotateCcw, t!("color-default"))
                .on_click(cx.listener(move |s, _, window, cx| {
                    s.list.0[i] = cx.new(|cx| ColorPickerState::new(window, cx));
                    cx.notify();
                }));
            let row = h_flex().gap_2().child(div().w(px(130.)).child(select));
            line(name, row.when(own, |d| d.child(reset)))
        }));
        out
    }

    fn look(&mut self, cx: &mut Context<Self>) -> Div {
        let (tags, names): (Vec<_>, Vec<_>) = uc_i18n::languages().into_iter().unzip();
        let mut languages = vec![t!("system-language")];
        languages.extend(names);
        let language = tags.iter().position(|l| *l == self.draft.language).map_or(0, |i| i + 1);
        let language = self.list(
            "language",
            languages,
            language,
            move |c, i| {
                c.language = i.checked_sub(1).map_or(String::new(), |i| tags[i].clone());
            },
            cx,
        );
        const THEMES: [ThemeChoice; 3] =
            [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark];
        let theme = self.list(
            "theme",
            vec![t!("theme-system"), t!("theme-light"), t!("theme-dark")],
            index(&THEMES, self.draft.theme),
            |c, i| c.theme = THEMES[i],
            cx,
        );
        page()
            .child(line(t!("language"), language))
            .child(line(t!("theme"), theme))
            .child(title(t!("list-font"), cx))
            .child(line(
                t!("font"),
                div().w(px(280.)).child(
                    Select::new(&self.fonts)
                        .id("font")
                        .small()
                        .search_placeholder(t!("filter"))
                        .menu_max_h(px(260.)),
                ),
            ))
            .child(line(t!("font-size"), small("font-size", &self.fields.font_size)))
            .child(title(t!("shown-bars"), cx))
            .child(self.check("bar-tools", t!("bar-tools"), |c| &mut c.bars.tools, cx))
            .child(self.check("bar-volumes", t!("bar-volumes"), |c| &mut c.bars.volumes, cx))
            .child(self.check("bar-tabs", t!("bar-tabs"), |c| &mut c.bars.tabs, cx))
            .child(self.check("bar-line", t!("bar-line"), |c| &mut c.bars.command_line, cx))
            .child(self.check("bar-keys", t!("bar-keys"), |c| &mut c.bars.keys, cx))
            .children(self.list_colors(cx))
    }

    fn files(&mut self, cx: &mut Context<Self>) -> Div {
        const ICONS: [IconChoice; 3] = [IconChoice::System, IconChoice::Simple, IconChoice::None];
        const SIZES: [SizeStyle; 3] = [SizeStyle::Bytes, SizeStyle::Kilobytes, SizeStyle::Auto];
        const DATES: [DateChoice; 2] = [DateChoice::Iso, DateChoice::System];
        let icons = self.list(
            "icons",
            vec![t!("icons-system"), t!("icons-simple"), t!("icons-none")],
            index(&ICONS, self.draft.icons),
            |c, i| c.icons = ICONS[i],
            cx,
        );
        let units = self.draft.view.units;
        let example = |s: SizeStyle| s.format(1_234_567, units);
        let sizes = self.list(
            "sizes",
            SIZES
                .into_iter()
                .zip([t!("sizes-bytes"), t!("sizes-kilobytes"), t!("sizes-auto")])
                .map(|(s, name)| format!("{name}: {}", example(s)))
                .collect(),
            index(&SIZES, self.draft.view.sizes),
            |c, i| c.view.sizes = SIZES[i],
            cx,
        );
        const UNITS: [SizeUnits; 3] = [SizeUnits::Decimal, SizeUnits::Binary, SizeUnits::Iec];
        let units = self.list(
            "units",
            UNITS.iter().map(|u| format!("{} = {} B", u.kilobyte(), u.base())).collect(),
            index(&UNITS, units),
            |c, i| c.view.units = UNITS[i],
            cx,
        );
        let now = std::time::SystemTime::now();
        let system = uc_core::format::DateStyle::of_locale(&uc_i18n::date_locale());
        let iso = uc_core::format::DateStyle::Iso.format(now, false);
        let dates = self.list(
            "dates",
            vec![iso, format!("{}: {}", t!("system-language"), system.format(now, false))],
            index(&DATES, self.draft.view.dates),
            |c, i| c.view.dates = DATES[i],
            cx,
        );
        let example = t!("dir-example");
        const STYLES: [DirStyle; 3] = [DirStyle::Plain, DirStyle::Brackets, DirStyle::Slash];
        let directories = self.list(
            "dir-style",
            vec![
                example.clone(),
                format!("[{example}]"),
                format!("{example}{}", std::path::MAIN_SEPARATOR),
            ],
            index(&STYLES, self.draft.view.directories),
            |c, i| c.view.directories = STYLES[i],
            cx,
        );
        let icon_size = self.list(
            "icon-size",
            Config::ICON_SIZES.map(|n| n.to_string()).to_vec(),
            index(&Config::ICON_SIZES, self.draft.view.icon_size),
            |c, i| c.view.icon_size = Config::ICON_SIZES[i],
            cx,
        );
        let sorting = self.list(
            "sorting",
            vec![t!("sort-numbers"), t!("sort-signs")],
            !self.draft.view.natural_order as usize,
            |c, i| c.view.natural_order = i == 0,
            cx,
        );
        let sorted_dirs = self.list(
            "sorted-dirs",
            vec![t!("dirs-like-files"), t!("dirs-by-name")],
            self.draft.view.directories_by_name as usize,
            |c, i| c.view.directories_by_name = i == 1,
            cx,
        );
        let ignore = div().w(px(280.)).child(Input::new(&self.fields.ignore).id("ignore").small());
        let rows = self.colors.iter().enumerate().map(|(i, (mask, color))| {
            h_flex()
                .gap_2()
                .child(div().w(px(280.)).child(Input::new(mask).id(("mask", i)).small()))
                .child(div().w(px(130.)).child(ColorSelect::new(color).small()))
                .child(icon_button(("remove-color", i), IconName::Trash, t!("remove")).on_click(
                    cx.listener(move |s, _, _, cx| {
                        s.colors.remove(i);
                        cx.notify();
                    }),
                ))
        });
        let rows: Vec<_> = rows.collect();
        page()
            .child(self.check("hidden", t!("cmd-toggle-hidden"), |c| &mut c.show_hidden, cx))
            .when(cfg!(windows), |d| {
                let system = t!("hide-system");
                d.child(self.check("hide-system", system, |c| &mut c.view.hide_system, cx))
            })
            .child(line(t!("ignore-files"), ignore))
            .child(line(t!("dir-style"), directories))
            .child(self.check(
                "joined-ext",
                t!("joined-extension"),
                |c| &mut c.view.joined_extension,
                cx,
            ))
            .child(self.check("name-tips", t!("name-tips"), |c| &mut c.view.name_tips, cx))
            .child(line(t!("brief-width"), small("brief-width", &self.fields.brief)))
            .child(line(t!("sort-names"), sorting))
            .child(line(t!("sort-dirs"), sorted_dirs))
            .child(title(t!("columns-and-icons"), cx))
            .child(line(t!("file-icons"), icons))
            .when(self.draft.icons != IconChoice::None, |d| {
                d.child(line(t!("icon-size"), icon_size))
            })
            .child(line(t!("size-format"), sizes))
            .child(line(t!("size-units"), units))
            .child(line(t!("show-dates"), dates))
            .child(self.check("seconds", t!("show-seconds"), |c| &mut c.view.seconds, cx))
            .child(title(t!("type-colors"), cx))
            .child(note(t!("type-colors-help"), cx))
            .children(rows)
            .child(h_flex().child(Button::new("add-color").small().label(t!("add")).on_click(
                cx.listener(|s, _, window, cx| {
                    s.add_color("", colors(cx).archive, window, cx);
                    let mask = s.colors.last().map(|(m, _)| m.read(cx).focus_handle(cx));
                    mask.iter().for_each(|m| m.focus(window, cx));
                    cx.notify();
                }),
            )))
    }

    fn control(&mut self, cx: &mut Context<Self>) -> Div {
        const PROFILES: [Profile; 2] = [Profile::TotalCommander, Profile::Native];
        const BUTTONS: [MarkButton; 3] = [MarkButton::Profile, MarkButton::Right, MarkButton::Left];
        let profile = self.list(
            "profile",
            vec!["Total Commander".into(), t!("profile-native")],
            index(&PROFILES, self.draft.keys.profile),
            |c, i| c.keys.profile = PROFILES[i],
            cx,
        );
        let mouse = self.list(
            "mouse",
            vec![t!("mark-profile"), t!("mark-right"), t!("mark-left")],
            index(&BUTTONS, self.draft.mark_with),
            |c, i| c.mark_with = BUTTONS[i],
            cx,
        );
        const MODES: [QuickSearch; 3] =
            [QuickSearch::Letters, QuickSearch::Alt, QuickSearch::CtrlAlt];
        let with = |keys: &str| t!("quick-with", keys = keys.to_string());
        let keys = match Os::CURRENT {
            Os::Mac => ["⌥", "⌃⌥"],
            _ => ["Alt", "Ctrl+Alt"],
        };
        let quick = self.list(
            "quick",
            vec![t!("quick-letters"), with(keys[0]), with(keys[1])],
            index(&MODES, self.draft.quick_search),
            |c, i| c.quick_search = MODES[i],
            cx,
        );
        page()
            .h_full()
            .child(line(t!("key-profile"), profile))
            .child(line(t!("mark-with"), mouse))
            .child(self.check("single-click", t!("single-click"), |c| &mut c.single_click, cx))
            .child(line(t!("quick-keys"), quick))
            .when(self.draft.quick_search != QuickSearch::Letters, |d| {
                d.child(note(t!("quick-line"), cx))
            })
            .child(self.check("inside", t!("search-inside"), |c| &mut c.search_inside, cx))
            .when(Os::CURRENT == Os::Mac, |d| {
                d.child(self.check("strict", t!("strict-ctrl"), |c| &mut c.keys.strict_ctrl, cx))
                    .child(note(t!("mac-function-keys"), cx))
            })
            .child(title(t!("shortcuts"), cx))
            .child(note(t!("shortcuts-at-once"), cx))
            .child(div().flex_1().min_h(px(200.)).child(self.shortcuts.clone()))
    }

    fn operations(&mut self, cx: &mut Context<Self>) -> Div {
        const CHOICES: [OnConflict; 3] = [OnConflict::Ask, OnConflict::Older, OnConflict::Skip];
        let f = &self.fields;
        let conflict = self.list(
            "on-conflict",
            vec![t!("policy-ask"), t!("policy-older"), t!("skip")],
            index(&CHOICES, self.draft.on_conflict),
            |c, i| c.on_conflict = CHOICES[i],
            cx,
        );
        let wide = |id, i| div().w(px(300.)).child(Input::new(i).id(id).small());
        let (editor, terminal) = (wide("editor", &f.editor), wide("terminal", &f.terminal));
        let viewer = wide("viewer", &f.viewer);
        const ASK: [Confirm; 3] = [Confirm::Always, Confirm::Directories, Confirm::Never];
        let confirm = self.list(
            "confirm",
            vec![t!("confirm-always"), t!("confirm-directories"), t!("confirm-never")],
            index(&ASK, self.draft.confirm_delete),
            |c, i| c.confirm_delete = ASK[i],
            cx,
        );
        page()
            .child(line(t!("editor"), editor))
            .child(line(t!("viewer"), viewer))
            .child(line(t!("terminal-program"), terminal))
            .child(self.check("archives", t!("archives-as-dirs"), |c| &mut c.archives_as_dirs, cx))
            .child(self.check("follow", t!("follow-changes"), |c| &mut c.follow_changes, cx))
            .child(title(t!("copy-and-delete"), cx))
            .child(line(t!("on-conflict"), conflict))
            .child(self.check("verify", t!("verify-copy"), |c| &mut c.io.verify_after_copy, cx))
            .child(self.check("confirm-drop", t!("confirm-drop"), |c| &mut c.confirm_drop, cx))
            .child(self.check("to-trash", t!("f8-to-trash"), |c| &mut c.delete_to_trash, cx))
            .child(line(t!("confirm-delete"), confirm))
    }

    /// What only this system or its file systems have.
    fn system(&mut self, cx: &mut Context<Self>) -> Div {
        let f = &self.fields;
        let (buffer, direct) = (small("buffer", &f.buffer), small("direct", &f.direct));
        let disks = match Os::CURRENT {
            Os::Linux => "Btrfs, XFS, bcachefs",
            Os::Mac => "APFS",
            Os::Windows => "ReFS, Dev Drive",
        };
        page()
            .child(self.check("clone", t!("use-clone"), |c| &mut c.io.use_clone, cx))
            .child(note(t!("use-clone-note", disks = disks.to_string()), cx))
            .when(crate::dialogs::ACCESS_LISTS, |d| {
                d.child(self.check(
                    "security",
                    crate::dialogs::access_label(),
                    |c| &mut c.io.copy_security,
                    cx,
                ))
            })
            .when(cfg!(unix), |d| {
                d.child(self.check(
                    "extended",
                    t!("copy-extended"),
                    |c| &mut c.io.copy_extended,
                    cx,
                ))
            })
            .when(cfg!(target_os = "linux"), |d| {
                let text = t!("flush-removable");
                d.child(self.check("flush", text, |c| &mut c.io.flush_removable, cx))
            })
            .when(cfg!(target_os = "macos"), |d| {
                let text = t!("packages-as-dirs");
                d.child(self.check("packages", text, |c| &mut c.packages_as_dirs, cx))
            })
            .child(self.check("ignore-hour", t!("ignore-hour"), |c| &mut c.io.ignore_hour, cx))
            .child(title(t!("large-files"), cx))
            .child(line(t!("buffer-size"), buffer))
            .child(line(t!("direct-io-from"), direct))
    }

    fn history(&mut self, cx: &mut Context<Self>) -> Div {
        let f = &self.fields;
        let dir = |id, button, input: &Entity<InputState>| {
            h_flex()
                .w(px(340.))
                .gap_1()
                .child(div().flex_1().child(Input::new(input).id(id).small()))
                .child(folder_button(button, input, false))
        };
        let (left, right) =
            (dir("left-dir", "find-left", &f.left), dir("right-dir", "find-right", &f.right));
        let (dirs, values) = (small("directories", &f.directories), small("values", &f.values));
        let startup = self.list(
            "startup",
            vec![t!("startup-last"), t!("startup-fixed")],
            self.draft.startup.fixed as usize,
            |c, i| c.startup.fixed = i == 1,
            cx,
        );
        page()
            .child(line(t!("startup"), startup))
            .when(self.draft.startup.fixed, |d| {
                d.child(line(t!("startup-left"), left))
                    .child(line(t!("startup-right"), right))
                    .child(note(t!("startup-empty"), cx))
            })
            .child(title(t!("bar-tabs"), cx))
            .child(self.check("tab-single", t!("tabs-single"), |c| &mut c.tabs.show_single, cx))
            .child(self.check("tab-end", t!("tabs-at-end"), |c| &mut c.tabs.at_end, cx))
            .child(title(t!("history"), cx))
            .child(line(t!("history-directories"), dirs))
            .child(line(t!("history-fields"), values))
            .child(note(t!("history-none"), cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("clear-history")
                            .small()
                            .label(t!("clear-history"))
                            .disabled(self.cleared)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.cleared = true;
                                in_main(&s.app, cx, |a, window, cx| a.clear_history(window, cx));
                                cx.notify();
                            })),
                    )
                    .when(self.cleared, |d| d.child(note(t!("history-cleared"), cx))),
            )
    }

    fn plugins(&mut self, cx: &mut Context<Self>) -> Div {
        let error = colors(cx).error;
        let rows = self.plugins.iter().enumerate().map(|(i, p)| {
            let name = std::path::Path::new(&p.file).file_name().unwrap_or_default();
            let name = name.to_string_lossy().into_owned();
            let row = h_flex()
                .gap_2()
                .child(
                    div().w(px(200.)).truncate().child(
                        Checkbox::new(("plugin", i))
                            .label(name)
                            .checked(p.enabled)
                            .tooltip(p.file.clone())
                            .on_click(cx.listener(move |s, on: &bool, _, cx| {
                                s.plugins[i].enabled = *on;
                                cx.notify();
                            })),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&p.extensions).id(("extensions", i)).small()),
                )
                .child(icon_button(("remove-plugin", i), IconName::Trash, t!("remove")).on_click(
                    cx.listener(move |s, _, _, cx| {
                        s.plugins.remove(i);
                        cx.notify();
                    }),
                ));
            let e = p.error.clone();
            v_flex().child(row).children(e.map(|e| div().text_color(error).child(e)))
        });
        let rows: Vec<_> = rows.collect();
        page()
            .child(note(t!("plugins-help"), cx))
            .when(!cfg!(windows), |d| d.child(note(t!("plugins-wine"), cx)))
            .children(rows)
            .child(
                h_flex().child(
                    Button::new("add-plugin")
                        .small()
                        .label(t!("plugin-add"))
                        .on_click(cx.listener(|s, _, window, cx| s.choose_plugin(window, cx))),
                ),
            )
    }

    fn connections(&mut self, cx: &mut Context<Self>) -> Div {
        let f = &self.fields;
        page()
            .child(line(t!("vault-lock-minutes"), small("lock", &f.lock)))
            .child(line(t!("net-timeout"), small("timeout", &f.timeout)))
            .child(line(t!("net-retries"), small("retries", &f.retries)))
            .child(self.check("passive", t!("net-passive"), |c| &mut c.net.passive, cx))
            .child(note(t!("net-new-only"), cx))
            .when(crate::updates::available(), |d| {
                d.child(self.check(
                    "check-updates",
                    t!("version-weekly"),
                    |c| &mut c.check_updates,
                    cx,
                ))
            })
    }
}

/// Plugins come with a description for the installer of Total Commander.
fn default_extensions(plugin: &std::path::Path) -> Option<String> {
    let text = std::fs::read(plugin.with_file_name("pluginst.inf")).ok()?;
    String::from_utf8_lossy(&text).lines().find_map(|l| {
        let (key, value) = l.split_once('=')?;
        let ours = key.trim().eq_ignore_ascii_case("defaultextension");
        ours.then(|| value.trim().replace(',', ";"))
    })
}

fn list_pickers(
    c: &Config,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> ([Entity<ColorPickerState>; ListColors::COUNT], bool) {
    let dark = cx.theme().is_dark();
    let set = if dark { &c.view.dark } else { &c.view.light };
    let pickers = set.all().map(|text| {
        cx.new(|cx| {
            let p = ColorPickerState::new(window, cx);
            match rgb_of(text) {
                Some(c) => p.default_value(to_hsla(c)),
                None => p,
            }
        })
    });
    (pickers, dark)
}

fn index<T: PartialEq>(all: &[T], v: T) -> usize {
    all.iter().position(|x| *x == v).unwrap_or(0)
}

fn page() -> Div {
    v_flex().w_full().gap_2()
}

fn line(label: String, control: impl IntoElement) -> Div {
    h_flex().gap_2().child(div().w(px(250.)).flex_none().child(label)).child(control)
}

/// Field for a number.
fn small(id: &'static str, input: &Entity<InputState>) -> Div {
    div().w(px(80.)).child(Input::new(input).id(id).small())
}

fn title(text: String, cx: &App) -> Div {
    div()
        .mt_2()
        .pb_0p5()
        .border_b_1()
        .border_color(colors(cx).border)
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

fn note(text: String, cx: &App) -> Div {
    div().text_sm().text_color(colors(cx).dim).child(text)
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        if self.list.1 != cx.theme().is_dark() {
            let mut draft = self.draft.clone();
            self.keep_list_colors(&mut draft, cx);
            self.draft = draft;
            self.list = list_pickers(&self.draft, window, cx);
        }
        let content = match self.page {
            LOOK => self.look(cx),
            FILES => self.files(cx),
            2 => self.control(cx),
            3 => self.operations(cx),
            SYSTEM => self.system(cx),
            HISTORY => self.history(cx),
            CONNECTIONS => self.connections(cx),
            _ => self.plugins(cx),
        };
        let file = self.app.read(cx).dir.join("config.toml").display().to_string();
        let message = match &self.error {
            Some(e) => div().text_color(c.error).child(e.clone()),
            None => note(t!("config-file", path = file), cx),
        };
        v_flex()
            .id("settings")
            .size_full()
            .p_3()
            .gap_3()
            .bg(c.bar)
            .text_color(c.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|s, e, window, cx| s.key(e, window, cx)))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .gap_4()
                    .child(v_flex().w(px(180.)).flex_none().gap_1().children(
                        PAGES.into_iter().enumerate().map(|(i, (id, icon))| {
                            Button::new(id)
                                .ghost()
                                .small()
                                .w_full()
                                .accessibility_label(uc_i18n::translate(id, &[]))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(Icon::from(icon).size(px(15.)))
                                        .child(uc_i18n::translate(id, &[])),
                                )
                                .selected(i == self.page)
                                .on_click(cx.listener(move |s, _, w, cx| s.show(i, w, cx)))
                        }),
                    ))
                    .child(
                        div()
                            .id(("page", self.page))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .child(content),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().child(message))
                    .child(
                        Button::new("ok")
                            .small()
                            .primary()
                            .label(t!("ok"))
                            .on_click(cx.listener(|s, _, w, cx| s.apply(true, w, cx))),
                    )
                    .child(
                        Button::new("cancel")
                            .small()
                            .label(t!("cancel"))
                            .on_click(|_, w, _| w.remove_window()),
                    )
                    .child(
                        Button::new("apply")
                            .small()
                            .label(t!("apply"))
                            .on_click(cx.listener(|s, _, w, cx| s.apply(false, w, cx))),
                    ),
            )
    }
}

struct Shortcuts {
    app: Entity<Commander>,
    filter: Entity<InputState>,
    /// The next key pressed becomes the shortcut of this command.
    waiting: Option<Command>,
    note: Option<String>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

pub fn shortcuts(app: Entity<Commander>, cx: &mut App) {
    crate::tool_window(&t!("cmd-help"), 640., 720., cx, move |window, cx| {
        let view = cx.new(|cx| Shortcuts::new(app, window, cx));
        view.read(cx).filter.read(cx).focus_handle(cx).focus(window, cx);
        view
    })
}

impl Shortcuts {
    fn new(app: Entity<Commander>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("filter")));
        let subs = vec![
            cx.observe(&app, |_, _, cx| cx.notify()),
            cx.observe(&filter, |_, _, cx| cx.notify()),
        ];
        Self { app, filter, waiting: None, note: None, focus: cx.focus_handle(), _subs: subs }
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let Some(cmd) = self.waiting else {
            if k.key == "escape" {
                window.remove_window();
            }
            return;
        };
        cx.stop_propagation();
        self.waiting = None;
        cx.notify();
        let chord = keys::chord(k);
        if chord.key != "escape" {
            self.assign(cmd, chord, cx);
        }
    }

    fn assign(&mut self, cmd: Command, chord: Chord, cx: &mut Context<Self>) {
        let old = self.app.read(cx).keymap.get(&chord).filter(|c| *c != cmd);
        self.note = old
            .map(|o| t!("shortcut-taken", keys = keys::label(&chord), command = command_name(o)));
        in_main(&self.app, cx, move |a, window, cx| {
            let text = chord.to_string().to_lowercase();
            let o = &mut a.config.keys.overrides;
            // Two overrides of one shortcut would be a conflict.
            for list in o.values_mut() {
                list.retain(|s| *s != text);
            }
            o.insert(cmd.id().into(), vec![text]);
            a.rebuild_keymap(window, cx);
            a.save_settings(window, cx);
            cx.notify();
        });
    }

    fn reset(&mut self, cmd: Command, cx: &mut Context<Self>) {
        self.note = None;
        in_main(&self.app, cx, move |a, window, cx| {
            a.config.keys.overrides.remove(cmd.id());
            a.rebuild_keymap(window, cx);
            a.save_settings(window, cx);
            cx.notify();
        });
    }
}

impl Render for Shortcuts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let wanted = uc_core::text::fold(&self.filter.read(cx).value());
        let rows: Vec<_> = {
            let a = self.app.read(cx);
            Command::ALL
                .iter()
                .filter(|c| **c != Command::CheckUpdates || crate::updates::available())
                .map(|cmd| {
                    let keys: Vec<_> = a.keymap.chords(*cmd).map(keys::label).collect();
                    (
                        *cmd,
                        command_name(*cmd),
                        keys.join(", "),
                        a.config.keys.overrides.contains_key(cmd.id()),
                    )
                })
                .filter(|(_, name, keys, _)| {
                    uc_core::text::fold(&format!("{name} {keys}")).contains(&wanted)
                })
                .collect()
        };
        v_flex()
            .id("shortcuts")
            .size_full()
            .p_2()
            .gap_2()
            .bg(c.bar)
            .text_color(c.text)
            .key_context("UcPanel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|s, e, window, cx| s.key(e, window, cx)))
            .child(Input::new(&self.filter).id("filter").small())
            .when_some(self.note.clone(), |d, n| d.child(div().text_color(c.error).child(n)))
            .child(
                v_flex()
                    .id("commands")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .bg(c.panel)
                    .border_1()
                    .border_color(c.border)
                    .children(rows.into_iter().enumerate().map(|(i, (cmd, name, keys, own))| {
                        let waiting = self.waiting == Some(cmd);
                        let keys = if waiting { t!("press-key") } else { keys };
                        h_flex()
                            .px_2()
                            .py_0p5()
                            .gap_2()
                            .when(i % 2 == 1, |d| d.bg(c.stripe))
                            .child(div().flex_1().child(name))
                            .child(
                                div()
                                    .w(px(200.))
                                    .font_weight(if own {
                                        FontWeight::BOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(keys),
                            )
                            .child(
                                Button::new(("change", i)).xsmall().label(t!("change")).on_click(
                                    cx.listener(move |s, _, window, cx| {
                                        s.waiting = Some(cmd);
                                        s.focus.focus(window, cx);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                Button::new(("reset", i))
                                    .xsmall()
                                    .ghost()
                                    .label(t!("reset"))
                                    .disabled(!own)
                                    .on_click(cx.listener(move |s, _, _, cx| s.reset(cmd, cx))),
                            )
                    })),
            )
    }
}
