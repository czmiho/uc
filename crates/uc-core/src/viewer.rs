//! Lister model: reads only the visible window, so file size does not matter.

use crate::{ReadSeek, VfsResult, text::TextEncoding, text::looks_binary};
use std::{
    io::{Read, SeekFrom},
    ops::Range,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Text,
    Hex,
}

pub const HEX_WIDTH: u64 = 16;
/// Longer lines are broken so that a 1 GB single-line file stays scrollable.
const MAX_LINE: usize = 4096;
const CHUNK: usize = 64 * 1024;
const MAX_MADE_UP: u64 = 16 << 20;

pub struct Viewer {
    src: Box<dyn ReadSeek>,
    pub size: u64,
    pub mode: ViewMode,
    pub encoding: TextEncoding,
    /// Byte offset of the first visible line.
    pub offset: u64,
    /// Columns after which lines of text are wrapped.
    width: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewLine {
    pub offset: u64,
    pub text: String,
    /// As it is in the file, without the end of the line.
    pub bytes: Vec<u8>,
}

impl ViewLine {
    /// Where these bytes of the line are in `text`, as far as they are in it.
    pub fn text_range(&self, encoding: TextEncoding, r: Range<usize>) -> Range<usize> {
        let at = |i: usize| shown(encoding, &self.bytes[..i.min(self.bytes.len())]).len();
        // The usual case, asked for many times.
        if encoding.unit() == 1 && self.bytes.is_ascii() && self.text.len() == self.bytes.len() {
            return r.start.min(self.text.len())..r.end.min(self.text.len());
        }
        at(r.start)..at(r.end)
    }
}

/// Text of a line, without what would only disturb.
fn shown(encoding: TextEncoding, bytes: &[u8]) -> String {
    encoding
        .decode(bytes)
        .trim_start_matches('\u{feff}')
        .chars()
        .map(|c| if c.is_control() && c != '\t' { '·' } else { c })
        .collect()
}

impl Viewer {
    pub fn new(mut src: Box<dyn ReadSeek>) -> VfsResult<Self> {
        // Some files in `/proc` do not even know where they end.
        let mut size = src.seek(SeekFrom::End(0)).unwrap_or(0);
        if size == 0 {
            // Files that the system makes up, as in `/proc`, have no size.
            let mut all = Vec::new();
            src.rewind()?;
            (&mut src).take(MAX_MADE_UP).read_to_end(&mut all)?;
            if !all.is_empty() {
                size = all.len() as u64;
                src = Box::new(std::io::Cursor::new(all));
            }
        }
        let (mode, encoding) = (ViewMode::Text, TextEncoding::Utf8);
        let mut v = Self { src, size, mode, encoding, offset: 0, width: None };
        let sample = v.read_at(0, 8192)?;
        v.encoding = TextEncoding::detect(&sample);
        if looks_binary(&sample) {
            v.mode = ViewMode::Hex;
        }
        Ok(v)
    }

    pub fn read_at(&mut self, offset: u64, len: usize) -> VfsResult<Vec<u8>> {
        self.src.seek(SeekFrom::Start(offset))?;
        let mut buf = Vec::with_capacity(len);
        (&mut self.src).take(len as u64).read_to_end(&mut buf)?;
        Ok(buf)
    }

    /// Somebody may be writing into the file.
    fn measure(&mut self) -> VfsResult<()> {
        self.size = self.src.seek(SeekFrom::End(0))?;
        self.offset = self.offset.min(self.size);
        Ok(())
    }

    /// Each line of [`Self::lines`] has at most so many columns then, so one is
    /// one row on the screen.
    pub fn wrap(&mut self, columns: Option<usize>) -> VfsResult<()> {
        let was = std::mem::replace(&mut self.width, columns.map(|n| n.max(1)));
        if was.is_some() && self.width.is_none() && self.mode == ViewMode::Text && self.offset > 0 {
            // It may be in the middle of a line.
            self.seek_line_containing(self.offset)?;
        }
        Ok(())
    }

