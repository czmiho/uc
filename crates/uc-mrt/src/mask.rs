//! Rename masks: `[N]`, `[E2-5]`, `[C10+2:4]`, `[YMD]`…

use crate::{
    data::Field,
    spec::{Counter, Item},
};
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct MaskError(pub String);
impl fmt::Display for MaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid placeholder [{}]", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Pos {
    /// 1-based from the start.
    Start(usize),
    /// 1 is the last character.
    End(usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Cut {
    All,
    One(Pos),
    /// Both ends inclusive; `None` is the end of the text.
    Range(Pos, Option<Pos>),
    Len(Pos, usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Case {
    Keep,
    Upper,
    Lower,
    Words,
}

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Text(String),
    Name(Cut),
    Ext(Cut),
    Parent(Cut),
    Grandparent(Cut),
    /// Unset values come from the dialog.
    Count {
        start: Option<i64>,
        step: Option<i64>,
        digits: Option<usize>,
    },
    Letters {
        start: u64,
        step: Option<i64>,
        width: usize,
        upper: bool,
    },
    Date(&'static str),
    /// From inside of the file, dates in this format.
    Data(Field, String),
    Case(Case),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mask(Vec<Part>);

impl Mask {
    pub fn parse(s: &str) -> Result<Self, MaskError> {
        let mut parts = Vec::new();
        let mut text = String::new();
        let mut rest = s;
        while let Some(i) = rest.find('[') {
            text += &rest[..i];
            rest = &rest[i + 1..];
            // `[[]` and `[]]` stand for the brackets themselves.
            if let Some(r) = rest.strip_prefix("[]").or(rest.strip_prefix("]]")) {
                text.push(rest.chars().next().unwrap());
                rest = r;
                continue;
            }
            let end = rest.find(']').ok_or_else(|| MaskError(rest.into()))?;
            if !text.is_empty() {
                parts.push(Part::Text(std::mem::take(&mut text)));
            }
            placeholder(&rest[..end], &mut parts).ok_or_else(|| MaskError(rest[..end].into()))?;
            rest = &rest[end + 1..];
        }
        text += rest;
        if !text.is_empty() {
            parts.push(Part::Text(text));
        }
        Ok(Self(parts))
    }

    /// Files have to be read for it.
    pub(crate) fn needs_data(&self) -> bool {
        self.0.iter().any(|p| matches!(p, Part::Data(..)))
    }

    pub(crate) fn apply(&self, item: &Item, index: usize, counter: &Counter) -> String {
        let mut out = String::new();
        let mut case = Case::Keep;
        for p in &self.0 {
            let s = match p {
                Part::Case(c) => {
                    case = *c;
                    continue;
                }
                Part::Text(t) => t.clone(),
                Part::Name(c) => cut(&item.stem, *c),
                Part::Ext(c) => cut(&item.ext, *c),
                Part::Parent(c) => cut(&item.parent, *c),
                Part::Grandparent(c) => cut(&item.grandparent, *c),
                Part::Count { start, step, digits } => {
                    let n = start
                        .unwrap_or(counter.start)
                        .saturating_add(step.unwrap_or(counter.step).saturating_mul(index as i64));
                    let w = digits.unwrap_or(counter.digits);
                    if n < 0 { format!("-{:0w$}", n.unsigned_abs()) } else { format!("{n:0w$}") }
                }
                Part::Letters { start, step, width, upper } => {
                    let by = step.unwrap_or(counter.step).saturating_mul(index as i64);
                    letters(start.saturating_add_signed(by), *width, *upper)
                }
                Part::Data(f, format) => item.data.text(*f, format),
                Part::Date(f) => {
                    item.modified.map(|t| uc_core::format::local_time(t, f)).unwrap_or_default()
                }
            };
            out += &match case {
                Case::Keep => s,
                Case::Upper => s.to_uppercase(),
                Case::Lower => s.to_lowercase(),
                Case::Words => words(&s, out.chars().last()),
            };
        }
        out
    }
}

/// Upper-case the first letter of every word, `before` being the character
/// in front of the text.
pub(crate) fn words(s: &str, before: Option<char>) -> String {
    let mut prev = before.is_some_and(char::is_alphanumeric);
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if prev {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
        prev = c.is_alphanumeric() || c == '\'';
    }
    out
}

fn letters(mut n: u64, width: usize, upper: bool) -> String {
    let a = if upper { b'A' } else { b'a' };
    let mut s = Vec::new();
    while n > 0 || s.len() < width {
        s.push((a + (n % 26) as u8) as char);
        n /= 26;
    }
    s.iter().rev().collect()
}

fn date(c: char) -> Option<&'static str> {
    Some(match c {
        'Y' => "%Y",
        'y' => "%y",
        'M' => "%m",
        'D' => "%d",
        'h' => "%H",
        'm' => "%M",
        's' => "%S",
        'd' => "%Y-%m-%d",
        't' => "%H-%M-%S",
        _ => return None,
    })
}

fn separator(c: char) -> Option<char> {
    matches!(c, '-' | '_' | '.' | ' ').then_some(c)
}

fn placeholder(s: &str, out: &mut Vec<Part>) -> Option<()> {
    let first = s.chars().next()?;
    let rest = &s[first.len_utf8()..];
    if let Some(s) = s.strip_prefix('=') {
        let (name, format) = s.split_once(':').map_or((s, None), |(n, f)| (n, Some(f)));
        let field = Field::ALL.iter().find(|f| f.0 == name)?.1;
        if format.is_some() && field != Field::Taken {
            return None;
        }
        let mut parts = String::new();
        for c in format.unwrap_or("Y-M-D").chars() {
            match date(c) {
                Some(f) => parts += f,
                None => parts.push(separator(c)?),
            }
        }
        out.push(Part::Data(field, parts));
        return Some(());
    }
    if date(first).is_some() {
        // Several may share one bracket: [YMD], [Y-M-D].
        for c in s.chars() {
            out.push(match date(c) {
                Some(f) => Part::Date(f),
                None => Part::Text(separator(c)?.into()),
            });
        }
        return Some(());
    }
    out.push(match first {
        'N' => Part::Name(parse_cut(rest)?),
        'E' => Part::Ext(parse_cut(rest)?),
        'P' => Part::Parent(parse_cut(rest)?),
        'G' => Part::Grandparent(parse_cut(rest)?),
        'C' => parse_counter(rest)?,
        'U' | 'L' | 'F' | 'n' if rest.is_empty() => Part::Case(match first {
            'U' => Case::Upper,
            'L' => Case::Lower,
            'F' => Case::Words,
            _ => Case::Keep,
        }),
        _ => return None,
    });
    Some(())
}

fn parse_pos(s: &str) -> Option<(Pos, &str)> {
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let n: usize = s[..end].parse().ok().filter(|n| *n > 0)?;
    Some((if neg { Pos::End(n) } else { Pos::Start(n) }, &s[end..]))
}

fn parse_cut(s: &str) -> Option<Cut> {
    if s.is_empty() {
        return Some(Cut::All);
    }
    let (from, rest) = parse_pos(s)?;
    Some(match rest.split_at_checked(1) {
        None | Some(("", _)) => Cut::One(from),
        Some(("-", "")) => Cut::Range(from, None),
        // `[N-8-5]`: from the 8th to the 5th character from the end.
        Some(("-", r)) => {
            let n = r.parse().ok().filter(|n| *n > 0)?;
            let to = if matches!(from, Pos::End(_)) { Pos::End(n) } else { Pos::Start(n) };
            Cut::Range(from, Some(to))
        }
        Some((",", r)) => Cut::Len(from, r.parse().ok()?),
        _ => return None,
    })
}

fn cut(s: &str, c: Cut) -> String {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    // May be out of range on either side.
    let at = |p: Pos| match p {
        Pos::Start(n) => n as i64 - 1,
        Pos::End(n) => len as i64 - n as i64,
    };
    let (a, b) = match c {
        Cut::All => return s.into(),
        Cut::One(p) => (at(p), at(p) + 1),
        Cut::Range(p, None) => (at(p), len as i64),
        Cut::Range(p, Some(q)) => (at(p), at(q) + 1),
        // From the end, a name that is too short starts at its beginning.
        Cut::Len(p, n) => (at(p).max(0), at(p).max(0).saturating_add(n as i64)),
    };
    let clamp = |x: i64| x.clamp(0, len as i64) as usize;
    if a >= b { String::new() } else { chars[clamp(a)..clamp(b)].iter().collect() }
}

fn parse_counter(s: &str) -> Option<Part> {
    let (s, digits) = match s.split_once(':') {
        Some((a, d)) => (a, Some(d.parse::<usize>().ok().filter(|d| *d <= 50)?)),
        None => (s, None),
    };
    let word = s.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(s.len());
    let step = |r: &str| match r {
        "" => Some(None),
        r => r.strip_prefix('+').unwrap_or(r).parse::<i64>().ok().map(Some),
    };
    if word > 0 {
        let w = &s[..word];
        let upper = w.starts_with(|c: char| c.is_ascii_uppercase());
        let start = w.bytes().try_fold(0u64, |n, b| {
            n.checked_mul(26)?.checked_add((b.to_ascii_lowercase() - b'a') as u64)
        })?;
        return Some(Part::Letters { start, step: step(&s[word..])?, width: w.len(), upper });
    }
    let sign = s.starts_with('-') as usize;
    let end = s[sign..].find(|c: char| !c.is_ascii_digit()).map_or(s.len(), |i| i + sign);
    let start = if end == 0 { None } else { Some(s[..end].parse().ok()?) };
    Some(Part::Count { start, step: step(&s[end..])?, digits })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn item() -> Item {
        Item {
            stem: "Příliš_dlouhý název".into(),
            ext: "JPEG".into(),
            parent: "Photos".into(),
            grandparent: "home".into(),
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000)),
            data: Default::default(),
        }
    }
    fn at(mask: &str, i: usize) -> String {
        let c = Counter { start: 1, step: 1, digits: 1 };
        Mask::parse(mask).unwrap().apply(&item(), i, &c)
    }
    fn a(mask: &str) -> String {
        at(mask, 0)
    }

    #[test]
    fn ranges() {
        assert_eq!(a("[N]"), "Příliš_dlouhý název");
        assert_eq!(a("[N1]"), "P");
        assert_eq!(a("[N2-5]"), "říli");
        assert_eq!(a("[N2,5]"), "říliš");
        assert_eq!(a("[N2-]"), "říliš_dlouhý název");
        assert_eq!(a("[N-5,3]"), "náz");
        assert_eq!(a("[N-5-2]"), "náze");
        assert_eq!(a("[N-1]"), "v");
        assert_eq!(a("[N-99,3]"), "Pří");
        assert_eq!(a("[N50-60]"), "");
        assert_eq!(a("[N5-2]"), "");
        assert_eq!(a("[E1-2][P][G1]"), "JPPhotosh");
    }

    #[test]
    fn counters() {
        assert_eq!(at("x[C]", 4), "x5");
        assert_eq!(at("[C10+2:4]", 3), "0016");
        assert_eq!(at("[C:3]", 0), "001");
        assert_eq!(at("[C5]", 1), "6");
        assert_eq!(at("[C10-5]", 3), "-5");
        assert_eq!(at("[Caa]", 27), "bb");
        assert_eq!(at("[CA]", 26), "BA");
        assert_eq!(at("[Caz+1]", 1), "ba");
    }

    #[test]
    fn dates_case_and_brackets() {
        let y = a("[Y]-[M]-[D]");
        assert_eq!(y, a("[Y-M-D]"));
        assert_eq!(y, a("[d]"));
        assert!(y.starts_with("2020-09-1"));
        assert_eq!(a("[U][N1-6][L]ABC[n]Def"), "PŘÍLIŠabcDef");
        assert_eq!(a("[F]hello wORLD's end"), "Hello World's End");
        assert_eq!(a("[[]x[]]"), "[x]");
        assert_eq!(a("plain"), "plain");
        assert_eq!(a(""), "");
    }

    #[test]
    fn errors() {
        for m in ["[", "[X]", "[N0]", "[Nx]", "[N2-x]", "[C:x]", "[]", "[Ux]", "[C1+]"] {
            assert!(Mask::parse(m).is_err(), "{m}");
        }
    }

    proptest::proptest! {
        #[test]
        fn never_panics(m in "\\[[NEPGC][-+:,0-9a-c]{0,8}\\]", i in 0usize..1000) {
            if let Ok(m) = Mask::parse(&m) {
                m.apply(&item(), i, &Counter::default());
            }
        }
    }
}
