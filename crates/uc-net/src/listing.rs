//! Directory listings of FTP servers and of `ls`.

use crate::names;
use jiff::{
    SignedDuration, Timestamp,
    civil::{Date, DateTime, Time},
    tz::TimeZone,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uc_core::{FileKind, FileMetadata};

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub name: String,
    pub meta: FileMetadata,
    pub target: Option<String>,
}

fn time(t: DateTime) -> Option<SystemTime> {
    epoch(TimeZone::UTC.to_timestamp(t).ok()?.as_second())
}

fn epoch(s: i64) -> Option<SystemTime> {
    let d = Duration::from_secs(s.unsigned_abs());
    if s >= 0 { UNIX_EPOCH.checked_add(d) } else { UNIX_EPOCH.checked_sub(d) }
}

/// Words of a line with their end positions.
fn words(l: &str) -> Vec<(&str, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in l.char_indices().chain([(l.len(), ' ')]) {
        match (c == ' ' || c == '\t', start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                out.push((&l[s..i], i));
                start = None;
            }
            _ => {}
        }
    }
    out
}

const MONTHS: [&str; 12] =
    ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

fn permissions(s: &str) -> Option<(FileKind, u32)> {
    let b = s.as_bytes();
    if b.len() < 10 || !b[1..10].iter().all(|c| b"-rwxsStTlL".contains(c)) {
        return None;
    }
    let kind = match b[0] {
        b'-' => FileKind::File,
        b'd' => FileKind::Dir,
        b'l' => FileKind::Symlink { to_dir: false },
        b'p' => FileKind::Fifo,
        b's' => FileKind::Socket,
        b'b' => FileKind::BlockDevice,
        b'c' => FileKind::CharDevice,
        _ => return None,
    };
    let mut mode = 0;
    for (i, c) in b[1..10].iter().enumerate() {
        let bit = 0o400 >> i;
        match c {
            b'-' => {}
            b's' | b't' => mode |= bit | (0o4000 >> (i / 3)),
            b'S' | b'T' | b'l' | b'L' => mode |= 0o4000 >> (i / 3),
            _ => mode |= bit,
        }
    }
    Some((kind, mode))
}

/// How a line of `ls -l` was made.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// By an FTP server.
    Any,
    /// With `-n`: owner and group are numbers.
    Numbers,
    /// With `-n --time-style=+%s`.
    Epoch,
    /// With `-nT` of macOS and BSD: `Feb 13 23:31:30 2009`.
    Full,
}

/// Attributes from a line of `ls -l`, and where the name starts.
pub fn unix_meta(l: &str, style: Style, now: Timestamp) -> Option<(FileMetadata, usize)> {
    let w = words(l);
    let (kind, mode) = permissions(w.first()?.0)?;
    let device = matches!(kind, FileKind::BlockDevice | FileKind::CharDevice);
    // Position of the last word of the date and of the size before it.
    let (end, size, modified) = if style == Style::Epoch {
        let i = if device { 6 } else { 5 };
        (w.get(i)?.1, w[i - 1].0, epoch(w[i].0.parse().ok()?))
    } else {
        // Owner or group may be missing or contain spaces.
        let i = (2..w.len().saturating_sub(2)).find(|&i| {
            MONTHS.contains(&w[i].0.to_ascii_lowercase().as_str())
                && w[i + 1].0.parse::<u32>().is_ok_and(|d| (1..=31).contains(&d))
                && w[i - 1].0.bytes().all(|b| b.is_ascii_digit())
        })?;
        let month = MONTHS.iter().position(|m| w[i].0.eq_ignore_ascii_case(m))? as i8 + 1;
        let day = w[i + 1].0.parse().ok()?;
        // The last word of the date.
        let last = i + if style == Style::Full { 3 } else { 2 };
        let t = match w[i + 2].0.split_once(':') {
            Some(_) if style == Style::Full => {
                let clock = Time::strptime("%H:%M:%S", w[i + 2].0).ok()?;
                Date::new(w.get(last)?.0.parse().ok()?, month, day)
                    .map(|d| d.to_datetime(clock))
                    .ok()
            }
            Some((h, m)) => {
                // Without a year it is one of the last twelve months.
                let at =
                    |y| DateTime::new(y, month, day, h.parse().ok()?, m.parse().ok()?, 0, 0).ok();
                let now = TimeZone::UTC.to_datetime(now);
                let limit = now.saturating_add(SignedDuration::from_hours(24));
                at(now.year()).filter(|t| *t <= limit).or_else(|| at(now.year() - 1))
            }
            None => DateTime::new(w[i + 2].0.parse().ok()?, month, day, 0, 0, 0, 0).ok(),
        };
        (w[last].1, w[i - 1].0, t.and_then(time))
    };
    let mut meta = FileMetadata::new(kind, if device { 0 } else { size.parse().ok()? });
    meta.mode = Some(mode);
    if style != Style::Any {
        meta.owner = w[2].0.parse().ok().zip(w[3].0.parse().ok());
    }
    meta.modified = modified;
    // One space; the others belong to the name.
    Some((meta, end + 1))
}

