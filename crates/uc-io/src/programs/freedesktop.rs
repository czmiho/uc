//! `.desktop` files and the lists of what they open.

use super::Program;
use crate::{
    icons::freedesktop::{config_home, data_dirs, ini, kinds},
    launch,
};
use std::{
    collections::HashMap,
    env, fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct Start {
    exec: String,
    terminal: bool,
    name: String,
    file: PathBuf,
}

pub fn choose(_: &Path, _: super::Report) -> Option<io::Result<()>> {
    None
}

pub fn for_file(file: &Path) -> Vec<Program> {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let mut ids = Vec::new();
    let lists = Lists::read();
    let kinds = kinds(&name);
    for kind in &kinds {
        lists.add(kind, &mut ids);
    }
    if ids.is_empty() && kinds.is_empty() {
        lists.add("text/plain", &mut ids);
    }
    let dirs: Vec<_> = data_dirs().iter().map(|d| d.join("applications")).collect();
    let mut out: Vec<Program> = Vec::new();
    for id in ids {
        // `kde-x.desktop` may also be `kde/x.desktop`.
        let names = [id.clone(), id.replacen('-', "/", 1)];
        let found = dirs.iter().find_map(|d| {
            let f = names.iter().map(|n| d.join(n)).find(|p| p.is_file())?;
            Some((fs::read_to_string(&f).ok()?, f))
        });
        if let Some((text, f)) = found
            && let Some(p) = program(&text, f)
            && !out.iter().any(|o| o.name == p.name)
        {
            out.push(p);
        }
    }
    out
}

/// Which program opens which kind.
#[derive(Default)]
struct Lists {
    default: HashMap<String, Vec<String>>,
    added: HashMap<String, Vec<String>>,
    removed: HashMap<String, Vec<String>>,
    known: HashMap<String, Vec<String>>,
}

impl Lists {
    fn read() -> Self {
        let mut out = Self::default();
        let config = env::var("XDG_CONFIG_DIRS").ok().filter(|v| !v.is_empty());
        let config = config.unwrap_or_else(|| "/etc/xdg".into());
        let config = [config_home()].into_iter().chain(config.split(':').map(PathBuf::from));
        let data: Vec<_> = data_dirs().iter().map(|d| d.join("applications")).collect();
        let desktops = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        // The first list that names a program wins.
        for d in config.chain(data.iter().cloned()) {
            for desktop in desktops.split(':').filter(|d| !d.is_empty()) {
                out.add_list(&d.join(format!("{desktop}-mimeapps.list")));
            }
            out.add_list(&d.join("mimeapps.list"));
        }
        for d in data {
            out.add_list(&d.join("mimeinfo.cache"));
        }
        out
    }

    fn add_list(&mut self, file: &Path) {
        self.parse(&fs::read_to_string(file).unwrap_or_default());
    }

    fn parse(&mut self, text: &str) {
        for (section, kind, ids) in ini(text) {
            let map = match section {
                "Default Applications" => &mut self.default,
                "Added Associations" => &mut self.added,
                "Removed Associations" => &mut self.removed,
                "MIME Cache" => &mut self.known,
                _ => continue,
            };
            let ids = ids.split(';').map(str::trim).filter(|s| !s.is_empty());
            map.entry(kind.into()).or_default().extend(ids.map(String::from));
        }
    }

    fn add(&self, kind: &str, out: &mut Vec<String>) {
        let removed = self.removed.get(kind);
        let all = [&self.default, &self.added, &self.known];
        for id in all.iter().filter_map(|m| m.get(kind)).flatten() {
            if !out.contains(id) && !removed.is_some_and(|r| r.contains(id)) {
                out.push(id.clone());
            }
        }
    }
}

fn program(text: &str, file: PathBuf) -> Option<Program> {
    let entry: HashMap<_, _> =
        ini(text).filter(|(s, ..)| *s == "Desktop Entry").map(|(_, k, v)| (k, v)).collect();
    let on = |k: &str| entry.get(k).is_some_and(|v| *v == "true");
    if on("Hidden") || entry.get("Type").is_some_and(|t| *t != "Application") {
        return None;
    }
    let exec = entry.get("Exec")?.to_string();
    let lang = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|v| env::var(v).ok());
    let lang = lang.unwrap_or_default();
    let full = lang.split(['.', '@']).next().unwrap_or_default();
    let short = full.split('_').next().unwrap_or_default();
    let name = [full, short].iter().find_map(|l| entry.get(format!("Name[{l}]").as_str()));
    let name = name.or_else(|| entry.get("Name"))?.to_string();
    let start = Start { exec, terminal: on("Terminal"), name: name.clone(), file };
    Some(Program { name, start })
}

