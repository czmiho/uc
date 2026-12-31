//! Compare by content: text side by side, and binary.

use crate::JobCtx;
use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};
use std::{
    io::Read,
    ops::Range,
    time::{Duration, Instant},
};
use uc_core::{Vfs, VfsPath, VfsResult};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextOptions {
    /// Runs of blanks count as one, blanks at the ends as none.
    pub ignore_whitespace: bool,
    pub ignore_case: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Same,
    Changed,
    /// Only on the left.
    Removed,
    /// Only on the right.
    Added,
}

/// One line of the side by side view, as indexes into the lines of each file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    pub left: Option<usize>,
    pub right: Option<usize>,
}

pub struct TextDiff {
    pub left: Vec<String>,
    pub right: Vec<String>,
    pub rows: Vec<Row>,
    /// First row of each block of differences.
    pub blocks: Vec<usize>,
}

impl TextDiff {
    /// Line ends (`\n`, `\r\n`) never count as a difference.
    pub fn new(left: &str, right: &str, o: TextOptions) -> Self {
        let lines = |s: &str| s.lines().map(str::to_string).collect::<Vec<_>>();
        let (left, right) = (lines(left), lines(right));
        let keys = |l: &[String]| l.iter().map(|s| key(s, o)).collect::<Vec<_>>();
        // Two large files with nothing in common would take forever; after the
        // deadline the result is still correct, just not the shortest one.
        let end = Instant::now() + Duration::from_secs(4);
        let ops = capture_diff_slices_deadline(
            Algorithm::Histogram,
            &keys(&left),
            &keys(&right),
            Some(end),
        );
        let mut rows = Vec::new();
        let mut blocks: Vec<usize> = Vec::new();
        let mut in_block = false;
        for op in ops {
            let (l, r) = (op.old_range(), op.new_range());
            let same = matches!(op, DiffOp::Equal { .. });
            if !same && !in_block {
                blocks.push(rows.len());
            }
            in_block = !same;
            for i in 0..l.len().max(r.len()) {
                let (a, b) = (l.clone().nth(i), r.clone().nth(i));
                let kind = match (a, b) {
                    _ if same => RowKind::Same,
                    (Some(_), Some(_)) => RowKind::Changed,
                    (Some(_), None) => RowKind::Removed,
                    _ => RowKind::Added,
                };
                rows.push(Row { kind, left: a, right: b });
            }
        }
        Self { left, right, rows, blocks }
    }

