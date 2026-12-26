//! Gives the program its icon on Windows, and puts the manual next to it:
//! `target/<profile>/manual/<language>.html`. Packages take it from there.

use std::{env::var, path::Path};

fn main() -> std::io::Result<()> {
    // The texts are compiled into `uc-manual`, so a change runs this again.
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=../../packaging/windows");
    #[cfg(windows)]
    embed_resource::compile("../../packaging/windows/uc.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("the icon");
    let out = var("OUT_DIR").expect("set by Cargo");
    // <profile>/build/…/out, with one or two levels between them.
    let build = Path::new(&out).ancestors().find(|d| d.ends_with("build"));
    let profile = build.and_then(Path::parent).expect("the directory of the profile");
    let os = var("CARGO_CFG_TARGET_OS").expect("set by Cargo");
    uc_manual::write(&profile.join("manual"), uc_manual::system(&os))
}
