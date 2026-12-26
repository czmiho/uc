use crate::{Vfs, VfsError, VfsErrorKind, VfsResult};
use std::{
    borrow::Cow,
    collections::HashMap,
    ffi::{OsStr, OsString},
    fmt,
    path::{Component, Path, PathBuf, Prefix},
};

/// A path inside one [`Vfs`](crate::Vfs).
///
/// Local paths keep the exact OS representation, so names that are not valid
/// UTF-8 survive every operation. Remote and archive paths always use `/`,
/// also when the application itself runs on Windows.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum VfsPath {
    Local(PathBuf),
    Posix(String),
}

impl VfsPath {
    pub fn local(p: impl Into<PathBuf>) -> Self {
        Self::Local(p.into())
    }

    /// Absolute, `/`-separated path; `.`, `..` and duplicate slashes are resolved.
    pub fn posix(p: impl AsRef<str>) -> Self {
        let mut parts: Vec<&str> = Vec::new();
        for c in p.as_ref().split('/') {
            match c {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                c => parts.push(c),
            }
        }
        Self::Posix(format!("/{}", parts.join("/")))
    }

    pub fn as_local(&self) -> Option<&Path> {
        match self {
            Self::Local(p) => Some(p),
            Self::Posix(_) => None,
        }
    }

    pub fn as_posix(&self) -> Option<&str> {
        match self {
            Self::Posix(p) => Some(p),
            Self::Local(_) => None,
        }
    }

    /// Append one entry name. Whatever a server or an archive calls its files,
    /// the result lies directly in this directory.
    pub fn join(&self, name: impl AsRef<OsStr>) -> Self {
        let name = name.as_ref();
        match self {
            Self::Local(p) => Self::Local(p.join(one_name(name))),
            Self::Posix(p) => {
                Self::Posix(format!("{}/{}", p.trim_end_matches('/'), name.to_string_lossy()))
            }
        }
    }

    /// Append a relative path given as separate names.
    pub fn join_all<S: AsRef<OsStr>>(&self, names: impl IntoIterator<Item = S>) -> Self {
        names.into_iter().fold(self.clone(), |p, n| p.join(n))
    }

    pub fn parent(&self) -> Option<Self> {
        match self {
            Self::Local(p) if is_server(p) => None,
            Self::Local(p) => match share(p) {
                Some((server, _)) => {
                    let mut s = OsString::from("\\\\");
                    s.push(server);
                    Some(Self::local(s))
                }
                None => p.parent().map(|p| Self::Local(p.to_path_buf())),
            },
            Self::Posix(p) if p == "/" => None,
            Self::Posix(p) => {
                let i = p.rfind('/')?;
                Some(Self::Posix(if i == 0 { "/".into() } else { p[..i].into() }))
            }
        }
    }

    pub fn file_name(&self) -> Option<OsString> {
        match self {
            Self::Local(p) if is_server(p) => None,
            Self::Local(p) => share(p).map(|s| s.1).or(p.file_name()).map(Into::into),
            Self::Posix(p) => p.rsplit('/').next().filter(|s| !s.is_empty()).map(Into::into),
        }
    }

    /// Names below `base`, or `None` when `self` is not inside `base`.
    pub fn relative_to(&self, base: &Self) -> Option<Vec<OsString>> {
        match (self, base) {
            (Self::Local(p), Self::Local(b)) => Some(
                p.strip_prefix(b)
                    .ok()?
                    .components()
                    .filter_map(|c| match c {
                        Component::Normal(n) => Some(n.to_os_string()),
                        _ => None,
                    })
                    .collect(),
            ),
            (Self::Posix(p), Self::Posix(b)) => {
                let rest = p.strip_prefix(b.trim_end_matches('/'))?;
                if !rest.is_empty() && !rest.starts_with('/') {
                    return None;
                }
                Some(rest.split('/').filter(|s| !s.is_empty()).map(Into::into).collect())
            }
            _ => None,
        }
    }

    /// Where this file is after `names` were changed: its own name or that of
    /// a directory above it.
    pub fn renamed(&self, names: &HashMap<Self, Self>) -> Option<Self> {
        let mut dir = Some(self.clone());
        while let Some(d) = dir {
            if let Some(to) = names.get(&d) {
                return Some(to.join_all(self.relative_to(&d)?));
            }
            dir = d.parent();
        }
        None
    }

