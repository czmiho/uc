//! Icon theme and shared MIME database of freedesktop.org.

use super::{Kind, Picture};
use crate::volumes::VolumeKind;
use std::io::Read;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uc_core::{FileEntry, VfsPath};

pub struct Source {
    types: Types,
    /// The chosen theme, then those it inherits from.
    themes: Vec<Theme>,
    /// Pictures that belong to no theme.
    loose: Vec<PathBuf>,
    /// Downloads, Documents and so on, with the name of their icon.
    special: HashMap<PathBuf, &'static str>,
}

/// What the MIME database says about names.
#[derive(Default)]
struct Types {
    names: HashMap<String, (u32, String)>,
    suffixes: HashMap<String, (u32, String)>,
    prefixes: Vec<(String, String)>,
    icons: HashMap<String, String>,
    generic: HashMap<String, String>,
    parents: HashMap<String, String>,
}

struct Theme {
    /// Directories with icons, the best size first.
    dirs: Vec<PathBuf>,
}

fn home() -> PathBuf {
    env::home_dir().unwrap_or_default()
}

pub fn config_home() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home().join(".config"), PathBuf::from)
}

/// The directories with data, those of the user first.
pub fn data_dirs() -> Vec<PathBuf> {
    let user = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home().join(".local/share"), PathBuf::from);
    let all = env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty());
    let all = all.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    [user].into_iter().chain(all.split(':').map(PathBuf::from)).collect()
}

/// `(section, key, value)` of an INI file.
pub fn ini(text: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    let mut section = "";
    text.lines().filter_map(move |l| {
        let l = l.trim();
        if let Some(s) = l.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = s;
            return None;
        }
        let (k, v) = l.split_once('=')?;
        (!l.starts_with('#')).then(|| (section, k.trim(), v.trim()))
    })
}

fn setting(file: &Path, section: &str, key: &str) -> Option<String> {
    // Any file may have such a name, also a pipe or one of many GB.
    let mut text = Vec::new();
    crate::local::open_regular(&VfsPath::local(file))
        .ok()?
        .take(1 << 20)
        .read_to_end(&mut text)
        .ok()?;
    let text = String::from_utf8_lossy(&text);
    ini(&text)
        .find(|(s, k, v)| *s == section && *k == key && !v.is_empty())
        .map(|(_, _, v)| v.to_string())
}

/// Name of the theme that the desktop of the user is set to.
fn chosen_theme() -> String {
    let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
    let config = config_home();
    let kde = || {
        [
            config.join("kdeglobals"),
            config.join("kdedefaults/kdeglobals"),
            "/etc/xdg/kdeglobals".into(),
        ]
        .iter()
        .find_map(|f| setting(f, "Icons", "Theme"))
    };
    if desktop.contains("kde") {
        return kde().unwrap_or_else(|| "breeze".into());
    }
    let gsettings = || {
        let out = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "icon-theme"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let name = String::from_utf8(out.stdout).ok()?;
        let name = name.trim().trim_matches('\'');
        (out.status.success() && !name.is_empty()).then(|| name.to_string())
    };
    gsettings()
        .or_else(|| {
            ["gtk-4.0", "gtk-3.0"].iter().find_map(|d| {
                setting(&config.join(d).join("settings.ini"), "Settings", "gtk-icon-theme-name")
            })
        })
        .or_else(kde)
        .unwrap_or_else(|| "Adwaita".into())
}

/// `breeze` and `breeze-dark`, `Papirus-Light` and `Papirus-Dark` are one theme
/// for two backgrounds.
fn variant(name: &str, dark: bool, exists: impl Fn(&str) -> bool) -> String {
    let lower = name.to_lowercase();
    let stem = ["-dark", "-light"]
        .iter()
        .find(|s| lower.ends_with(**s))
        .map_or(name, |s| &name[..name.len() - s.len()]);
    let wanted = if dark {
        [format!("{stem}-dark"), format!("{stem}-Dark"), name.to_string()]
    } else {
        [format!("{stem}-light"), format!("{stem}-Light"), stem.to_string()]
    };
    wanted.into_iter().find(|n| exists(n)).unwrap_or_else(|| name.to_string())
}

