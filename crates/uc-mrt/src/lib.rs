//! Ctrl+M: Multi-Rename Tool.
//!
//! `spec` turns old names into new ones, `check` finds every reason why the
//! result could not be applied, `exec` renames so that no file is ever lost
//! and everything can be undone.

mod check;
mod data;
mod exec;
mod mask;
mod spec;

pub use check::{Preview, Status, is_case_insensitive, preview};
pub use data::{Data, Field};
pub use exec::{
    Failure, History, Record, Step, Undone, exchanged, execute, final_names, plan, undo,
};
pub use mask::{Mask, MaskError};
pub use spec::{CaseMode, Counter, Item, Presets, Spec};
