//! The parts of `~/.ssh/config` that matter for file transfers.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostConfig {
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<PathBuf>,
    pub identities_only: bool,
    pub identity_agent: Option<String>,
    /// `None`: not set; empty: `none`.
    pub proxy_jump: Option<Vec<String>>,
    pub proxy_command: bool,
}

/// `login` turns the configured user into the one that will log in.
pub fn lookup(file: &Path, host: &str, login: &dyn Fn(Option<&str>) -> String) -> HostConfig {
    let mut c = HostConfig::default();
    let mut only = None;
    read(file, host, &mut c, &mut only, 0);
    c.identities_only = only.unwrap_or(false);
    let home = std::env::home_dir().unwrap_or_default();
    // In HostName itself `%h` is the name from the command line.
    c.host_name = c.host_name.map(|h| h.replace("%h", host));
    let real = c.host_name.clone().unwrap_or_else(|| host.into());
    let user = login(c.user.as_deref());
    let expand = |s: &str| {
        s.replace("%h", &real).replace("%r", &user).replace("%d", &home.to_string_lossy())
    };
    for f in &mut c.identity_files {
        *f = expand_home(&expand(&f.to_string_lossy()));
    }
    c.identity_agent = c.identity_agent.map(|a| expand(&a));
    c
}

pub fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), std::env::home_dir()) {
        (Some(rest), Some(h)) => h.join(rest),
        _ => p.into(),
    }
}

fn tokens(l: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    for c in l.chars() {
        match c {
            '"' => quoted = !quoted,
            ' ' | '\t' if !quoted => out.push(String::new()),
            '=' if !quoted && out.iter().filter(|s| !s.is_empty()).count() == 1 => {
                out.push(String::new())
            }
            c => out.last_mut().expect("never empty").push(c),
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

pub fn pattern(p: &str, s: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p.first() {
            None => s.is_empty(),
            Some(b'*') => (0..=s.len()).any(|i| go(&p[1..], &s[i..])),
            Some(b'?') => !s.is_empty() && go(&p[1..], &s[1..]),
            Some(c) => s.first() == Some(c) && go(&p[1..], &s[1..]),
        }
    }
    go(p.to_ascii_lowercase().as_bytes(), s.to_ascii_lowercase().as_bytes())
}

/// Any pattern matches and no `!pattern` does.
pub fn matches<'a>(patterns: impl IntoIterator<Item = &'a str>, host: &str) -> bool {
    let mut yes = false;
    for p in patterns {
        match p.strip_prefix('!') {
            Some(p) if pattern(p, host) => return false,
            Some(_) => {}
            None => yes |= pattern(p, host),
        }
    }
    yes
}

fn read(file: &Path, host: &str, c: &mut HostConfig, only: &mut Option<bool>, depth: u32) {
    let Ok(text) = std::fs::read_to_string(file) else { return };
    let mut active = true;
    for l in text.lines() {
        let l = l.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let t = tokens(l);
        let [key, args @ ..] = t.as_slice() else { continue };
        let Some(first) = args.first() else { continue };
        let key = key.to_ascii_lowercase();
        match key.as_str() {
            "host" => active = matches(args.iter().map(String::as_str), host),
            // Conditions that run commands are not evaluated.
            "match" => active = first.eq_ignore_ascii_case("all"),
            _ if !active => {}
            // The first value wins.
            "hostname" => _ = c.host_name.get_or_insert(first.clone()),
            "user" => _ = c.user.get_or_insert(first.clone()),
            "port" => c.port = c.port.or(first.parse().ok()),
            "identityfile" => {
                if !first.eq_ignore_ascii_case("none") {
                    c.identity_files.push(first.into());
                }
            }
            "identitiesonly" => _ = only.get_or_insert(first.eq_ignore_ascii_case("yes")),
            "identityagent" => _ = c.identity_agent.get_or_insert(first.clone()),
            "proxyjump" if c.proxy_jump.is_none() && !c.proxy_command => {
                c.proxy_jump = Some(if first.eq_ignore_ascii_case("none") {
                    Vec::new()
                } else {
                    first.split(',').map(Into::into).collect()
                });
            }
            "proxycommand" if c.proxy_jump.is_none() => {
                if first.eq_ignore_ascii_case("none") {
                    c.proxy_jump = Some(Vec::new());
                } else {
                    c.proxy_command = true;
                }
            }
            "include" if depth < 8 => {
                for a in args {
                    let p = expand_home(a);
                    let p = file.parent().unwrap_or(Path::new("")).join(p);
                    for f in glob(&p) {
                        read(&f, host, c, only, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Wildcards in the last component, which is what people use.
fn glob(p: &Path) -> Vec<PathBuf> {
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !name.contains(['*', '?']) {
        return vec![p.into()];
    }
    let mut v: Vec<PathBuf> = p
        .parent()
        .and_then(|d| std::fs::read_dir(d).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| pattern(&name, &e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// `user@host:port`, `ssh://…`, `[::1]:22`
pub fn parse_hop(s: &str) -> (Option<String>, String, Option<u16>) {
    let s = s.trim().trim_start_matches("ssh://").trim_end_matches('/');
    let (user, s) = match s.rsplit_once('@') {
        Some((u, h)) => (Some(u.to_string()), h),
        None => (None, s),
    };
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.ends_with(']') => (h, p.parse().ok()),
        _ => (s, None),
    };
    (user, host.trim_matches(['[', ']']).into(), port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_file() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("conf.d")).unwrap();
        std::fs::write(d.path().join("conf.d/a.conf"), "Host inc\n  HostName included.test\n")
            .unwrap();
        let f = d.path().join("config");
        std::fs::write(
            &f,
            "Include conf.d/*.conf\n# comment\nHost web* !web9\n  HostName %h.example.test\n  User joe\n  Port=2222\n\
             IdentityFile \"~/my key\"\n  ProxyJump gate,j2@b:23\nMatch exec true\n  User bad\n\
             Host *\n  User other\n  IdentityFile /k/%h-%r\n  IdentitiesOnly yes\n",
        )
        .unwrap();
        let lookup = |f: &Path, h: &str| lookup(f, h, &|u| u.unwrap_or("me").into());
        let c = lookup(&f, "web1");
        assert_eq!(c.host_name.as_deref(), Some("web1.example.test"));
        assert_eq!((c.user.as_deref(), c.port), (Some("joe"), Some(2222)));
        assert_eq!(c.identity_files, [expand_home("~/my key"), "/k/web1.example.test-joe".into()]);
        assert_eq!(c.proxy_jump, Some(vec!["gate".into(), "j2@b:23".into()]));
        assert!(c.identities_only);
        let c = lookup(&f, "web9");
        assert_eq!((c.user.as_deref(), c.port), (Some("other"), None));
        assert_eq!(lookup(&f, "inc").host_name.as_deref(), Some("included.test"));
        assert_eq!(lookup(Path::new("/nonexistent"), "x"), HostConfig::default());
    }

    #[test]
    fn hops() {
        assert_eq!(parse_hop("a@b@h:2"), (Some("a@b".into()), "h".into(), Some(2)));
        assert_eq!(parse_hop("[::1]:22"), (None, "::1".into(), Some(22)));
        assert_eq!(parse_hop("::1"), (None, "::1".into(), None));
        assert_eq!(parse_hop("ssh://h/"), (None, "h".into(), None));
    }
}
