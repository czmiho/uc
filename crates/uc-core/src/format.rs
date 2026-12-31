use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use std::{
    sync::RwLock,
    time::{Duration, SystemTime},
};

/// Sizes of files in lists. What does not fit is written with units, see
/// `size_forms`.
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

/// What a kilobyte is, and its sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SizeUnits {
    #[serde(rename = "KB1000")]
    Decimal,
    /// As in Total Commander and Windows.
    #[default]
    #[serde(rename = "KB1024")]
    Binary,
    #[serde(rename = "KiB")]
    Iec,
}

impl SizeUnits {
    pub fn base(self) -> u32 {
        if self == Self::Decimal { 1000 } else { 1024 }
    }

    pub fn kilobyte(self) -> &'static str {
        if self == Self::Iec { "KiB" } else { "KB" }
    }

    /// `1.4 GB`
    pub fn format(self, n: u64) -> String {
        self.with_places(n, 1)
    }

    fn with_places(self, n: u64, places: usize) -> String {
        const U: [&str; 7] = ["", "K", "M", "G", "T", "P", "E"];
        let (base, scale) = (self.base() as f64, 10f64.powi(places as i32));
        let (mut v, mut i) = (n as f64, 0);
        // What would be rounded to a thousand takes the next unit.
        while (if i == 0 { v } else { (v * scale).round() / scale }) >= base && i + 1 < U.len() {
            v /= base;
            i += 1;
        }
        match i {
            0 => format!("{n} B"),
            _ => format!("{v:.places$} {}{}", U[i], &self.kilobyte()[1..]),
        }
    }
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
    pub fn format(self, n: u64, units: SizeUnits) -> String {
        match self {
            Self::Bytes => grouped(n),
            // Only an empty file has none.
            Self::Kilobytes => {
                format!("{} {}", grouped(n.div_ceil(units.base() as u64)), units.kilobyte())
            }
            Self::Auto => units.format(n),
        }
    }
}

/// How the program writes dates and sizes, like the language of its texts.
static STYLES: RwLock<(DateStyle, bool, SizeStyle, SizeUnits)> =
    RwLock::new((DateStyle::Iso, false, SizeStyle::Bytes, SizeUnits::Binary));

/// `seconds` is for the lists of files.
pub fn set_styles(dates: DateStyle, seconds: bool, sizes: SizeStyle, units: SizeUnits) {
    *STYLES.write().unwrap_or_else(|e| e.into_inner()) = (dates, seconds, sizes, units);
}

fn styles() -> (DateStyle, bool, SizeStyle, SizeUnits) {
    *STYLES.read().unwrap_or_else(|e| e.into_inner())
}

/// Size in a list of files, from what the user has chosen to what takes the
/// least room. Digits must never be cut off, nobody would know how many.
pub fn size_forms(n: u64) -> [String; 3] {
    let (_, _, style, units) = styles();
    [style.format(n, units), units.format(n), units.with_places(n, 0)]
}

pub fn date_style() -> DateStyle {
    styles().0
}

pub fn has_seconds() -> bool {
    styles().1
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

/// `1.4 GB`, in the units of the settings.
pub fn human_size(n: u64) -> String {
    styles().3.format(n)
}

pub fn date_time(t: SystemTime) -> String {
    date_style().format(t, has_seconds())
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
        use SizeUnits::*;
        assert_eq!(SizeStyle::Bytes.format(1025, Iec), "1\u{a0}025");
        assert_eq!(SizeStyle::Kilobytes.format(1025, Binary), "2 KB");
        assert_eq!(SizeStyle::Kilobytes.format(1025, Iec), "2 KiB");
        assert_eq!(SizeStyle::Kilobytes.format(2000, Decimal), "2 KB");
        assert_eq!(SizeStyle::Kilobytes.format(0, Binary), "0 KB");
        assert_eq!(SizeStyle::Auto.format(1536, Binary), "1.5 KB");
        for (n, binary, decimal, iec) in [
            (999, "999 B", "999 B", "999 B"),
            (1000, "1000 B", "1.0 KB", "1000 B"),
            // Not `1024.0 KB`.
            ((1 << 20) - 1, "1.0 MB", "1.0 MB", "1.0 MiB"),
            (999_999, "976.6 KB", "1.0 MB", "976.6 KiB"),
            (5_000_000_000, "4.7 GB", "5.0 GB", "4.7 GiB"),
            (u64::MAX, "16.0 EB", "18.4 EB", "16.0 EiB"),
        ] {
            assert_eq!([Binary, Decimal, Iec].map(|u| u.format(n)), [binary, decimal, iec]);
        }
        assert_eq!(size_forms(1_234_567), ["1\u{a0}234\u{a0}567", "1.2 MB", "1 MB"]);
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
