//! Copies one file and tells how: `copy SOURCE TARGET [clone] [cached] [verify] [buffer in MB]`.

use std::{path::Path, time::Instant};
use uc_core::config::IoConfig;
use uc_io::{CopyOptions, copy_file};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |w: &str| args[2..].iter().any(|a| a == w);
    let (from, to) = (Path::new(&args[0]), Path::new(&args[1]));
    let mut io = IoConfig {
        use_clone: has("clone"),
        verify_after_copy: has("verify"),
        ..IoConfig::default()
    };
    if has("cached") {
        io.direct_io_threshold = 0;
    }
    if let Some(mb) = args[2..].iter().find_map(|a| a.parse::<usize>().ok()) {
        io.buffer_size = mb << 20;
    }
    let o = CopyOptions { io, overwrite: true, ..CopyOptions::default() };
    let start = Instant::now();
    let r = copy_file(from, to, &o, &|_| Ok(())).unwrap();
    let t = start.elapsed().as_secs_f64();
    let speed = r.bytes as f64 / t / 1e6;
    println!("{:?} {} B {t:.2} s {speed:.0} MB/s {:?}", r.strategy, r.bytes, r.warnings);
}
