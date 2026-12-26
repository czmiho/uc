//! One interface, one implementation per operating system.
//!
//! | function          | contract                                                |
//! |-------------------|---------------------------------------------------------|
//! | `try_clone`       | copy-on-write copy into a new file, `None` = cannot     |
//! | `kernel_copy`     | in-kernel copy of a range, `None` = cannot              |
//! | `open_source`     | open without blocking; second value: cache is bypassed  |
//! | `create_dest`     | exclusive create; second value: cache is bypassed       |
//! | `leave_direct`    | handle that accepts the unaligned tail of the file      |
//! | `preallocate`     | reserve space; only "disk full" is an error             |
//! | `data_segments`   | non-hole ranges, `None` = unknown                       |
//! | `make_sparse`     | what is not written to a new file takes no space        |
//! | `copy_attributes` | everything beyond data, times, mode and access lists    |
//! | `copy_mode`       | permissions, and attributes such as "hidden"            |
//! | `copy_security`   | owner and access list of Windows                        |
//! | `finish`          | what only a file in its final place can get             |
//! | `keep_security`   | the list of a file that is about to be replaced         |
//! | `copy_link`       | the same kind of link once more                         |
//! | `native`          | the path so that the system takes every name and length |
//! | `explain`         | an error with the programs that are in the way          |
//! | `volumes`…        | see `volumes.rs`                                        |

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(not(target_os = "macos"))]
pub use trash::delete as trash;
/// Elsewhere there are enough of them.
#[cfg(not(target_os = "macos"))]
pub fn allow_more_files() {}
/// Memory freed by a thread stays with the program, and the C library of Linux
/// lets each thread have a store of its own, up to eight per processor: walking
/// through large directories, each read in a new thread, took 100 MB more. Eight
/// stores take 18 MB and search about as fast; with two, a search by name takes
/// ten times longer.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn keep_less_memory() {
    // SAFETY: only sets a number, before other threads start.
    unsafe { libc::mallopt(libc::M_ARENA_MAX, 8) };
}
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn keep_less_memory() {}
/// Only macOS has directories that stand for a file.
#[cfg(not(target_os = "macos"))]
pub fn is_package(_: &std::path::Path) -> bool {
    false
}

#[cfg(all(unix, not(target_os = "macos")))]
mod linux;
#[cfg(all(unix, not(target_os = "macos")))]
pub use linux::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