    /// Lines from the current offset.
    pub fn lines(&mut self, count: usize) -> VfsResult<Vec<ViewLine>> {
        match self.mode {
            ViewMode::Hex => {
                let start = self.offset / HEX_WIDTH * HEX_WIDTH;
                let data = self.read_at(start, count * HEX_WIDTH as usize)?;
                Ok(data
                    .chunks(HEX_WIDTH as usize)
                    .enumerate()
                    .map(|(i, c)| {
                        let offset = start + i as u64 * HEX_WIDTH;
                        ViewLine { offset, text: hex_line(offset, c), bytes: c.to_vec() }
                    })
                    .collect())
            }
            ViewMode::Text => {
                let mut out = Vec::with_capacity(count);
                let mut buf = self.read_at(self.offset, CHUNK)?;
                let (mut base, mut pos) = (self.offset, 0);
                while out.len() < count {
                    if buf.len() - pos < MAX_LINE + 4 && base + (buf.len() as u64) < self.size {
                        base += pos as u64;
                        buf = self.read_at(base, CHUNK)?;
                        pos = 0;
                    }
                    if pos >= buf.len() {
                        break;
                    }
                    let (len, eol) = self.line_len(&buf[pos..]);
                    let bytes = buf[pos..pos + len].to_vec();
                    out.push(ViewLine {
                        offset: base + pos as u64,
                        text: shown(self.encoding, &bytes),
                        bytes,
                    });
                    pos += len + eol;
                }
                Ok(out)
            }
        }
    }

    /// Whether this ASCII character is at `i`.
    fn is(&self, b: &[u8], i: usize, c: u8) -> bool {
        match self.encoding {
            TextEncoding::Utf16Le => b.get(i) == Some(&c) && b.get(i + 1) == Some(&0),
            TextEncoding::Utf16Be => b.get(i) == Some(&0) && b.get(i + 1) == Some(&c),
            _ => b.get(i) == Some(&c),
        }
    }

    /// Length of the first line and of its terminator, in bytes.
    fn line_len(&self, b: &[u8]) -> (usize, usize) {
        let unit = self.encoding.unit();
        let is = |i: usize, c: u8| self.is(b, i, c);
        let (mut i, mut used, mut blank) = (0, 0, None);
        while i < b.len() && i < MAX_LINE {
            if is(i, b'\n') {
                return (i, unit);
            }
            if is(i, b'\r') && is(i + unit, b'\n') {
                return (i, 2 * unit);
            }
            let Some(width) = self.width else {
                i += unit;
                continue;
            };
            let (len, columns) = self.char_at(&b[i..]);
            if used + columns > width && i > 0 {
                // Between words, if there are any.
                return (blank.unwrap_or(i), 0);
            }
            (i, used) = (i + len, used + columns);
            if is(i - len, b' ') || is(i - len, b'\t') {
                blank = Some(i);
            }
        }
        let mut i = i.min(b.len());
        if self.encoding == TextEncoding::Utf8 && i < b.len() {
            // Do not cut a character in half.
            while i > 1 && b[i] & 0xc0 == 0x80 {
                i -= 1;
            }
        }
        (i.max(1), 0)
    }

    /// Bytes and columns of the first character.
    fn char_at(&self, b: &[u8]) -> (usize, usize) {
        let len = match (self.encoding, b[0]) {
            (TextEncoding::Utf8, 0xc0..=0xdf) => 2,
            (TextEncoding::Utf8, 0xe0..=0xef) => 3,
            (TextEncoding::Utf8, 0xf0..) => 4,
            (TextEncoding::Utf16Le, _) if matches!(b.get(1), Some(0xd8..=0xdb)) => 4,
            (TextEncoding::Utf16Be, 0xd8..=0xdb) => 4,
            (e, _) => e.unit(),
        };
        let len = len.min(b.len());
        let c = match self.encoding.unit() {
            2 => self.encoding.decode(&b[..len]).chars().next(),
            _ if len == 1 => Some(if b[0] == b'\t' { '\t' } else { ' ' }),
            _ => match std::str::from_utf8(&b[..len]) {
                Ok(s) => s.chars().next(),
                // Shown as one sign, and what follows may be fine.
                Err(_) => return (1, 1),
            },
        };
        (len, c.map_or(1, columns))
    }