    pub fn starts_with(&self, base: &Self) -> bool {
        self.relative_to(base).is_some()
    }

    /// Text form for journals; exact even for names that are not UTF-8.
    pub fn encode(&self) -> String {
        match self {
            Self::Posix(p) => format!("p:{p}"),
            Self::Local(p) => match p.to_str() {
                Some(s) => format!("l:{s}"),
                None => {
                    #[cfg(windows)]
                    let b: Vec<u8> = std::os::windows::ffi::OsStrExt::encode_wide(p.as_os_str())
                        .flat_map(u16::to_be_bytes)
                        .collect();
                    #[cfg(not(windows))]
                    let b = p.as_os_str().as_encoded_bytes();
                    format!("x:{}", b.iter().map(|b| format!("{b:02x}")).collect::<String>())
                }
            },
        }
    }

    pub fn decode(s: &str) -> Option<Self> {
        match s.split_at_checked(2)? {
            ("p:", p) => Some(Self::Posix(p.into())),
            ("l:", p) => Some(Self::Local(p.into())),
            #[cfg(unix)]
            ("x:", h) => {
                use std::os::unix::ffi::OsStringExt;
                let b = crate::viewer::parse_hex(h)?;
                Some(Self::Local(OsString::from_vec(b).into()))
            }
            #[cfg(windows)]
            ("x:", h) => {
                let b = crate::viewer::parse_hex(h)?;
                let w: Vec<u16> = b.as_chunks().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
                let s: OsString = std::os::windows::ffi::OsStringExt::from_wide(&w);
                Some(Self::Local(s.into()))
            }
            _ => None,
        }
    }

    /// Clickable path header parts: label and the path it leads to.
    pub fn breadcrumbs(&self) -> Vec<(String, VfsPath)> {
        let mut out = Vec::new();
        let mut cur = Some(self.clone());
        while let Some(p) = cur {
            let label = match p.file_name() {
                Some(n) => n.to_string_lossy().into_owned(),
                None => p.to_string(),
            };
            cur = p.parent().filter(|q| *q != p);
            out.push((label, p));
        }
        out.reverse();
        out.retain(|(l, _)| !l.is_empty());
        out
    }
}

/// `\\\\server` on Windows: the directory of its shares, which the standard
/// library does not know.
pub fn is_server(p: &Path) -> bool {
    let s = p.as_os_str().to_string_lossy();
    let name = s.strip_prefix(r"\\").map(|s| s.trim_end_matches('\\'));
    cfg!(windows) && name.is_some_and(|n| !matches!(n, "" | "?" | ".") && !n.contains(['\\', '/']))
}

/// Server and name, if this is the root of a share.
fn share(p: &Path) -> Option<(&OsStr, &OsStr)> {
    let mut c = p.components();
    match (c.next()?, c.next(), c.next()) {
        (Component::Prefix(x), None | Some(Component::RootDir), None) => match x.kind() {
            Prefix::UNC(server, name) | Prefix::VerbatimUNC(server, name) => Some((server, name)),
            _ => None,
        },
        _ => None,
    }
}

/// `..\x` or `C:` is an ordinary name on Linux and in archives, but would lead
/// elsewhere on Windows.
fn one_name(name: &OsStr) -> Cow<'_, OsStr> {
    let mut c = Path::new(name).components();
    if name.is_empty()
        || matches!((c.next(), c.next()), (Some(Component::Normal(n)), None) if n == name)
    {
        return Cow::Borrowed(name);
    }
    let s = name.to_string_lossy().replace(['/', '\\', ':'], "_");
    Cow::Owned(if s.chars().all(|c| c == '.') { "_".repeat(s.len()) } else { s }.into())
}

/// The file that a link leads to, through any number of further links.
pub fn behind_links(vfs: &dyn Vfs, path: &VfsPath) -> VfsResult<VfsPath> {
    let mut p = path.clone();
    for _ in 0..40 {
        match vfs.symlink_metadata(&p) {
            Ok(m) if m.kind.is_symlink() => {}
            // Deleted on the server: the upload brings it back.
            Err(e) if p == *path && e.kind == VfsErrorKind::NotFound => return Ok(p),
            Err(e) => return Err(e),
            // `..` in a link was worked out from the text, which can be wrong.
            Ok(_) if p != *path && !vfs.metadata(path)?.is_same_version(&vfs.metadata(&p)?) => {
                break;
            }
            Ok(_) => return Ok(p),
        }
        let Some(dir) = p.parent() else { break };
        p = resolve(Path::new(&vfs.read_link(&p)?), vfs, &dir);
    }
    Err(VfsError::io("cannot find out where this link leads").at(path))
}

