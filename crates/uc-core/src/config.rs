//! Settings (`config.toml`, edited by people) and session state
//! (`state.toml`, written by the app) in the standard place of each OS.

use crate::{
    VfsPath,
    format::{SizeStyle, SizeUnits},
    keymap::Profile,
    panel::Sort,
};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    ops::RangeInclusive,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// `en-US`, `cs-CZ`, or empty for the system language.
    pub language: String,
    pub theme: ThemeChoice,
    pub icons: IconChoice,
    pub view: ViewConfig,
    pub bars: Bars,
    pub keys: Keys,
    /// The mouse button that marks files.
    pub mark_with: MarkButton,
    /// External editor for F4; empty uses `$VISUAL`, `$EDITOR`, then the OS.
    pub editor: String,
    /// Terminal program; empty picks the system one.
    pub terminal: String,
    /// Program for Alt+F3; empty is the one that the system would use.
    pub viewer: String,
    pub confirm_delete: Confirm,
    /// F8 moves to the trash; otherwise it deletes for good.
    pub delete_to_trash: bool,
    /// Ask before copying files that the mouse has dropped.
    pub confirm_drop: bool,
    /// Enter opens an archive as a directory, not in its program.
    pub archives_as_dirs: bool,
    /// macOS: Enter opens applications and the like as directories.
    pub packages_as_dirs: bool,
    /// What the dialogs offer first when the target exists.
    pub on_conflict: OnConflict,
    pub show_hidden: bool,
    /// Enter and the double click become a single click.
    pub single_click: bool,
    pub quick_search: QuickSearch,
    /// Typed letters may be anywhere in the name.
    pub search_inside: bool,
    /// Panels follow what other programs do.
    pub follow_changes: bool,
    pub tabs: TabsConfig,
    pub io: IoConfig,
    pub startup: Startup,
    pub history: HistoryConfig,
    pub net: NetConfig,
    pub hotlist: Vec<HotDir>,
    /// Ways to synchronize directories that the user has given a name.
    pub sync: Vec<SyncPreset>,
    /// Packer plugins of Total Commander.
    pub plugins: Vec<PluginConfig>,
    /// Lock the connection vault after this many idle minutes; 0 never locks.
    pub vault_lock_minutes: u64,
    /// Ask GitHub about a new version once a week. Off until the user wants it.
    pub check_updates: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: String::new(),
            theme: ThemeChoice::Light,
            icons: IconChoice::System,
            view: ViewConfig::default(),
            bars: Bars::default(),
            keys: Keys::default(),
            mark_with: MarkButton::Profile,
            editor: String::new(),
            terminal: String::new(),
            viewer: String::new(),
            confirm_delete: Confirm::Always,
            delete_to_trash: true,
            confirm_drop: true,
            archives_as_dirs: true,
            packages_as_dirs: false,
            on_conflict: OnConflict::Ask,
            show_hidden: false,
            single_click: false,
            quick_search: QuickSearch::Letters,
            search_inside: false,
            follow_changes: true,
            tabs: TabsConfig::default(),
            io: IoConfig::default(),
            startup: Startup::default(),
            history: HistoryConfig::default(),
            net: NetConfig::default(),
            hotlist: Vec::new(),
            sync: Vec::new(),
            plugins: Vec::new(),
            vault_lock_minutes: 15,
            check_updates: false,
        }
    }
}

impl Config {
    pub const FONT_SIZES: RangeInclusive<u32> = 8..=32;
    pub const ICON_SIZES: [u32; 4] = [16, 20, 24, 32];
    pub const BRIEF_WIDTHS: RangeInclusive<u32> = 80..=1000;
    pub const TIMEOUTS: RangeInclusive<u64> = 1..=600;
    pub const RETRIES: RangeInclusive<u32> = 0..=50;
    pub const HISTORY: RangeInclusive<usize> = 0..=200;
    pub const BUFFERS: RangeInclusive<usize> = 4 << 10..=64 << 20;

