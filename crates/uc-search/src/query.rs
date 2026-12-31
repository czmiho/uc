use crate::content::ContentMatcher;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime};
use uc_core::{FileEntry, FileKind, FileMetadata, mask::Mask, text::TextEncoding, text::nfc};

/// Everything the search dialog can express. Serializable, so it is also the
/// format of saved presets.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    pub name: String,
    pub name_regex: bool,
    /// Several directories separated by `;`. Empty: the current one.
    pub roots: String,
    /// `None`: all levels, `Some(0)`: only the directory itself.
    pub depth: Option<u32>,
    pub follow_links: bool,
    pub archives: bool,
    pub text: Option<TextQuery>,
    pub date: DateFilter,
    /// Not changed for at least this long.
    pub older: Option<Age>,
    pub size: Option<SizeFilter>,
    pub attrs: AttrFilter,
    pub duplicates: Option<Duplicates>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextMode {
    #[default]
    Plain,
    Regex,
    Hex,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextQuery {
    pub pattern: String,
    pub mode: TextMode,
    pub case_sensitive: bool,
    pub whole_words: bool,
    pub encodings: Vec<TextEncoding>,
    /// Files that do NOT contain the text.
    pub negate: bool,
}

impl Default for TextQuery {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            mode: TextMode::Plain,
            case_sensitive: false,
            whole_words: false,
            encodings: vec![TextEncoding::Utf8, TextEncoding::Utf16Le, TextEncoding::Utf16Be],
            negate: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DateFilter {
    #[default]
    Any,
    /// Seconds since 1970, both inclusive.
    Between {
        from: Option<i64>,
        to: Option<i64>,
    },
    NotOlderThan {
        count: u32,
        unit: TimeUnit,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Age {
    pub count: u32,
    pub unit: TimeUnit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimeUnit {
    Minutes,
    Hours,
    #[default]
    Days,
    Weeks,
    Months,
    Years,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SizeCmp {
    Equal,
    Less,
    Greater,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeFilter {
    pub cmp: SizeCmp,
    pub value: u64,
    /// 1, 1024, 1024²… `=` compares in this unit, rounded down.
    pub unit: u64,
}

impl SizeFilter {
    /// `> 10 MB`, `<5k`, `= 0`, `100` (at least).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_lowercase();
        let (cmp, rest) = match s.as_bytes().first()? {
            b'=' => (SizeCmp::Equal, &s[1..]),
            b'<' => (SizeCmp::Less, &s[1..]),
            b'>' => (SizeCmp::Greater, &s[1..]),
            _ => (SizeCmp::Greater, &s[..]),
        };
        let rest = rest.trim();
        let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let unit = match rest[digits..].trim() {
            "" | "b" => 1,
            "k" | "kb" => 1 << 10,
            "m" | "mb" => 1 << 20,
            "g" | "gb" => 1 << 30,
            "t" | "tb" => 1 << 40,
            _ => return None,
        };
        Some(Self { cmp, value: rest[..digits].parse().ok()?, unit })
    }

    fn matches(&self, size: u64) -> bool {
        // A changed file with stored searches may say zero.
        let unit = self.unit.max(1);
        let limit = self.value.saturating_mul(unit);
        match self.cmp {
            SizeCmp::Equal => size / unit == self.value,
            SizeCmp::Less => size < limit,
            SizeCmp::Greater => size > limit,
        }
    }
}

/// `Some(true)`: must have, `Some(false)`: must not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AttrFilter {
    pub directory: Option<bool>,
    pub symlink: Option<bool>,
    pub hidden: Option<bool>,
    pub readonly: Option<bool>,
    pub executable: Option<bool>,
    pub setuid: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Duplicates {
    pub same_name: bool,
    pub same_size: bool,
    pub same_content: bool,
}

enum Name {
    Mask(Mask),
    /// Matched against the name, and against the path when the pattern
    /// contains a separator.
    Regex {
        re: Regex,
        path: bool,
    },
}

/// A checked query, ready to run.
pub struct Compiled {
    name: Name,
    oldest: Option<SystemTime>,
    newest: Option<SystemTime>,
    size: Option<SizeFilter>,
    attrs: AttrFilter,
    pub(crate) content: Option<ContentMatcher>,
    pub(crate) negate: bool,
    files_only: bool,
    /// What counts is in the file, not in a link to it.
    pub(crate) behind_links: bool,
}

impl Query {
    /// Errors are messages for the user (invalid regex, odd hex digits…).
    pub fn compile(&self, now: SystemTime) -> Result<Compiled, String> {
        let name = if self.name_regex && !self.name.is_empty() {
            let re = RegexBuilder::new(&nfc(&self.name))
                .case_insensitive(true)
                .build()
                .map_err(|e| e.to_string())?;
            Name::Regex { re, path: self.name.contains('/') }
        } else {
            Name::Mask(Mask::parse_search(&self.name))
        };
        let at = |s: i64| {
            let d = Duration::from_secs(s.unsigned_abs());
            if s >= 0 { SystemTime::UNIX_EPOCH + d } else { SystemTime::UNIX_EPOCH - d }
        };
        let (oldest, newest) = match self.date {
            DateFilter::Any => (None, None),
            DateFilter::Between { from, to } => {
                // `to` covers its whole second.
                (from.map(at), to.map(|t| at(t) + Duration::from_nanos(999_999_999)))
            }
            DateFilter::NotOlderThan { count, unit } => (Some(back(now, count, unit)), None),
        };
        let older = self.older.map(|a| back(now, a.count, a.unit));
        let newest = newest.into_iter().chain(older).min();
        let text = self.text.as_ref().filter(|t| !t.pattern.is_empty());
        Ok(Compiled {
            name,
            oldest,
            newest,
            size: self.size,
            attrs: self.attrs,
            content: text.map(ContentMatcher::new).transpose()?,
            negate: text.is_some_and(|t| t.negate),
            behind_links: (text.is_some() || self.size.is_some()) && self.duplicates.is_none(),
            files_only: text.is_some() || self.duplicates.is_some() || self.size.is_some(),
        })
    }
}

fn back(now: SystemTime, n: u32, unit: TimeUnit) -> SystemTime {
    use jiff::{Span, Timestamp, tz::TimeZone};
    let secs = |s: u64| now.checked_sub(Duration::from_secs(s * n as u64));
    let months = |n: u32| {
        let t = Timestamp::try_from(now).ok()?.to_zoned_datetime(TimeZone::system());
        t.checked_sub(Span::new().try_months(n).ok()?).ok()?.timestamp().try_into().ok()
    };
    match unit {
        TimeUnit::Minutes => secs(60),
        TimeUnit::Hours => secs(3600),
        TimeUnit::Days => secs(86400),
        TimeUnit::Weeks => secs(7 * 86400),
        TimeUnit::Months => months(n),
        TimeUnit::Years => months(n.saturating_mul(12)),
    }
    .unwrap_or(SystemTime::UNIX_EPOCH)
}

impl Compiled {
    pub(crate) fn excludes_dir(&self, name: &str) -> bool {
        match &self.name {
            Name::Mask(m) => m.excludes_dir(name),
            Name::Regex { .. } => false,
        }
    }

    /// Everything except the content.
    pub fn matches_entry(&self, e: &FileEntry) -> bool {
        self.matches(e, &e.meta)
    }

    pub(crate) fn matches_name(&self, e: &FileEntry) -> bool {
        let name = e.name.to_string_lossy();
        match &self.name {
            Name::Mask(m) => m.matches(&name),
            Name::Regex { re, path: false } => re.is_match(&nfc(&name)),
            Name::Regex { re, .. } => re.is_match(&nfc(&e.path.to_string().replace('\\', "/"))),
        }
    }

    /// `m` belongs to the entry, or to what it leads to.
    pub(crate) fn matches(&self, e: &FileEntry, m: &FileMetadata) -> bool {
        if self.files_only && m.kind != FileKind::File {
            return false;
        }
        let named = self.matches_name(e);
        let is = |want: Option<bool>, have: bool| want.is_none_or(|w| w == have);
        named
            && self.size.is_none_or(|s| s.matches(m.size))
            && self.oldest.is_none_or(|t| m.modified.is_some_and(|x| x >= t))
            && self.newest.is_none_or(|t| m.modified.is_some_and(|x| x <= t))
            && is(self.attrs.directory, m.is_dir())
            && is(self.attrs.symlink, e.meta.kind.is_symlink())
            && is(self.attrs.hidden, m.hidden)
            && is(self.attrs.readonly, m.readonly)
            && is(self.attrs.executable, m.is_executable())
            && is(self.attrs.setuid, m.mode.is_some_and(|m| m & 0o6000 != 0))
    }
}

/// Named presets stored in `searches.toml`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Presets {
    pub items: std::collections::BTreeMap<String, Query>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use uc_core::{FileMetadata, VfsPath};

    fn e(name: &str, size: u64, age_secs: u64, now: SystemTime) -> FileEntry {
        let mut m = FileMetadata::new(FileKind::File, size);
        m.modified = Some(now - Duration::from_secs(age_secs));
        m.mode = Some(0o644);
        FileEntry::new(VfsPath::posix("/dir").join(name), m)
    }

    #[test]
    fn sizes() {
        let f = |s| SizeFilter::parse(s).unwrap();
        assert!(f("> 1 KB").matches(1025) && !f("> 1 KB").matches(1024));
        assert!(f("<5k").matches(5119) && !f("<5k").matches(5120));
        assert!(f("=1kb").matches(1500) && !f("=1kb").matches(2048));
        assert!(f("=0").matches(0));
        assert!(SizeFilter::parse("> 1 xb").is_none() && SizeFilter::parse(">").is_none());
        assert!(!f("> 99999999999 t").matches(u64::MAX));
        // From a file that somebody has changed.
        assert!(SizeFilter { unit: 0, ..f("=5") }.matches(5));
    }

    #[test]
    fn filters_combine() {
        let now = SystemTime::now();
        let q = |f: &dyn Fn(&mut Query)| {
            let mut q = Query::default();
            f(&mut q);
            q.compile(now).unwrap()
        };
        let old = e("Report 2020.TXT", 10, 40 * 86400, now);
        let new = e("report.rs", 5000, 60, now);
        let hit = |c: &Compiled| (c.matches_entry(&old), c.matches_entry(&new));
        assert_eq!(hit(&q(&|q| q.name = "*.txt".into())), (true, false));
        assert_eq!(hit(&q(&|q| q.name = "report".into())), (true, true));
        assert_eq!(
            hit(&q(&|q| (q.name, q.name_regex) = (r"\d{4}\.txt$".into(), true))),
            (true, false)
        );
        assert_eq!(
            hit(&q(&|q| (q.name, q.name_regex) = (r"^/dir/rep.*rs".into(), true))),
            (false, true)
        );
        for (count, unit, want) in [
            (2, TimeUnit::Minutes, (false, true)),
            (1, TimeUnit::Months, (false, true)),
            (6, TimeUnit::Weeks, (true, true)),
            (1, TimeUnit::Years, (true, true)),
        ] {
            assert_eq!(hit(&q(&|q| q.date = DateFilter::NotOlderThan { count, unit })), want);
        }
        let secs = now.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64;
        let c = q(&|q| q.date = DateFilter::Between { from: None, to: Some(secs - 86400) });
        assert_eq!(hit(&c), (true, false));
        let c = q(&|q| q.older = Some(Age { count: 1, unit: TimeUnit::Days }));
        assert_eq!(hit(&c), (true, false));
        assert_eq!(hit(&q(&|q| q.size = SizeFilter::parse(">1k"))), (false, true));
        assert_eq!(hit(&q(&|q| q.attrs.executable = Some(true))), (false, false));
        assert_eq!(hit(&q(&|q| q.attrs.directory = Some(false))), (true, true));
        assert!(
            Query { name: "(".into(), name_regex: true, ..Default::default() }
                .compile(now)
                .is_err()
        );
    }
}
