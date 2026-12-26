//! Who keeps a file open.

use super::{volumes::text, wide};
use std::{io, path::Path, ptr::null};
use windows_sys::Win32::{
    Foundation::{ERROR_LOCK_VIOLATION, ERROR_MORE_DATA, ERROR_SHARING_VIOLATION},
    System::RestartManager::{
        CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
        RmStartSession,
    },
};

fn users(path: &Path) -> Vec<String> {
    let (mut session, mut key) = (0, [0u16; CCH_RM_SESSION_KEY as usize + 1]);
    // SAFETY: valid outputs; the key has the documented length.
    if unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) } != 0 {
        return Vec::new();
    }
    let file = wide(path);
    // SAFETY: an open session and one valid string.
    unsafe { RmRegisterResources(session, 1, &file.as_ptr(), 0, null(), 0, null()) };
    let mut found = vec![RM_PROCESS_INFO::default(); 8];
    let mut n = 0;
    // More programs may come between two attempts.
    for _ in 0..3 {
        let (mut needed, mut why, mut room) = (0, 0, found.len() as u32);
        // SAFETY: an open session and a buffer with its length.
        let r = unsafe { RmGetList(session, &mut needed, &mut room, found.as_mut_ptr(), &mut why) };
        if r != ERROR_MORE_DATA {
            n = if r == 0 { room as usize } else { 0 };
            break;
        }
        found.resize(needed as usize + 4, RM_PROCESS_INFO::default());
    }
    // SAFETY: ended once.
    unsafe { RmEndSession(session) };
    let name = |p: &RM_PROCESS_INFO| format!("{} ({})", text(&p.strAppName), p.Process.dwProcessId);
    found[..n].iter().map(name).collect()
}

/// Names the programs that are in the way.
pub fn explain(path: &Path, e: io::Error) -> io::Error {
    let code = e.raw_os_error().unwrap_or(0) as u32;
    if ![ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION].contains(&code) {
        return e;
    }
    match users(path) {
        who if who.is_empty() => e,
        who => io::Error::new(e.kind(), format!("{e} [{}]", who.join(", "))),
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn names_who_is_in_the_way() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a");
        let mut o = std::fs::File::options();
        let _mine = o.write(true).create(true).share_mode(0).open(&p).unwrap();
        let e = super::explain(&p, std::fs::File::open(&p).unwrap_err()).to_string();
        assert!(e.contains(&format!("({})", std::process::id())), "{e}");
    }
}
