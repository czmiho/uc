//! Starting other programs.

use std::{
    ffi::OsStr,
    io,
    path::Path,
    process::{Command, Stdio},
};
use uc_core::keymap::Os;

fn spawn(mut c: Command) -> io::Result<()> {
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    // Reap it, otherwise it stays as a zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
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
/// The setting may contain arguments, e.g. `code --wait`.
pub fn edit(path: &Path, configured: &str) -> io::Result<()> {
    let env = |n| std::env::var(n).ok();
    let cmd = [Some(configured.to_string()), env("VISUAL"), env("EDITOR")]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty());
    let Some(cmd) = cmd else { return open(path) };
    let parts = split_command(&cmd);
    let terminal_only = ["vi", "vim", "nvim", "nano", "mcedit", "micro", "hx", "helix"];
    let program = parts[0].clone();
    let base = Path::new(&program).file_name().unwrap_or(OsStr::new("")).to_string_lossy();
    let in_terminal = terminal_only.contains(&base.as_ref())
        || base == "emacs" && parts.iter().any(|p| p == "-nw" || p == "--no-window-system");
    if Os::CURRENT == Os::Linux && in_terminal {
        let mut c = in_linux_terminal("");
        c.args(&parts).arg(path);
        return spawn(c);
    }
    let mut c = Command::new(program);
    c.args(&parts[1..]).arg(path);
    spawn(c)
}

/// To be followed by a program and its arguments.
fn in_linux_terminal(configured: &str) -> Command {
    let t = terminal_program(configured);
    let mut c = Command::new(&t);
    c.arg(if t.ends_with("gnome-terminal") || t.ends_with("ptyxis") { "--" } else { "-e" });
    c
}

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
    let mut c = match Os::CURRENT {
        Os::Mac => {
            let mut c = Command::new("open");
            let app = if configured.is_empty() { "Terminal" } else { configured };
            c.args(["-a", app]).arg(dir);
            c
        }
        Os::Linux => Command::new(terminal_program(configured)),
        Os::Windows => {
            let mut c = Command::new("cmd");
            c.args(["/c", "start", if configured.is_empty() { "cmd" } else { configured }]);
            c
        }
    };
    c.current_dir(dir);
    spawn(c)
}

/// A terminal running `program args…` (used for SSH).
pub fn terminal_run(program: &str, args: &[String], configured: &str) -> io::Result<()> {
    let mut c;
    match Os::CURRENT {
        Os::Linux => {
            c = in_linux_terminal(configured);
            c.arg(program).args(args);
        }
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
        Os::Windows => {
            c = Command::new("cmd");
            c.args(["/c", "start", program]).args(args);
        }
    }
    spawn(c)
}

/// The command line below the panels: run through the user's shell.
pub fn shell(line: &str, dir: &Path) -> io::Result<()> {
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
    spawn(c)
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
    #[test]
    fn command_splitting() {
        assert_eq!(super::split_command("\"/a b/code\"  --wait"), ["/a b/code", "--wait"]);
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