pub fn unix(l: &str, style: Style, now: Timestamp) -> Option<Item> {
    let (meta, at) = unix_meta(l, style, now)?;
    let name = l.get(at..)?;
    if !meta.kind.is_symlink() {
        return finish(name, meta, None);
    }
    // The size of a link is the length of its target, which tells the arrow
    // from one that belongs to a name.
    let raw = names::encode(name.trim_end_matches('\r'));
    let target = usize::try_from(meta.size).unwrap_or(usize::MAX).saturating_add(4);
    let at = raw.len().checked_sub(target);
    if let Some(at) = at.filter(|at| raw[*at..].starts_with(b" -> ")) {
        return finish(&names::decode(&raw[..at]), meta, Some(names::decode(&raw[at + 4..])));
    }
    match name.split_once(" -> ") {
        Some((n, t)) => finish(n, meta, Some(t.to_string())),
        None => finish(name, meta, None),
    }
}

/// Starts like the line of a file, so if it cannot be read, a file is missing.
pub fn is_entry(l: &str) -> bool {
    let first = l.split_whitespace().next().unwrap_or("");
    permissions(first).is_some()
        || (first.contains('=') && first.contains(';'))
        || (first.len() >= 8 && first.starts_with(|c: char| c.is_ascii_digit()))
}

/// Lines of a listing that stand for no file.
pub fn is_noise(l: &str) -> bool {
    let l = l.trim_end();
    let low = l.trim_start().to_ascii_lowercase();
    l.is_empty()
        || low.starts_with("total ")
        || (!l.starts_with('-') && (l.ends_with(" .") || l.ends_with(" ..")))
}

/// The same for MLSD, which also names the directory itself and that above.
pub fn is_noise_of_facts(l: &str) -> bool {
    let l = l.trim_matches([' ', '\r', '\n']);
    let Some((facts, name)) = l.split_once(' ') else { return l.is_empty() };
    let above = |f: &str| ["type=cdir", "type=pdir"].iter().any(|t| f.eq_ignore_ascii_case(t));
    name == "." || name == ".." || facts.split(';').any(above)
}

/// `12-24-26  09:15PM       <DIR>          name`
pub fn dos(l: &str) -> Option<Item> {
    let w = words(l);
    if w.len() < 4 {
        return None;
    }
    let day = ["%m-%d-%y", "%m-%d-%Y", "%m/%d/%Y", "%Y-%m-%d"]
        .iter()
        .filter(|f| f.contains("%Y") == (w[0].0.len() == 10))
        .find_map(|f| Date::strptime(f, w[0].0).ok())?;
    let hour = ["%I:%M%p", "%H:%M"].iter().find_map(|f| Time::strptime(f, w[1].0).ok())?;
    let mut meta = match w[2].0 {
        "<DIR>" => FileMetadata::new(FileKind::Dir, 0),
        "<JUNCTION>" | "<SYMLINKD>" => FileMetadata::new(FileKind::Symlink { to_dir: true }, 0),
        "<SYMLINK>" => FileMetadata::new(FileKind::Symlink { to_dir: false }, 0),
        s => FileMetadata::new(FileKind::File, s.replace(',', "").parse().ok()?),
    };
    meta.modified = time(day.to_datetime(hour));
    // Directory names start in the column where file names do.
    let name = l.get(w[2].1..)?;
    let name = if meta.is_dir() { name.trim_start() } else { name.strip_prefix(' ')? };
    finish(name, meta, None)
}

