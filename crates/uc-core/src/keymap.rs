//! Commands, key chords and switchable shortcut profiles.
//!
//! One table serves all systems: profiles are written with the Windows/TC
//! modifiers and [`Os`] decides how they map to the machine's keyboard.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, str::FromStr};

macro_rules! commands {
    ($($name:ident = $id:literal),* $(,)?) => {
        /// Everything a key, a toolbar button or a menu item can trigger.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Command { $($name),* }
        impl Command {
            pub const ALL: &'static [Command] = &[$(Command::$name),*];
            /// Stable identifier used in config files and as a translation key.
            pub fn id(self) -> &'static str { match self { $(Self::$name => $id),* } }
        }
        impl FromStr for Command {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, String> {
                match s { $($id => Ok(Self::$name),)* _ => Err(format!("unknown command: {s}")) }
            }
        }
    };
}

commands! {
    SwitchPanel = "switch-panel", Open = "open", GoUp = "go-up", GoRoot = "go-root",
    HistoryBack = "history-back", HistoryForward = "history-forward",
    OpenInLeft = "open-in-left", OpenInRight = "open-in-right",
    VolumesLeft = "volumes-left", VolumesRight = "volumes-right",
    CursorUp = "cursor-up", CursorDown = "cursor-down", PageUp = "page-up",
    PageDown = "page-down", CursorHome = "cursor-home", CursorEnd = "cursor-end",
    ToggleSelect = "toggle-select", ToggleSelectSize = "toggle-select-size",
    SelectUp = "select-up", SelectDown = "select-down",
    SelectMask = "select-mask", UnselectMask = "unselect-mask",
    InvertSelection = "invert-selection", SelectSameExt = "select-same-ext",
    SelectAll = "select-all", UnselectAll = "unselect-all",
    View = "view", Edit = "edit", Copy = "copy", Move = "move", RenameInline = "rename-inline",
    MakeDir = "make-dir", Delete = "delete", DeletePermanent = "delete-permanent",
    Search = "search", MultiRename = "multi-rename", Connections = "connections",
    Disconnect = "disconnect", ServerCommand = "server-command", TrashCan = "trash-can", Refresh = "refresh", QuickFilter = "quick-filter",
    NewTab = "new-tab", CloseTab = "close-tab", NextTab = "next-tab", PrevTab = "prev-tab",
    SwapPanels = "swap-panels", SamePath = "same-path", DirSizes = "dir-sizes",
    Hotlist = "hotlist", ToggleHidden = "toggle-hidden", EditPath = "edit-path",
    CommandLine = "command-line", InsertName = "insert-name", InsertPath = "insert-path",
    SortName = "sort-name", SortExt = "sort-ext", SortDate = "sort-date", SortSize = "sort-size",
    SortNone = "sort-none", SortReverse = "sort-reverse", ViewBrief = "view-brief",
    ViewFull = "view-full", DirHistory = "dir-history", MainMenu = "main-menu", About = "about",
    QuickView = "quick-view", BranchView = "branch-view", CompareContent = "compare-content",
    SyncDirs = "sync-dirs", Pack = "pack", Unpack = "unpack", Checksum = "checksum",
    VerifyChecksum = "verify-checksum", Transfers = "transfers", ToggleTheme = "toggle-theme",
    CopyNames = "copy-names", Terminal = "terminal", Permissions = "permissions", Properties = "properties",
    MapDrive = "map-drive", PackageContents = "package-contents",
    CompareDirs = "compare-dirs", SaveSelection = "save-selection",
    RestoreSelection = "restore-selection", OnlyMarked = "only-marked",
    CopyPaths = "copy-paths", TestArchive = "test-archive", ArchiveNames = "archive-names", OccupiedSpace = "occupied-space",
    DirTree = "dir-tree", SplitFile = "split-file", CombineFiles = "combine-files",
    Import = "import", Settings = "settings", Manual = "manual", Help = "help",
    CheckUpdates = "check-updates", Quit = "quit",
    ClipCopy = "clip-copy", ClipCut = "clip-cut", ClipPaste = "clip-paste",
    NewFile = "new-file", CopyHere = "copy-here", ContextMenu = "context-menu",
    OpenWith = "open-with", OpenInNewTab = "open-in-new-tab", CreateLink = "create-link",
    SelectPageUp = "select-page-up", SelectPageDown = "select-page-down",
    SelectHome = "select-home", SelectEnd = "select-end",
    TabList = "tab-list", CloseAllTabs = "close-all-tabs", UnselectSameExt = "unselect-same-ext",
    SelectSameName = "select-same-name", SelectFiles = "select-files", SelectDirs = "select-dirs",
    NextMarked = "next-marked", PrevMarked = "prev-marked",
    SelectionToFile = "selection-to-file", SelectionFromFile = "selection-from-file",
    SelectionFromClip = "selection-from-clip", BranchMarked = "branch-marked",
    SyncBrowsing = "sync-browsing", ViewThumbs = "view-thumbs", TreePanel = "tree-panel",
    ViewExternal = "view-external", ToolBar = "tool-bar",
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Command on macOS, Super elsewhere.
    pub cmd: bool,
    /// Lower-case: `f5`, `a`, `num+`, `space`, `left`, `pageup`…
    pub key: String,
}