impl Theme {
    /// Also returns the names of the inherited themes.
    fn read(name: &str, bases: &[PathBuf], size: i32) -> Option<(Self, Vec<String>)> {
        let roots: Vec<PathBuf> =
            bases.iter().map(|b| b.join(name)).filter(|d| d.is_dir()).collect();
        let text = roots.iter().find_map(|r| fs::read_to_string(r.join("index.theme")).ok())?;
        let (parents, dirs) = parse_theme(&text, size);
        let dirs = dirs.iter().flat_map(|d| roots.iter().map(move |r| r.join(d)));
        Some((Self { dirs: dirs.filter(|d| d.is_dir()).collect() }, parents))
    }

    fn find(&self, name: &str) -> Option<PathBuf> {
        find_in(&self.dirs, name)
    }
}

fn find_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter().find_map(|d| {
        ["svg", "png"].iter().map(|e| d.join(format!("{name}.{e}"))).find(|p| p.is_file())
    })
}

/// Inherited themes and the directories ordered by how well their size fits.
fn parse_theme(text: &str, wanted: i32) -> (Vec<String>, Vec<String>) {
    #[derive(Default)]
    struct Dir {
        kind: String,
        numbers: HashMap<String, i32>,
    }
    let list = |v: &str| -> Vec<String> {
        v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    };
    let (mut parents, mut listed) = (Vec::new(), Vec::new());
    let mut dirs: HashMap<&str, Dir> = HashMap::new();
    for (section, k, v) in ini(text) {
        match (section, k) {
            ("Icon Theme", "Inherits") => parents = list(v),
            ("Icon Theme", "Directories" | "ScaledDirectories") => listed.extend(list(v)),
            ("Icon Theme", _) => {}
            (s, "Type") => dirs.entry(s).or_default().kind = v.to_lowercase(),
            (s, _) => {
                if let Ok(n) = v.parse() {
                    dirs.entry(s).or_default().numbers.insert(k.into(), n);
                }
            }
        }
    }
    let distance = |name: &String| {
        let Some(d) = dirs.get(name.as_str()) else { return (i32::MAX, 0) };
        let n = |k: &str, default: i32| d.numbers.get(k).copied().unwrap_or(default);
        let (size, scale) = (n("Size", 48), n("Scale", 1));
        let (min, max) = match d.kind.as_str() {
            "scalable" => (n("MinSize", size), n("MaxSize", size)),
            "fixed" => (size, size),
            _ => (size - n("Threshold", 2), size + n("Threshold", 2)),
        };
        // Making a bigger picture smaller looks better than the other way.
        let off = if wanted < min {
            min - wanted
        } else if wanted > max {
            (wanted - max) * 100
        } else {
            0
        };
        (off, scale)
    };
    listed.sort_by_cached_key(distance);
    let mut seen = HashSet::new();
    listed.retain(|d| seen.insert(d.clone()));
    (parents, listed)
}

/// MIME types of a file with this name, from the exact one to general ones.
pub fn kinds(name: &str) -> Vec<String> {
    let types = Types::read(&data_dirs());
    let mut out = Vec::new();
    let mut next = types.of(name);
    while let Some(k) = next.filter(|_| out.len() < 8) {
        out.push(k.to_string());
        next = types.parents.get(k).map(String::as_str);
    }
    // All text types are plain text, too.
    let plain = "text/plain".to_string();
    if out.first().is_some_and(|k| k.starts_with("text/")) && !out.contains(&plain) {
        out.push(plain);
    }
    out
}