    /// The file is edited by people. Numbers that nothing could work with are
    /// moved to the nearest usable ones.
    pub fn limited(mut self) -> Self {
        fn limit<T: Ord + Copy>(v: &mut T, r: RangeInclusive<T>) {
            *v = (*v).clamp(*r.start(), *r.end());
        }
        limit(&mut self.view.font_size, Self::FONT_SIZES);
        limit(&mut self.view.brief_width, Self::BRIEF_WIDTHS);
        limit(&mut self.view.icon_size, Self::ICON_SIZES[0]..=Self::ICON_SIZES[3]);
        limit(&mut self.bars.tool_size, Self::ICON_SIZES[0]..=Self::ICON_SIZES[3]);
        limit(&mut self.net.timeout_seconds, Self::TIMEOUTS);
        limit(&mut self.net.retries, Self::RETRIES);
        limit(&mut self.history.directories, Self::HISTORY);
        limit(&mut self.history.fields, Self::HISTORY);
        limit(&mut self.io.buffer_size, Self::BUFFERS);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    Light,
    Dark,
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewConfig {
    /// Font of the file lists; empty is the one of the program.
    pub font: String,
    pub font_size: u32,
    pub dates: DateChoice,
    /// Times in the lists have seconds.
    pub seconds: bool,
    pub sizes: SizeStyle,
    pub units: SizeUnits,
    pub icon_size: u32,
    pub directories: DirStyle,
    /// The extension right behind the name, not in a column of its own.
    pub joined_extension: bool,
    /// `file2` before `file10`.
    pub natural_order: bool,
    /// Directories stay in the order of their names whatever files are sorted by.
    pub directories_by_name: bool,
    /// Pixels of one column in the brief view.
    pub brief_width: u32,
    /// Whole names of files that do not fit in, under the mouse.
    pub name_tips: bool,
    /// Files and directories that panels never show, as `*.bak;Thumbs.db`.
    pub ignore: String,
    /// Windows: files marked as both hidden and system stay out of sight, also
    /// when hidden files are shown.
    pub hide_system: bool,
    /// Colours of the file lists in the light and in the dark theme.
    pub light: ListColors,
    pub dark: ListColors,
    /// Colours of files by name, the first one that fits is used.
    pub colors: Vec<TypeColor>,
}

impl Default for ViewConfig {
    fn default() -> Self {
        Self {
            font: String::new(),
            font_size: 13,
            dates: DateChoice::Iso,
            seconds: false,
            sizes: SizeStyle::Bytes,
            units: SizeUnits::Binary,
            icon_size: 16,
            directories: DirStyle::Plain,
            joined_extension: false,
            natural_order: true,
            directories_by_name: false,
            brief_width: 210,
            name_tips: true,
            ignore: String::new(),
            hide_system: false,
            light: ListColors::default(),
            dark: ListColors::default(),
            colors: Vec::new(),
        }
    }
}

/// How the names of directories are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DirStyle {
    #[default]
    Plain,
    /// `[name]`
    Brackets,
    /// `name/`
    Slash,
}

/// `#rrggbb`, or empty for the colour of the theme.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ListColors {
    pub text: String,
    pub background: String,
    /// Of every other line.
    pub stripe: String,
    pub marked: String,
    pub cursor: String,
}

impl ListColors {
    pub const COUNT: usize = 5;
    pub fn all(&self) -> [&String; Self::COUNT] {
        [&self.text, &self.background, &self.stripe, &self.marked, &self.cursor]
    }
    pub fn of([text, background, stripe, marked, cursor]: [String; Self::COUNT]) -> Self {
        Self { text, background, stripe, marked, cursor }
    }
}

