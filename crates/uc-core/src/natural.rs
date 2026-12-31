//! Natural ordering: `file2` before `file10`, case-insensitive.

use crate::text::fold;
use std::cmp::Ordering;

/// Precomputed key; build once per name, then compare cheaply.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NaturalKey {
    /// Runs of digits and of text, written so that comparing the bytes gives
    /// the natural order: a mark, for numbers their length, the run itself,
    /// for text an end mark.
    order: Vec<u8>,
    /// Makes the order total for names that differ only in case or zeros.
    raw: String,
}

impl NaturalKey {
    pub fn new(s: &str) -> Self {
        let folded = fold(s);
        let mut order = Vec::with_capacity(folded.len() + 16);
        let mut rest = folded.as_str();
        while !rest.is_empty() {
            let digit = rest.starts_with(|c: char| c.is_ascii_digit());
            let end = rest.find(|c: char| c.is_ascii_digit() != digit).unwrap_or(rest.len());
            let (run, tail) = rest.split_at(end);
            if digit {
                let n = run.trim_start_matches('0');
                order.push(1);
                // Length first gives numeric order for numbers of any size.
                order.extend((n.len() as u32).to_be_bytes());
                order.extend(n.as_bytes());
            } else {
                order.push(2);
                order.extend(run.as_bytes());
                order.push(0);
            }
            rest = tail;
        }
        Self { order, raw: s.into() }
    }

    /// Digits are signs like any other: `file10` before `file2`.
    pub fn plain(s: &str) -> Self {
        Self { order: fold(s).into_bytes(), raw: s.into() }
    }
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    NaturalKey::new(a).cmp(&NaturalKey::new(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_numbers_and_case() {
        let mut v = vec![
            "file10",
            "File2",
            "file1",
            "a",
            "10",
            "9",
            "file02",
            "file99999999999999999999999",
        ];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            ["9", "10", "a", "file1", "File2", "file02", "file10", "file99999999999999999999999"]
        );
    }

    proptest::proptest! {
        #[test]
        fn total_order(a in ".{0,12}", b in ".{0,12}", c in ".{0,12}") {
            proptest::prop_assert_eq!(natural_cmp(&a, &b), natural_cmp(&b, &a).reverse());
            let mut v = [a, b, c];
            v.sort_by(|x, y| natural_cmp(x, y));
            proptest::prop_assert!(natural_cmp(&v[0], &v[2]).is_le());
            proptest::prop_assert_eq!(natural_cmp(&v[0], &v[1]).is_eq(), v[0] == v[1]);
        }
    }
}
