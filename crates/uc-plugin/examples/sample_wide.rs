//! The test plugin with the Unicode functions and sizes over 4 GB.
#![allow(non_snake_case)]

mod sample;

use std::ffi::{c_char, c_int, c_void};

use sample::*;

#[repr(C)]
struct Header {
    archive: [u16; 1024],
    name: [u16; 1024],
    flags: c_int,
    packed: u32,
    packed_high: u32,
    size: u32,
    size_high: u32,
    numbers: [c_int; 6],
}

unsafe fn text(p: *const u16) -> String {
    let n = (0..).take_while(|i| unsafe { *p.add(*i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

#[unsafe(no_mangle)]
unsafe extern "system" fn OpenArchiveW(d: *mut OpenData) -> *mut Archive {
    let d = unsafe { &mut *d };
    open(&unsafe { text(d.name.cast()) }).unwrap_or_else(|e| {
        d.result = e;
        std::ptr::null_mut()
    })
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ReadHeaderExW(a: *mut Archive, h: *mut Header) -> c_int {
    let (a, h) = unsafe { (&*a, &mut *h) };
    let Some((name, size)) = a.next() else { return 10 };
    for (to, c) in h.name.iter_mut().zip(name.encode_utf16()) {
        *to = c;
    }
    (h.size, h.size_high) = (size as u32, (size >> 32) as u32);
    (h.packed, h.packed_high) = (h.size, h.size_high);
    // 2 Jan 2020 3:04:06
    h.numbers = [0, 0, 40 << 25 | 1 << 21 | 2 << 16 | 3 << 11 | 4 << 5 | 3, 0, 0, 0x20];
    0
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ProcessFileW(
    a: *mut Archive,
    operation: c_int,
    _dir: *const u16,
    to: *const u16,
) -> c_int {
    let to = (!to.is_null()).then(|| unsafe { text(to) });
    unsafe { &mut *a }.process(operation, to)
}

#[unsafe(no_mangle)]
unsafe extern "system" fn SetProcessDataProcW(a: *mut Archive, p: Progress) {
    // With -1 it would belong to packing.
    if a as isize != -1 {
        set_progress(a, p);
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn SetChangeVolProcW(_a: *mut Archive, _p: *const c_void) {}

#[unsafe(no_mangle)]
unsafe extern "system" fn CanYouHandleThisFileW(name: *const u16) -> c_int {
    recognize(&unsafe { text(name) })
}

#[repr(C)]
struct Params {
    size: c_int,
    low: u32,
    high: u32,
    ini: [c_char; 260],
}

#[unsafe(no_mangle)]
unsafe extern "system" fn PackSetDefaultParams(p: *const Params) {
    let ini = unsafe { std::ffi::CStr::from_ptr((*p).ini.as_ptr()) };
    *INI.lock().unwrap() = ini.to_bytes().to_vec();
}