impl Types {
    fn read(dirs: &[PathBuf]) -> Self {
        let mut out = Self::default();
        // What the user has set goes last and wins.
        for d in dirs.iter().rev() {
            let file = |n: &str| fs::read_to_string(d.join("mime").join(n)).unwrap_or_default();
            out.add_globs(&file("globs2"));
            for (name, map, sep) in [
                ("icons", &mut out.icons, ':'),
                ("generic-icons", &mut out.generic, ':'),
                ("subclasses", &mut out.parents, ' '),
            ] {
                let text = file(name);
                let pairs = text.lines().filter_map(|l| l.split_once(sep));
                map.extend(pairs.map(|(a, b)| (a.to_string(), b.to_string())));
            }
        }
        out
    }

    fn add_globs(&mut self, text: &str) {
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let mut parts = line.splitn(4, ':');
            let (Some(weight), Some(kind), Some(glob)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            // Patterns with exact case are kept as they are: `C` is C++.
            let exact = parts.next().is_some_and(|f| f.split(',').any(|f| f == "cs"));
            let glob = if exact { glob.to_string() } else { glob.to_lowercase() };
            let weight = weight.parse().unwrap_or(50);
            let plain = |s: &str| !s.contains(['*', '?', '[']);
            let (map, key) = match (glob.strip_prefix('*'), glob.strip_suffix('*')) {
                (Some(s), _) if plain(s) => (&mut self.suffixes, s),
                (_, Some(p)) if plain(p) => {
                    self.prefixes.push((p.to_string(), kind.to_string()));
                    continue;
                }
                (None, None) if plain(&glob) => (&mut self.names, glob.as_str()),
                _ => continue,
            };
            match map.get(key) {
                Some((w, _)) if *w > weight => {}
                _ => {
                    map.insert(key.to_string(), (weight, kind.to_string()));
                }
            }
        }
    }

    fn of(&self, name: &str) -> Option<&str> {
        let lower = name.to_lowercase();
        if let Some((_, t)) = self.names.get(name).or_else(|| self.names.get(&lower)) {
            return Some(t);
        }
        // The longest suffix wins: `.tar.gz` before `.gz`. Of two as long, that
        // in the same case.
        let longest = |n: &str| {
            let mut ends = n.char_indices().map(|(i, _)| &n[i..]);
            ends.find_map(|s| Some((s.len(), self.suffixes.get(s)?)))
        };
        let hits = [longest(&lower), longest(name)].into_iter().flatten();
        if let Some((_, (_, t))) = hits.max_by_key(|h| h.0) {
            return Some(t);
        }
        self.prefixes.iter().find(|(p, _)| lower.starts_with(p)).map(|(_, t)| t.as_str())
    }

    /// Icon names for a type, from the exact one to the general one.
    fn icon_names(&self, kind: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut kind = kind;
        for _ in 0..4 {
            out.extend(self.icons.get(kind).cloned());
            out.push(kind.replace('/', "-"));
            out.extend(self.generic.get(kind).cloned());
            if let Some((media, _)) = kind.split_once('/') {
                out.push(format!("{media}-x-generic"));
            }
            match self.parents.get(kind) {
                Some(p) => kind = p,
                None => break,
            }
        }
        out
    }
}

/// The directories that every desktop knows.
fn special_dirs() -> HashMap<PathBuf, &'static str> {
    let home = home();
    let text = fs::read_to_string(config_home().join("user-dirs.dirs")).unwrap_or_default();
    let mut out = HashMap::from([(home.clone(), "user-home")]);
    for (_, k, v) in ini(&text) {
        let icon = match k {
            "XDG_DESKTOP_DIR" => "user-desktop",
            "XDG_DOWNLOAD_DIR" => "folder-download",
            "XDG_DOCUMENTS_DIR" => "folder-documents",
            "XDG_MUSIC_DIR" => "folder-music",
            "XDG_PICTURES_DIR" => "folder-pictures",
            "XDG_VIDEOS_DIR" => "folder-videos",
            "XDG_TEMPLATES_DIR" => "folder-templates",
            "XDG_PUBLICSHARE_DIR" => "folder-publicshare",
            _ => continue,
        };
        let v = v.trim_matches('"');
        let path = match v.strip_prefix("$HOME") {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => v.into(),
        };
        // A directory that is not used points to the home directory.
        out.entry(path).or_insert(icon);
    }
    out
}

