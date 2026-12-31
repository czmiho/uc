//! Starting other programs.

use std::{
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uc_core::keymap::Os;

fn spawn(mut c: Command) -> io::Result<()> {
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    // Reap it, otherwise it stays as a zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Start a program and do not wait for it.
pub fn program(program: &OsStr, args: &[OsString], dir: Option<&Path>) -> io::Result<()> {
    let mut c = Command::new(program);
    c.args(args);
    if let Some(d) = dir {
        c.current_dir(d);
    }
    spawn(c)
}

/// What the user has typed: a program with its arguments, then the file.
pub fn typed(line: &str, file: &Path) -> io::Result<()> {
    start(&configured_command(line), file, file.parent())
}

/// A program with its arguments, then the file.
fn start(parts: &[String], file: &Path, dir: Option<&Path>) -> io::Result<()> {
    let (name, args) = parts.split_first().ok_or(io::ErrorKind::InvalidInput)?;
    #[cfg(windows)]
    if let Some(p) = in_path(name, &["com", "exe", "bat", "cmd"]) {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new(&p);
        c.args(args).arg(file);
        if let Some(d) = dir {
            c.current_dir(d);
        }
        // Such as that of VS Code, which only starts another program.
        if p.extension().is_some_and(|e| ["cmd", "bat"].iter().any(|x| e.eq_ignore_ascii_case(x))) {
            c.creation_flags(CREATE_NO_WINDOW);
        }
        return spawn(c);
    }
    let found = if Os::CURRENT == Os::Mac { on_mac(name) } else { OnMac::Program(name.into()) };
    match found {
        OnMac::Program(p) => {
            let mut args: Vec<OsString> = args.iter().map(OsString::from).collect();
            args.push(file.into());
            program(&p, &args, dir)
        }
        OnMac::App => {
            // The name may have spaces: `Visual Studio Code`.
            let r = open_with(&parts.join(" "), &[], file);
            if r.is_ok() || args.is_empty() {
                return r;
            }
            open_with(name, args, file).or(r)
        }
    }
}

/// With an application of macOS.
fn open_with(name: &str, args: &[String], file: &Path) -> io::Result<()> {
    let mut c = Command::new("open");
    c.args(["-a", name]).arg(file);
    if !args.is_empty() {
        c.arg("--args").args(args);
    }
    // It ends at once, and only it knows whether there is such an application.
    let out = c.stdin(Stdio::null()).output()?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(io::Error::new(io::ErrorKind::NotFound, text))
}

/// Where the command line would find a program. Windows itself would look into
/// the current directory first, where anybody may have put one of that name,
/// and knows only those that end with `.exe`. `ends` are those to be found.
#[cfg(windows)]
fn in_path(program: &str, ends: &[&str]) -> Option<PathBuf> {
    if program.contains(['/', '\\', ':']) {
        return None;
    }
    let end = Path::new(program).extension();
    let whole = end.is_some_and(|e| ends.iter().any(|x| e.eq_ignore_ascii_case(x)));
    let names: Vec<_> = match whole {
        true => vec![program.to_string()],
        false => ends.iter().map(|e| format!("{program}.{e}")).collect(),
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .flat_map(|d| names.iter().map(move |n| d.join(n)).collect::<Vec<_>>())
        // Programs of the store are links that cannot be followed.
        .find(|p| p.symlink_metadata().is_ok_and(|m| !m.is_dir()))
}

enum OnMac {
    Program(OsString),
    App,
}

fn is_app(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e == "app")
}

/// A program started from the Finder does not know the paths of the user, such
/// as those of Homebrew. What is not there either is the name of an application.
fn on_mac(name: &str) -> OnMac {
    static PATHS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    if is_app(name) {
        return OnMac::App;
    }
    if name.contains('/') {
        return OnMac::Program(name.into());
    }
    let find = |paths: &[PathBuf]| paths.iter().map(|d| d.join(name)).find(|p| p.is_file());
    let own = std::env::var_os("PATH").unwrap_or_default();
    find(&std::env::split_paths(&own).collect::<Vec<_>>())
        .or_else(|| {
            find(PATHS.get_or_init(|| {
                let mut c = Command::new(std::env::var_os("SHELL").unwrap_or("/bin/sh".into()));
                let out = c.args(["-l", "-c", "printenv PATH"]).stdin(Stdio::null()).output();
                let out = out.map(|o| o.stdout).unwrap_or_default();
                // Before it may come a greeting.
                let text = String::from_utf8_lossy(&out);
                let line = text.lines().last().unwrap_or_default();
                std::env::split_paths(line).collect()
            }))
        })
        .map_or(OnMac::App, |p| OnMac::Program(p.into()))
}

/// Open with the default application.
pub fn open(path: &Path) -> io::Result<()> {
    let mut c = opener();
    c.arg(path);
    if let Some(d) = path.parent() {
        c.current_dir(d);
    }
    spawn(c)
}

fn opener() -> Command {
    match Os::CURRENT {
        Os::Mac => Command::new("open"),
        Os::Linux => Command::new("xdg-open"),
        Os::Windows => {
            let mut c = Command::new("rundll32");
            c.arg("url.dll,FileProtocolHandler");
            c
        }
    }
}

/// F4: the configured editor, `$VISUAL`, `$EDITOR`, then the default program.
/// The setting may contain arguments, e.g. `code --wait`. Some editors need a
/// `terminal`, which may be configured as well.
pub fn edit(path: &Path, configured: &str, terminal: &str) -> io::Result<()> {
    let env = |n| std::env::var(n).ok();
    let cmd = [Some(configured.to_string()), env("VISUAL"), env("EDITOR")]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty());
    run_with(path, &cmd.unwrap_or_default(), terminal)
}

/// Alt+F3: the configured viewer, or the default program.
pub fn view(path: &Path, configured: &str, terminal: &str) -> io::Result<()> {
    run_with(path, configured, terminal)
}

fn run_with(path: &Path, cmd: &str, terminal: &str) -> io::Result<()> {
    if cmd.trim().is_empty() {
        return open(path);
    }
    let parts = configured_command(cmd);
    let terminal_only = ["vi", "vim", "nvim", "nano", "mcedit", "micro", "hx", "helix", "less"];
    let program = parts[0].clone();
    let base = Path::new(&program).file_stem().unwrap_or(OsStr::new("")).to_string_lossy();
    let in_terminal = terminal_only.contains(&base.as_ref())
        || base == "emacs" && parts.iter().any(|p| p == "-nw" || p == "--no-window-system");
    let mut args = parts[1..].to_vec();
    // Paths that are no text go to a program directly.
    if in_terminal && let Some(p) = path.to_str() {
        args.push(p.into());
        return terminal_run(&program, &args, terminal);
    }
    start(&parts, path, None)
}

/// To be followed by a program and its arguments.
#[cfg(not(windows))]
fn in_linux_terminal(configured: &str) -> Command {
    let t = terminal_program(configured);
    let mut c = Command::new(&t[0]);
    c.args(&t[1..]).arg(before_program(&t[0]));
    c
}

/// The option of a terminal that takes all the rest as a program with its
/// arguments. After `-e` some of them want everything in one word.
#[cfg(not(windows))]
fn before_program(terminal: &str) -> &'static str {
    let name = Path::new(terminal).file_name().and_then(OsStr::to_str).unwrap_or_default();
    match name {
        "gnome-terminal" | "ptyxis" => "--",
        "xfce4-terminal" | "mate-terminal" => "-x",
        _ => "-e",
    }
}

