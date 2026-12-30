//! Marked files as a list of names, and panels that go the same way.

use crate::{Commander, commander::Goto, prelude::*};
use std::path::PathBuf;
use uc_core::{VfsError, VfsPath, text::TextEncoding};

/// Longer ones are no lists of names.
const TOO_LONG: u64 = 64 << 20;

/// One name per line, as other programs understand it.
fn list(a: &Commander) -> String {
    let end = if cfg!(windows) { "\r\n" } else { "\n" };
    a.here().targets().iter().map(|e| e.display_name() + end).collect()
}

fn mark(
    a: &mut Commander,
    side: usize,
    text: &str,
    window: &mut Window,
    cx: &mut Context<Commander>,
) {
    // Lists with whole paths are good as well, and names with quotation marks.
    let names = text.lines().map(|l| l.trim().trim_matches('"'));
    let n = a.panel_mut(side).mark_names(names);
    if n == 0 {
        info(t!("marks-none"), window, cx);
    }
    cx.notify();
}

pub fn from_clipboard(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let text = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
    mark(a, a.active, &text, window, cx);
}

pub fn to_file(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let text = list(a);
    let home = || std::env::home_dir().unwrap_or_default();
    let dir = a.local_dir(a.active).unwrap_or_else(home);
    // The system asks before it lets a file be replaced.
    let to = cx.prompt_for_new_path(&dir, Some("list.txt"));
    cx.spawn_in(window, async move |this, cx| {
        let to = match to.await {
            Ok(Ok(Some(to))) => to,
            Ok(Err(e)) => return tell(&this, cx, VfsError::io(e.to_string())),
            _ => return,
        };
        let work = blocking(move || {
            std::fs::write(&to, text).map_err(|e| VfsError::from(e).at(to.display()))
        });
        if let Err(e) = work.await {
            tell(&this, cx, e);
        }
    })
    .detach();
}

pub fn from_file(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let what = PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
    let from = cx.prompt_for_paths(what);
    // The user may go on meanwhile.
    let side = a.active;
    let place = move |a: &Commander| {
        let p = a.panel(side);
        (a.sides[side].tabs.active, p.vfs.id(), p.path.clone())
    };
    let asked = place(a);
    cx.spawn_in(window, async move |this, cx| {
        let from = match from.await {
            Ok(Ok(Some(mut l))) if !l.is_empty() => l.remove(0),
            Ok(Err(e)) => return tell(&this, cx, VfsError::io(e.to_string())),
            _ => return,
        };
        match blocking(move || read(from)).await {
            Ok(text) => {
                let _ = this.update_here(cx, |a, w, cx| match place(a) == asked {
                    true => mark(a, side, &text, w, cx),
                    false => info(t!("marks-none"), w, cx),
                });
            }
            Err(e) => tell(&this, cx, e),
        }
    })
    .detach();
}

fn read(from: PathBuf) -> uc_core::VfsResult<String> {
    use std::io::Read;
    let mut data = Vec::new();
    let open = std::fs::File::open(&from);
    open.and_then(|f| f.take(TOO_LONG + 1).read_to_end(&mut data))
        .map_err(|e| VfsError::from(e).at(from.display()))?;
    if data.len() as u64 > TOO_LONG {
        return Err(VfsError::io("too long for a list of names").at(from.display()));
    }
    let text = TextEncoding::detect(&data).decode(&data);
    Ok(text.trim_start_matches('\u{feff}').into())
}

fn tell(this: &WeakEntity<Commander>, cx: &mut AsyncWindowContext, e: VfsError) {
    let _ = this.update_here(cx, |_, w, cx| notify_error(e, w, cx));
}

/// How many times up and then where, to get from one directory to another.
fn way(from: &VfsPath, to: &VfsPath) -> Option<(usize, Vec<std::ffi::OsString>)> {
    let mut at = from.clone();
    for ups in 0.. {
        if let Some(down) = to.relative_to(&at) {
            return Some((ups, down));
        }
        at = at.parent()?;
    }
    None
}

impl Commander {
    /// The other panel goes the same way, if it can.
    pub fn go_along(
        &mut self,
        side: usize,
        from: &VfsPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let other = 1 - side;
        let (vfs, there) = self.going_to(other);
        let to = way(from, &self.panel(side).path).and_then(|(ups, down)| {
            let up = (0..ups).try_fold(there.clone(), |p, _| p.parent())?;
            Some(down.iter().fold(up, |p, n| p.join(n)))
        });
        match to {
            Some(to) if to == there => {}
            Some(to) => self.go(other, vfs, to, Goto::Along, window, cx),
            None => self.part(window, cx),
        }
    }

    /// The directories are not alike any more.
    pub fn part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.together = false;
        info(t!("sync-browsing-off"), window, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn ways_between_directories() {
        let way = |a: &str, b: &str| {
            let (ups, down) = way(&VfsPath::posix(a), &VfsPath::posix(b)).unwrap();
            let down: Vec<_> = down.iter().map(|n| n.to_string_lossy().into_owned()).collect();
            (ups, down.join("/"))
        };
        assert_eq!(way("/a", "/a/b/c"), (0, "b/c".into()));
        assert_eq!(way("/a/b", "/a"), (1, String::new()));
        assert_eq!(way("/a/b", "/a/c"), (1, "c".into()));
        assert_eq!(way("/a", "/a"), (0, String::new()));
    }
}