/// `type=file;size=5;modify=20261224101500; name` (MLSD, MLST)
pub fn facts(l: &str) -> Option<Item> {
    let (facts, name) = l.trim_start_matches(' ').split_once(' ')?;
    let mut meta = FileMetadata::new(FileKind::File, 0);
    let mut target = None;
    for f in facts.split(';').filter(|f| !f.is_empty()) {
        let (k, v) = f.split_once('=')?;
        match k.to_ascii_lowercase().as_str() {
            "type" => {
                let low = v.to_ascii_lowercase();
                meta.kind = match low.as_str() {
                    "file" => FileKind::File,
                    "dir" => FileKind::Dir,
                    "cdir" | "pdir" => return None,
                    t if t.starts_with("os.unix=slink") || t.starts_with("os.unix=symlink") => {
                        target = v.split_once(':').map(|(_, t)| t.to_string());
                        FileKind::Symlink { to_dir: false }
                    }
                    _ => FileKind::Other,
                }
            }
            "size" | "sizd" => meta.size = v.parse().unwrap_or(0),
            "modify" => {
                let t = v.get(..14).unwrap_or(v);
                meta.modified = DateTime::strptime("%Y%m%d%H%M%S", t).ok().and_then(time);
            }
            "unix.mode" => meta.mode = u32::from_str_radix(v, 8).ok().map(|m| m & 0o7777),
            _ => {}
        }
    }
    if meta.is_dir() {
        meta.size = 0;
    }
    // MLST answers with the whole path.
    let name = name.trim_end_matches(['\r', '\n']);
    finish(name.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(name), meta, target)
}

fn finish(name: &str, mut meta: FileMetadata, target: Option<String>) -> Option<Item> {
    let name = name.trim_end_matches(['\r', '\n']);
    // A name with a slash from a hostile server could point anywhere.
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return None;
    }
    meta.hidden = name.starts_with('.');
    Some(Item { name: name.into(), meta, target })
}

