//! Alt+F7: parallel search by name, attributes and content, duplicate
//! detection, and the result list that can be fed to a panel.

pub mod content;
mod dups;
mod engine;
mod list;
mod query;

pub use dups::find_duplicates;
pub use engine::{Archives, Hit, Scope, SearchStats, search};
pub use list::ListVfs;
pub use query::*;