#[cfg(not(windows))]
fn terminal_program(configured: &str) -> Vec<String> {
    if !configured.trim().is_empty() {
        return configured_command(configured);
    }
    if let Some(t) = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty()) {
        return configured_command(&t);
    }
    let known = ["konsole", "gnome-terminal", "ptyxis", "xfce4-terminal", "kitty", "alacritty"];
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found =
        known.into_iter().find(|t| std::env::split_paths(&path).any(|d| d.join(t).is_file()));
    vec![found.unwrap_or("x-terminal-emulator").into()]
}

pub fn terminal(dir: &Path, configured: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
        let line = match configured.trim() {
            "" => vec![std::env::var("ComSpec").unwrap_or("cmd".into())],
            c => configured_command(c),
        };
        let name = Path::new(&line[0]).file_stem().unwrap_or_default();
        if on_network(dir)
            && line.len() == 1
            && name.eq_ignore_ascii_case("cmd")
            && let Some(d) = dir.to_str().and_then(|d| quote_for(d, true))
        {
            // It would start in the directory of Windows instead.
            return new_console(&line[0], &format!("/k pushd {d}"), None);
        }
        new_console(&line[0], &windows_line(&line[1..]), Some(dir))
    }
    #[cfg(not(windows))]
    spawn(terminal_in(dir, configured))
}

