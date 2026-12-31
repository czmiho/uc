//! Panels follow what other programs do in their directories.

use crate::{Commander, commander::Goto, prelude::*};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

/// Several changes at once are shown together.
const WAIT: Duration = Duration::from_millis(300);
/// Reading must not take more than a small part of the time.
const REST: u32 = 10;

pub struct Watched {
    dir: PathBuf,
    _task: Task<()>,
}

impl Commander {
    /// Of the directories that are shown.
    pub fn watch_dirs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for side in 0..2 {
            let p = self.panel(side);
            // Lists over many directories would take too long to read again.
            let dir = (self.config.follow_changes && !p.is_far())
                .then(|| p.vfs.local_path(&p.path))
                .flatten();
            if self.sides[side].watched.as_ref().map(|w| &w.dir) == dir.as_ref() {
                continue;
            }
            self.sides[side].watched = dir.map(|dir| {
                let _task = cx.spawn_in(window, {
                    let dir = dir.clone();
                    async move |this, cx| {
                        let (tx, rx) = async_channel::bounded(1);
                        let work = blocking(move || {
                            Ok(uc_io::watch::watch(&dir, move || {
                                let _ = tx.try_send(());
                            }))
                        });
                        let Ok(Some(_watcher)) = work.await else { return };
                        while rx.recv().await.is_ok() {
                            cx.background_executor().timer(WAIT).await;
                            let _ = rx.try_recv();
                            while let Ok(false) =
                                this.update_here(cx, |a, w, cx| a.look_again(side, w, cx))
                            {
                                cx.background_executor().timer(WAIT).await;
                            }
                            // Not with the time that the user was busy.
                            let start = Instant::now();
                            let read = |a: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                                a.sides[side].is_read()
                            };
                            while let Ok(false) = this.update_here(cx, read) {
                                cx.background_executor().timer(WAIT / 10).await;
                            }
                            cx.background_executor().timer(start.elapsed() * REST).await;
                        }
                    }
                });
                Watched { dir, _task }
            });
        }
    }

    /// False when it is not the right moment.
    fn look_again(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let s = &self.sides[side];
        let busy = !s.is_read() || s.rename.is_some() || s.loading;
        if busy || self.right.is_some() || self.held.is_some() || cx.has_active_drag() {
            return false;
        }
        let (v, p) = (self.panel(side).newest().clone(), self.panel(side).path.clone());
        self.go(side, v, p, Goto::Quiet, window, cx);
        true
    }
}
