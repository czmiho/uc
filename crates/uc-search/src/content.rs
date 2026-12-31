//! Content search. Every pattern becomes a byte regex; its literal prefilter
//! is SIMD accelerated, so plain text costs no more than `memmem`.

use crate::query::{TextMode, TextQuery};
use regex::bytes::{Regex, RegexBuilder};
use std::{io::Read, ops::Range};
use uc_core::{VfsResult, text::TextEncoding, viewer::parse_hex};
use unicode_normalization::UnicodeNormalization;

const CHUNK: usize = 1 << 20;
/// The longest match across lines that is certain to be found.
const OVERLAP: usize = 64 << 10;

pub struct ContentMatcher {
    kind: Kind,
}

enum Kind {
    /// One regex per encoding, applied to the raw bytes.
    Bytes { patterns: Vec<(TextEncoding, Regex)>, longest: usize, whole_words: bool },
    /// Applied to whole lines of text decoded to UTF-8. The encoding is for
    /// files that are neither UTF-8 nor UTF-16.
    Text(Regex, TextEncoding),
}

impl ContentMatcher {
    pub fn new(q: &TextQuery) -> Result<Self, String> {
        let kind = match q.mode {
            TextMode::Hex => {
                let b = parse_hex(&q.pattern).ok_or("invalid hexadecimal text")?;
                Kind::Bytes {
                    patterns: vec![(TextEncoding::Utf8, byte_regex(&escape(&b))?)],
                    longest: b.len(),
                    whole_words: false,
                }
            }
            TextMode::Regex => {
                let p = if q.whole_words {
                    format!(r"\b(?:{})\b", q.pattern)
                } else {
                    q.pattern.clone()
                };
                let legacy = |e: &&TextEncoding| {
                    matches!(
                        e,
                        TextEncoding::Windows1250
                            | TextEncoding::Iso8859_2
                            | TextEncoding::Windows1252
                    )
                };
                let legacy = q.encodings.iter().find(legacy);
                Kind::Text(
                    RegexBuilder::new(&p)
                        .case_insensitive(!q.case_sensitive)
                        .multi_line(true)
                        .crlf(true)
                        .build()
                        .map_err(|e| e.to_string())?,
                    legacy.copied().unwrap_or(TextEncoding::Windows1250),
                )
            }
            TextMode::Plain => {
                let (mut patterns, mut longest) = (Vec::new(), 0);
                for enc in &q.encodings {
                    let mut alternatives = Vec::new();
                    // Both Unicode forms: `č` may be stored as one or two
                    // code points.
                    for form in [q.pattern.nfc().collect::<String>(), q.pattern.nfd().collect()] {
                        if let Some((re, len)) = plain(*enc, &form, q.case_sensitive)
                            && !alternatives.contains(&re)
                        {
                            longest = longest.max(len);
                            alternatives.push(re);
                        }
                    }
                    if !alternatives.is_empty() {
                        patterns.push((*enc, byte_regex(&alternatives.join("|"))?));
                    }
                }
                if patterns.is_empty() {
                    return Err("the text cannot be written in the selected encodings".into());
                }
                Kind::Bytes { patterns, longest, whole_words: q.whole_words }
            }
        };
        Ok(Self { kind })
    }

    /// Byte offset of the first match. For a regex in a file that is not
    /// UTF-8 the offset is approximate (start of the chunk).
    pub fn find(
        &self,
        r: &mut dyn Read,
        check: &dyn Fn() -> VfsResult<()>,
    ) -> VfsResult<Option<u64>> {
        Ok(self.find_range(r, check)?.map(|r| r.start))
    }