#[cfg(not(windows))]
fn terminal_in(dir: &Path, configured: &str) -> Command {
    let mut c = match Os::CURRENT {
        Os::Mac => {
            let mut c = Command::new("open");
            let app = if configured.is_empty() { "Terminal" } else { configured };
            c.args(["-a", app]).arg(dir);
            c
        }
        _ => {
            let t = terminal_program(configured);
            let mut c = Command::new(&t[0]);
            c.args(&t[1..]);
            c
        }
    };
    c.current_dir(dir);
    c
}

/// A terminal running `program args…`.
#[cfg(windows)]
pub fn terminal_run(program: &str, args: &[String], _configured: &str) -> io::Result<()> {
    new_console(program, &windows_line(args), None)
}

/// A program in a window of its own. Never through `cmd`: it has other rules for
/// quotes, and names from a server would become commands of this computer.
#[cfg(windows)]
fn new_console(program: &str, args: &str, dir: Option<&Path>) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide = |s: &OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
    // A batch file would be carried out by `cmd`.
    let found = in_path(program, &["com", "exe"]);
    if found.is_none() && !program.contains(['/', '\\', ':']) {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("{program} not found")));
    }
    let program = wide(found.as_deref().map_or(OsStr::new(program), Path::as_os_str));
    let args = wide(OsStr::new(args));
    let dir = dir.map(|d| wide(d.as_os_str()));
    let dir = dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr());
    // SAFETY: all texts end with zero and live until the end of the call.
    let r = unsafe {
        let (none, no_verb) = (std::ptr::null_mut(), std::ptr::null());
        ShellExecuteW(none, no_verb, program.as_ptr(), args.as_ptr(), dir, SW_SHOWNORMAL)
    };
    // Up to 32 these are errors, and mostly the usual ones.
    if r as usize > 32 { Ok(()) } else { Err(io::Error::from_raw_os_error(r as usize as i32)) }
}

/// Arguments as programs on Windows take them apart again.
#[cfg(any(windows, test))]
fn windows_line(args: &[String]) -> String {
    let mut line = String::new();
    for a in args {
        if !line.is_empty() {
            line.push(' ');
        }
        if !a.is_empty() && !a.contains([' ', '\t', '\n', '"']) {
            line.push_str(a);
            continue;
        }
        line.push('"');
        let mut slashes = 0;
        for c in a.chars() {
            // Only before a quote do they have a meaning.
            if c == '"' {
                line.extend(std::iter::repeat_n('\\', slashes + 1));
            }
            slashes = if c == '\\' { slashes + 1 } else { 0 };
            line.push(c);
        }
        line.extend(std::iter::repeat_n('\\', slashes));
        line.push('"');
    }
    line
}

/// A terminal running `program args…`.
#[cfg(not(windows))]
pub fn terminal_run(program: &str, args: &[String], configured: &str) -> io::Result<()> {
    let mut c;
    match Os::CURRENT {
        Os::Mac => {
            let line = std::iter::once(program)
                .chain(args.iter().map(String::as_str))
                .map(|a| format!("'{}'", a.replace('\'', r"'\''")))
                .collect::<Vec<_>>()
                .join(" ");
            let quoted = line.replace('\\', r"\\").replace('"', "\\\"");
            c = Command::new("osascript");
            c.arg("-e").arg(format!("tell application \"Terminal\" to do script \"{quoted}\""));
        }
        _ => {
            c = in_linux_terminal(configured);
            c.arg(program).args(args);
        }
    }
    spawn(c)
}

/// The command line below the panels: run through the user's shell.
pub fn shell(line: &str, dir: &Path) -> io::Result<()> {
    shell_with(line, dir, &[])
}

/// `\\server\share\…`, which `cmd` cannot start in.
pub fn on_network(dir: &Path) -> bool {
    use std::path::{Component, Prefix};
    let first = dir.components().next();
    matches!(first, Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::UNC(..)))
}