impl FromStr for Chord {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let mut c = Chord::default();
        let lower = s.trim().to_lowercase();
        let mut rest = lower.as_str();
        while let Some((m, tail)) = rest.split_once('+') {
            match m {
                "ctrl" => c.ctrl = true,
                "alt" | "option" => c.alt = true,
                "shift" => c.shift = true,
                "cmd" | "super" | "win" => c.cmd = true,
                _ => break,
            }
            rest = tail;
        }
        if rest.is_empty() || (rest.len() > 1 && rest.contains('+') && rest != "num+") {
            return Err(format!("invalid shortcut: {s}"));
        }
        c.key = rest.into();
        Ok(c)
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, n) in
            [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+"), (self.cmd, "Cmd+")]
        {
            if on {
                f.write_str(n)?;
            }
        }
        let mut c = self.key.chars();
        match c.next() {
            Some(first) => write!(f, "{}{}", first.to_uppercase(), c.as_str()),
            None => Ok(()),
        }
    }
}

impl Chord {
    /// The shortcut as users of the system know it.
    pub fn label(&self, os: Os) -> String {
        let key = match self.key.as_str() {
            "pageup" => "PgUp",
            "pagedown" => "PgDn",
            "left" => "←",
            "right" => "→",
            "up" => "↑",
            "down" => "↓",
            _ => "",
        };
        let s = if key.is_empty() {
            self.to_string()
        } else {
            Chord { key: key.into(), ..self.clone() }.to_string()
        };
        match os {
            Os::Mac => [("Cmd+", "⌘"), ("Ctrl+", "⌃"), ("Alt+", "⌥"), ("Shift+", "⇧")]
                .iter()
                .fold(s, |s, (from, to)| s.replace(from, to)),
            Os::Windows => s.replace("Cmd+", "Win+"),
            Os::Linux => s.replace("Cmd+", "Super+"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Mac,
    Linux,
    Windows,
}

impl Os {
    pub const CURRENT: Os = if cfg!(target_os = "macos") {
        Os::Mac
    } else if cfg!(windows) {
        Os::Windows
    } else {
        Os::Linux
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    #[default]
    TotalCommander,
    Native,
}

const TC: &[(&str, Command)] = {
    use Command::*;
    &[
        ("tab", SwitchPanel),
        ("shift+tab", SwitchPanel),
        ("enter", Open),
        ("alt+enter", Properties),
        ("backspace", GoUp),
        ("ctrl+pageup", GoUp),
        ("ctrl+pagedown", PackageContents),
        ("ctrl+\\", GoRoot),
        ("alt+left", HistoryBack),
        ("alt+right", HistoryForward),
        ("ctrl+left", OpenInLeft),
        ("ctrl+right", OpenInRight),
        ("alt+f1", VolumesLeft),
        ("alt+f2", VolumesRight),
        ("up", CursorUp),
        ("down", CursorDown),
        ("pageup", PageUp),
        ("pagedown", PageDown),
        ("home", CursorHome),
        ("end", CursorEnd),
        ("insert", ToggleSelect),
        ("space", ToggleSelectSize),
        ("shift+up", SelectUp),
        ("shift+down", SelectDown),
        ("shift+pageup", SelectPageUp),
        ("shift+pagedown", SelectPageDown),
        ("shift+home", SelectHome),
        ("shift+end", SelectEnd),
        ("num+", SelectMask),
        ("num-", UnselectMask),
        ("num*", InvertSelection),
        ("alt+num+", SelectSameExt),
        ("alt+num-", UnselectSameExt),
        ("alt+shift+down", NextMarked),
        ("alt+shift+up", PrevMarked),
        ("ctrl+a", SelectAll),
        ("ctrl+num+", SelectAll),
        ("ctrl+num-", UnselectAll),
        ("f3", View),
        ("alt+f3", ViewExternal),
        ("f4", Edit),
        ("shift+f4", NewFile),
        ("f5", Copy),
        ("shift+f5", CopyHere),
        ("f6", Move),
        ("ctrl+c", ClipCopy),
        ("ctrl+x", ClipCut),
        ("ctrl+v", ClipPaste),
        ("shift+f10", ContextMenu),
        ("menu", ContextMenu),
        ("shift+f6", RenameInline),
        ("f7", MakeDir),
        ("f8", Delete),
        ("delete", Delete),
        ("shift+f8", DeletePermanent),
        ("shift+delete", DeletePermanent),
        ("alt+f7", Search),
        ("ctrl+m", MultiRename),
        ("ctrl+f", Connections),
        ("ctrl+shift+f", Disconnect),
        ("ctrl+r", Refresh),
        ("f2", Refresh),
        ("ctrl+s", QuickFilter),
        ("ctrl+t", NewTab),
        ("ctrl+up", OpenInNewTab),
        ("ctrl+w", CloseTab),
        ("ctrl+shift+w", CloseAllTabs),
        ("ctrl+shift+a", TabList),
        ("ctrl+tab", NextTab),
        ("ctrl+shift+tab", PrevTab),
        ("ctrl+u", SwapPanels),
        ("ctrl+=", SamePath),
        ("alt+shift+enter", DirSizes),
        ("ctrl+d", Hotlist),
        ("ctrl+h", ToggleHidden),
        ("ctrl+l", EditPath),
        ("shift+left", CommandLine),
        ("ctrl+enter", InsertName),
        ("ctrl+shift+enter", InsertPath),
        ("ctrl+f3", SortName),
        ("ctrl+f4", SortExt),
        ("ctrl+f5", SortDate),
        ("ctrl+f6", SortSize),
        ("ctrl+f7", SortNone),
        ("ctrl+f1", ViewBrief),
        ("ctrl+f2", ViewFull),
        ("ctrl+shift+f1", ViewThumbs),
        ("ctrl+shift+f8", TreePanel),
        ("alt+down", DirHistory),
        ("f10", MainMenu),
        ("ctrl+q", QuickView),
        ("ctrl+b", BranchView),
        ("ctrl+shift+b", BranchMarked),
        ("shift+f3", CompareContent),
        ("shift+f2", SyncDirs),
        ("alt+f5", Pack),
        ("alt+f9", Unpack),
        ("alt+shift+f9", TestArchive),
        ("alt+f10", DirTree),
        ("num/", RestoreSelection),
        ("ctrl+shift+t", Transfers),
        ("ctrl+shift+c", CopyNames),
        ("f9", Terminal),
        ("ctrl+,", Settings),
        ("f1", Manual),
        ("alt+f4", Quit),
    ]
};

/// Changes on top of the TC table for users who prefer their system's habits.
const NATIVE: &[(&str, Command)] = {
    use Command::*;
    &[
        ("f2", RenameInline),
        ("f5", Refresh),
        ("ctrl+f", Search),
        ("ctrl+shift+n", MakeDir),
        ("ctrl+k", Connections),
        ("alt+up", GoUp),
        ("space", QuickView),
        ("ctrl+q", Quit),
    ]
};

/// What the shortcuts of all programs mean on macOS, and where the commands
/// that would have them went. Cmd+F5 belongs to VoiceOver.
const MAC: &[(&str, Command)] = {
    use Command::*;
    &[
        ("cmd+q", Quit),
        ("ctrl+q", QuickView),
        ("ctrl+f5", SortDate),
        ("ctrl+h", ToggleHidden),
        ("cmd+backspace", Delete),
        ("cmd+pagedown", PackageContents),
    ]
};
/// Cmd+H hides the program.
const NOT_ON_MAC: [&str; 3] = ["cmd+h", "cmd+f5", "alt+f4"];

#[derive(Debug, Clone)]
pub struct Keymap {
    map: BTreeMap<Chord, Command>,
}

/// Two commands fighting for one shortcut in the user's overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub chord: Chord,
    pub kept: Command,
    pub ignored: Command,
}

impl Keymap {
    /// `strict_ctrl` keeps Ctrl on macOS instead of mapping it to Command.
    pub fn build(
        profile: Profile,
        os: Os,
        strict_ctrl: bool,
        overrides: &BTreeMap<String, Vec<String>>,
    ) -> (Self, Vec<Conflict>, Vec<String>) {
        let mut map = BTreeMap::new();
        let layers: &[&[(&str, Command)]] =
            if profile == Profile::Native { &[TC, NATIVE] } else { &[TC] };
        for (s, c) in layers.iter().copied().flatten() {
            let mut chord: Chord = s.parse().expect("built-in shortcut");
            // Cmd+Tab belongs to the macOS app switcher.
            if os == Os::Mac && !strict_ctrl && chord.ctrl && chord.key != "tab" {
                chord.ctrl = false;
                chord.cmd = true;
            }
            map.insert(chord, *c);
        }
        if os == Os::Mac {
            let chord = |s: &str| s.parse::<Chord>().expect("built-in shortcut");
            map.retain(|c, _| NOT_ON_MAC.iter().all(|s| *c != chord(s)));
            map.extend(MAC.iter().map(|(s, c)| (chord(s), *c)));
        }

        let (mut conflicts, mut errors) = (Vec::new(), Vec::new());
        let mut user: BTreeMap<Chord, Command> = BTreeMap::new();
        for (id, chords) in overrides {
            let cmd: Command = match id.parse() {
                Ok(c) => c,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            // An override replaces all default shortcuts of that command.
            map.retain(|_, c| *c != cmd);
            for s in chords {
                match s.parse::<Chord>() {
                    Ok(ch) => match user.get(&ch) {
                        Some(k) if *k != cmd => {
                            conflicts.push(Conflict { chord: ch, kept: *k, ignored: cmd })
                        }
                        _ => {
                            user.insert(ch, cmd);
                        }
                    },
                    Err(e) => errors.push(e),
                }
            }
        }
        map.extend(user);
        (Self { map }, conflicts, errors)
    }

    pub fn get(&self, c: &Chord) -> Option<Command> {
        self.map.get(c).copied()
    }

    pub fn chords(&self, cmd: Command) -> impl Iterator<Item = &Chord> {
        self.map.iter().filter(move |(_, c)| **c == cmd).map(|(k, _)| k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(m: &Keymap, s: &str) -> Option<Command> {
        m.get(&s.parse().unwrap())
    }

    #[test]
    fn chords_parse() {
        for s in ["ctrl+=", "num+", "alt+num+", "ctrl+shift+f5", "+", "ctrl++", "num-"] {
            let c: Chord = s.parse().unwrap();
            assert_eq!(c.to_string().parse::<Chord>().unwrap(), c, "{s}");
        }
        assert!("ctrl+".parse::<Chord>().is_err());
        assert!("foo+a".parse::<Chord>().is_err());
    }

    #[test]
    fn labels() {
        let label = |s: &str, os| s.parse::<Chord>().unwrap().label(os);
        assert_eq!(label("ctrl+shift+pagedown", Os::Linux), "Ctrl+Shift+PgDn");
        assert_eq!(label("alt+left", Os::Windows), "Alt+←");
        assert_eq!(label("cmd+shift+f", Os::Mac), "⇧⌘F");
        assert_eq!(label("cmd+num+", Os::Windows), "Win+Num+");
    }

    #[test]
    fn no_duplicate_default_shortcuts() {
        for t in [TC, NATIVE] {
            let mut seen = std::collections::HashSet::new();
            for (s, _) in t {
                assert!(seen.insert(s.parse::<Chord>().unwrap()), "{s}");
            }
        }
    }

    #[test]
    fn mac_maps_ctrl_to_cmd() {
        let none = BTreeMap::new();
        let (m, ..) = Keymap::build(Profile::TotalCommander, Os::Mac, false, &none);
        assert_eq!(get(&m, "cmd+m"), Some(Command::MultiRename));
        assert_eq!(get(&m, "ctrl+m"), None);
        assert_eq!(get(&m, "ctrl+tab"), Some(Command::NextTab));
        assert_eq!(get(&m, "alt+f7"), Some(Command::Search));
        assert_eq!((get(&m, "cmd+q"), get(&m, "cmd+h")), (Some(Command::Quit), None));
        assert_eq!(get(&m, "ctrl+q"), Some(Command::QuickView));
        let (m, ..) = Keymap::build(Profile::TotalCommander, Os::Mac, true, &none);
        assert_eq!(get(&m, "ctrl+m"), Some(Command::MultiRename));
        let (m, ..) = Keymap::build(Profile::Native, Os::Linux, false, &none);
        assert_eq!(get(&m, "f5"), Some(Command::Refresh));
    }

    #[test]
    fn overrides_and_conflicts() {
        let o = BTreeMap::from([
            ("copy".to_string(), vec!["ctrl+y".to_string()]),
            ("move".to_string(), vec!["ctrl+y".to_string()]),
            ("nonsense".to_string(), vec![]),
        ]);
        let (m, c, e) = Keymap::build(Profile::TotalCommander, Os::Linux, false, &o);
        assert_eq!(get(&m, "ctrl+y"), Some(Command::Copy));
        assert_eq!(get(&m, "f5"), None);
        assert_eq!(c.len(), 1);
        assert_eq!(e.len(), 1);
    }

    #[test]
    fn ids_round_trip() {
        for c in Command::ALL {
            assert_eq!(c.id().parse::<Command>().unwrap(), *c);
        }
    }
}
