//! Users and groups that a file can belong to.

use crate::{Vfs, VfsPath, VfsResult};
use std::io::Read;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Accounts {
    pub users: Vec<Account>,
    pub groups: Vec<Account>,
    /// What an ordinary user may do: give their files to one of these groups.
    /// `None`: everything is allowed, or it cannot be told.
    pub only_groups: Option<Vec<u32>>,
    /// Who we are, if known.
    pub me: Option<u32>,
}

/// The format of `/etc/passwd` and `/etc/group`, sorted by name.
pub fn parse(text: &str) -> Vec<Account> {
    let mut out: Vec<Account> = text
        .lines()
        .filter_map(|l| {
            let mut parts = l.split(':');
            let (name, id) = (parts.next()?, parts.nth(1)?);
            let id = id.trim().parse().ok()?;
            (!name.is_empty()).then(|| Account { id, name: name.into() })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    out.dedup();
    out
}

/// From the files of a Unix server.
pub fn from_files(vfs: &dyn Vfs) -> VfsResult<Accounts> {
    let read = |name: &str| -> VfsResult<Vec<Account>> {
        let mut data = Vec::new();
        vfs.open_read(&VfsPath::posix(name), 0)?.take(4 << 20).read_to_end(&mut data)?;
        Ok(parse(&String::from_utf8_lossy(&data)))
    };
    Ok(Accounts { users: read("/etc/passwd")?, groups: read("/etc/group")?, ..Accounts::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_passwd_and_group() {
        let l = parse("root:x:0:0:root:/root:/bin/sh\n# comment\nbad\nadm:*:4:syslog,joe\n:x:7:\n");
        assert_eq!(
            l,
            [Account { id: 4, name: "adm".into() }, Account { id: 0, name: "root".into() }]
        );
    }
}
