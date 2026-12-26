use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use std::{
    sync::RwLock,
    time::{Duration, SystemTime},
};

/// Sizes of files in lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SizeStyle {
    /// `1 234 567`
    #[default]
    Bytes,
    /// `1 206 KB`
    Kilobytes,
    /// `1.2 MB`
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DateStyle {
    /// `2026-12-25 14:05`
    #[default]
    Iso,
    /// `25.12.2026 14:05`
    Dots,
    /// `25/12/2026 14:05`
    Slashes,
    /// `12/25/2026 02:05 PM`
    American,
}

impl DateStyle {
    /// What is usual for a locale such as `cs_CZ.UTF-8` or `en-US`.
    pub fn of_locale(locale: &str) -> Self {
        let l = locale.split(['.', '@']).next().unwrap_or("").replace('_', "-").to_lowercase();
        match (l.split('-').next().unwrap_or(""), l.rsplit('-').next().unwrap_or("")) {
            ("en", "us" | "en" | "ph") => Self::American,
            ("en", "ca" | "za" | "dk" | "se") => Self::Iso,
            ("de" | "fr" | "it", "ch") => Self::Dots,
            ("fr", "ca") => Self::Iso,
            (
                "cs" | "sk" | "de" | "pl" | "ru" | "uk" | "be" | "bg" | "ro" | "hr" | "sr" | "bs"
                | "sl" | "mk" | "et" | "lv" | "fi" | "nb" | "nn" | "no" | "da" | "is" | "tr" | "az"
                | "kk" | "hy" | "ka",
                _,
            ) => Self::Dots,
            (
                "en" | "fr" | "es" | "it" | "pt" | "el" | "ca" | "gl" | "nl" | "ga" | "cy" | "vi"
                | "id" | "ms" | "th" | "hi" | "he" | "ar",
                _,
            ) => Self::Slashes,
            _ => Self::Iso,
        }
    }

    pub fn format(self, t: SystemTime, seconds: bool) -> String {
        let f = match (self, seconds) {
            (Self::Iso, false) => "%Y-%m-%d %H:%M",
            (Self::Iso, true) => "%Y-%m-%d %H:%M:%S",
            (Self::Dots, false) => "%d.%m.%Y %H:%M",
            (Self::Dots, true) => "%d.%m.%Y %H:%M:%S",
            (Self::Slashes, false) => "%d/%m/%Y %H:%M",
            (Self::Slashes, true) => "%d/%m/%Y %H:%M:%S",
            (Self::American, false) => "%m/%d/%Y %I:%M %p",
            (Self::American, true) => "%m/%d/%Y %I:%M:%S %p",
        };
        local_time(t, f)
    }
}

/// In the time zone of the system. Empty for a time so far away that it has no
/// calendar date; a damaged disk may contain it.
pub fn local_time(t: SystemTime, format: &str) -> String {
    let t = Timestamp::try_from(t).map(|t| t.to_zoned_datetime(TimeZone::system()));
    t.map_or(String::new(), |t| t.strftime(format).to_string())
}

impl SizeStyle {
    pub fn format(self, n: u64) -> String {
        match self {
            Self::Bytes => grouped(n),
            // Only an empty file has none.
            Self::Kilobytes => format!("{} KB", grouped(n.div_ceil(1024))),
            Self::Auto => human_size(n),
        }
    }
}

/// How the program writes dates and sizes, like the language of its texts.
static STYLES: RwLock<(DateStyle, SizeStyle)> = RwLock::new((DateStyle::Iso, SizeStyle::Bytes));

pub fn set_styles(dates: DateStyle, sizes: SizeStyle) {
    *STYLES.write().unwrap_or_else(|e| e.into_inner()) = (dates, sizes);
}

fn styles() -> (DateStyle, SizeStyle) {
    *STYLES.read().unwrap_or_else(|e| e.into_inner())
}

/// Size in a list of files.
pub fn file_size(n: u64) -> String {
    styles().1.format(n)
}

pub fn date_style() -> DateStyle {
    styles().0
}

/// `1 234 567`
pub fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('\u{a0}');
        }
        out.push(c);
    }
    out
}

/// `1.4 GB`, 1024-based as in Total Commander.
pub fn human_size(n: u64) -> String {
    const U: [&str; 7] = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1024.0 && i + 1 < U.len() {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", U[i]) }
}

pub fn date_time(t: SystemTime) -> String {
    date_style().format(t, false)
}

pub fn date_time_seconds(t: SystemTime) -> String {
    date_style().format(t, true)
}

/// The same everywhere, for fields that the user edits.
pub fn iso_time(t: SystemTime) -> String {
    DateStyle::Iso.format(t, true)
}

/// `drwxr-xr-x`, with setuid/setgid/sticky.
pub fn permissions(kind: char, mode: u32) -> String {
    let mut s: Vec<char> = "rwxrwxrwx".chars().collect();
    for (i, c) in s.iter_mut().enumerate() {
        if mode & (0o400 >> i) == 0 {
            *c = '-';
        }
    }
    for (bit, i, set, unset) in
        [(0o4000, 2, 's', 'S'), (0o2000, 5, 's', 'S'), (0o1000, 8, 't', 'T')]
    {
        if mode & bit != 0 {
            s[i] = if s[i] == 'x' { set } else { unset };
        }
    }
    s.insert(0, kind);
    s.into_iter().collect()
}

pub fn duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_sizes() {
        use DateStyle::*;
        for (l, s) in [
            ("cs_CZ.UTF-8", Dots),
            ("en-US", American),
            ("en", American),
            ("en_GB", Slashes),
            ("fr_CA", Iso),
            ("de_CH", Dots),
            ("sv-SE", Iso),
            ("C", Iso),
            ("", Iso),
        ] {
            assert_eq!(DateStyle::of_locale(l), s, "{l}");
        }
        let t = jiff::civil::DateTime::new(2026, 3, 9, 14, 5, 6, 0).unwrap();
        let t = TimeZone::system().to_timestamp(t).unwrap().try_into().unwrap();
        assert_eq!(Iso.format(t, true), "2026-03-09 14:05:06");
        assert_eq!(Dots.format(t, false), "09.03.2026 14:05");
        assert_eq!(Slashes.format(t, false), "09/03/2026 14:05");
        assert_eq!(American.format(t, false), "03/09/2026 02:05 PM");
        // Further than any calendar goes.
        if let Some(t) = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(1 << 62)) {
            assert_eq!(Iso.format(t, true), "");
        }
        assert_eq!(SizeStyle::Bytes.format(1025), "1\u{a0}025");
        assert_eq!(SizeStyle::Kilobytes.format(1025), "2 KB");
        assert_eq!(SizeStyle::Kilobytes.format(0), "0 KB");
        assert_eq!(SizeStyle::Auto.format(1536), "1.5 KB");
    }

    #[test]
    fn formats() {
        assert_eq!(grouped(1234567), "1\u{a0}234\u{a0}567");
        assert_eq!(grouped(12), "12");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(u64::MAX), "16.0 EB");
        assert_eq!(permissions('d', 0o755), "drwxr-xr-x");
        assert_eq!(permissions('-', 0o4644), "-rwSr--r--");
        assert_eq!(permissions('d', 0o1777), "drwxrwxrwt");
        assert_eq!(duration(Duration::from_secs(3725)), "1:02:05");
    }
}