pub fn open(p: &Start, file: &Path, terminal: &str) -> io::Result<()> {
    let line = command(p, file);
    let (program, args) = line.split_first().ok_or(io::ErrorKind::InvalidData)?;
    if p.terminal {
        let args: Vec<_> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        return launch::terminal_run(&program.to_string_lossy(), &args, terminal);
    }
    launch::program(program, args, file.parent())
}

/// The command of the entry with its fields filled in.
fn command(p: &Start, file: &Path) -> Vec<std::ffi::OsString> {
    let mut out = Vec::new();
    let mut given = false;
    for word in words(&p.exec) {
        match word.as_str() {
            // One file, or a list with the only one. A path is an address, too.
            "%f" | "%F" | "%u" | "%U" => {
                out.push(file.into());
                given = true;
            }
            "%i" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            w => {
                let w = w.replace("%c", &p.name).replace("%k", &p.file.to_string_lossy());
                let inside = ["%f", "%u"].iter().find(|f| w.contains(**f));
                match (inside, file.to_str()) {
                    (Some(f), Some(path)) => {
                        out.push(w.replace(*f, path).replace("%%", "%").into());
                        given = true;
                    }
                    _ => out.push(w.replace("%%", "%").into()),
                }
            }
        }
    }
    if !given {
        out.push(file.into());
    }
    out
}

/// Words of `Exec`: only double quotes, inside them a backslash.
fn words(s: &str) -> Vec<String> {
    // Values of keys have backslashes of their own.
    let s = s.replace("\\\\", "\\");
    let (mut out, mut word, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => (quoted, any) = (!quoted, true),
            '\\' if quoted => word.extend(chars.next()),
            ' ' | '\t' if !quoted => {
                if any || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => word.push(c),
        }
    }
    if any || !word.is_empty() {
        out.push(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_commands() {
        let mut l = Lists::default();
        l.parse("[Default Applications]\nimage/png=b.desktop;\n[Removed Associations]\nimage/png=c.desktop\n");
        l.parse("[MIME Cache]\nimage/png=a.desktop;b.desktop;c.desktop;\n");
        let mut ids = Vec::new();
        l.add("image/png", &mut ids);
        assert_eq!(ids, ["b.desktop", "a.desktop"]);

        let text = "[Desktop Entry]\nType=Application\nName=Look\nExec=\"/opt/a b/look\" --title=%c %U\n[Desktop Action x]\nName=No\n";
        let p = program(text, "/x.desktop".into()).unwrap();
        assert_eq!(p.name, "Look");
        let f = Path::new("/d/a b.png");
        assert_eq!(command(&p.start, f), ["/opt/a b/look", "--title=Look", "/d/a b.png"]);
        let start = |exec: &str| Start { exec: exec.into(), ..p.start.clone() };
        assert_eq!(command(&start("run --in=%f 100%%"), f), ["run", "--in=/d/a b.png", "100%"]);
        assert_eq!(command(&start("run -i %i"), f), ["run", "-i", "/d/a b.png"]);
        assert!(program("[Desktop Entry]\nHidden=true\nName=a\nExec=a", "/a".into()).is_none());
    }
}