impl Source {
    pub fn load(dark: bool, size: u32) -> Self {
        let data = data_dirs();
        let mut bases = vec![home().join(".icons")];
        bases.extend(data.iter().map(|d| d.join("icons")));
        let exists = |n: &str| bases.iter().any(|b| b.join(n).join("index.theme").is_file());
        let mut waiting = vec![variant(&chosen_theme(), dark, exists)];
        let mut last: Vec<String> = [variant("breeze", dark, exists), "Adwaita".into()].into();
        last.push("hicolor".into());
        let (mut seen, mut themes) = (HashSet::new(), Vec::new());
        loop {
            if waiting.is_empty() {
                if last.is_empty() {
                    break;
                }
                waiting.push(last.remove(0));
            }
            let name = waiting.remove(0);
            // It is the parent of everything but must not win over the others.
            if name == "hicolor" && !last.is_empty() || !seen.insert(name.clone()) {
                continue;
            }
            if let Some((theme, parents)) = Theme::read(&name, &bases, size as i32) {
                themes.push(theme);
                waiting.splice(0..0, parents);
            }
        }
        let loose = data.iter().map(|d| d.join("pixmaps")).filter(|d| d.is_dir()).collect();
        Self { types: Types::read(&data), themes, loose, special: special_dirs() }
    }

    pub fn has_own(&self, path: &Path, name: &str, e: &FileEntry) -> bool {
        if e.meta.kind.is_dir_like() {
            self.special.contains_key(path)
        } else {
            name.ends_with(".desktop")
        }
    }

    pub fn type_of(&self, name: &str) -> Option<Box<str>> {
        self.types.of(name).map(Into::into)
    }

    pub fn picture(&self, kind: &Kind) -> Option<Picture> {
        let names = match kind {
            Kind::Directory => vec!["folder".into(), "inode-directory".into()],
            Kind::Executable => vec!["application-x-executable".into(), "system-run".into()],
            Kind::Type(t) if t.is_empty() => vec!["unknown".into(), "text-x-generic".into()],
            Kind::Type(t) => {
                let mut names = self.types.icon_names(t);
                names.extend(["unknown".into(), "text-x-generic".into()]);
                names
            }
            Kind::Volume(kind, _) => {
                let names: &[&str] = match kind {
                    VolumeKind::Fixed | VolumeKind::Memory => &[],
                    VolumeKind::Removable => {
                        &["drive-removable-media-usb", "drive-removable-media"]
                    }
                    VolumeKind::Optical => &["media-optical", "drive-optical"],
                    VolumeKind::Network => &["folder-network", "folder-remote", "network-server"],
                    VolumeKind::Home => &["user-home", "folder-home"],
                };
                names.iter().chain(&["drive-harddisk"]).map(|n| n.to_string()).collect()
            }
            Kind::Program(p) => {
                // Usually they have the same name.
                let name = Path::new(&**p).file_name()?.to_string_lossy().into_owned();
                if self.find(&name).is_none() {
                    return find_in(&self.loose, &name).map(Picture::File);
                }
                vec![name]
            }
            Kind::Own(p) => match self.special.get(p) {
                Some(icon) => vec![icon.to_string(), "folder".into()],
                None => {
                    let icon = setting(p, "Desktop Entry", "Icon").unwrap_or_default();
                    if icon.starts_with('/') && [".svg", ".png"].iter().any(|e| icon.ends_with(e)) {
                        return Some(Picture::File(icon.into()));
                    }
                    if let Some(p) = find_in(&self.loose, &icon)
                        && self.find(&icon).is_none()
                    {
                        return Some(Picture::File(p));
                    }
                    vec![icon, "application-x-desktop".into(), "application-x-executable".into()]
                }
            },
        };
        // The whole theme first, so that the pictures look alike.
        let path = self.themes.iter().find_map(|t| names.iter().find_map(|n| t.find(n)));
        path.map(Picture::File)
    }

