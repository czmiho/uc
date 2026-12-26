//! Changing files of others on Linux. The system asks for the password in a
//! dialog of its own (polkit); it never passes through this program.

use std::{
    io,
    path::PathBuf,
    process::{Command, Stdio},
};

/// What `find`, `chown`, `chmod` and `touch` are to do. Empty strings leave
/// that part as it is.
#[derive(Debug, Clone, Default)]
pub struct Change {
    /// `1000:1000`, `1000` or `:1000`.
    pub owner: String,
    /// As for `chmod`: `u+rw,g-w`.
    pub mode: String,
    pub dir_mode: String,
    /// Seconds since 1970.
    pub modified: Option<i64>,
    pub deep: bool,
    pub files: bool,
    pub dirs: bool,
}

/// The values come as arguments, so no name can become a command.
const SCRIPT: &str = r#"
set -e
owner=$1 mode=$2 dirmode=$3 time=$4 depth=$5 files=$6 dirs=$7
shift 7
if [ "$depth" = one ]; then set -- "$@" -maxdepth 0; fi
if [ -n "$owner" ]; then
  if [ "$files" = 1 ]; then find "$@" ! -type d -exec chown -h -- "$owner" {} +; fi
  if [ "$dirs" = 1 ]; then find "$@" -depth -type d -exec chown -h -- "$owner" {} +; fi
fi
if [ -n "$mode" ] && [ "$files" = 1 ]; then
  find "$@" ! -type d ! -type l -exec chmod -- "$mode" {} +
fi
if [ -n "$time" ] && [ "$files" = 1 ]; then find "$@" ! -type d -exec touch -h -m -d "@$time" -- {} +; fi
if [ -n "$dirmode" ] && [ "$dirs" = 1 ]; then find "$@" -depth -type d -exec chmod -- "$dirmode" {} +; fi
if [ -n "$time" ] && [ "$dirs" = 1 ]; then find "$@" -depth -type d -exec touch -h -m -d "@$time" -- {} +; fi
"#;

/// Whether the system can ask for the rights of the administrator.
pub fn available() -> bool {
    cfg!(target_os = "linux")
        && rustix::process::geteuid().as_raw() != 0
        && std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("pkexec").is_file()))
}

fn script(run: &mut Command, c: &Change, paths: &[PathBuf]) -> io::Result<()> {
    let flag = |b: bool| if b { "1" } else { "0" };
    let time = c.modified.map(|t| t.to_string()).unwrap_or_default();
    let depth = if c.deep { "all" } else { "one" };
    // The rest of the command line has its limit too.
    let bytes: usize = paths.iter().map(|p| p.as_os_str().len() + 9).sum();
    if bytes > 1_000_000 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "too many files at once"));
    }
    if paths.is_empty() || paths.iter().any(|p| !p.is_absolute()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    run.args(["-c", SCRIPT, "uc"])
        .args([&c.owner, &c.mode, &c.dir_mode, &time])
        .args([depth, flag(c.files), flag(c.dirs)])
        .args(paths)
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    Ok(())
}

fn finish(mut run: Command) -> io::Result<()> {
    let out = run.output()?;
    let text = String::from_utf8_lossy(&out.stderr);
    let text = text.lines().take(5).collect::<Vec<_>>().join("\n");
    match out.status.code() {
        Some(0) => Ok(()),
        // Codes of pkexec: the user gave up, or may not do this.
        Some(126 | 127) => Err(io::Error::new(io::ErrorKind::PermissionDenied, text)),
        _ => Err(io::Error::other(text)),
    }
}

pub fn change(c: &Change, paths: &[PathBuf]) -> io::Result<()> {
    let mut run = Command::new("pkexec");
    run.arg("/bin/sh");
    script(&mut run, c, paths)?;
    finish(run)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, path::Path};

    /// The same script without the administrator.
    #[test]
    fn script_changes_only_what_it_should() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        std::fs::create_dir_all(p("a b/in")).unwrap();
        std::fs::write(p("a b/$(touch x)"), "1").unwrap();
        std::fs::write(p("-rf"), "2").unwrap();
        std::fs::write(p("other"), "3").unwrap();
        std::os::unix::fs::symlink("../other", p("a b/link")).unwrap();
        let mode = |n: &str| std::fs::metadata(p(n)).unwrap().permissions().mode() & 0o7777;
        let old = mode("other");
        let me = rustix::process::geteuid().as_raw();
        let c = Change {
            owner: me.to_string(),
            mode: "u+rw,u-x,g-rwx,o-rwx".into(),
            dir_mode: "u+rwx,g-rwx,o-rwx".into(),
            modified: Some(1_000_000_000),
            deep: true,
            files: true,
            dirs: true,
        };
        let mut run = Command::new("/bin/sh");
        script(&mut run, &c, &[p("a b"), p("-rf")]).unwrap();
        finish(run).unwrap();
        assert_eq!((mode("a b"), mode("a b/in"), mode("a b/$(touch x)")), (0o700, 0o700, 0o600));
        assert_eq!((mode("-rf"), mode("other")), (0o600, old));
        for n in ["a b", "a b/in", "-rf"] {
            let t = std::fs::metadata(p(n)).unwrap().modified().unwrap();
            assert_eq!(t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1_000_000_000);
        }
        // Not below, and only files.
        let c =
            Change { mode: "a+r".into(), dir_mode: "a+r".into(), files: true, ..Change::default() };
        let mut run = Command::new("/bin/sh");
        script(&mut run, &c, &[p("a b"), p("-rf")]).unwrap();
        finish(run).unwrap();
        assert_eq!((mode("a b"), mode("a b/$(touch x)"), mode("-rf")), (0o700, 0o600, 0o644));
        assert!(!Path::new("x").exists());
    }
}
