use crate::{
    data::Data,
    mask::{Mask, words},
};
use regex::{Captures, Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::time::SystemTime;
use uc_core::{FileEntry, text::nfc, vfs::split_extension};

/// Source data of one file for the placeholders.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub stem: String,
    /// Without the dot. Empty for directories.
    pub ext: String,
    pub parent: String,
    pub grandparent: String,
    pub modified: Option<SystemTime>,
    /// Only read when it is needed.
    pub data: Data,
}

impl Item {
    pub fn new(e: &FileEntry) -> Self {
        let name = e.name.to_string_lossy();
        // Composed form, so that [N1] is one visible character on macOS too.
        let name = nfc(&name);
        let (stem, ext) = if e.meta.kind.is_dir_like() {
            (name.into_owned(), String::new())
        } else {
            split_extension(&name)
        };
        let dir = e.path.parent();
        let of = |p: Option<&uc_core::VfsPath>| {
            p.and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        Self {
            stem,
            ext,
            parent: of(dir.as_ref()),
            grandparent: of(dir.as_ref().and_then(|d| d.parent()).as_ref()),
            modified: e.meta.modified,
            data: Data::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counter {
    pub start: i64,
    pub step: i64,
    pub digits: usize,
}

impl Default for Counter {
    fn default() -> Self {
        Self { start: 1, step: 1, digits: 1 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaseMode {
    #[default]
    Unchanged,
    Lower,
    Upper,
    FirstUpper,
    EachWord,
}

/// The whole dialog; also the preset format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spec {
    pub name: String,
    pub ext: String,
    pub search: String,
    pub replace: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub first_only: bool,
    /// Search and replace in the extension too.
    pub in_ext: bool,
    pub case: CaseMode,
    pub counter: Counter,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            name: "[N]".into(),
            ext: "[E]".into(),
            search: String::new(),
            replace: String::new(),
            regex: false,
            case_sensitive: false,
            first_only: false,
            in_ext: false,
            case: CaseMode::Unchanged,
            counter: Counter::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Presets {
    pub items: std::collections::BTreeMap<String, Spec>,
}

impl Spec {
    pub fn needs_data(&self) -> bool {
        [&self.name, &self.ext].iter().any(|m| Mask::parse(m).is_ok_and(|m| m.needs_data()))
    }

    /// New names in the order of `items`, which also drives the counter.
    pub fn names(&self, items: &[Item]) -> Result<Vec<String>, String> {
        let name = Mask::parse(&self.name).map_err(|e| e.to_string())?;
        let ext = Mask::parse(&self.ext).map_err(|e| e.to_string())?;
        let rules = self.rules()?;
        Ok(items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let stem = name.apply(item, i, &self.counter);
                let ext = ext.apply(item, i, &self.counter);
                let join = |s: &str, e: &str| {
                    if e.is_empty() { s.to_string() } else { format!("{s}.{e}") }
                };
                let full = if self.in_ext {
                    self.run_rules(&rules, &join(&stem, &ext))
                } else {
                    join(&self.run_rules(&rules, &stem), &ext)
                };
                self.apply_case(full)
            })
            .collect())
    }

    /// `a|b` replaced by `x|y`: pairs applied one after another. In regex mode
    /// `|` keeps its regex meaning.
    fn rules(&self) -> Result<Vec<(Regex, String)>, String> {
        if self.search.is_empty() {
            return Ok(Vec::new());
        }
        let build = |p: &str| {
            RegexBuilder::new(p)
                .case_insensitive(!self.case_sensitive)
                .build()
                .map_err(|e| e.to_string())
        };
        if self.regex {
            return Ok(vec![(build(&nfc(&self.search))?, self.replace.clone())]);
        }
        let to: Vec<&str> = self.replace.split('|').collect();
        self.search
            .split('|')
            .enumerate()
            .filter(|(_, s)| !s.is_empty())
            .map(|(i, s)| {
                Ok((build(&regex::escape(&nfc(s)))?, to.get(i).copied().unwrap_or("").into()))
            })
            .collect()
    }

    fn run_rules(&self, rules: &[(Regex, String)], s: &str) -> String {
        let mut s = s.to_string();
        for (re, to) in rules {
            let f = |c: &Captures| if self.regex { expand(to, c) } else { to.clone() };
            s = re.replacen(&s, self.first_only as usize, f).into_owned();
        }
        s
    }

    fn apply_case(&self, s: String) -> String {
        match self.case {
            CaseMode::Unchanged => s,
            CaseMode::Lower => s.to_lowercase(),
            CaseMode::Upper => s.to_uppercase(),
            CaseMode::FirstUpper => {
                let mut c = s.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c.flat_map(char::to_lowercase)).collect())
                    .unwrap_or_default()
            }
            CaseMode::EachWord => {
                // `.Jpg` is not a word.
                let (stem, ext) = split_extension(&s);
                let stem = words(&stem, None);
                if ext.is_empty() { stem } else { format!("{stem}.{}", ext.to_lowercase()) }
            }
        }
    }
}

/// `$1abc` means group 1 followed by `abc`, as in Total Commander. (The regex
/// crate would look for a group called `1abc`.)
fn expand(to: &str, c: &Captures) -> String {
    let mut out = String::new();
    let mut it = to.chars().peekable();
    while let Some(ch) = it.next() {
        match (ch, it.peek()) {
            ('$', Some('$')) => {
                it.next();
                out.push('$');
            }
            ('$', Some(d)) if d.is_ascii_digit() => {
                let i = d.to_digit(10).unwrap() as usize;
                it.next();
                out += c.get(i).map_or("", |m| m.as_str());
            }
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(f: impl Fn(&mut Spec), names: &[&str]) -> Vec<String> {
        let mut s = Spec::default();
        f(&mut s);
        let items: Vec<_> = names
            .iter()
            .map(|n| {
                let (stem, ext) = split_extension(n);
                Item {
                    stem,
                    ext,
                    parent: "P".into(),
                    grandparent: "G".into(),
                    modified: None,
                    data: Data::default(),
                }
            })
            .collect();
        s.names(&items).unwrap()
    }

    #[test]
    fn default_changes_nothing() {
        let n = ["a.tar.gz", ".bashrc", "x", "Č.TXT"];
        assert_eq!(run(|_| {}, &n), n);
    }

    #[test]
    fn replace() {
        let n = ["Áb ab.AB"];
        let s = |se: &str, re: &str, f: &dyn Fn(&mut Spec)| {
            run(
                |s| {
                    s.search = se.into();
                    s.replace = re.into();
                    f(s);
                },
                &n,
            )[0]
            .clone()
        };
        assert_eq!(s("ab", "x", &|_| {}), "Áb x.AB");
        assert_eq!(s("b", "x", &|_| {}), "Áx ax.AB");
        assert_eq!(s("b", "x", &|s| s.first_only = true), "Áx ab.AB");
        assert_eq!(s("ab", "x", &|s| s.in_ext = true), "Áb x.x");
        assert_eq!(s("AB", "x", &|s| (s.in_ext, s.case_sensitive) = (true, true)), "Áb ab.x");
        assert_eq!(s("á|b", "a|c", &|_| {}), "ac ac.AB");
        assert_eq!(s("a|b", "$1", &|_| {}), "Á $1.AB");
        assert_eq!(s(r"(\w+) (\w+)", "$2_$1x$$", &|s| s.regex = true), "ab_Ábx$.AB");
        let e = Spec { search: "(".into(), regex: true, ..Default::default() }.names(&[]);
        assert!(e.is_err());
    }

    #[test]
    fn case_and_counter() {
        let c = |m| run(move |s| s.case = m, &["heLLo wORLD.TXT"])[0].clone();
        assert_eq!(c(CaseMode::Lower), "hello world.txt");
        assert_eq!(c(CaseMode::Upper), "HELLO WORLD.TXT");
        assert_eq!(c(CaseMode::FirstUpper), "Hello world.txt");
        assert_eq!(c(CaseMode::EachWord), "Hello World.txt");
        let v = run(|s| s.name = "img[C5+5:3]".into(), &["a.jpg", "b.jpg"]);
        assert_eq!(v, ["img005.jpg", "img010.jpg"]);
    }
}
