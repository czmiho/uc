//! Which program should open the file.

use crate::{
    Commander,
    form::{self, Form},
    menus::{Entry, item},
    prelude::*,
};
use std::path::Path;
use uc_core::{VfsError, VfsResult};
use uc_io::{launch, programs};

fn tell(r: std::io::Result<()>, path: &Path, window: &mut Window, cx: &mut App) {
    if let Err(e) = r {
        notify_error(VfsError::from(e).at(path.display()), window, cx);
    }
}

pub fn menu(a: &mut Commander, window: &mut Window, cx: &mut Context<Commander>) {
    let side = a.active;
    let vfs = a.place(side).0;
    let Some(e) = a.here().current().cloned() else { return };
    a.with_local_copy(vfs, e, false, window, cx, move |_, path, window, cx| {
        if let Some(r) = programs::choose(path, report(window, cx)) {
            return tell(r, path, window, cx);
        }
        let path = path.to_path_buf();
        let file = path.clone();
        let work = blocking(move || VfsResult::Ok(programs::for_file(&file)));
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await.unwrap_or_default();
            let _ = this.update_here(cx, |a, window, cx| {
                let mut entries: Vec<Entry> = found
                    .into_iter()
                    .map(|p| {
                        let path = path.clone();
                        item(p.name.clone(), "", false, move |a, w, cx| {
                            tell(p.open(&path, &a.config.terminal), &path, w, cx)
                        })
                    })
                    .collect();
                if !entries.is_empty() {
                    entries.push(Entry::Separator);
                }
                entries.push(item(t!("open-with-other"), "", false, move |a, w, cx| {
                    other(a, &path, w, cx)
                }));
                let at = a.at_cursor(side, window);
                a.show_menu(at, entries, window, cx);
            });
        })
        .detach();
    });
}

fn other(a: &mut Commander, path: &Path, window: &mut Window, cx: &mut Context<Commander>) {
    let this = cx.entity();
    let path = path.to_path_buf();
    let earlier = a.earlier("open-with");
    let last = earlier.first().cloned().unwrap_or_default();
    Form::new(t!("cmd-open-with"))
        .field(form::combo("program", t!("open-with-command"), last, earlier))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, window, cx| {
            let line = v.text("program");
            if line.trim().is_empty() {
                return Err(t!("invalid-value"));
            }
            this.update(cx, |a, _| a.keep_value("open-with", line.trim()));
            tell(launch::typed(&line, &path), &path, window, cx);
            Ok(())
        });
}