    pub fn scroll(&mut self, delta: i64) -> VfsResult<()> {
        if delta > 0 {
            self.measure()?;
        }
        if self.mode == ViewMode::Hex {
            let d = delta.saturating_mul(HEX_WIDTH as i64);
            let max = self.size.saturating_sub(1) / HEX_WIDTH * HEX_WIDTH;
            self.offset = self.offset.saturating_add_signed(d).min(max);
            return Ok(());
        }
        if delta >= 0 {
            let l = self.lines(delta as usize + 1)?;
            if let Some(last) = l.last() {
                self.offset = last.offset;
            }
            return Ok(());
        }
        for _ in 0..delta.unsigned_abs() {
            if self.offset == 0 {
                break;
            }
            self.offset = self.previous_line(self.offset)?;
        }
        Ok(())
    }

    /// Start of the line that ends at `offset`. Long lines are split in the same
    /// places as on the way down.
    fn previous_line(&mut self, offset: u64) -> VfsResult<u64> {
        let unit = self.encoding.unit();
        for window in [MAX_LINE + 2 * unit, CHUNK] {
            let start = offset.saturating_sub(window as u64);
            // Where a line is wrapped depends on the word that comes after.
            let more = if self.width.is_some() { MAX_LINE } else { 0 };
            let b = self.read_at(start, (offset - start) as usize + more)?;
            let here = b.len().min((offset - start) as usize);
            // Without the end of the line itself.
            let ends = (0..here.saturating_sub(unit)).step_by(unit).rev();
            let begin = ends.into_iter().find(|i| self.is(&b, *i, b'\n')).map(|i| i + unit);
            let Some(mut pos) = begin.or((start == 0).then_some(0)) else { continue };
            let mut line = pos;
            while pos < here {
                line = pos;
                let (len, eol) = self.line_len(&b[pos..]);
                pos += len + eol;
            }
            return Ok(start + line as u64);
        }
        // The line may go on for gigabytes.
        let start = offset - self.width.map_or(MAX_LINE, |w| (w * unit).min(MAX_LINE)) as u64;
        let b = self.read_at(start, 3)?;
        let inside = |c: &&u8| self.encoding == TextEncoding::Utf8 && **c & 0xc0 == 0x80;
        Ok(start + b.iter().take_while(inside).count() as u64)
    }

    /// Jump to a position given as a fraction of the file.
    pub fn seek_fraction(&mut self, f: f64) -> VfsResult<()> {
        let target = (self.size as f64 * f.clamp(0.0, 1.0)) as u64;
        self.seek_line_containing(target.min(self.size.saturating_sub(1)))
    }

    pub fn seek_end(&mut self, page: usize) -> VfsResult<()> {
        self.measure()?;
        self.offset = self.size;
        self.scroll(-(page as i64))
    }

    pub fn seek_line_containing(&mut self, target: u64) -> VfsResult<()> {
        let unit = self.encoding.unit() as u64;
        self.offset = match self.mode {
            ViewMode::Hex => target / HEX_WIDTH * HEX_WIDTH,
            ViewMode::Text if target < unit => 0,
            ViewMode::Text => self.previous_line((target / unit + 1) * unit)?,
        };
        Ok(())
    }

    /// To the line with this place, so that what is there can be seen whole also
    /// in a line that had to be broken.
    pub fn seek_range(&mut self, r: Range<u64>) -> VfsResult<()> {
        self.seek_line_containing(r.start)?;
        if self.mode == ViewMode::Hex || self.width.is_some() {
            return Ok(());
        }
        let unit = self.encoding.unit() as u64;
        let end = self.lines(1)?.first().map_or(r.end, |l| l.offset + l.bytes.len() as u64);
        if end < r.end && end - self.offset > MAX_LINE as u64 - 4 {
            let start = r.start.saturating_sub(MAX_LINE as u64 / 2).max(self.offset) / unit * unit;
            let b = self.read_at(start, 3)?;
            let inside = |c: &&u8| self.encoding == TextEncoding::Utf8 && **c & 0xc0 == 0x80;
            self.offset = start + b.iter().take_while(inside).count() as u64;
        }
        Ok(())
    }