    fn find(&self, name: &str) -> Option<PathBuf> {
        self.themes.iter().find_map(|t| t.find(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_give_types() {
        let mut t = Types::default();
        t.add_globs(
            "# comment\n50:application/gzip:*.gz\n50:application/x-compressed-tar:*.tar.gz\n\
             50:text/x-csrc:*.c:cs\n50:text/x-c++src:*.C:cs\n50:text/x-makefile:makefile\n\
             10:text/x-readme:readme*\n40:text/other:*.rs\n60:text/rust:*.rs\n30:text/old:*.rs\n",
        );
        for (name, kind) in [
            ("a.gz", Some("application/gzip")),
            ("A.TAR.GZ", Some("application/x-compressed-tar")),
            ("a.TAR.gz", Some("application/x-compressed-tar")),
            ("x.c", Some("text/x-csrc")),
            ("x.C", Some("text/x-c++src")),
            ("Makefile", Some("text/x-makefile")),
            ("README.first", Some("text/x-readme")),
            ("main.rs", Some("text/rust")),
            ("žluť", None),
        ] {
            assert_eq!(t.of(name), kind, "{name}");
        }
        t.parents.insert("text/rust".into(), "text/plain".into());
        t.generic.insert("text/rust".into(), "text-x-script".into());
        assert_eq!(
            t.icon_names("text/rust"),
            ["text-rust", "text-x-script", "text-x-generic", "text-plain", "text-x-generic"]
        );
    }

    #[test]
    fn settings_are_read_only_from_files() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.desktop");
        fs::write(&p, "[Desktop Entry]\nIcon = x\n").unwrap();
        assert_eq!(setting(&p, "Desktop Entry", "Icon").as_deref(), Some("x"));
        fs::remove_file(&p).unwrap();
        // Would wait for somebody to write into it.
        crate::local::make_fifo(&p, 0o600).unwrap();
        assert_eq!(setting(&p, "Desktop Entry", "Icon"), None);
    }

    #[test]
    fn themes_offer_the_best_size_first() {
        let (parents, dirs) = parse_theme(
            "[Icon Theme]\nInherits=breeze,hicolor\nDirectories=a/64,a/22,a/16,a/12,s\n\
             ScaledDirectories=a/16@2x\n[a/64]\nSize=64\nType=Fixed\n[a/22]\nSize=22\nType=Fixed\n\
             [a/16]\nSize=16\nType=Fixed\n[a/16@2x]\nSize=16\nScale=2\nType=Fixed\n\
             [a/12]\nSize=12\nType=Fixed\n[s]\nSize=64\nMinSize=20\nMaxSize=256\nType=Scalable\n",
            16,
        );
        assert_eq!(parents, ["breeze", "hicolor"]);
        assert_eq!(dirs, ["a/16", "a/16@2x", "s", "a/22", "a/64", "a/12"]);
    }

    #[test]
    fn dark_and_light_variants() {
        let have = ["breeze", "breeze-dark", "Papirus", "Papirus-Dark", "Papirus-Light", "Solo"];
        let exists = |n: &str| have.contains(&n);
        for (name, dark, out) in [
            ("breeze", true, "breeze-dark"),
            ("breeze-dark", false, "breeze"),
            ("Papirus-Dark", false, "Papirus-Light"),
            ("Papirus-Light", true, "Papirus-Dark"),
            ("Solo", true, "Solo"),
        ] {
            assert_eq!(variant(name, dark, exists), out);
        }
    }

    #[test]
    fn finds_pictures_on_this_computer() {
        if !Path::new("/usr/share/mime/globs2").exists() || !Path::new("/usr/share/icons").exists()
        {
            return eprintln!("skipped: no icon theme");
        }
        let s = Source::load(false, 16);
        if s.themes.len() < 2 {
            return eprintln!("skipped: only hicolor");
        }
        for k in [Kind::Directory, Kind::Type("application/pdf".into()), Kind::Type("".into())] {
            assert!(matches!(s.picture(&k), Some(Picture::File(p)) if p.is_file()), "{k:?}");
        }
    }
}
