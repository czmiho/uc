//! One JSON object per line, requests to the helper and replies from it.
//! Contents of files do not travel here, plugins write them to the disk.

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "do")]
pub enum Request {
    /// `ini` is where the plugin may keep its settings.
    Load {
        plugin: String,
        ini: String,
    },
    List {
        archive: String,
    },
    /// Entries are found by their position; `items` are in ascending order.
    Extract {
        archive: String,
        items: Vec<Item>,
    },
    /// Whether the plugin recognizes the contents of the file.
    Recognize {
        file: String,
    },
    /// Valid at any time, also while the plugin is busy.
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Item {
    pub index: u32,
    /// Where to write it, `None` only tests it.
    pub to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "is")]
pub enum Reply {
    /// The first line, sent without being asked.
    Hello {
        version: u32,
        bits: u32,
    },
    Loaded(Plugin),
    Entry(Entry),
    /// Bytes since the last report, or a percentage when negative.
    Progress {
        size: i32,
    },
    /// One item of `Extract` is finished; `code` is an error of the plugin.
    Item {
        index: u32,
        code: i32,
    },
    Recognized {
        yes: bool,
    },
    Done,
    /// The request failed. `code` is an error of the plugin or of Windows.
    Failed {
        what: Failure,
        code: i32,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// Windows could not load the file.
    Load,
    /// A function every packer plugin must have is missing.
    NotAPlugin,
    /// The request came before `Load`.
    NotLoaded,
    Open,
    Read,
    /// The archive has changed and has fewer entries now.
    Missing,
    BadRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Plugin {
    /// `PK_CAPS_…`
    pub caps: i32,
    /// `BACKGROUND_…`
    pub background: i32,
    pub unicode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub index: u32,
    /// As the plugin gave it, with backslashes. Not to be trusted as a path.
    pub name: String,
    pub size: u64,
    pub packed: u64,
    /// Local time in the format of MS-DOS.
    pub time: u32,
    pub attributes: u32,
}

pub const E_END_ARCHIVE: i32 = 10;
pub const E_UNKNOWN_FORMAT: i32 = 14;
pub const E_ABORTED: i32 = 21;
/// Also what the client reports when nothing was written.
pub const E_NOT_SUPPORTED: i32 = 24;
/// The plugin can tell by the contents of a file whether it is for it.
pub const PK_CAPS_BY_CONTENT: i32 = 64;