    /// Show this place under so many other lines. Returns the column where it ends.
    pub fn show_range(&mut self, r: Range<u64>, above: usize) -> VfsResult<usize> {
        self.seek_range(r.clone())?;
        let there = self.offset;
        self.scroll(-(above as i64))?;
        if self.mode == ViewMode::Hex {
            return Ok(0);
        }
        // Coming from above, a long line may be broken at other places.
        let mut line = self.line_of(r.start, above + 3)?;
        let cut = |l: &ViewLine| {
            l.bytes.len() > MAX_LINE - 4 && l.offset + (l.bytes.len() as u64) < r.end
        };
        if self.width.is_none() && line.as_ref().is_none_or(cut) {
            self.offset = there;
            line = self.line_of(r.start, 1)?;
        }
        let Some(l) = line else { return Ok(0) };
        let part = |n: u64| n.saturating_sub(l.offset) as usize;
        let end = l.text_range(self.encoding, part(r.start)..part(r.end)).end;
        // Half a character may have been looked for.
        Ok(l.text.get(..end).unwrap_or(&l.text).chars().map(columns).sum())
    }

    /// The one with this place among the next lines.
    fn line_of(&mut self, at: u64, count: usize) -> VfsResult<Option<ViewLine>> {
        Ok(self.lines(count)?.into_iter().rfind(|l| l.offset <= at))
    }

