//! Owner and access list of a file on Windows.

/// Who may do what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessEntry {
    pub who: String,
    pub allow: bool,
    pub rights: Rights,
    /// Comes from a directory above.
    pub inherited: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rights {
    Full,
    Modify,
    ReadExecute,
    Read,
    Write,
    Special,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccessList {
    pub owner: String,
    pub entries: Vec<AccessEntry>,
    /// Nothing comes from the directories above.
    pub protected: bool,
}

pub use crate::platform::{access_list, reset_access};