fn shell_with(line: &str, dir: &Path, files: &[OsString]) -> io::Result<()> {
    #[cfg(windows)]
    let mut c = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        // It has no window of its own, and an empty one would only be closed
        // by the user, together with the program that works there.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
        // The usual escaping of quotes is not what `cmd` understands.
        if on_network(dir) {
            // `cmd` would start in the directory of Windows instead. This gives
            // the share a letter for a while.
            c.env("UC_DIR", dir).env("UC_LINE", line);
            // The line gets a shell of its own, as `for` and `if` would take
            // `popd` for a part of them. With `!` it comes there as it is.
            let enter = "pushd \"!UC_DIR!\" || exit 1";
            let run = "cmd /d /s /c \"!UC_LINE!\"";
            c.raw_arg(format!("/d /v:on /s /c \"{enter} & {run} & popd\""));
        } else {
            c.raw_arg(format!("/d /s /c \"{line}\"")).current_dir(dir);
        }
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = Command::new(std::env::var_os("SHELL").unwrap_or("/bin/sh".into()));
        // A program started from the Finder does not know the paths of the user,
        // such as those of Homebrew. A login shell does.
        if Os::CURRENT == Os::Mac {
            c.arg("-l");
        }
        c.args(["-c", line]).current_dir(dir);
        c
    };
    c.envs(files.iter().enumerate().map(|(i, f)| (variable(i), f)));
    spawn(c)
}

fn variable(i: usize) -> String {
    format!("UC_FILE_{i}")
}

/// What `%P`, `%T`, `%N` and `%S` in the command of a button mean.
#[derive(Debug, Default)]
pub struct Files {
    /// Directories of this panel and of the other one.
    pub here: Option<PathBuf>,
    pub there: Option<PathBuf>,
    /// The file under the cursor.
    pub current: Option<PathBuf>,
    /// The marked ones, or that under the cursor.
    pub marked: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Missing {
    /// The panel shows a place that is not on this computer.
    Place,
    File,
    /// `cmd` has no way to write the name.
    Name,
}

/// Run the command of a button.
pub fn button(line: &str, files: &Files, dir: &Path) -> Result<io::Result<()>, Missing> {
    let (line, values) = fill_in(line, files, dir, cfg!(windows))?;
    Ok(shell_with(&line, dir, &values))
}

/// Puts files into a command. A name must never become a part of the command,
/// whatever quotes there are around it. So a shell of Unix gets variables and
/// their values; `cmd` replaces variables too early for that, but there no name
/// contains a quote.
fn fill_in(
    line: &str,
    files: &Files,
    dir: &Path,
    windows: bool,
) -> Result<(String, Vec<OsString>), Missing> {
    let text: Vec<char> = line.chars().collect();
    // `%PATH%` is a variable of Windows, `%P%N` are two of ours.
    let sign = |i: usize| {
        let c = text.get(i + 1).filter(|c| text[i] == '%' && "PTNS".contains(**c))?;
        let ends = text.get(i + 2).is_none_or(|n| !n.is_alphanumeric() && *n != '_');
        ends.then_some(*c)
    };
    let (mut out, mut values, mut quote, mut i) = (String::new(), Vec::new(), None, 0);
    while i < text.len() {
        let Some(first) = sign(i) else {
            let c = text[i];
            match (c, quote) {
                ('%', _) if text.get(i + 1) == Some(&'%') && !windows => i += 1,
                // The next one is nothing special.
                ('\\', None | Some('"')) if !windows => {
                    out.push(c);
                    i += 1;
                    if let Some(next) = text.get(i) {
                        out.push(*next);
                    }
                    i += 1;
                    continue;
                }
                ('"', None) => quote = Some(c),
                ('\'', None) if !windows => quote = Some(c),
                (_, Some(q)) if q == c => quote = None,
                _ => {}
            }
            out.push(c);
            i += 1;
            continue;
        };
        i += 2;
        // A directory and what follows are one path.
        let (base, what) = match first {
            'P' | 'T' => {
                let base = if first == 'P' { &files.here } else { &files.there };
                let next = text.get(i).and_then(|_| sign(i)).filter(|c| "NS".contains(*c));
                i += if next.is_some() { 2 } else { 0 };
                (Some(base.as_ref().ok_or(Missing::Place)?), next)
            }
            c => (None, Some(c)),
        };
        let list: Vec<&PathBuf> = match what {
            Some('N') => files.current.iter().collect(),
            Some(_) => files.marked.iter().collect(),
            None => Vec::new(),
        };
        if what.is_some() && list.is_empty() {
            return Err(if files.here.is_none() { Missing::Place } else { Missing::File });
        }
        let word = |p: &PathBuf| -> OsString {
            let name = p.file_name().unwrap_or(p.as_os_str());
            match base {
                Some(b) if first == 'T' => b.join(name).into(),
                // A name alone is found only where the program starts.
                None if p.parent() == Some(dir) && !on_network(dir) => {
                    // Otherwise it would be an option.
                    let option = name.as_encoded_bytes().starts_with(b"-");
                    if option { Path::new(".").join(name).into() } else { name.into() }
                }
                _ => p.into(),
            }
        };
        let words: Vec<OsString> = match (what, base) {
            (None, Some(b)) => vec![b.into()],
            _ => list.into_iter().map(word).collect(),
        };
        for (n, w) in words.into_iter().enumerate() {
            let q = quote.map(String::from).unwrap_or_default();
            // Each one is a word of its own.
            if n > 0 {
                out += &format!("{q} {q}");
            }
            if !windows {
                out += &format!("{q}\"${}\"{q}", variable(values.len()));
                values.push(w);
                continue;
            }
            let w = w.to_str().ok_or(Missing::Name)?;
            match quote {
                // Inside of quotes there is no way to write this sign.
                Some(_) if w.contains(['"', '%']) => return Err(Missing::Name),
                Some(q) => {
                    out += w;
                    // Programs read `\"` as a quote inside of the word.
                    if w.ends_with('\\') && text.get(i) == Some(&q) {
                        out.push('.');
                    }
                }
                None => {
                    let q = quote_for(w, true).ok_or(Missing::Name)?;
                    out += &q.strip_suffix("\\\"").map_or(q.clone(), |s| format!("{s}\\.\""));
                }
            }
        }
    }
    Ok((out, values))
}

/// The program that a command starts, for its picture.
pub fn program_of(line: &str) -> String {
    let mut rest = line.trim_start();
    let mut word = || {
        let end = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => rest[1..].find(q).map(|i| i + 2),
            _ => rest.find(char::is_whitespace),
        };
        let (w, tail) = rest.split_at(end.unwrap_or(rest.len()));
        rest = tail.trim_start();
        unquote(w)
    };
    let first = word();
    // Programs of macOS are directories.
    if first == "open" && word() == "-a" { word() } else { first }
}

