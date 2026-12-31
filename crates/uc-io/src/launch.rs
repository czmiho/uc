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
    let parts = split_command(line);
    let (p, args) = parts.split_first().ok_or(io::ErrorKind::InvalidInput)?;
    let mut args: Vec<OsString> = args.iter().map(OsString::from).collect();
    args.push(file.into());
    program(p.as_ref(), &args, file.parent())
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
    let parts = split_command(cmd);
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
    let mut c = Command::new(program);
    c.args(&args).arg(path);
    spawn(c)
}

/// To be followed by a program and its arguments.
#[cfg(not(windows))]
fn in_linux_terminal(configured: &str) -> Command {
    let t = terminal_program(configured);
    let mut c = Command::new(&t);
    c.arg(if t.ends_with("gnome-terminal") || t.ends_with("ptyxis") { "--" } else { "-e" });
    c
}

#[cfg(not(windows))]
fn terminal_program(configured: &str) -> String {
    if !configured.trim().is_empty() {
        return configured.trim().into();
    }
    if let Some(t) = std::env::var("TERMINAL").ok().filter(|t| !t.is_empty()) {
        return t;
    }
    let known = ["konsole", "gnome-terminal", "ptyxis", "xfce4-terminal", "kitty", "alacritty"];
    let path = std::env::var_os("PATH").unwrap_or_default();
    known
        .into_iter()
        .find(|t| std::env::split_paths(&path).any(|d| d.join(t).is_file()))
        .unwrap_or("x-terminal-emulator")
        .into()
}

pub fn terminal(dir: &Path, configured: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
        let line = match configured.trim() {
            "" => vec![std::env::var("ComSpec").unwrap_or("cmd".into())],
            // Without quotes, too.
            c if Path::new(c).is_file() => vec![c.into()],
            c => split_command(c),
        };
        new_console(&line[0], &line[1..], Some(dir))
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
        _ => Command::new(terminal_program(configured)),
    };
    c.current_dir(dir);
    c
}

/// A terminal running `program args…`.
#[cfg(windows)]
pub fn terminal_run(program: &str, args: &[String], _configured: &str) -> io::Result<()> {
    new_console(program, args, None)
}

/// A program in a window of its own. Never through `cmd`: it has other rules for
/// quotes, and names from a server would become commands of this computer.
#[cfg(windows)]
fn new_console(program: &str, args: &[String], dir: Option<&Path>) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide = |s: &OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
    // Windows would look into the directory first, where anybody may have put
    // a program of that name.
    let mut found = None;
    if !program.contains(['/', '\\', ':']) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        found = std::env::split_paths(&path)
            .filter(|d| d.is_absolute())
            .flat_map(|d| [d.join(program), d.join(format!("{program}.exe"))])
            // Programs of the store are links that cannot be followed.
            .find(|p| p.symlink_metadata().is_ok_and(|m| !m.is_dir()));
        if found.is_none() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{program} not found")));
        }
    }
    let program = wide(found.as_deref().map_or(OsStr::new(program), Path::as_os_str));
    let args = wide(OsStr::new(&windows_line(args)));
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

fn shell_with(line: &str, dir: &Path, files: &[OsString]) -> io::Result<()> {
    #[cfg(windows)]
    let mut c = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        // The usual escaping of quotes is not what `cmd` understands.
        c.raw_arg(format!("/d /s /c \"{line}\""));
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
        c.args(["-c", line]);
        c
    };
    c.current_dir(dir);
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
                None if p.parent() == Some(dir) => {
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
                Some(_) => out += w,
                None => out += &quote_for(w, true).ok_or(Missing::Name)?,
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
        let odd = Files { current: Some("d/%A%".into()), ..Files::default() };
        assert_eq!(fill_in("x \"%N\"", &odd, Path::new("d"), true), Err(Missing::Name));
        assert_eq!(fill_in("x %N", &odd, Path::new("d"), true).unwrap().0, r#"x ""^%"A"^%"""#);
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
        super::new_console("powershell", &args, Some(d.path())).unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        while !d.path().join("out").exists() {
            assert!(Instant::now() < end, "nothing has started");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(std::fs::read_to_string(d.path().join("out")).unwrap(), text);
        assert!(super::new_console("no-such-program", &[], None).is_err());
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
