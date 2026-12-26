//! `\\server`: the list of what it shares.

use super::wide;
use std::{io, path::Path, ptr::null_mut};
use windows_sys::Win32::{
    NetworkManagement::NetManagement::{MAX_PREFERRED_LENGTH, NetApiBufferFree},
    Storage::FileSystem::{NetShareEnum, SHARE_INFO_1},
};

/// Names of the shared directories, and whether each is a hidden one.
pub fn shares(server: &Path) -> io::Result<Vec<(String, bool)>> {
    let name = server.to_string_lossy();
    let name = wide(Path::new(name.trim_end_matches('\\')));
    let (mut data, mut n, mut total) = (null_mut(), 0, 0);
    // SAFETY: valid string and output pointers.
    let r = unsafe {
        NetShareEnum(
            name.as_ptr(),
            1,
            &mut data,
            MAX_PREFERRED_LENGTH,
            &mut n,
            &mut total,
            null_mut(),
        )
    };
    let n = if r == 0 { n } else { 0 };
    let mut out = Vec::new();
    for i in 0..n as usize {
        // SAFETY: `n` structures with strings inside of the same buffer.
        let (name, kind) = unsafe {
            let s = &*data.cast::<SHARE_INFO_1>().add(i);
            let len = (0..).take_while(|i| *s.shi1_netname.add(*i) != 0).count();
            let name = std::slice::from_raw_parts(s.shi1_netname, len);
            (String::from_utf16_lossy(name), s.shi1_type)
        };
        // Printers and pipes are no directories; the top bits are only marks.
        if kind & 0xffff == 0 {
            out.push((name.clone(), name.ends_with('$')));
        }
    }
    if !data.is_null() {
        // SAFETY: allocated by the call above, released once.
        unsafe { NetApiBufferFree(data.cast()) };
    }
    if r == 0 { Ok(out) } else { Err(io::Error::from_raw_os_error(r as i32)) }
}
