//! Says in the helper what it is, see `resource.rs`.

#[cfg(windows)]
include!("../../packaging/windows/resource.rs");

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(windows)]
    {
        let wide = std::env::var("CARGO_CFG_TARGET_POINTER_WIDTH").unwrap() == "64";
        let file = if wide { "uc-plugin-host" } else { "uc-plugin-host32" };
        describe("Ultimate Commander: helper for packer plugins (WCX)", file, true);
    }
}