/// When deleting asks first. In the file it is `true`, `false` or
/// `"directories"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "ConfirmText", into = "ConfirmText")]
pub enum Confirm {
    #[default]
    Always,
    Directories,
    Never,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum ConfirmText {
    Plain(bool),
    Some(Only),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Only {
    Directories,
}

impl From<ConfirmText> for Confirm {
    fn from(t: ConfirmText) -> Self {
        match t {
            ConfirmText::Plain(true) => Self::Always,
            ConfirmText::Plain(false) => Self::Never,
            ConfirmText::Some(Only::Directories) => Self::Directories,
        }
    }
}
impl From<Confirm> for ConfirmText {
    fn from(c: Confirm) -> Self {
        match c {
            Confirm::Always => Self::Plain(true),
            Confirm::Never => Self::Plain(false),
            Confirm::Directories => Self::Some(Only::Directories),
        }
    }
}

/// Keys that look for a file by its name in the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QuickSearch {
    #[default]
    Letters,
    /// With Alt; letters alone go to the command line.
    Alt,
    CtrlAlt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabsConfig {
    /// The line with tabs is there also when there is only one.
    pub show_single: bool,
    /// New ones go behind all others, not next to the current one.
    pub at_end: bool,
}

impl Default for TabsConfig {
    fn default() -> Self {
        Self { show_single: true, at_end: false }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DateChoice {
    /// 2026-12-25 14:05
    #[default]
    Iso,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeColor {
    pub mask: String,
    /// `#7a2fa0`
    pub color: String,
}

impl TypeColor {
    pub fn rgb(&self) -> Option<u32> {
        rgb_of(&self.color)
    }
}

/// `None` also for what is no colour.
pub fn rgb_of(text: &str) -> Option<u32> {
    let hex = text.trim().strip_prefix('#')?;
    let ok = hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    u32::from_str_radix(hex, 16).ok().filter(|_| ok)
}

/// What the main window shows besides the files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bars {
    pub tools: bool,
    pub volumes: bool,
    pub tabs: bool,
    pub command_line: bool,
    pub keys: bool,
    /// Of the pictures in the tool bar.
    pub tool_size: u32,
    /// What the user has put into the tool bar; the usual buttons otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buttons: Option<Vec<ToolButton>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolButton {
    /// The id of a command, or [`ToolButton::LINE`].
    Command(String),
    Program(ToolProgram),
}

impl ToolButton {
    pub const LINE: &str = "-";
}

/// A button that starts a program or goes to a directory.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolProgram {
    pub name: String,
    /// As in the command line, also `cd`, with `%N`, `%S`, `%P` and `%T`.
    pub command: String,
    /// Where it starts; empty is the directory of the panel.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dir: String,
    /// One of the pictures that the program has; empty is that of the system.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub icon: String,
}

impl Default for Bars {
    fn default() -> Self {
        Self {
            tools: true,
            volumes: true,
            tabs: true,
            command_line: true,
            keys: true,
            tool_size: 20,
            buttons: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkButton {
    /// As the keyboard profile has it.
    #[default]
    Profile,
    Right,
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnConflict {
    #[default]
    Ask,
    /// Replace older files, keep the others.
    Older,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Startup {
    /// Open `left` and `right` instead of the last tabs. An empty one is the
    /// home directory.
    pub fixed: bool,
    pub left: String,
    pub right: String,
}

/// How much is remembered; 0 is nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryConfig {
    pub directories: usize,
    /// Values of each field in dialogs.
    pub fields: usize,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self { directories: 30, fields: 20 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetConfig {
    pub timeout_seconds: u64,
    /// Attempts to go on with a file after a lost connection.
    pub retries: u32,
    /// FTP: what new connections start with.
    pub passive: bool,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self { timeout_seconds: 20, retries: 4, passive: true }
    }
}

/// Pictures of files in the panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IconChoice {
    #[default]
    System,
    Simple,
    None,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Keys {
    pub profile: Profile,
    /// macOS: keep Ctrl shortcuts on Ctrl instead of Command.
    pub strict_ctrl: bool,
    /// `copy = ["ctrl+y"]`
    pub overrides: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IoConfig {
    /// Files of at least this size bypass the OS cache; 0: none do.
    pub direct_io_threshold: u64,
    pub buffer_size: usize,
    pub verify_after_copy: bool,
    /// Owner and access list on Windows, access list on macOS.
    pub copy_security: bool,
    /// Copy-on-write clones on the same volume. Without them every copy on a
    /// local disk has data of its own.
    pub use_clone: bool,
    /// Extended attributes such as tags. What protects the file is kept anyway:
    /// access lists and the mark of files from the internet on macOS. Windows
    /// always keeps the streams of a file.
    pub copy_extended: bool,
    /// Linux: a copy to a removable disk ends when the data is really there.
    pub flush_removable: bool,
    /// Times that differ by one hour are the same: FAT disks and some servers
    /// move them with daylight saving.
    pub ignore_hour: bool,
}

impl Default for IoConfig {
    fn default() -> Self {
        Self {
            direct_io_threshold: 16 << 20,
            buffer_size: 2 << 20,
            verify_after_copy: false,
            copy_security: false,
            use_clone: true,
            copy_extended: true,
            flush_removable: false,
            ignore_hour: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HotDir {
    /// `Work/Projects` puts the entry into a submenu.
    pub name: String,
    /// As it is typed. What cannot be typed exactly is [`EXACT`] and the path
    /// as [`VfsPath::encode`] writes it.
    pub path: String,
    /// Folder and name of the connection whose server the path is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<[String; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginConfig {
    /// The `.wcx` or `.wcx64` file.
    pub file: String,
    /// `mht;mhtml`
    pub extensions: String,
    pub enabled: bool,
}

impl PluginConfig {
    pub fn handles(&self, ext: &str) -> bool {
        self.extensions
            .split([';', ',', ' '])
            .map(|e| e.trim_start_matches(['*', '.']))
            .any(|e| !e.is_empty() && e.eq_ignore_ascii_case(ext))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncPreset {
    pub name: String,
    /// The server or the archive, empty for this computer, and the path.
    pub left: [String; 2],
    pub right: [String; 2],
    pub mask: String,
    pub subdirs: bool,
    pub by_content: bool,
    pub ignore_time: bool,
    pub asymmetric: bool,
    pub ignore_case: bool,
}

/// No file system has a path like that, not even Windows with its drives.
const EXACT: &str = "exact:";

impl HotDir {
    pub fn text(p: &Path) -> String {
        match p.to_str() {
            Some(s) if s == s.trim() => s.into(),
            _ => format!("{EXACT}{}", VfsPath::local(p).encode()),
        }
    }
    /// The directory, unless the text is one that somebody could type.
    pub fn exact(&self) -> Option<VfsPath> {
        VfsPath::decode(self.path.strip_prefix(EXACT)?)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub left: SideState,
    pub right: SideState,
    pub right_active: bool,
    /// Share of the left panel in the width, half when missing.
    pub split: Option<f32>,
    /// Widths of the columns extension, size, date and attributes; 0 for the
    /// usual one.
    pub columns: [f32; 4],
    /// The directory tree next to the panels.
    pub tree: bool,
    pub command_history: Vec<String>,
    /// Visited directories, the last one first.
    pub recent_dirs: Vec<String>,
    /// What was typed into the fields of dialogs, the last one first.
    pub fields: BTreeMap<String, Vec<String>>,
    pub window: Option<[f32; 4]>,
    /// The last successful question about a new version, seconds since 1970.
    pub updates_checked: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SideState {
    pub active: usize,
    pub tabs: Vec<TabState>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabState {
    pub path: String,
    #[serde(default)]
    pub sort: Sort,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub brief: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub thumbs: bool,
    /// Where a locked tab returns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
}

/// `UC_CONFIG_DIR` overrides the location (portable installs, tests).
pub fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("UC_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return d.into();
    }
    match ProjectDirs::from("win", "miho", "ultimatecommander") {
        Some(p) => p.config_dir().to_path_buf(),
        None => PathBuf::from(".ultimatecommander"),
    }
}

/// For what programs make themselves and nobody edits.
pub fn data_dir() -> PathBuf {
    if std::env::var_os("UC_CONFIG_DIR").is_some_and(|d| !d.is_empty()) {
        return config_dir();
    }
    match ProjectDirs::from("win", "miho", "ultimatecommander") {
        Some(p) => p.data_local_dir().to_path_buf(),
        None => config_dir(),
    }
}

/// Missing file gives defaults. A broken file is an error: silently replacing
/// it would destroy the user's settings on the next save.
pub fn load<T: DeserializeOwned + Default>(file: &Path) -> io::Result<T> {
    match std::fs::read_to_string(file) {
        Ok(s) => toml::from_str(&s).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

pub fn save<T: Serialize>(file: &Path, value: &T) -> io::Result<()> {
    let s = toml::to_string_pretty(value).map_err(io::Error::other)?;
    write_atomic(file, s.as_bytes(), false)
}

/// For what is stored often and could be lost: does not wait for the disk,
/// which may take seconds while large files are copied.
pub fn save_soon<T: Serialize>(file: &Path, value: &T) -> io::Result<()> {
    let s = toml::to_string_pretty(value).map_err(io::Error::other)?;
    replace(file, s.as_bytes(), false, false)
}

/// Settings that several running copies of the application share.
pub struct Shared<T> {
    file: std::path::PathBuf,
    /// As it was in the file the last time.
    seen: T,
    /// Content that could not be read and is kept in another file.
    aside: Option<Vec<u8>>,
}

impl<T: Serialize + DeserializeOwned + Default + Clone> Shared<T> {
    pub fn new(file: impl Into<std::path::PathBuf>, seen: &T) -> Self {
        Self { file: file.into(), seen: seen.clone(), aside: None }
    }

    /// A file that cannot be read is kept aside, and the error tells about it.
    pub fn load(file: impl Into<std::path::PathBuf>) -> (Self, T, Option<io::Error>) {
        let file = file.into();
        match load::<T>(&file) {
            Ok(v) => (Self::new(file, &v), v, None),
            Err(e) => {
                let v = T::default();
                let mut s = Self::new(file, &v);
                let e = s.set_aside().err().unwrap_or(e);
                (s, v, Some(e))
            }
        }
    }

    /// The next save replaces a file that cannot be read; a copy of it stays.
    pub fn set_aside(&mut self) -> io::Result<()> {
        if load::<T>(&self.file).is_err() {
            let broken = std::fs::read(&self.file)?;
            let mut aside = self.file.clone().into_os_string();
            aside.push(".broken");
            std::fs::write(aside, &broken)?;
            self.aside = Some(broken);
        }
        Ok(())
    }

    /// Bring into `ours` what somebody else has changed in the file.
    pub fn update(&mut self, ours: &mut T) -> io::Result<()> {
        // Somebody may be editing it: saving over a file with a mistake would
        // destroy the work.
        let theirs = match load::<T>(&self.file) {
            Ok(t) => t,
            Err(_) if self.aside.is_some() && std::fs::read(&self.file).ok() == self.aside => {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if !self.file.exists() {
            return Ok(());
        }
        *ours = merged(&self.seen, ours, &theirs)?;
        self.seen = theirs;
        Ok(())
    }

    pub fn save(&mut self, ours: &mut T) -> io::Result<()> {
        let _one = lock(&self.file);
        self.update(ours)?;
        save(&self.file, ours)?;
        self.seen = ours.clone();
        Ok(())
    }
}

/// One running copy of the program at a time reads a file in this directory,
/// changes it and writes it back. Not every file system can do that, and a copy
/// that hangs must not stop the others, so it may also be `None`.
pub fn lock(file: &Path) -> Option<std::fs::File> {
    let f = std::fs::File::create(file.parent()?.join(".lock")).ok()?;
    for _ in 0..100 {
        match f.try_lock() {
            Ok(()) => return Some(f),
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
    None
}

/// `theirs` with everything that differs between `old` and `ours`.
pub fn merged<T: Serialize + DeserializeOwned>(old: &T, ours: &T, theirs: &T) -> io::Result<T> {
    let table = |v: &T| toml::Table::try_from(v).map_err(io::Error::other);
    merge(&table(old)?, table(ours)?, table(theirs)?).try_into().map_err(io::Error::other)
}

fn merge(old: &toml::Table, ours: toml::Table, mut theirs: toml::Table) -> toml::Table {
    use toml::Value::{Array, Table};
    for k in old.keys().filter(|k| !ours.contains_key(*k)) {
        // Deleted here, unless it was changed there.
        if theirs.get(k) == old.get(k) {
            theirs.remove(k);
        }
    }
    let (none, nothing) = (toml::Table::new(), Vec::new());
    for (k, v) in ours {
        if old.get(&k) == Some(&v) {
            continue;
        }
        let v = match (v, theirs.remove(&k)) {
            (Table(a), Some(Table(b))) => {
                let old = old.get(&k).and_then(|o| o.as_table()).unwrap_or(&none);
                Table(merge(old, a, b))
            }
            // A list of things, such as favourite directories: what was added
            // and removed on both sides.
            (Array(a), Some(Array(b))) if a.iter().chain(&b).all(|v| v.is_table()) => {
                let old = old.get(&k).and_then(|o| o.as_array()).unwrap_or(&nothing);
                if b == *old {
                    Array(a)
                } else {
                    let kept = b.iter().filter(|v| !old.contains(v) || a.contains(v)).cloned();
                    let new = a.iter().filter(|v| !old.contains(v) && !b.contains(v)).cloned();
                    Array(kept.chain(new).collect())
                }
            }
            (v, _) => v,
        };
        theirs.insert(k, v);
    }
    theirs
}

/// A new file for the current user only; one that exists stays as it is.
pub fn write_new(file: &Path, data: &[u8]) -> io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(file)?;
    let done = f.write_all(data).and_then(|()| f.sync_all());
    drop(f);
    if done.is_err() {
        let _ = std::fs::remove_file(file);
    }
    done
}

/// Replace a file so that a crash leaves either the old or the new content.
/// `private` restricts it to the current user before any byte is written.
pub fn write_atomic(file: &Path, data: &[u8], private: bool) -> io::Result<()> {
    replace(file, data, private, true)
}

fn replace(file: &Path, data: &[u8], private: bool, wait: bool) -> io::Result<()> {
    // Settings kept elsewhere, with a link to them here, stay there.
    let real = file.is_symlink().then(|| std::fs::canonicalize(file).ok()).flatten();
    let file = real.as_deref().unwrap_or(file);
    let dir = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut o = std::fs::OpenOptions::new();
    // Never an existing file: in a shared directory it could be a link that
    // somebody prepared.
    o.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut n = 0;
    let (tmp, mut f) = loop {
        let mut name = file.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}-{n}.tmp", std::process::id()));
        let tmp = dir.join(name);
        match o.open(&tmp) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
            r => break (tmp, r?),
        }
    };
    let done = (|| {
        f.write_all(data)?;
        if wait {
            f.sync_all()?;
        }
        drop(f);
        std::fs::rename(&tmp, file)
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_to_ask_before_deleting() {
        use super::Confirm::*;
        // As older versions have written it.
        for (text, c) in [("true", Always), ("false", Never), ("\"directories\"", Directories)] {
            let read: Config = toml::from_str(&format!("confirm_delete = {text}")).unwrap();
            assert_eq!(read.confirm_delete, c);
            let again = toml::to_string_pretty(&read).unwrap();
            assert!(again.contains(&format!("confirm_delete = {text}")), "{again}");
            assert_eq!(toml::from_str::<Config>(&again).unwrap(), read);
        }
        assert!(toml::from_str::<Config>("confirm_delete = \"sometimes\"").is_err());
    }

    #[test]
    fn unusable_values() {
        let mut c = Config::default();
        assert_eq!(c.clone().limited(), c);
        (c.view.font_size, c.net.timeout_seconds, c.io.buffer_size) = (0, 0, 0);
        c.history.fields = usize::MAX;
        let c = c.limited();
        assert_eq!((c.view.font_size, c.net.timeout_seconds), (8, 1));
        assert_eq!((c.io.buffer_size, c.history.fields), (4096, 200));
        let rgb = |s: &str| TypeColor { color: s.into(), ..Default::default() }.rgb();
        assert_eq!(rgb("#7A2fa0"), Some(0x7a2fa0));
        for bad in ["", "7a2fa0", "#7a2fa", "#+a2fa0", "#7a2fa0ff"] {
            assert_eq!(rgb(bad), None, "{bad}");
        }
    }

    #[test]
    fn two_running_copies_keep_the_changes_of_each_other() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("config.toml");
        let hot = |n: &str| HotDir { name: n.into(), path: format!("/{n}"), server: None };
        let mut first = Config { hotlist: vec![hot("a")], ..Default::default() };
        save(&f, &first).unwrap();
        let mut second = first.clone();
        let mut stored = [Shared::new(&f, &first), Shared::new(&f, &second)];
        first.hotlist.push(hot("b"));
        first.view.font_size = 20;
        first.editor = "vi".into();
        stored[0].save(&mut first).unwrap();
        second.view.sizes = SizeStyle::Auto;
        second.editor = "nano".into();
        stored[1].save(&mut second).unwrap();
        assert_eq!(second.hotlist, first.hotlist);
        assert_eq!((second.view.font_size, second.view.sizes), (20, SizeStyle::Auto));
        assert_eq!(second.editor, "nano");
        // Taken away here, and that arrives there.
        second.hotlist.clear();
        stored[1].save(&mut second).unwrap();
        stored[0].update(&mut first).unwrap();
        assert_eq!(first, second);
        // Both change the same list.
        first.hotlist = vec![hot("1"), hot("2")];
        stored[0].save(&mut first).unwrap();
        stored[1].update(&mut second).unwrap();
        first.hotlist.remove(0);
        stored[0].save(&mut first).unwrap();
        second.hotlist.push(hot("3"));
        stored[1].save(&mut second).unwrap();
        assert_eq!(second.hotlist, [hot("2"), hot("3")]);

        // Somebody is just writing it by hand.
        std::fs::write(&f, "language = ").unwrap();
        assert!(stored[1].save(&mut second).is_err());
        assert_eq!(std::fs::read(&f).unwrap(), b"language = ");
        stored[1].set_aside().unwrap();
        stored[1].save(&mut second).unwrap();
        assert_eq!(load::<Config>(&f).unwrap(), second);

        // A broken file is not lost.
        std::fs::write(&f, "language = 5").unwrap();
        let (mut stored, mut c, e) = Shared::<Config>::load(&f);
        assert!(e.is_some() && c == Config::default());
        stored.save(&mut c).unwrap();
        assert_eq!(std::fs::read(d.path().join("config.toml.broken")).unwrap(), b"language = 5");
        assert_eq!(load::<Config>(&f).unwrap(), c);
    }

    /// Reading, changing and writing back are one step. So few of them that a
    /// slow disk does not reach the time that `lock` waits.
    #[test]
    fn copies_that_save_at_the_same_time() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("config.toml");
        save(&f, &Config::default()).unwrap();
        std::thread::scope(|s| {
            for who in ["a", "b", "c"] {
                let f = &f;
                s.spawn(move || {
                    let mut c = Config::default();
                    let mut stored = Shared::new(f, &c);
                    for i in 0..5 {
                        let name = format!("{who}{i}");
                        c.hotlist.push(HotDir { path: format!("/{name}"), name, server: None });
                        stored.save(&mut c).unwrap();
                    }
                });
            }
        });
        assert_eq!(load::<Config>(&f).unwrap().hotlist.len(), 15);
    }

    #[test]
    fn favourites_that_nobody_can_type() {
        use std::ffi::OsString;
        for plain in ["/a b", "/ž"] {
            assert_eq!(HotDir::text(Path::new(plain)), plain);
        }
        #[cfg(unix)]
        let odd: PathBuf =
            <OsString as std::os::unix::ffi::OsStringExt>::from_vec(b"/a\xff".to_vec()).into();
        // Half of a pair in UTF-16.
        #[cfg(windows)]
        let odd: PathBuf =
            <OsString as std::os::windows::ffi::OsStringExt>::from_wide(&[0x5c, 0xd800]).into();
        for p in [PathBuf::from("/a "), odd] {
            let h = HotDir { name: String::new(), path: HotDir::text(&p), server: None };
            assert_eq!(h.exact(), Some(VfsPath::local(&p)), "{}", h.path);
        }
        let typed = HotDir { name: String::new(), path: "~/x".into(), server: None };
        assert_eq!(typed.exact(), None);
    }

    #[test]
    fn a_new_file_replaces_nothing() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("export");
        write_new(&f, b"mine").unwrap();
        let e = write_new(&f, b"other").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&f).unwrap(), b"mine");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn round_trip_partial_and_broken() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("sub/config.toml");
        assert_eq!(load::<Config>(&f).unwrap(), Config::default());
        let mut c = Config { language: "cs-CZ".into(), ..Default::default() };
        c.keys.overrides.insert("copy".into(), vec!["ctrl+y".into()]);
        c.hotlist.push(HotDir { name: "A".into(), path: "/a".into(), server: None });
        c.view.colors.push(TypeColor { mask: "*.zip".into(), color: "#7a2fa0".into() });
        c.startup = Startup { fixed: true, left: "~/x".into(), right: String::new() };
        (c.theme, c.view.sizes) = (ThemeChoice::System, SizeStyle::Auto);
        save(&f, &c).unwrap();
        assert_eq!(load::<Config>(&f).unwrap(), c);
        std::fs::write(&f, "theme = \"dark\"\n[io]\nverify_after_copy = true").unwrap();
        let c: Config = load(&f).unwrap();
        assert_eq!(c.theme, ThemeChoice::Dark);
        assert_eq!(c.io.buffer_size, 2 << 20);
        std::fs::write(&f, "theme = 5").unwrap();
        assert!(load::<Config>(&f).is_err());
        assert_eq!(std::fs::read_dir(f.parent().unwrap()).unwrap().count(), 1);
        // A foreign file under the temporary name is left alone.
        let other = d.path().join(format!("sub/config.toml.{}-0.tmp", std::process::id()));
        std::fs::write(&other, "other").unwrap();
        save(&f, &Config::default()).unwrap();
        assert!(load::<Config>(&f).is_ok());
        assert_eq!(std::fs::read_to_string(other).unwrap(), "other");
    }

    #[test]
    fn buttons_of_the_tool_bar() {
        assert_eq!(toml::from_str::<Config>("").unwrap().bars.buttons, None);
        let text = r#"
            [bars]
            buttons = ["search", "-", { name = "Editor", command = "gimp %S" }]
        "#;
        let c: Config = toml::from_str(text).unwrap();
        let program =
            ToolProgram { name: "Editor".into(), command: "gimp %S".into(), ..Default::default() };
        let all = ["search", ToolButton::LINE].map(|s| ToolButton::Command(s.into()));
        let all = [all.to_vec(), vec![ToolButton::Program(program)]].concat();
        assert_eq!(c.bars.buttons.as_ref(), Some(&all));
        assert!(c.bars.tools);
        let again: Config = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(again, c);
    }

    #[test]
    #[cfg(unix)]
    fn a_link_to_the_settings_stays() {
        let d = tempfile::tempdir().unwrap();
        let (real, link) = (d.path().join("real"), d.path().join("link"));
        std::fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink("real", &link).unwrap();
        write_atomic(&link, b"new", false).unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
    }
}
