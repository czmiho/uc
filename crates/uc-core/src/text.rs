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