/// `path` as it is, seen from the directory `cwd`.
pub fn resolve(path: &Path, vfs: &dyn Vfs, cwd: &VfsPath) -> VfsPath {
    match vfs.local_path(cwd) {
        // Not a path that the standard library understands.
        Some(_) if is_server(path) => VfsPath::local(path),
        Some(d) => {
            let mut out = PathBuf::new();
            for c in d.join(path).components() {
                match c {
                    Component::ParentDir => {
                        out.pop();
                    }
                    Component::CurDir => {}
                    c => out.push(c),
                }
            }
            VfsPath::local(out)
        }
        None => match path.to_string_lossy() {
            s if s.starts_with('/') => VfsPath::posix(s),
            s => VfsPath::posix(format!("{cwd}/{s}")),
        },
    }
}

impl fmt::Display for VfsPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(p) => p.display().fmt(f),
            Self::Posix(p) => f.write_str(p),
        }
    }
}

/// Names that Windows, FAT and SMB shares cannot store.
pub fn windows_name_problem(name: &OsStr) -> Option<&'static str> {
    let n = name.to_string_lossy();
    let stem = n.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p)
            .is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit() && d != "0")
    };
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
    {
        return Some("reserved device name");
    }
    if n.ends_with(['.', ' ']) {
        return Some("ends with a dot or space");
    }
    if n.chars().any(|c| (c as u32) < 32 || "<>:\"|?*\\".contains(c)) {
        return Some("character not allowed on Windows");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn servers_are_above_shares() {
        let p = VfsPath::local(r"\\s\d\a");
        let share = p.parent().unwrap();
        assert_eq!(share.file_name().unwrap(), "d");
        let server = share.parent().unwrap();
        assert_eq!(server, VfsPath::local(r"\\s"));
        assert_eq!((server.parent(), server.file_name()), (None, None));
        assert_eq!(server.join("d").join("a"), p);
        assert_eq!(VfsPath::local(r"C:\").parent(), None);
    }

    #[test]
    fn posix_paths() {
        let p = VfsPath::posix("/a//b/../c/");
        assert_eq!(p.to_string(), "/a/c");
        assert_eq!(p.join("d").to_string(), "/a/c/d");
        assert_eq!(VfsPath::posix("/").join("d").to_string(), "/d");
        assert_eq!(VfsPath::posix("/d").parent(), Some(VfsPath::posix("/")));
        assert_eq!(VfsPath::posix("/").parent(), None);
        assert_eq!(VfsPath::posix("/..").to_string(), "/");
        assert_eq!(VfsPath::decode(&p.encode()), Some(p.clone()));
        assert_eq!(VfsPath::decode("č"), None);
        assert!(!VfsPath::posix("/ab").starts_with(&VfsPath::posix("/a")));
        assert_eq!(p.relative_to(&VfsPath::posix("/")).unwrap(), ["a", "c"]);
    }

    #[test]
    fn a_name_cannot_leave_its_directory() {
        let d = VfsPath::local("base");
        for n in ["..", ".", "/etc/passwd", "../x", "a/b", r"..\x", r"C:\x", "C:", r"\\s\x"] {
            let p = d.join(n);
            assert_eq!(p.parent(), Some(d.clone()), "{n}");
            assert_eq!(p.relative_to(&d).unwrap().len(), 1, "{n}");
        }
        assert_eq!(d.join("a b.txt"), VfsPath::local("base/a b.txt"));
        #[cfg(unix)]
        assert_eq!(d.join(r"a\b").file_name().unwrap(), r"a\b");
    }

    #[cfg(unix)]
    #[test]
    fn invalid_utf8_is_preserved() {
        use std::os::unix::ffi::OsStrExt;
        let raw = OsStr::from_bytes(b"x\xff");
        let p = VfsPath::local("/tmp").join(raw);
        assert_eq!(p.file_name().unwrap().as_bytes(), b"x\xff");
        assert_eq!(p.breadcrumbs().len(), 3);
        assert_eq!(VfsPath::decode(&p.encode()), Some(p));
    }
}