    /// The whole match; of a regex only where it starts.
    pub fn find_range(
        &self,
        r: &mut dyn Read,
        check: &dyn Fn() -> VfsResult<()>,
    ) -> VfsResult<Option<Range<u64>>> {
        match &self.kind {
            Kind::Bytes { patterns, longest, whole_words } => {
                // Kept from the previous chunk: a match that crosses the
                // border plus one character of context on both sides.
                let keep = longest + 8;
                let mut buf = Vec::with_capacity(CHUNK + 2 * keep);
                let mut base = 0u64;
                loop {
                    check()?;
                    let got = (&mut *r).take(CHUNK as u64).read_to_end(&mut buf)?;
                    let end = got == 0;
                    let mut best: Option<Range<usize>> = None;
                    for (enc, re) in patterns {
                        let mut at = 0;
                        while let Some(m) = re.find_at(&buf, at) {
                            // Its right context has not arrived yet.
                            if !end && m.end() + 4 > buf.len() {
                                break;
                            }
                            // UTF-16 code units start at even offsets.
                            let aligned =
                                (base + m.start() as u64).is_multiple_of(enc.unit() as u64);
                            if aligned && (!whole_words || is_word(&buf, m.start(), m.end(), *enc))
                            {
                                let sooner = |b: &Range<usize>| b.start <= m.start();
                                best = best.filter(sooner).or(Some(m.range()));
                                break;
                            }
                            at = m.start() + 1;
                        }
                    }
                    if let Some(b) = best {
                        return Ok(Some(base + b.start as u64..base + b.end as u64));
                    }
                    if end {
                        return Ok(None);
                    }
                    // Even, so that UTF-16 alignment is preserved.
                    let cut = buf.len().saturating_sub(keep) & !1;
                    buf.drain(..cut);
                    base += cut as u64;
                }
            }
            Kind::Text(re, legacy) => Ok(find_text(re, *legacy, r, check)?.map(|at| at..at)),
        }
    }
}

fn find_text(
    re: &Regex,
    legacy: TextEncoding,
    r: &mut dyn Read,
    check: &dyn Fn() -> VfsResult<()>,
) -> VfsResult<Option<u64>> {
    let mut raw = Vec::new();
    (&mut *r).take(CHUNK as u64).read_to_end(&mut raw)?;
    let sample = |from: usize| &raw[from..raw.len().min(from + 8192)];
    let mut enc = TextEncoding::detect(sample(0));
    if enc == TextEncoding::Utf8
        && let Some(from) = raw.iter().position(|b| !b.is_ascii())
    {
        // A long English header says nothing about the rest.
        enc = TextEncoding::detect(sample(from));
    }
    let enc = match enc {
        TextEncoding::Windows1250 => legacy,
        e => e,
    };
    let newline: &[u8] = match enc {
        TextEncoding::Utf16Le => b"\n\0",
        TextEncoding::Utf16Be => b"\0\n",
        _ => b"\n",
    };
    // The first line starts after the byte order mark.
    let mark = enc.encode("\u{feff}").filter(|m| raw.starts_with(m)).map_or(0, |m| m.len());
    raw.drain(..mark);
    let mut base = mark as u64;
    // Bytes at the start that only tell what precedes the text, for `^`.
    let mut before = 0;
    loop {
        check()?;
        let mut more = Vec::new();
        (&mut *r).take(CHUNK as u64).read_to_end(&mut more)?;
        let end = more.is_empty();
        // Search whole lines only; the rest waits for the next chunk. A line
        // longer than 8 MB is cut.
        let cut = if end || raw.len() > 8 * CHUNK {
            raw.len()
        } else {
            raw.chunks_exact(newline.len())
                .rposition(|c| c == newline)
                .map_or(0, |i| (i + 1) * newline.len())
        };
        // Start of the match, and whether it reaches to the cut.
        let m = if enc == TextEncoding::Utf8 {
            let m = re.find_at(&raw[..cut], before.min(cut));
            m.map(|m| (m.start(), m.end() == cut))
        } else {
            let text = enc.decode(&raw[..cut]);
            let from = text.chars().next().filter(|_| before > 0).map_or(0, char::len_utf8);
            re.find_at(text.as_bytes(), from).map(|m| (0, m.end() == text.len()))
        };
        // `$` and `\z` hold at the cut, but maybe not in the file.
        let unsure = matches!(m, Some((_, true))) && !end;
        if let Some((m, _)) = m.filter(|_| !unsure) {
            return Ok(Some(base + m as u64));
        }
        if end {
            return Ok(None);
        }
        // The end is searched again with the next chunk, for expressions that
        // span several lines, or all from the unsure match on.
        let from = m.filter(|_| raw.len() <= 8 * CHUNK).map_or(cut, |m| m.0);
        let done = cut.saturating_sub(OVERLAP).min(from) / newline.len() * newline.len();
        if done > 0 {
            before = newline.len();
            raw.drain(..done - before);
            base += (done - before) as u64;
        }
        raw.append(&mut more);
    }
}

