//! How many files there are and how much space they take, counted while the
//! user already reads or types something else.

use crate::prelude::*;
use std::time::{Duration, Instant};
use uc_core::{FileEntry, VfsRef, format};
use uc_ops::walk::{self, Totals};

pub struct TotalsView {
    totals: Totals,
    /// Also what the files take on the disk.
    disk: bool,
    done: bool,
    _work: Work,
}

impl TotalsView {
    pub fn new(vfs: VfsRef, items: Vec<FileEntry>, disk: bool, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let work = Work::default();
            let ctx = work.ctx();
            let (tx, rx) = async_channel::bounded(1);
            let count = blocking(move || {
                let mut last = Instant::now();
                walk::totals(&*vfs, items, disk, &mut |t| {
                    if last.elapsed() > Duration::from_millis(150) {
                        last = Instant::now();
                        let _ = tx.try_send(*t);
                    }
                    ctx.check()
                })
            });
            cx.spawn(async move |this, cx| {
                while let Ok(t) = rx.recv().await {
                    let shown = this.update(cx, |v: &mut Self, cx| {
                        v.totals = t;
                        cx.notify();
                    });
                    if shown.is_err() {
                        return;
                    }
                }
                let r = count.await;
                let _ = this.update(cx, |v, cx| {
                    if let Ok(t) = r {
                        (v.totals, v.done) = (t, true);
                    }
                    cx.notify();
                });
            })
            .detach();
            Self { totals: Totals::default(), disk, done: false, _work: work }
        })
    }

    pub fn text(&self) -> String {
        let t = &self.totals;
        let mut s = t!(
            "totals",
            files = t!("files", count = t.files as i64),
            dirs = t!("directories", count = t.dirs as i64),
            size = size(t.bytes)
        );
        if self.disk && t.on_disk > 0 {
            s += &format!("\n{}", t!("totals-on-disk", size = size(t.on_disk)));
        }
        if t.unreadable > 0 {
            s += &format!("\n{}", t!("totals-unreadable", count = t.unreadable as i64));
        }
        if !self.done {
            s += &format!("\n{}", t!("totals-counting"));
        }
        s
    }
}

/// `1.5 MB (1 572 864 B)`
fn size(n: u64) -> String {
    match n < 1024 {
        true => format!("{n} B"),
        false => format!("{} ({} B)", format::human_size(n), format::grouped(n)),
    }
}

impl Render for TotalsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("totals")
            .role(Role::Status)
            .text_sm()
            .text_color(colors(cx).dim)
            .child(self.text())
    }
}
