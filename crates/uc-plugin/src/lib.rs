//! Total Commander packer plugins (WCX) running in a helper process.
//!
//! A plugin is a Windows DLL that nobody can vouch for, so it never gets into
//! our process: `uc-plugin-host` loads it and answers over its standard input
//! and output. That works the same on Windows and through Wine.

mod client;
pub mod protocol;

pub use client::{Error, Host, HostCommand, has_wine};
