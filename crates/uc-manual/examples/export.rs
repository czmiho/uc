//! Write the manual in all languages into a directory:
//! `cargo run -p uc-manual --example export -- <directory> [linux|windows|macos]`

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().expect("a directory"));
    let os = args.next().unwrap_or(std::env::consts::OS.into());
    uc_manual::write(&dir, uc_manual::system(&os))
}