/// A command that opens the file, or goes to the directory. `None` when there
/// is no way to write its name.
pub fn command_for(path: &Path) -> Option<String> {
    let name = quote(path.to_str()?)?;
    if path.is_dir() && !crate::is_package(path) {
        return Some(format!("cd {name}"));
    }
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        path.metadata().is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    };
    #[cfg(windows)]
    let executable = true;
    // See `fill_in`.
    let name = if cfg!(windows) { name } else { name.replace('%', "%%") };
    Some(match Os::CURRENT {
        Os::Mac if path.extension().is_some_and(|e| e == "app") => format!("open -a {name}"),
        _ if executable => name,
        Os::Mac => format!("open {name}"),
        _ => format!("xdg-open {name}"),
    })
}

/// A file name as one harmless word for [`shell`]. `None` when `cmd` has no
/// way to write it; only names from other systems are like that.
pub fn quote(name: &str) -> Option<String> {
    quote_for(name, cfg!(windows))
}

fn quote_for(name: &str, windows: bool) -> Option<String> {
    if windows && name.contains(|c: char| c == '"' || c.is_control()) {
        return None;
    }
    // Otherwise it would be an option.
    let s = if name.starts_with('-') { format!("./{name}") } else { name.to_string() };
    let plain = |c: char| c.is_alphanumeric() || "_-./+:@".contains(c) || (windows && c == '\\');
    Some(if !s.is_empty() && s.chars().all(plain) {
        s
    } else if windows {
        // Variables are replaced even between quotes; with this no such name exists.
        format!("\"{}\"", s.replace('%', "\"^%\""))
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    })
}

/// The word that [`quote`] made, or typed in simple quotes of either sort.
pub fn unquote(s: &str) -> String {
    let inside = |q: char| s.strip_prefix(q).and_then(|s| s.strip_suffix(q));
    if let Some(s) = inside('\'') {
        s.replace(r"'\''", "'")
    } else if let Some(s) = inside('"') {
        s.replace("\"^%\"", "%")
    } else {
        s.to_string()
    }
}

