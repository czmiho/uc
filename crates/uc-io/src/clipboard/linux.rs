//! What file managers of KDE, GNOME and others exchange. Wayland and X11 only
//! carry it.

use super::{Files, wayland, x11};
use std::{
    ffi::{OsString, c_void},
    io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

pub const GNOME: &str = "x-special/gnome-copied-files";
pub const KDE_CUT: &str = "application/x-kde-cutselection";
pub const URIS: &str = "text/uri-list";
pub const TEXT: [&str; 4] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING"];

/// The way to the clipboard of the display that our windows are on.
pub trait Clipboard: Send + Sync {
    /// `None` leaves it empty.
    fn offer(&self, files: Option<Files>) -> io::Result<()>;
    /// The formats that are there; `Err` holds what we have put there ourselves.
    fn formats(&self) -> io::Result<Result<Vec<String>, Files>>;
    fn read(&self, format: &str) -> io::Result<Vec<u8>>;
}

static CLIPBOARD: Mutex<Option<Arc<dyn Clipboard>>> = Mutex::new(None);

fn attach(c: Option<Arc<dyn Clipboard>>) {
    // Drop the old one without holding the lock.
    let _old = std::mem::replace(&mut *CLIPBOARD.lock().unwrap_or_else(PoisonError::into_inner), c);
}

/// # Safety
/// `display` is a `wl_display` that lives until `detach`.
pub unsafe fn attach_wayland(display: *mut c_void) -> io::Result<()> {
    // SAFETY: passed on to the caller.
    let c = unsafe { wayland::Wayland::new(display)? };
    attach(Some(Arc::new(c)));
    Ok(())
}

pub fn attach_x11() -> io::Result<()> {
    attach(Some(Arc::new(x11::X11::new()?)));
    Ok(())
}

/// Before the display is closed.
pub fn detach() {
    attach(None);
}

fn clipboard() -> io::Result<Arc<dyn Clipboard>> {
    let c = CLIPBOARD.lock().unwrap_or_else(PoisonError::into_inner).clone();
    c.ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "no clipboard for files"))
}

pub fn set(files: Files) -> io::Result<()> {
    clipboard()?.offer(Some(files))
}

pub fn clear() -> io::Result<()> {
    clipboard()?.offer(None)
}

pub fn get() -> io::Result<Option<Files>> {
    let c = clipboard()?;
    let formats = match c.formats()? {
        Ok(f) => f,
        Err(own) => return Ok(Some(own)),
    };
    let has = |f: &str| formats.iter().any(|x| x == f);
    if has(GNOME) {
        return Ok(Some(from_gnome(&c.read(GNOME)?)));
    }
    if !has(URIS) {
        return Ok(None);
    }
    let paths = from_uris(&c.read(URIS)?);
    let cut = has(KDE_CUT) && c.read(KDE_CUT)?.starts_with(b"1");
    Ok(Some(Files { paths, cut }))
}

/// All formats that `content` knows.
pub fn offered(files: &Files) -> Vec<&'static str> {
    let mut out = vec![URIS, GNOME];
    if files.cut {
        out.push(KDE_CUT);
    }
    out.extend(TEXT);
    out
}

pub fn content(files: &Files, format: &str) -> Option<Vec<u8>> {
    let uris = || files.paths.iter().map(|p| uri(p));
    Some(match format {
        URIS => uris().map(|u| u + "\r\n").collect::<String>().into_bytes(),
        GNOME => {
            let mut s = String::from(if files.cut { "cut" } else { "copy" });
            uris().for_each(|u| s += &format!("\n{u}"));
            s.into_bytes()
        }
        KDE_CUT if files.cut => b"1".to_vec(),
        f if TEXT.contains(&f) => {
            let names: Vec<_> = files.paths.iter().map(|p| p.to_string_lossy()).collect();
            names.join("\n").into_bytes()
        }
        _ => return None,
    })
}

fn uri(p: &Path) -> String {
    let mut s = String::from("file://");
    for &b in p.as_os_str().as_bytes() {
        match b {
            b'/' | b'-' | b'_' | b'.' | b'~' => s.push(b as char),
            b if b.is_ascii_alphanumeric() => s.push(b as char),
            b => s += &format!("%{b:02X}"),
        }
    }
    s
}

/// Only files of this computer have a path.
fn path(uri: &[u8]) -> Option<PathBuf> {
    let rest = uri.strip_prefix(b"file:")?;
    let rest = match rest.strip_prefix(b"//") {
        Some(r) => {
            let at = r.iter().position(|b| *b == b'/')?;
            let host = &r[..at];
            let here = rustix::system::uname();
            if !host.is_empty() && host != b"localhost" && host != here.nodename().to_bytes() {
                return None;
            }
            &r[at..]
        }
        None => rest,
    };
    let hex = |b: Option<&u8>| (*b? as char).to_digit(16);
    let (mut out, mut i) = (Vec::new(), 0);
    while i < rest.len() {
        match (rest[i], hex(rest.get(i + 1)), hex(rest.get(i + 2))) {
            (b'%', Some(a), Some(b)) => {
                out.push((a * 16 + b) as u8);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    (out.starts_with(b"/") && !out.contains(&0)).then(|| OsString::from_vec(out).into())
}

fn from_uris(b: &[u8]) -> Vec<PathBuf> {
    b.split(|b| matches!(b, b'\n' | b'\r' | 0)).filter_map(path).collect()
}

fn from_gnome(b: &[u8]) -> Files {
    Files { cut: b.starts_with(b"cut"), paths: from_uris(b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_of_other_programs() {
        let odd = PathBuf::from(OsString::from_vec(b"/a b/100%/\xff\n#?.txt".to_vec()));
        let paths = vec!["/home/me/příloha.txt".into(), odd];
        for cut in [false, true] {
            let f = Files { paths: paths.clone(), cut };
            assert_eq!(from_gnome(&content(&f, GNOME).unwrap()), f);
            assert_eq!(from_uris(&content(&f, URIS).unwrap()), paths);
            assert_eq!(content(&f, KDE_CUT).is_some(), cut);
            assert!(offered(&f).iter().all(|m| content(&f, m).is_some()));
        }
        let text = b"# comment\r\nfile://localhost/a%20b\r\nfile:/c\r\nhttp://x/y\r\nfile://other.example/z\r\nfile://\r\n";
        assert_eq!(from_uris(text), [PathBuf::from("/a b"), "/c".into()]);
        assert_eq!(from_gnome(b"cut\nfile:///x").paths, [PathBuf::from("/x")]);
    }
}
