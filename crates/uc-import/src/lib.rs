//! Reading connections and favourites of Total Commander and WinSCP.

mod ini;
mod master;
mod tc;
mod winscp;

pub use tc::{hotlist, total_commander};
pub use winscp::winscp;

use std::collections::HashMap;
use uc_i18n::t;
use uc_vault::Connection;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Imported {
    pub connections: Vec<Connection>,
    /// Shown to the user before anything is saved.
    pub warnings: Vec<String>,
}

/// The file has a check value, and the given password does not match it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrongMasterPassword;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnDuplicate {
    #[default]
    Skip,
    Replace,
    Rename,
}

/// Add imported connections to an existing list. Returns (added, skipped).
pub fn merge(
    into: &mut Vec<Connection>,
    new: Vec<Connection>,
    mode: OnDuplicate,
) -> (usize, usize) {
    let (mut added, mut skipped) = (0, 0);
    let mut at: HashMap<_, usize> = HashMap::new();
    for (i, c) in into.iter().enumerate() {
        at.entry(c.key()).or_insert(i);
    }
    for mut c in new {
        match at.get(&c.key()) {
            Some(_) if mode == OnDuplicate::Skip => {
                skipped += 1;
                continue;
            }
            Some(i) if mode == OnDuplicate::Replace => {
                // Lists for sharing have no passwords.
                c.keep_secrets(&into[*i]);
                into[*i] = c;
            }
            found => {
                if found.is_some() {
                    let base = c.name.clone();
                    for n in 2.. {
                        c.name = format!("{base} ({n})");
                        if !at.contains_key(&c.key()) {
                            break;
                        }
                    }
                }
                at.insert(c.key(), into.len());
                into.push(c);
            }
        }
        added += 1;
    }
    (added, skipped)
}

/// `C:\…` or `\\server\…` does not exist on this machine.
fn windows_path(p: &str) -> bool {
    let b = p.as_bytes();
    !cfg!(windows)
        && (p.starts_with(r"\\")
            || (b.len() > 2
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && matches!(b[2], b'\\' | b'/')))
}

fn check_paths(c: &mut Connection, warnings: &mut Vec<String>) {
    let tunnel = c.jump.as_ref().map_or("", |j| &j.key_file);
    for (name, key) in [(c.name.clone(), &c.key_file[..]), (format!("{} (tunnel)", c.name), tunnel)]
    {
        if windows_path(key) {
            warnings.push(t!("import-w-key-path", name = name.to_string(), key = key.to_string()));
        }
        if key.to_ascii_lowercase().ends_with(".ppk") {
            warnings.push(t!("import-w-ppk", name = name.to_string()));
        }
    }
    if c.jump.as_ref().is_some_and(|j| j.host.is_empty()) {
        warnings.push(t!("import-w-tunnel-empty", name = c.name.clone()));
    }
    if c.jump.is_some() && !(c.protocol.is_ssh() || c.protocol.is_ftp()) {
        warnings.push(t!("import-w-tunnel", name = c.name.clone()));
    }
    if windows_path(&c.local_dir) {
        c.local_dir.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicates() {
        let c =
            |n: &str, h: &str| Connection { name: n.into(), host: h.into(), ..Default::default() };
        let run = |m| {
            let mut v = vec![c("a", "old"), c("a (2)", "x")];
            let r = merge(&mut v, vec![c("a", "new"), c("b", "b")], m);
            (r, v.iter().map(|c| format!("{}={}", c.name, c.host)).collect::<Vec<_>>())
        };
        assert_eq!(
            run(OnDuplicate::Skip),
            ((1, 1), vec!["a=old".into(), "a (2)=x".into(), "b=b".into()])
        );
        assert_eq!(run(OnDuplicate::Replace).1[0], "a=new");
        assert_eq!(run(OnDuplicate::Rename).1[2], "a (3)=new");
    }
}