/// `LIST` of any known server.
pub fn any(l: &str, now: Timestamp) -> Option<Item> {
    unix(l, Style::Any, now).or_else(|| dos(l))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        "2026-03-10T12:00:00Z".parse().unwrap()
    }
    fn date(i: &Item) -> String {
        let t = Timestamp::try_from(i.meta.modified.unwrap()).unwrap();
        t.strftime("%Y-%m-%d %H:%M:%S").to_string()
    }

    #[test]
    fn unix_lines() {
        let i = any("-rwsr-x--T   1 owner group      1234 Mar  1 08:30  two  spaces.txt", now())
            .unwrap();
        assert_eq!((i.name.as_str(), i.meta.size), (" two  spaces.txt", 1234));
        assert_eq!(i.meta.mode, Some(0o5750));
        assert_eq!(date(&i), "2026-03-01 08:30:00");
        // Autumn seen in March was last year.
        let i = any("drwxr-xr-x 2 0 0 4096 Nov 30 23:59 dir", now()).unwrap();
        assert!(i.meta.is_dir());
        assert_eq!(date(&i), "2025-11-30 23:59:00");
        let i = any("lrwxrwxrwx 1 a b 7 Jan  5  2019 link -> a -> b", now()).unwrap();
        assert_eq!((i.name.as_str(), i.target.as_deref()), ("link", Some("a -> b")));
        assert_eq!(date(&i), "2019-01-05 00:00:00");
        // The size of the target says where the name ends.
        let i = any("lrwxrwxrwx 1 a b 3 Jan  5  2019 a -> b -> \u{10d}c", now()).unwrap();
        assert_eq!((i.name.as_str(), i.target.as_deref()), ("a -> b", Some("\u{10d}c")));
        // No group; a name that looks like a date.
        let i = any("-rw-r--r-- 1 user 5 Feb 29 2024 May 5 2020 x", now()).unwrap();
        assert_eq!((i.name.as_str(), i.meta.size), ("May 5 2020 x", 5));
        let i = unix("crw-rw-rw- 1 0 0 1, 3 1700000000 null", Style::Epoch, now()).unwrap();
        assert_eq!((i.name.as_str(), i.meta.kind), ("null", FileKind::CharDevice));
        let i = unix("-rw-r--r--+ 1 0 0 9 1700000000 a -> b", Style::Epoch, now()).unwrap();
        assert_eq!((i.name.as_str(), i.meta.size), ("a -> b", 9));
        let l = "-rw-r--r--@ 1 501  20  9 Feb 13 23:31:30 2009  2010 a";
        let i = unix(l, Style::Full, now()).unwrap();
        assert_eq!((i.name.as_str(), i.meta.owner), (" 2010 a", Some((501, 20))));
        assert_eq!(date(&i), "2009-02-13 23:31:30");
    }

    #[test]
    fn dos_lines() {
        let i = any("12-24-25  09:15PM       <DIR>          My Docs", now()).unwrap();
        assert_eq!((i.name.as_str(), i.meta.kind), ("My Docs", FileKind::Dir));
        assert_eq!(date(&i), "2025-12-24 21:15:00");
        let i = any("12-24-2025  12:05AM            1,234 a b.txt", now()).unwrap();
        assert_eq!((i.name.as_str(), i.meta.size), ("a b.txt", 1234));
        assert_eq!(date(&i), "2025-12-24 00:05:00");
    }

    #[test]
    fn mlsd_lines() {
        let i =
            facts("Type=file;Size=5;Modify=20250102030405.123;UNIX.mode=0644; a b;c.txt").unwrap();
        assert_eq!((i.name.as_str(), i.meta.size, i.meta.mode), ("a b;c.txt", 5, Some(0o644)));
        assert_eq!(date(&i), "2025-01-02 03:04:05");
        let above = "type=cdir;modify=20250102030405; .";
        assert!(facts(above).is_none() && is_noise_of_facts(above));
        // Files that we cannot read, whatever their names look like.
        for l in ["type=file;what; report .", "type=file;what; a;type=pdir; b"] {
            assert!(facts(l).is_none() && !is_noise_of_facts(l) && is_entry(l), "{l}");
        }
        let i = facts("type=OS.unix=slink:/etc;modify=20250102030405; l").unwrap();
        assert_eq!(i.target.as_deref(), Some("/etc"));
        assert_eq!(facts(" type=dir; /a/b").unwrap().name, "b");
        // Without a usable time it is still a file.
        let i = facts("type=file;size=12;modify=20261224; b").unwrap();
        assert_eq!((i.name.as_str(), i.meta.modified), ("b", None));
        assert!(facts("type=file;what; b").is_none() && is_entry("type=file;what; b"));
        assert!(!is_entry("No files found"));
    }

    #[test]
    fn lines_without_a_file() {
        for l in ["", "total 12", "drwxr-xr-x 2 0 0 4096 Nov 30 23:59 ..", "type=cdir;modify=1; ."]
        {
            assert!(is_noise(l), "{l}");
        }
        assert!(!is_noise("-rw-r--r-- 1 a b 5 \u{159}\u{ed}j 1 10:00 x"));
    }

    #[test]
    fn rubbish_and_hostile_names() {
        for l in [
            "",
            "total 12",
            "-rw-r--r--",
            "-rw-r--r-- 1 a b 5 Mar 1 10:00 ../../etc/passwd",
            "-rw-r--r-- 1 a b 5 Mar 1 10:00 ..",
            "řřř řř ř",
            "-rw-r--r-- 1 a b x Mar 1",
        ] {
            assert!(any(l, now()).is_none(), "{l}");
        }
        assert!(facts("type=file; ..").is_none());
        assert_eq!(facts("type=file; a/../b").unwrap().name, "b");
    }
}
