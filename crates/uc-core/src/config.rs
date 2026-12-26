//! Settings (`config.toml`, edited by people) and session state
//! (`state.toml`, written by the app) in the standard place of each OS.

use crate::{format::SizeStyle, keymap::Profile, panel::Sort};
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
    pub confirm_delete: bool,
    /// What the dialogs offer first when the target exists.
    pub on_conflict: OnConflict,
    pub show_hidden: bool,
    pub io: IoConfig,
    pub startup: Startup,
    pub history: HistoryConfig,
    pub net: NetConfig,
    pub hotlist: Vec<HotDir>,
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
            confirm_delete: true,
            on_conflict: OnConflict::Ask,
            show_hidden: false,
            io: IoConfig::default(),
            startup: Startup::default(),
            history: HistoryConfig::default(),
            net: NetConfig::default(),
            hotlist: Vec::new(),
            vault_lock_minutes: 15,
            check_updates: false,
        }
    }
}

impl Config {
    pub const FONT_SIZES: RangeInclusive<u32> = 8..=32;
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
    pub sizes: SizeStyle,
    /// Colours of files by name, the first one that fits is used.
    pub colors: Vec<TypeColor>,
}

impl Default for ViewConfig {
    fn default() -> Self {
        Self {
            font: String::new(),
            font_size: 13,
            dates: DateChoice::Iso,
            sizes: SizeStyle::Bytes,
            colors: Vec::new(),
        }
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
        let hex = self.color.trim().strip_prefix('#')?;
        let ok = hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit());
        u32::from_str_radix(hex, 16).ok().filter(|_| ok)
    }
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
}

impl Default for Bars {
    fn default() -> Self {
        Self { tools: true, volumes: true, tabs: true, command_line: true, keys: true }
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
    /// Copy-on-write clones on the same volume.
    pub use_clone: bool,
}

impl Default for IoConfig {
    fn default() -> Self {
        Self {
            direct_io_threshold: 16 << 20,
            buffer_size: 2 << 20,
            verify_after_copy: false,
            copy_security: false,
            use_clone: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotDir {
    /// `Work/Projects` puts the entry into a submenu.
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub left: SideState,
    pub right: SideState,
    pub right_active: bool,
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

/// Settings that several running copies of the application share.
pub struct Shared<T> {
    file: std::path::PathBuf,
    /// As it was in the file the last time.
    seen: T,
}

impl<T: Serialize + DeserializeOwned + Default + Clone> Shared<T> {
    pub fn new(file: impl Into<std::path::PathBuf>, seen: &T) -> Self {
        Self { file: file.into(), seen: seen.clone() }
    }

    /// A file that cannot be read is kept aside, and the error tells about it.
    pub fn load(file: impl Into<std::path::PathBuf>) -> (Self, T, Option<io::Error>) {
        let file = file.into();
        let (value, error) = match load::<T>(&file) {
            Ok(v) => (v, None),
            Err(e) => {
                let mut aside = file.clone().into_os_string();
                aside.push(".broken");
                (T::default(), Some(std::fs::copy(&file, aside).err().unwrap_or(e)))
            }
        };
        (Self::new(file, &value), value, error)
    }

    /// Bring into `ours` what somebody else has changed in the file.
    pub fn update(&mut self, ours: &mut T) -> io::Result<()> {
        let Ok(theirs) = load::<T>(&self.file) else { return Ok(()) };
        if !self.file.exists() {
            return Ok(());
        }
        let table = |v: &T| toml::Table::try_from(v).map_err(io::Error::other);
        let merged = merge(&table(&self.seen)?, table(ours)?, table(&theirs)?);
        *ours = merged.try_into().map_err(io::Error::other)?;
        self.seen = theirs;
        Ok(())
    }

    pub fn save(&mut self, ours: &mut T) -> io::Result<()> {
        self.update(ours)?;
        save(&self.file, ours)?;
        self.seen = ours.clone();
        Ok(())
    }
}

/// `theirs` with everything that differs between `old` and `ours`.
fn merge(old: &toml::Table, ours: toml::Table, mut theirs: toml::Table) -> toml::Table {
    use toml::Value::Table;
    for k in old.keys().filter(|k| !ours.contains_key(*k)) {
        // Deleted here, unless it was changed there.
        if theirs.get(k) == old.get(k) {
            theirs.remove(k);
        }
    }
    let none = toml::Table::new();
    for (k, v) in ours {
        if old.get(&k) == Some(&v) {
            continue;
        }
        let v = match (v, theirs.remove(&k)) {
            (Table(a), Some(Table(b))) => {
                let old = old.get(&k).and_then(|o| o.as_table()).unwrap_or(&none);
                Table(merge(old, a, b))
            }
            (v, _) => v,
        };
        theirs.insert(k, v);
    }
    theirs
}

/// Replace a file so that a crash leaves either the old or the new content.
/// `private` restricts it to the current user before any byte is written.
pub fn write_atomic(file: &Path, data: &[u8], private: bool) -> io::Result<()> {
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
        f.sync_all()?;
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
        let hot = |n: &str| HotDir { name: n.into(), path: format!("/{n}") };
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

        // A broken file is not lost.
        std::fs::write(&f, "language = 5").unwrap();
        let (mut stored, mut c, e) = Shared::<Config>::load(&f);
        assert!(e.is_some() && c == Config::default());
        stored.save(&mut c).unwrap();
        assert_eq!(std::fs::read(d.path().join("config.toml.broken")).unwrap(), b"language = 5");
        assert_eq!(load::<Config>(&f).unwrap(), c);
    }

    #[test]
    fn round_trip_partial_and_broken() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("sub/config.toml");
        assert_eq!(load::<Config>(&f).unwrap(), Config::default());
        let mut c = Config { language: "cs-CZ".into(), ..Default::default() };
        c.keys.overrides.insert("copy".into(), vec!["ctrl+y".into()]);
        c.hotlist.push(HotDir { name: "A".into(), path: "/a".into() });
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
}