fn byte_regex(p: &str) -> Result<Regex, String> {
    RegexBuilder::new(p)
        .unicode(false)
        .dot_matches_new_line(true)
        .build()
        .map_err(|e| e.to_string())
}

fn escape(b: &[u8]) -> String {
    b.iter().map(|b| format!("\\x{b:02x}")).collect()
}

/// Regex source for `s` in `enc`, and the length of its longest match.
fn plain(enc: TextEncoding, s: &str, case_sensitive: bool) -> Option<(String, usize)> {
    let (mut re, mut len) = (String::new(), 0);
    for c in s.chars() {
        let mut variants = vec![enc.encode(&c.to_string())?];
        if !case_sensitive {
            for v in [c.to_lowercase().collect::<String>(), c.to_uppercase().collect()] {
                if let Some(b) = enc.encode(&v)
                    && !variants.contains(&b)
                {
                    variants.push(b);
                }
            }
        }
        len += variants.iter().map(Vec::len).max().unwrap_or(0);
        let v: Vec<_> = variants.iter().map(|b| escape(b)).collect();
        if v.len() == 1 {
            re += &v[0];
        } else {
            re += &format!("(?:{})", v.join("|"));
        }
    }
    Some((re, len))
}

fn is_word(buf: &[u8], start: usize, end: usize, enc: TextEncoding) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let (before, after) = match enc {
        TextEncoding::Utf8 => {
            let mut s = start.saturating_sub(4);
            // Step to the beginning of the previous character.
            for i in (s..start).rev() {
                s = i;
                if buf[i] & 0xc0 != 0x80 {
                    break;
                }
            }
            (
                String::from_utf8_lossy(&buf[s..start]).chars().last(),
                String::from_utf8_lossy(&buf[end..buf.len().min(end + 4)]).chars().next(),
            )
        }
        _ => {
            let u = enc.unit();
            (
                enc.decode(&buf[start.saturating_sub(u)..start]).chars().last(),
                enc.decode(&buf[end..buf.len().min(end + u)]).chars().next(),
            )
        }
    };
    !word(before) && !word(after)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(q: &TextQuery, data: &[u8]) -> Option<u64> {
        // Tiny reads, so that chunk handling is exercised.
        struct Slow<'a>(&'a [u8]);
        impl Read for Slow<'_> {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                let n = b.len().min(self.0.len()).min(100_003);
                b[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        ContentMatcher::new(q).unwrap().find(&mut Slow(data), &|| Ok(())).unwrap()
    }

    fn q(p: &str) -> TextQuery {
        TextQuery { pattern: p.into(), ..Default::default() }
    }

    #[test]
    fn the_first_line_after_a_byte_order_mark() {
        let query = TextQuery { mode: TextMode::Regex, ..q("^<\\?xml") };
        assert_eq!(find(&query, "\u{feff}<?xml".as_bytes()), Some(3));
        for e in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            assert!(find(&query, &e.encode("\u{feff}<?xml version").unwrap()).is_some());
        }
        assert_eq!(find(&query, b"a <?xml"), None);
    }

    #[test]
    fn plain_text_in_all_encodings() {
        for enc in TextEncoding::ALL {
            if enc == TextEncoding::Windows1252 {
                continue; // has no ť
            }
            let mut data = enc.encode("Zde je Žluťoučký kůň.").unwrap();
            let mut t = q("žluťoučký KŮŇ");
            t.encodings = TextEncoding::ALL.to_vec();
            let want = enc.encode("Zde je ").unwrap().len() as u64;
            assert_eq!(find(&t, &data), Some(want), "{enc:?}");
            t.case_sensitive = true;
            assert_eq!(find(&t, &data), None);
            data.clear();
            assert_eq!(find(&t, &data), None);
        }
    }

    #[test]
    fn both_unicode_forms() {
        let nfd: String = "příliš".nfd().collect();
        assert!(find(&q("PŘÍLIŠ"), nfd.as_bytes()).is_some());
        assert!(find(&q(&nfd), "příliš".as_bytes()).is_some());
    }

    #[test]
    fn whole_words() {
        let t = TextQuery { whole_words: true, ..q("kód") };
        assert_eq!(find(&t, "překódovat kód".as_bytes()), Some(13));
        assert_eq!(find(&t, "kódy žkód kód_".as_bytes()), None);
        assert_eq!(find(&t, "kód".as_bytes()), Some(0));
        let u16 = TextEncoding::Utf16Le.encode("kódy kód").unwrap();
        assert_eq!(find(&t, &u16), Some(10));
    }

    #[test]
    fn matches_across_chunk_borders() {
        for shift in 0..12 {
            let mut d = vec![b'.'; CHUNK - 6 + shift];
            d.extend(b"needle");
            assert_eq!(find(&q("NEEDLE"), &d), Some((CHUNK - 6 + shift) as u64));
            d.extend(b"\nend");
            let r = TextQuery { mode: TextMode::Regex, ..q("need.e$") };
            assert_eq!(find(&r, &d), Some((CHUNK - 6 + shift) as u64));
            let w = TextQuery { whole_words: true, ..q("needle") };
            assert_eq!(find(&w, &d), Some((CHUNK - 6 + shift) as u64));
            d.truncate(CHUNK + shift);
            d.push(b'x');
            assert_eq!(find(&w, &d), None, "{shift}");
        }
    }

    #[test]
    fn ends_of_chunks_are_no_ends_of_text() {
        let r = |p: &str| TextQuery { mode: TextMode::Regex, ..q(p) };
        for enc in [TextEncoding::Utf8, TextEncoding::Utf16Le, TextEncoding::Windows1250] {
            let mut d = enc.encode(&"čtyři slova na řádku\n".repeat(250_000)).unwrap();
            for p in [r"^$", r"\n\z", r"^\s*$"] {
                assert_eq!(find(&r(p), &d[..d.len() - enc.unit()]), None, "{enc:?} {p}");
            }
            d.extend(enc.encode("\n\nkonec").unwrap());
            for p in [r"^$", r"konec\z", r"řádku\n\n\nkonec"] {
                assert!(find(&r(p), &d).is_some(), "{enc:?} {p}");
            }
        }
    }

    #[test]
    fn regex_and_hex() {
        let r = |p: &str| TextQuery { mode: TextMode::Regex, ..q(p) };
        assert_eq!(find(&r(r"^b\w+$"), b"a\r\nbcd\r\nx"), Some(3));
        assert!(find(&r("čau"), &TextEncoding::Utf16Be.encode("a\nČau\n").unwrap()).is_some());
        assert!(ContentMatcher::new(&r("(")).is_err());
        let h = |p: &str| TextQuery { mode: TextMode::Hex, ..q(p) };
        assert_eq!(find(&h("00 FF 0a"), b"x\x00\xff\x0a"), Some(1));
        assert!(ContentMatcher::new(&h("0")).is_err());
    }

    proptest::proptest! {
        #[test]
        fn agrees_with_naive_search(hay in "[ab\u{e1}]{0,40}", needle in "[ab\u{e1}]{1,3}") {
            let t = TextQuery { case_sensitive: true, encodings: vec![TextEncoding::Utf8], ..q(&needle) };
            proptest::prop_assert_eq!(find(&t, hay.as_bytes()), hay.find(&needle).map(|i| i as u64));
        }
    }
}
