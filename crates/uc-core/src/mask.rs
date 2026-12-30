//! Total Commander file masks: `*.rs; *.toml | target\; *.bak`.

use crate::text::fold;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mask {
    include: Vec<Vec<char>>,
    exclude_files: Vec<Vec<char>>,
    exclude_dirs: Vec<Vec<char>>,
}

impl Mask {
    /// Masks are separated by `;` (or spaces when there is no `;`), everything
    /// after `|` is excluded. A trailing `\` or `/` marks a directory mask.
    /// Double quotes protect spaces and semicolons.
    pub fn parse(s: &str) -> Self {
        let (inc, exc) = match s.split_once('|') {
            Some((i, e)) => (i, e),
            None => (s, ""),
        };
        let mut m = Self::default();
        for p in split_list(inc) {
            m.include.push(compile(&p));
        }
        for p in split_list(exc) {
            match p.strip_suffix(['/', '\\']) {
                Some(d) => m.exclude_dirs.push(compile(d)),
                None => m.exclude_files.push(compile(&p)),
            }
        }
        m
    }

    /// `foo` typed as a search name means `*foo*`.
    pub fn parse_search(s: &str) -> Self {
        let mut m = Self::parse(s);
        for p in &mut m.include {
            if !p.iter().any(|c| matches!(c, '*' | '?' | '.')) {
                p.insert(0, '*');
                p.push('*');
            }
        }
        m
    }

    /// Nothing is left out, neither files nor directories.
    pub fn is_everything(&self) -> bool {
        self.include.iter().all(|p| p.iter().all(|c| *c == '*'))
            && self.exclude_files.is_empty()
            && self.exclude_dirs.is_empty()
    }

    pub fn matches(&self, name: &str) -> bool {
        let n: Vec<char> = fold(name).chars().collect();
        (self.include.is_empty() || self.include.iter().any(|p| glob(p, &n)))
            && !self.exclude_files.iter().any(|p| glob(p, &n))
    }

    /// Should a recursive walk skip this directory?
    pub fn excludes_dir(&self, name: &str) -> bool {
        if self.exclude_dirs.is_empty() {
            return false;
        }
        let n: Vec<char> = fold(name).chars().collect();
        self.exclude_dirs.iter().any(|p| glob(p, &n))
    }
}

/// Whether a name typed as the target is a mask for new names.
pub fn is_wild(name: &str) -> bool {
    name.contains(['*', '?'])
}

/// The new name of a file for a target such as `*.bak` or `old_*.*`: `*` stands
/// for the whole name or extension, `?` for one letter of it. Without a dot in
/// the mask, both belong to the name.
pub fn renamed(mask: &str, name: &str) -> String {
    fn part(mask: &str, old: &str) -> String {
        let mut out = String::new();
        for (i, c) in mask.chars().enumerate() {
            match c {
                '*' => out += old,
                '?' => out.extend(old.chars().nth(i)),
                c => out.push(c),
            }
        }
        out
    }
    let Some((stem_mask, ext_mask)) = mask.rsplit_once('.') else { return part(mask, name) };
    let (stem, ext) = crate::vfs::split_extension(name);
    let (stem, ext) = (part(stem_mask, &stem), part(ext_mask, &ext));
    if ext.is_empty() { stem } else { format!("{stem}.{ext}") }
}

/// Split on `;`, or on spaces when there is no `;`, honouring quotes.
pub fn split_list(s: &str) -> Vec<String> {
    let mut quoted = false;
    let has_semi = s.chars().any(|c| {
        quoted ^= c == '"';
        c == ';' && !quoted
    });
    let (mut out, mut cur) = (Vec::new(), String::new());
    quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => out.push(std::mem::take(&mut cur)),
            ' ' if !quoted && !has_semi => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out.iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
}

fn compile(p: &str) -> Vec<char> {
    // `*.*` means "everything" in TC, including names without a dot.
    if p == "*.*" { vec!['*'] } else { fold(p).chars().collect() }
}

/// Iterative matcher: linear in practice, never exponential.
fn glob(p: &[char], s: &[char]) -> bool {
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, si));
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if let Some((sp, ss)) = star {
            pi = sp + 1;
            si = ss + 1;
            star = Some((sp, ss + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_names() {
        for (mask, name, new) in [
            ("*.bak", "a.txt", "a.bak"),
            ("*.bak", "a.b.txt", "a.b.bak"),
            ("*.bak", "Makefile", "Makefile.bak"),
            ("*.*", "a.txt", "a.txt"),
            ("*.*", "Makefile", "Makefile"),
            ("old_*.*", "a.txt", "old_a.txt"),
            ("old_*", "a.txt", "old_a.txt"),
            ("???.t?", "příloha.txt", "pří.tx"),
            ("*.", "a.txt", "a"),
        ] {
            assert_eq!(renamed(mask, name), new, "{mask} {name}");
        }
    }

    #[test]
    fn tc_semantics() {
        let m = Mask::parse("*.rs; *.toml | target\\; test_*");
        assert!(m.matches("main.RS"));
        assert!(m.matches("Cargo.toml"));
        assert!(!m.matches("test_a.rs"));
        assert!(!m.matches("a.txt"));
        assert!(m.excludes_dir("Target"));
        assert!(!m.excludes_dir("src"));
        assert!(Mask::parse("*.*").matches("Makefile"));
        assert!(Mask::parse("").matches("anything"));
        assert!(Mask::parse("| *.bak").matches("a.txt"));
        assert!(!Mask::parse("| *.bak").matches("a.bak"));
        assert!(Mask::parse("\"a b.txt\"").matches("a b.txt"));
        assert!(Mask::parse("*.c *.h").matches("x.h"));
        assert!(Mask::parse("*.c; my file").matches("my file"));
        assert!(Mask::parse_search("foo").matches("xfoox.txt"));
        assert!(!Mask::parse("foo").matches("xfoo"));
        assert!(Mask::parse("a?c*e").matches("abcdde"));
    }

    #[test]
    fn unicode_normalization() {
        assert!(Mask::parse("*č*").matches("mic\u{030c}e"));
        assert!(Mask::parse("?a").matches("c\u{030c}a"));
    }

    #[test]
    fn no_exponential_blowup() {
        assert!(
            !Mask::parse(&"a*".repeat(40).replace("a*", "*a")).matches(&("a".repeat(5000) + "b"))
        );
    }
}