/// A program from the settings and its arguments. A path with spaces needs no
/// quotes when it is all there is.
fn configured_command(s: &str) -> Vec<String> {
    let p = Path::new(s.trim());
    // Programs of macOS are directories.
    let whole = p.is_file() || is_app(s.trim()) && p.is_dir();
    if whole { vec![s.trim().into()] } else { split_command(s) }
}

/// Minimal word splitting with double quotes.
fn split_command(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut q) = (Vec::new(), String::new(), false);
    for c in s.trim().chars() {
        match c {
            '"' => q = !q,
            ' ' if !q => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Files, Missing, fill_in, program_of};
    use std::path::Path;

    #[cfg(unix)]
    fn files() -> Files {
        Files {
            here: Some("/a b".into()),
            there: Some("/c".into()),
            current: Some("/a b/x y.txt".into()),
            marked: vec!["/a b/-r".into(), "/a b/$(z)'\".txt".into()],
        }
    }

    #[test]
    #[cfg(unix)]
    fn files_in_commands_of_buttons() {
        use std::ffi::OsString;
        let fill = |line: &str| fill_in(line, &files(), Path::new("/a b"), false);
        let v = |s: &str| s.replace('#', "UC_FILE_");
        for (line, command, values) in [
            ("gimp %N", r#"gimp "$#0""#, &["x y.txt"] as &[&str]),
            ("x --a=\"%N\"", "x --a=\"\"\"$#0\"\"\"", &["x y.txt"]),
            ("x '%P%N' %T", r#"x ''"$#0"'' "$#1""#, &["/a b/x y.txt", "/c"]),
            ("x %T%N", r#"x "$#0""#, &["/c/x y.txt"]),
            ("x %P/z", r#"x "$#0"/z"#, &["/a b"]),
            // Not an option, and not a command.
            ("rm %S", r#"rm "$#0" "$#1""#, &["./-r", "$(z)'\".txt"]),
            (r#"x \"%N"#, r#"x \""$#0""#, &["x y.txt"]),
            ("date +%Y %PATH% 100%% %n", "date +%Y %PATH% 100% %n", &[]),
        ] {
            let values = values.iter().map(OsString::from).collect::<Vec<_>>();
            assert_eq!(fill(line), Ok((v(command), values)), "{line}");
        }
        let elsewhere = fill_in("x %N", &files(), Path::new("/"), false).unwrap();
        assert_eq!(elsewhere.1, ["/a b/x y.txt"]);
        let none = Files::default();
        assert_eq!(fill_in("x %S", &none, Path::new("/"), false), Err(Missing::Place));
        let empty = Files { here: Some("/".into()), ..Files::default() };
        assert_eq!(fill_in("x %N", &empty, Path::new("/"), false), Err(Missing::File));
        assert!(fill_in("ls", &none, Path::new("/"), false).is_ok());
    }

    #[test]
    fn files_in_commands_of_windows() {
        let f = Files {
            here: Some("d".into()),
            current: Some("d/a & b".into()),
            marked: vec!["d/a & b".into(), "d/c".into()],
            ..Files::default()
        };
        let fill = |line: &str| fill_in(line, &f, Path::new("d"), true).map(|(line, _)| line);
        assert_eq!(fill("x.exe %N").unwrap(), r#"x.exe "a & b""#);
        assert_eq!(fill(r#""C:\p f\x.exe" "%S""#).unwrap(), r#""C:\p f\x.exe" "a & b" "c""#);
        assert_eq!(fill("%SystemRoot%\\x %S").unwrap(), r#"%SystemRoot%\x "a & b" c"#);
        // A quote after `\` would belong to the name.
        let root = Files {
            here: Some(r"D:\".into()),
            there: Some(r"\\n\a b\".into()),
            ..Files::default()
        };
        let fill = |line: &str| fill_in(line, &root, Path::new("d"), true).unwrap().0;
        assert_eq!(fill(r#"x "%P" %P "%P\y""#), r#"x "D:\." D:\ "D:\\y""#);
        assert_eq!(fill("x %T y"), r#"x "\\n\a b\." y"#);
        let odd = Files { current: Some("d/%A%".into()), ..Files::default() };
        assert_eq!(fill_in("x \"%N\"", &odd, Path::new("d"), true), Err(Missing::Name));
        assert_eq!(fill_in("x %N", &odd, Path::new("d"), true).unwrap().0, r#"x ""^%"A"^%"""#);
    }

    #[test]
    #[cfg(windows)]
    fn commands_work_in_network_directories() {
        let d = tempfile::tempdir().unwrap();
        let local = d.path().canonicalize().unwrap();
        let local = local.to_str().unwrap().trim_start_matches(r"\\?\");
        // The share for administrators is not everywhere.
        let dir = std::path::PathBuf::from(format!(r"\\localhost\{}", local.replacen(':', "$", 1)));
        if std::fs::write(dir.join("a & b.txt"), "text").is_err() {
            return;
        }
        let f = Files { current: Some(dir.join("a & b.txt")), ..Files::default() };
        let wait = |n: &str| {
            for _ in 0..100 {
                if d.path().join(n).exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        };
        super::button("copy %N one & copy \"a & b.txt\" two", &f, &dir).unwrap().unwrap();
        wait("two");
        super::shell("for %f in (one two) do copy \"%f\" \"%f!\"", &dir).unwrap();
        wait("two!");
        std::thread::sleep(std::time::Duration::from_millis(300));
        for n in ["one", "two", "one!", "two!"] {
            assert_eq!(std::fs::read(d.path().join(n)).unwrap(), b"text", "{n}");
        }
    }

    #[test]
    fn programs_in_settings() {
        use super::configured_command;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a b.exe");
        std::fs::write(&p, "").unwrap();
        let p = p.to_str().unwrap();
        assert_eq!(configured_command(&format!(" {p} ")), [p]);
        assert_eq!(configured_command(&format!("\"{p}\" -x")), [p, "-x"]);
        assert_eq!(configured_command("kitty --single-instance"), ["kitty", "--single-instance"]);
    }

    /// As on the command line, not only `.exe`.
    #[test]
    #[cfg(windows)]
    fn programs_in_the_path() {
        use super::in_path;
        const ALL: &[&str] = &["com", "exe", "bat", "cmd"];
        let end = |n: &str| Some(in_path(n, ALL)?.extension()?.to_string_lossy().to_lowercase());
        assert_eq!(end("cmd").as_deref(), Some("exe"));
        assert_eq!(end("notepad.exe").as_deref(), Some("exe"));
        // A script that comes with Windows.
        assert_eq!(end("winrm").as_deref(), Some("cmd"));
        assert!(in_path("winrm", &["com", "exe"]).is_none());
        assert!(in_path("no such program", ALL).is_none() && in_path(r"C:\a", ALL).is_none());
    }

    /// Programs by their name, and what is not one is an application.
    #[test]
    #[cfg(target_os = "macos")]
    fn programs_and_applications() {
        use super::{OnMac, configured_command, on_mac};
        let program = |n: &str| match on_mac(n) {
            OnMac::Program(p) => Some(p),
            OnMac::App => None,
        };
        assert_eq!(program("ls").unwrap(), "/bin/ls");
        assert_eq!(program("/a/b").unwrap(), "/a/b");
        assert!(program("TextEdit").is_none() && program("/x/A B.app").is_none());
        let d = tempfile::tempdir().unwrap();
        let app = d.path().join("A B.app");
        std::fs::create_dir(&app).unwrap();
        assert_eq!(configured_command(app.to_str().unwrap()), [app.to_str().unwrap()]);
        let e = super::typed("No such application", d.path()).unwrap_err();
        assert!(e.to_string().contains("No such application"), "{e}");
    }

    #[test]
    #[cfg(not(windows))]
    fn programs_in_terminals() {
        use super::before_program;
        assert_eq!(before_program("/usr/bin/xfce4-terminal"), "-x");
        assert_eq!(before_program("gnome-terminal"), "--");
        assert_eq!(before_program("konsole"), "-e");
    }

    /// The shell itself must agree.
    #[test]
    #[cfg(unix)]
    fn names_never_become_commands() {
        let line = r#"printf '%%s\n' %S "%S" '%S' "a$(printf "%S")b""#;
        let (line, values) = fill_in(line, &files(), Path::new("/a b"), false).unwrap();
        for shell in ["sh", "bash", "zsh", "fish"] {
            let mut c = std::process::Command::new(shell);
            c.args(["-c", &line]);
            c.envs(values.iter().enumerate().map(|(i, v)| (super::variable(i), v)));
            let Ok(out) = c.output() else { continue };
            let text = String::from_utf8(out.stdout).unwrap();
            let lines: Vec<_> = text.lines().take(6).collect();
            assert_eq!(lines, ["./-r", "$(z)'\".txt"].repeat(3), "{shell} {line}");
            assert!(!String::from_utf8_lossy(&out.stderr).contains("not found"), "{shell}");
        }
    }

    #[test]
    fn programs_of_commands() {
        for (line, program) in [
            ("gimp %S", "gimp"),
            ("'/a b/c' x", "/a b/c"),
            (r#""C:\a b\c.exe""#, r"C:\a b\c.exe"),
            ("open -a '/A B.app' %S", "/A B.app"),
            ("open x", "open"),
            ("", ""),
        ] {
            assert_eq!(program_of(line), program);
        }
    }

    #[test]
    fn command_splitting() {
        assert_eq!(super::split_command("\"/a b/code\"  --wait"), ["/a b/code", "--wait"]);
    }

    /// Whatever is in a name, it stays one argument.
    #[test]
    fn arguments_on_windows() {
        let args =
            [r"a", "", "a b", r#"cd '/tmp/a"&calc&"' && exec "$SHELL" -l"#, r"c:\d e\", r#"\\""#]
                .map(String::from);
        let line = super::windows_line(&args);
        assert_eq!(
            line,
            r#"a "" "a b" "cd '/tmp/a\"&calc&\"' && exec \"$SHELL\" -l" "c:\d e\\" "\\\\\"""#
        );
        #[cfg(windows)]
        {
            use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};
            let wide: Vec<u16> = format!("x {line}\0").encode_utf16().collect();
            let mut n = 0;
            // SAFETY: the list has `n` texts, each of them ends with zero.
            let got: Vec<String> = unsafe {
                let list = CommandLineToArgvW(wide.as_ptr(), &mut n);
                let text = |i: usize| {
                    let p = *list.add(i);
                    let len = (0..).take_while(|k| *p.add(*k) != 0).count();
                    String::from_utf16(std::slice::from_raw_parts(p, len)).unwrap()
                };
                let got = (1..n as usize).map(text).collect();
                LocalFree(list.cast());
                got
            };
            assert_eq!(got, args);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_program_starts_in_the_directory_with_its_arguments() {
        use std::time::{Duration, Instant};
        let d = tempfile::tempdir().unwrap();
        // Must not be taken instead of the real one.
        std::fs::write(d.path().join("powershell.exe"), "no program").unwrap();
        let text = r#"a"&calc&" %PATH% \"#;
        let command =
            format!("[IO.File]::WriteAllText(\"$pwd\\part\", '{text}'); Rename-Item part out");
        let args = ["-NoProfile", "-Command", &command].map(String::from);
        super::new_console("powershell", &super::windows_line(&args), Some(d.path())).unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        while !d.path().join("out").exists() {
            assert!(Instant::now() < end, "nothing has started");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(std::fs::read_to_string(d.path().join("out")).unwrap(), text);
        assert!(super::new_console("no-such-program", "", None).is_err());
    }

    #[test]
    fn names_for_the_shell() {
        use super::{quote_for, unquote};
        for n in ["a.txt", "a b", "$(id)", "it's", "x;y", "-rf", "`w`", "\"q\"", "ě š", "a\nb"] {
            let q = quote_for(n, false).unwrap();
            let want = if n == "-rf" { "./-rf" } else { n };
            assert_eq!(unquote(&q), want);
            #[cfg(unix)]
            {
                let c = format!("printf %s {q}");
                let o = std::process::Command::new("sh").args(["-c", &c]).output().unwrap();
                assert_eq!(String::from_utf8(o.stdout).unwrap(), want);
            }
        }
        let windows = |n| quote_for(n, true);
        assert_eq!(windows(r"C:\a.txt").as_deref(), Some(r"C:\a.txt"));
        assert_eq!(windows("a&b 100%x").as_deref(), Some("\"a&b 100\"^%\"x\""));
        assert_eq!(windows("x\" & echo TEST & rem "), None);
        assert_eq!(unquote("\"a b\""), "a b");
    }
}
