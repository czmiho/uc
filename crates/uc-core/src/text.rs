//! Unicode helpers shared by sorting, filtering, search and renaming.

use encoding_rs::Encoding;
use std::borrow::Cow;
use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};

/// Composed form, so that names from macOS (often NFD) and Linux compare equal.
pub fn nfc(s: &str) -> Cow<'_, str> {
    if s.is_ascii() || is_nfc_quick(s.chars()) == IsNormalized::Yes {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.nfc().collect())
    }
}

/// Key for case-insensitive, normalization-insensitive comparison.
pub fn fold(s: &str) -> String {
    nfc(s).to_lowercase()
}

/// Text encodings offered by search and the viewer.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1250,
    Iso8859_2,
    Windows1252,
}

impl TextEncoding {
    pub const ALL: [Self; 6] = [
        Self::Utf8,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::Windows1250,
        Self::Iso8859_2,
        Self::Windows1252,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Windows1250 => "Windows-1250",
            Self::Iso8859_2 => "ISO-8859-2",
            Self::Windows1252 => "Windows-1252",
        }
    }

    fn codec(self) -> &'static Encoding {
        match self {
            Self::Utf8 => encoding_rs::UTF_8,
            Self::Utf16Le => encoding_rs::UTF_16LE,
            Self::Utf16Be => encoding_rs::UTF_16BE,
            Self::Windows1250 => encoding_rs::WINDOWS_1250,
            Self::Iso8859_2 => encoding_rs::ISO_8859_2,
            Self::Windows1252 => encoding_rs::WINDOWS_1252,
        }
    }

    /// Bytes per code unit.
    pub fn unit(self) -> usize {
        if matches!(self, Self::Utf16Le | Self::Utf16Be) { 2 } else { 1 }
    }

    pub fn decode(self, bytes: &[u8]) -> String {
        self.codec().decode_without_bom_handling(bytes).0.into_owned()
    }

    /// `None` when the text cannot be represented in this encoding.
    pub fn encode(self, s: &str) -> Option<Vec<u8>> {
        match self {
            Self::Utf16Le => Some(s.encode_utf16().flat_map(u16::to_le_bytes).collect()),
            Self::Utf16Be => Some(s.encode_utf16().flat_map(u16::to_be_bytes).collect()),
            _ => {
                let (b, _, bad) = self.codec().encode(s);
                (!bad).then(|| b.into_owned())
            }
        }
    }

    /// Guess from a BOM, then from UTF-8 validity and the density of zeros.
    pub fn detect(sample: &[u8]) -> Self {
        match sample {
            [0xff, 0xfe, ..] => return Self::Utf16Le,
            [0xfe, 0xff, ..] => return Self::Utf16Be,
            _ => {}
        }
        if sample.len() >= 4 {
            let zeros =
                |odd: usize| sample.iter().skip(odd).step_by(2).filter(|b| **b == 0).count();
            let (even, odd, half) = (zeros(0), zeros(1), sample.len() / 2);
            if odd * 10 > half * 6 && even * 10 < half {
                return Self::Utf16Le;
            }
            if even * 10 > half * 6 && odd * 10 < half {
                return Self::Utf16Be;
            }
        }
        match std::str::from_utf8(sample) {
            Ok(_) => Self::Utf8,
            // A character cut off by the end of the sample is fine.
            Err(e) if e.error_len().is_none() => Self::Utf8,
            Err(_) => Self::Windows1250,
        }
    }
}

/// A text file that is changed by lines. What is not touched stays as it was,
/// to the last byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    encoding: TextEncoding,
    bom: bool,
    /// With their ends.
    lines: Vec<String>,
}

impl TextFile {
    /// `None` when some bytes mean nothing in the encoding and would be lost.
    pub fn new(bytes: &[u8], encoding: TextEncoding) -> Option<Self> {
        let text = encoding.decode(bytes);
        if encoding.encode(&text).as_deref() != Some(bytes) {
            return None;
        }
        let (bom, text) = match text.strip_prefix('\u{feff}') {
            Some(t) => (true, t),
            None => (false, &*text),
        };
        Some(Self {
            encoding,
            bom,
            lines: text.split_inclusive('\n').map(str::to_string).collect(),
        })
    }

    /// Without the byte order mark.
    pub fn text(&self) -> String {
        self.lines.concat()
    }