    /// All from this place on, for searching.
    pub fn read_from(&mut self, offset: u64) -> VfsResult<&mut dyn Read> {
        self.src.seek(SeekFrom::Start(offset))?;
        Ok(&mut self.src)
    }
}

/// Columns that a character takes in a font of a fixed width.
pub fn columns(c: char) -> usize {
    match c as u32 {
        9 => 8,
        0x1100..=0x115f | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff => 2,
        0xfe30..=0xfe6f | 0xff00..=0xff60 | 0x1f300..=0x1faff | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

pub fn hex_line(offset: u64, data: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = format!("{offset:010X}  ");
    for i in 0..HEX_WIDTH as usize {
        match data.get(i) {
            Some(b) => write!(s, "{b:02X} ").unwrap(),
            None => s.push_str("   "),
        }
        if i == 7 {
            s.push(' ');
        }
    }
    s.push(' ');
    s.extend(data.iter().map(|b| if (32..127).contains(b) { *b as char } else { '.' }));
    s
}

/// `"DE AD be ef"` or `"deadbeef"`.
pub fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let d: Vec<u8> = s
        .replace("0x", "")
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    (!d.is_empty() && d.len() % 2 == 0).then(|| d.chunks(2).map(|c| c[0] << 4 | c[1]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    #[cfg(unix)]
    fn files_that_grow_or_tell_no_size() {
        use std::io::Write;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("log");
        std::fs::write(&p, "one\n").unwrap();
        let mut v = Viewer::new(Box::new(std::fs::File::open(&p).unwrap())).unwrap();
        let mut f = std::fs::File::options().append(true).open(&p).unwrap();
        f.write_all(b"two\nthree\n").unwrap();
        v.seek_end(1).unwrap();
        assert_eq!(v.lines(5).unwrap()[0].text, "three");
        let mut rest = String::new();
        v.read_from(4).unwrap().read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "two\nthree\n");
        f.set_len(4).unwrap();
        v.scroll(1).unwrap();
        assert!(v.size == 4 && v.offset <= 4);

        if let Ok(f) = std::fs::File::open("/proc/self/status") {
            let mut v = Viewer::new(Box::new(f)).unwrap();
            assert!(v.size > 100);
            v.seek_end(1).unwrap();
            assert!(v.offset > 0 && !v.lines(1).unwrap().is_empty());
        }
    }

    fn v(b: &[u8]) -> Viewer {
        Viewer::new(Box::new(Cursor::new(b.to_vec()))).unwrap()
    }

    /// Bytes in the file are not places in the text on the screen.
    #[test]
    fn places_in_the_text_of_a_line() {
        let place = |v: &mut Viewer, needle: &str| {
            v.mode = ViewMode::Text;
            let n = v.encoding.encode(needle).unwrap();
            let all = v.read_at(0, 100).unwrap();
            let at = all.windows(n.len()).position(|w| w == n).unwrap();
            let l = &v.lines(1).unwrap()[0];
            let r = l.text_range(v.encoding, at..at + n.len());
            l.text[r].to_string()
        };
        assert_eq!(place(&mut v("plain word".as_bytes()), "word"), "word");
        assert_eq!(place(&mut v("\u{feff}žluť\u{1} word".as_bytes()), "word"), "word");
        assert_eq!(place(&mut v("\u{feff}žluť\u{1} word".as_bytes()), "žl"), "žl");
        let wide: Vec<u8> = "\u{feff}žluť word".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(place(&mut v(&wide), "word"), "word");
        let mut old = v(b"\x9elu\x9d word");
        old.encoding = TextEncoding::Windows1250;
        assert_eq!(place(&mut old, "word"), "word");
    }

    /// A place may begin in one line and end in another one, or be the end itself.
    #[test]
    fn places_beyond_the_line() {
        let mut long = v(&[b"a ".repeat(100_000), b"needle b".to_vec()].concat());
        long.mode = ViewMode::Text;
        long.seek_range(200_000..200_006).unwrap();
        let l = &long.lines(1).unwrap()[0];
        let at = (200_000 - l.offset) as usize;
        assert_eq!(&l.text[l.text_range(long.encoding, at..at + 6)], "needle");
        // Wherever the line is broken, the column belongs to what is shown.
        for at in [100, 4094, 60_000, 77_822, 80_000, 105_000, 150_000] {
            let mut all = vec![b'x'; 200_000];
            all[at..at + 6].copy_from_slice(b"needle");
            let mut v = v(&all);
            v.mode = ViewMode::Text;
            let column = v.show_range(at as u64..at as u64 + 6, 11).unwrap();
            let lines = v.lines(16).unwrap();
            assert!(lines.iter().any(|l| l.text[..column.min(l.text.len())].ends_with("needle")));
        }
        for text in ["one\ntwo", "žlu\ntwo"] {
            let mut v = v(text.as_bytes());
            v.mode = ViewMode::Text;
            let l = &v.lines(1).unwrap()[0];
            let n = l.bytes.len();
            assert_eq!(l.text_range(v.encoding, n..n + 1), l.text.len()..l.text.len());
            assert_eq!(l.text_range(v.encoding, 0..n + 4), 0..l.text.len());
        }
    }

    #[test]
    fn text_scrolling() {
        let mut v = v("jedna\r\ndvě\n\nčtyři".as_bytes());
        let t: Vec<_> = v.lines(10).unwrap().into_iter().map(|l| l.text).collect();
        assert_eq!(t, ["jedna", "dvě", "", "čtyři"]);
        v.scroll(2).unwrap();
        assert_eq!(v.lines(1).unwrap()[0].text, "");
        v.scroll(-1).unwrap();
        assert_eq!(v.lines(1).unwrap()[0].text, "dvě");
        v.scroll(-9).unwrap();
        assert_eq!(v.offset, 0);
        v.seek_end(1).unwrap();
        assert_eq!(v.lines(5).unwrap()[0].text, "čtyři");
    }

    #[test]
    fn huge_line_and_many_lines() {
        let mut big = v(&vec![b'x'; 200_000]);
        assert_eq!(big.lines(3).unwrap()[2].offset, 2 * MAX_LINE as u64);
        let text: String = (0..50_000).map(|i| format!("line {i}\n")).collect();
        let mut many = v(text.as_bytes());
        assert_eq!(many.lines(50_000).unwrap()[49_999].text, "line 49999");
        many.seek_fraction(0.5).unwrap();
        assert!(many.lines(1).unwrap()[0].text.starts_with("line "));
    }

    /// Up and down through a line without an end, always whole characters.
    #[test]
    fn pages_of_a_long_line() {
        for (unit, pages) in [("x", 40), ("ž", 40), ("€", 40), ("ab€", 7)] {
            for start in ["", "first\n", "first\r\n"] {
                let text = format!("{start}{}", unit.repeat(pages * MAX_LINE / unit.len()));
                let mut v = v(text.as_bytes());
                v.encoding = TextEncoding::Utf8;
                v.mode = ViewMode::Text;
                v.offset = v.size;
                let mut back = 0;
                while v.offset > start.len() as u64 {
                    let before = v.offset;
                    v.scroll(-1).unwrap();
                    assert!(text.is_char_boundary(v.offset as usize), "{unit} {}", v.offset);
                    let step = before - v.offset;
                    assert!(step > 0 && step <= MAX_LINE as u64 + 4, "{unit} {step}");
                    back += 1;
                }
                assert_eq!(v.offset, start.len() as u64);
                assert!(back <= pages + 2, "{unit}: {back} steps");
            }
        }
        let wide = "ab".repeat(3 * MAX_LINE);
        let mut v = v(&TextEncoding::Utf16Le.encode(&wide).unwrap());
        (v.encoding, v.mode, v.offset) = (TextEncoding::Utf16Le, ViewMode::Text, v.size);
        while v.offset > 0 {
            v.scroll(-1).unwrap();
            assert!(v.offset % 2 == 0 && v.lines(1).unwrap()[0].text.starts_with("ab"));
        }
    }

    #[test]
    fn utf16_and_hex() {
        let mut b = vec![0xff, 0xfe];
        b.extend(TextEncoding::Utf16Le.encode("ahoj\nsvěte").unwrap());
        let mut w = v(&b);
        assert_eq!(w.lines(2).unwrap()[1].text, "světe");
        let mut h = v(b"\0\x01AB");
        assert_eq!(h.mode, ViewMode::Hex);
        assert!(h.lines(1).unwrap()[0].text.ends_with("..AB"));
        assert_eq!(parse_hex("DE ad"), Some(vec![0xde, 0xad]));
        assert_eq!(parse_hex("abc"), None);
    }

    /// One line of the viewer is one row on the screen, there and back.
    #[test]
    fn wrapped_paragraphs() {
        let words = "Příliš žluťoučký kůň úpěl ďábelské ódy. ".repeat(30);
        let text =
            format!("{words}\n\n{}\r\nčíst 漢字漢字漢字漢字漢字漢字 konec\n", "x".repeat(200));
        for encoding in [TextEncoding::Utf8, TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let mut v = v(&encoding.encode(&text).unwrap());
            (v.encoding, v.mode) = (encoding, ViewMode::Text);
            v.wrap(Some(24)).unwrap();
            let all = v.lines(1000).unwrap();
            assert!(all.iter().all(|l| l.text.chars().map(columns).sum::<usize>() <= 24));
            let shown: String = all.iter().map(|l| &*l.text).collect();
            assert_eq!(shown, text.replace(['\r', '\n'], ""));
            // Between words where there are some.
            assert_eq!(all[0].text, "Příliš žluťoučký kůň ");
            for l in &all[1..] {
                v.scroll(1).unwrap();
                assert_eq!(v.offset, l.offset);
            }
            for l in all.iter().rev().skip(1) {
                v.scroll(-1).unwrap();
                assert_eq!(v.offset, l.offset);
            }
            v.seek_end(3).unwrap();
            assert_eq!(v.lines(9).unwrap(), all[all.len() - 3..]);
            // To the row with that place, and to the whole line.
            v.seek_line_containing(all[5].offset + 2).unwrap();
            assert_eq!(v.offset, all[5].offset);
            v.wrap(None).unwrap();
            assert_eq!(v.offset, 0);
        }
        // Up through a line without an end.
        let long = "word ".repeat(40_000);
        let mut v = v(long.as_bytes());
        v.wrap(Some(50)).unwrap();
        v.seek_end(3).unwrap();
        assert!(v.size - v.offset <= 150 && v.offset < v.size);
    }

    #[test]
    fn empty_file() {
        let mut e = v(b"");
        assert!(e.lines(5).unwrap().is_empty());
        e.scroll(3).unwrap();
        e.scroll(-3).unwrap();
        e.seek_fraction(1.0).unwrap();
        e.seek_end(4).unwrap();
    }
}
