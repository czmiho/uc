//! Loads a plugin and does with it what `uc_plugin::protocol` says.

#[cfg(windows)]
#[path = "../host.rs"]
mod host;

#[cfg(windows)]
fn main() {
    host::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("uc-plugin-host runs only on Windows or in Wine");
    std::process::exit(1);
}