    pub fn is_equal(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Lines on the left and on the right that belong to a block. An empty range
    /// is the place where the lines of the other side are missing.
    pub fn block(&self, i: usize) -> [Range<usize>; 2] {
        let first = self.blocks[i];
        let rows = self.rows[first..].iter().take_while(|r| r.kind != RowKind::Same);
        let rows: Vec<_> = rows.map(|r| [r.left, r.right]).collect();
        [0, 1].map(|s| {
            let mut own = rows.iter().filter_map(|r| r[s]);
            if let Some(from) = own.next() {
                return from..own.next_back().unwrap_or(from) + 1;
            }
            let before = self.rows[..first].iter().rev().find_map(|r| [r.left, r.right][s]);
            let at = before.map_or(0, |n| n + 1);
            at..at
        })
    }

    /// The block that a row belongs to.
    pub fn block_of(&self, row: usize) -> Option<usize> {
        if self.rows.get(row)?.kind == RowKind::Same {
            return None;
        }
        self.blocks.partition_point(|b| *b <= row).checked_sub(1)
    }

    /// Rows with a difference and so many around them; `None` stands for the
    /// rows left out.
    pub fn excerpt(&self, around: usize) -> Vec<Option<usize>> {
        let mut out = Vec::new();
        let mut next = 0;
        for (i, _) in self.rows.iter().enumerate().filter(|(_, r)| r.kind != RowKind::Same) {
            let from = i.saturating_sub(around).max(next);
            if from > next {
                out.push(None);
            }
            // Beyond the previous difference its own surroundings are done.
            out.extend((from..=i).map(Some));
            next = i + 1;
            let last = (i + around).min(self.rows.len() - 1);
            while next <= last && self.rows[next].kind == RowKind::Same {
                out.push(Some(next));
                next += 1;
            }
        }
        if !out.is_empty() && next < self.rows.len() {
            out.push(None);
        }
        out
    }
}

fn key(s: &str, o: TextOptions) -> String {
    let s = if o.ignore_whitespace {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        s.to_string()
    };
    if o.ignore_case { s.to_lowercase() } else { s }
}

/// Byte ranges that differ within two lines, for highlighting.
pub fn inline(a: &str, b: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    fn index(s: &str) -> (Vec<char>, Vec<usize>) {
        s.char_indices().map(|(i, c)| (c, i)).chain([('\0', s.len())]).unzip()
    }
    // Of very long lines all between the first difference and the last one.
    if a.len().max(b.len()) > 5000 {
        let same = |p: (char, char)| (p.0 == p.1).then(|| p.0.len_utf8());
        let start: usize = a.chars().zip(b.chars()).map_while(same).sum();
        let ends = a[start..].chars().rev().zip(b[start..].chars().rev());
        let end: usize = ends.map_while(same).sum();
        let part = |s: &str| Some(start..s.len() - end).filter(|r| !r.is_empty());
        return (part(a).into_iter().collect(), part(b).into_iter().collect());
    }
    let ((ca, ia), (cb, ib)) = (index(a), index(b));
    let end = Instant::now() + Duration::from_millis(20);
    let ops = capture_diff_slices_deadline(Algorithm::Myers, &ca, &cb, Some(end));
    let (mut l, mut r) = (Vec::new(), Vec::new());
    for op in ops {
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        for (range, index, out) in [(op.old_range(), &ia, &mut l), (op.new_range(), &ib, &mut r)] {
            if !range.is_empty() {
                let to = index.get(range.end).or(index.last()).copied().unwrap_or(0);
                out.push(index[range.start]..to);
            }
        }
    }
    (l, r)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BinaryDiff {
    /// Places that differ, at most [`BinaryDiff::MAX`] of them.
    pub ranges: Vec<Range<u64>>,
    /// Number of differing bytes within the common length.
    pub count: u64,
    pub left_len: u64,
    pub right_len: u64,
}

impl BinaryDiff {
    pub const MAX: usize = 100_000;

    pub fn is_equal(&self) -> bool {
        self.count == 0 && self.left_len == self.right_len
    }
}

pub type Side<'a> = (&'a dyn Vfs, &'a VfsPath);

fn fill(ctx: &JobCtx, r: &mut dyn Read, buf: &mut [u8]) -> VfsResult<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => ctx.check()?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(n)
}

/// Walk through both files in step. `each` gets the offset and equally long
/// pieces; it returns false to stop. Yields the lengths seen.
fn in_step(
    ctx: &JobCtx,
    a: Side,
    b: Side,
    each: &mut dyn FnMut(u64, &[u8], &[u8]) -> bool,
) -> VfsResult<(u64, u64)> {
    let mut ra = a.0.open_read(a.1, 0).map_err(|e| e.at(a.1))?;
    let mut rb = b.0.open_read(b.1, 0).map_err(|e| e.at(b.1))?;
    let (mut ba, mut bb) = (vec![0; 256 << 10], vec![0; 256 << 10]);
    let (mut la, mut lb) = (0, 0);
    loop {
        let na = fill(ctx, &mut *ra, &mut ba).map_err(|e| e.at(a.1))?;
        let nb = fill(ctx, &mut *rb, &mut bb).map_err(|e| e.at(b.1))?;
        ctx.advance(na.max(nb) as u64)?;
        let common = na.min(nb);
        let go = each(la.min(lb), &ba[..common], &bb[..common]);
        la += na as u64;
        lb += nb as u64;
        if !go || na == 0 && nb == 0 {
            return Ok((la, lb));
        }
    }
}

pub fn binary(ctx: &JobCtx, a: Side, b: Side) -> VfsResult<BinaryDiff> {
    let mut d = BinaryDiff::default();
    let (l, r) = in_step(ctx, a, b, &mut |at, x, y| {
        if x != y {
            for (i, _) in x.iter().zip(y).enumerate().filter(|(_, (p, q))| p != q) {
                let pos = at + i as u64;
                d.count += 1;
                let full = d.ranges.len() >= BinaryDiff::MAX;
                match d.ranges.last_mut() {
                    Some(r) if r.end == pos => r.end += 1,
                    _ if full => {}
                    _ => d.ranges.push(pos..pos + 1),
                }
            }
        }
        true
    })?;
    (d.left_len, d.right_len) = (l, r);
    Ok(d)
}

/// Stops at the first difference.
pub fn same_content(ctx: &JobCtx, a: Side, b: Side) -> VfsResult<bool> {
    let mut same = true;
    let (l, r) = in_step(ctx, a, b, &mut |_, x, y| {
        same &= x == y;
        same
    })?;
    Ok(same && l == r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn side_by_side() {
        let d = TextDiff::new("a\nb\nc\nd\n", "a\r\nB\r\nc\r\nx\r\nd", TextOptions::default());
        let kinds: Vec<_> = d.rows.iter().map(|r| r.kind).collect();
        use RowKind::*;
        assert_eq!(kinds, [Same, Changed, Same, Added, Same]);
        assert_eq!(d.blocks, [1, 3]);
        let o = TextOptions { ignore_case: true, ignore_whitespace: true };
        assert!(TextDiff::new("a  B", " A b ", o).is_equal());
        assert!(!TextDiff::new("a  B", "A b", TextOptions::default()).is_equal());
    }

    #[test]
    fn blocks_know_their_lines() {
        let d = TextDiff::new("a\nb\nc\nd\n", "a\nB\nc\nx\ny\nd\n", TextOptions::default());
        assert_eq!(d.blocks.len(), 2);
        assert_eq!(d.block(0), [1..2, 1..2]);
        assert_eq!(d.block(1), [3..3, 3..5]);
        assert_eq!([0, 1, 2, 3, 4, 5, 9].map(|r| d.block_of(r)), {
            [None, Some(0), None, Some(1), Some(1), None, None]
        });
        let d = TextDiff::new("", "x\n", TextOptions::default());
        assert_eq!(d.block(0), [0..0, 0..1]);
    }

    #[test]
    fn excerpt_leaves_out_equal_rows() {
        let a: String = (0..20).map(|i| format!("{i}\n")).collect();
        let b = a.replace("\n5\n", "\nfive\n").replace("\n8\n", "\n").replace("\n19\n", "\n");
        let d = TextDiff::new(&a, &b, TextOptions::default());
        let want =
            [None, Some(4), Some(5), Some(6), Some(7), Some(8), Some(9), None, Some(18), Some(19)];
        assert_eq!(d.excerpt(1), want);
        assert_eq!(d.excerpt(100).len(), 20);
        assert_eq!(TextDiff::new(&a, &a, TextOptions::default()).excerpt(3), []);
    }

    #[test]
    fn inline_ranges() {
        let (a, b) = inline("žlutý kůň", "žlutý kun");
        assert_eq!((a.len(), b.len()), (1, 1));
        assert_eq!((&"žlutý kůň"[a[0].clone()], &"žlutý kun"[b[0].clone()]), ("ůň", "un"));
        assert_eq!(inline("ab", "abc"), (vec![], vec![2..3]));
    }

    #[test]
    fn long_lines_are_marked_where_they_differ() {
        let line = |s: &str| format!("{}{s}{}", "ž".repeat(9000), "x".repeat(9000));
        let (a, b) = (line("one"), line("three"));
        let (l, r) = inline(&a, &b);
        assert_eq!((&a[l[0].clone()], &b[r[0].clone()]), ("on", "thre"));
        assert_eq!(inline(&a, &a), (vec![], vec![]));
    }

    proptest! {
        /// Every line appears exactly once and in order.
        #[test]
        fn rows_are_complete(a in "[ab\n]{0,60}", b in "[ab\n]{0,60}") {
            let d = TextDiff::new(&a, &b, TextOptions::default());
            let l: Vec<_> = d.rows.iter().filter_map(|r| r.left).collect();
            let r: Vec<_> = d.rows.iter().filter_map(|r| r.right).collect();
            prop_assert_eq!(l, (0..d.left.len()).collect::<Vec<_>>());
            prop_assert_eq!(r, (0..d.right.len()).collect::<Vec<_>>());
            for r in d.rows.iter().filter(|r| r.kind == RowKind::Same) {
                prop_assert_eq!(&d.left[r.left.unwrap()], &d.right[r.right.unwrap()]);
            }
        }

        #[test]
        fn inline_is_on_char_boundaries(a in "\\PC{0,20}", b in "\\PC{0,20}") {
            let (x, y) = inline(&a, &b);
            for r in x { let _ = &a[r]; }
            for r in y { let _ = &b[r]; }
        }
    }
}