    pub fn lines(&self, range: std::ops::Range<usize>) -> &[String] {
        &self.lines[range]
    }

    /// The new lines get the line ends usual in this file.
    pub fn replace(&mut self, range: std::ops::Range<usize>, new: &[String]) {
        let end = |l: &str| match l {
            l if l.ends_with("\r\n") => "\r\n",
            l if l.ends_with('\n') => "\n",
            _ => "",
        };
        let usual = self.lines.first().or(new.first()).map_or("", |l| end(l));
        let usual = if usual.is_empty() { "\n" } else { usual };
        let new = new.iter().map(|l| match end(l) {
            "" => l.clone(),
            e => format!("{}{usual}", &l[..l.len() - e.len()]),
        });
        let new: Vec<_> = new.collect();
        let after = range.start + new.len();
        self.lines.splice(range.clone(), new);
        // Only the last line may be without an end.
        let last = self.lines.len().saturating_sub(1);
        for i in [range.start.wrapping_sub(1), after.wrapping_sub(1)] {
            if i < last && end(&self.lines[i]).is_empty() {
                self.lines[i] += usual;
            }
        }
    }

    /// `None` when the encoding has no such characters.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        let bom = if self.bom { "\u{feff}" } else { "" };
        self.encoding.encode(&format!("{bom}{}", self.text()))
    }

    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }
}

/// Heuristic for "show as text or as hex".
pub fn looks_binary(sample: &[u8]) -> bool {
    if TextEncoding::detect(sample).unit() == 2 {
        return false;
    }
    let bad = sample.iter().filter(|b| matches!(b, 0..=8 | 14..=26 | 28..=31)).count();
    sample.contains(&0) || bad * 50 > sample.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_carried_over() {
        let new = |s: &str| TextFile::new(s.as_bytes(), TextEncoding::Utf8).unwrap();
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut t = new("\u{feff}a\r\nb\nc");
        assert_eq!(t.bytes().unwrap(), "\u{feff}a\r\nb\nc".as_bytes());
        assert_eq!(t.text(), "a\r\nb\nc");
        t.replace(1..2, &lines(&["x\n", "y"]));
        assert_eq!(t.text(), "a\r\nx\r\ny\r\nc");
        // Behind the last line, which had no end, and there is one now.
        t.replace(4..4, &lines(&["d\n"]));
        assert_eq!(t.text(), "a\r\nx\r\ny\r\nc\r\nd\r\n");
        t.replace(3..5, &lines(&["z"]));
        assert_eq!(t.text(), "a\r\nx\r\ny\r\nz");
        t.replace(0..4, &[]);
        assert_eq!(t.text(), "");
        t.replace(0..0, &lines(&["one\r\n", "two"]));
        assert_eq!(t.text(), "one\r\ntwo");

        assert!(TextFile::new(b"a\xff", TextEncoding::Utf8).is_none());
        let mut t = TextFile::new(b"\x9e\n", TextEncoding::Windows1250).unwrap();
        assert_eq!(t.text(), "ž\n");
        t.replace(0..0, &lines(&["ř\n"]));
        assert_eq!(t.bytes().unwrap(), b"\xf8\n\x9e\n");
        t.replace(0..0, &lines(&["中\n"]));
        assert!(t.bytes().is_none());
    }

    #[test]
    fn nfd_equals_nfc() {
        assert_eq!(fold("Pr\u{030c}i\u{0301}lis\u{030c}"), fold("příliš"));
    }

    #[test]
    fn detects_encodings() {
        assert_eq!(TextEncoding::detect("žluťoučký".as_bytes()), TextEncoding::Utf8);
        assert_eq!(TextEncoding::detect(&"žluťoučký".as_bytes()[..1]), TextEncoding::Utf8);
        let cp = TextEncoding::Windows1250.encode("žluťoučký").unwrap();
        assert_eq!(TextEncoding::detect(&cp), TextEncoding::Windows1250);
        assert_eq!(TextEncoding::Windows1250.decode(&cp), "žluťoučký");
        for e in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let b = e.encode("hello world").unwrap();
            assert_eq!(TextEncoding::detect(&b), e);
            assert!(!looks_binary(&b));
        }
        assert!(looks_binary(b"\x7fELF\0\0\0\x01\x02\x03"));
    }
}
