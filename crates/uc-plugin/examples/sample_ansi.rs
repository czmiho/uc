//! The test plugin with the oldest functions only.
#![allow(non_snake_case)]

mod sample;

use std::ffi::{CStr, c_char, c_int, c_void};

use sample::*;

#[repr(C)]
struct Header {
    archive: [u8; 260],
    name: [u8; 260],
    flags: c_int,
    packed: c_int,
    size: c_int,
    numbers: [c_int; 6],
}

/// The tests keep to ASCII here, apart from paths, which come as 8.3 names.
unsafe fn text(p: *const c_char) -> String {
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

#[unsafe(no_mangle)]
unsafe extern "system" fn OpenArchive(d: *mut OpenData) -> *mut Archive {
    let d = unsafe { &mut *d };
    open(&unsafe { text(d.name.cast()) }).unwrap_or_else(|e| {
        d.result = e;
        std::ptr::null_mut()
    })
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ReadHeader(a: *mut Archive, h: *mut Header) -> c_int {
    let (a, h) = unsafe { (&*a, &mut *h) };
    let Some((name, size)) = a.next() else { return 10 };
    h.name[..name.len()].copy_from_slice(name.as_bytes());
    (h.size, h.packed) = (size as c_int, size as c_int);
    0
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ProcessFile(
    a: *mut Archive,
    operation: c_int,
    _dir: *const c_char,
    to: *const c_char,
) -> c_int {
    let to = (!to.is_null()).then(|| unsafe { text(to) });
    unsafe { &mut *a }.process(operation, to)
}

#[unsafe(no_mangle)]
unsafe extern "system" fn SetProcessDataProc(a: *mut Archive, p: Progress) {
    if a as isize != -1 {
        set_progress(a, p);
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn SetChangeVolProc(_a: *mut Archive, _p: *const c_void) {}

#[unsafe(no_mangle)]
unsafe extern "system" fn CanYouHandleThisFile(name: *const c_char) -> c_int {
    recognize(&unsafe { text(name) })
}
