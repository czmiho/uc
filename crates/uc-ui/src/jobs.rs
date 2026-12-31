//! Between the background jobs and the windows: progress, questions, results.

use crate::{
    commander::{Commander, in_main},
    conflict::Conflict,
    form::{self, Form},
    prelude::*,
    transfers,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use uc_core::{FileEntry, VfsPath, VfsRef, VfsResult};
use uc_ops::{Answer, Job, JobCtx, JobId, JobState, Question, Start, job::Place};

/// Called when a job has ended; the flag says whether it succeeded.
type Done = Box<dyn FnOnce(&mut Commander, bool, &mut Window, &mut Context<Commander>)>;

#[derive(Clone, Copy, PartialEq)]
pub enum Show {
    /// Progress dialog, and errors as dialogs.
    Dialog,
    /// Only messages in the corner.
    Quiet,
    /// The caller reports everything.
    Nothing,
}

pub struct Watch {
    pub job: Arc<Job>,
    show: Show,
    /// The question shown last.
    asked: Option<u64>,
    since: Instant,
    dialog: Option<component::dialog::DialogId>,
    done: Option<Done>,
}

/// Notifications about questions, one for each job.
struct Waiting;

const TICK: Duration = Duration::from_millis(100);
/// Quick operations end before a dialog would only flash.
const PATIENCE: Duration = Duration::from_millis(250);

impl Commander {
    #[allow(clippy::too_many_arguments)]
    pub fn start_job(
        &mut self,
        title: String,
        queue: String,
        start: Start,
        show: Show,
        _: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&JobCtx) -> VfsResult<()> + Send + 'static,
        done: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
    ) -> Arc<Job> {
        let job = self.jobs.submit(title, queue, start, work);
        self.watch(job.clone(), show, cx, done);
        job
    }

    /// Follow a job until it ends.
    pub fn watch(
        &mut self,
        job: Arc<Job>,
        show: Show,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.watches.push(Watch {
            job,
            show,
            asked: None,
            since: Instant::now(),
            dialog: None,
            done: Some(Box::new(done)),
        });
        if !self.ticking {
            self.ticking = true;
            // Jobs also start from other windows, but all dialogs belong here.
            let main = self.window;
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(TICK).await;
                    let more = main.update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| {
                            this.tick(window, cx);
                            this.ticking = !this.watches.is_empty();
                            this.ticking
                        })
                    });
                    if !more.is_ok_and(|m| m.unwrap_or(false)) {
                        return;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.jobs.jobs(); // starts waiting jobs
        // Progress must not cover a question, nor take the focus from a form.
        let mut question =
            self.watches.iter().any(|w| w.asked.is_some() || w.job.question().is_some());
        for mut w in std::mem::take(&mut self.watches) {
            let state = w.job.state();
            if state.is_finished() {
                if let Some(d) = w.dialog.take() {
                    window.close_dialog_by_id(d, cx);
                }
                window.remove_notification1::<Waiting>(w.job.id, cx);
                crate::clip::changed();
                self.finished(&w, &state, window, cx);
                if let Some(f) = w.done.take() {
                    f(self, state == JobState::Done, window, cx);
                }
                continue;
            }
            if w.show == Show::Dialog
                && !question
                && !window.has_active_dialog(cx)
                && w.dialog.is_none()
                && w.since.elapsed() >= PATIENCE
            {
                w.dialog = Some(progress_dialog(cx.entity(), w.job.clone(), window, cx));
            }
            // The next question may come before we notice the job went on.
            let asked = w.job.question().map(|q| q.0);
            let before = std::mem::replace(&mut w.asked, asked);
            if asked != before && before.is_some() {
                // Answered in the window with transfers, perhaps.
                window.remove_notification1::<Waiting>(w.job.id, cx);
            }
            if asked != before && asked.is_some() {
                question = true;
                if w.show == Show::Dialog {
                    ask(w.job.clone(), window, cx);
                } else {
                    let job = w.job.clone();
                    window.push_notification(
                        Notification::warning(t!("job-waiting", title = job.title.clone()))
                            .id1::<Waiting>(w.job.id)
                            .autohide(false)
                            .on_click(move |_, window, cx| ask(job.clone(), window, cx)),
                        cx,
                    );
                }
            }
            self.watches.push(w);
        }
        cx.notify();
    }

    fn finished(
        &mut self,
        w: &Watch,
        state: &JobState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if w.show == Show::Nothing {
            return;
        }
        let (title, warned) = (w.job.title.clone(), w.job.warned());
        // It stays until the user has seen which files it is about.
        let report = |n: Notification| {
            let job = w.job.clone();
            n.autohide(false).on_click(move |_, window, cx| report(&job, window, cx))
        };
        match state {
            JobState::Failed(_) if w.show == Show::Dialog => {
                crate::jobs::report(&w.job, window, cx)
            }
            JobState::Failed(e) => {
                let n = Notification::error(format!("{title}: {e}"));
                window.push_notification(if warned > 0 { report(n) } else { n }, cx);
            }
            _ if warned > 0 && w.show == Show::Dialog => crate::jobs::report(&w.job, window, cx),
            _ if warned > 0 => {
                let text = t!("job-done-warnings", title = title, count = warned as i64);
                window.push_notification(report(Notification::warning(text)), cx);
            }
            JobState::Done if w.show == Show::Quiet => window.push_notification(
                Notification::success(t!("job-done", title = w.job.title.clone())),
                cx,
            ),
            _ => {}
        }
    }

    /// The "Background" button: only the dialog goes away.
    pub fn to_background(&mut self, id: JobId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(w) = self.watches.iter_mut().find(|w| w.job.id == id) {
            w.show = Show::Quiet;
            if let Some(d) = w.dialog.take() {
                window.close_dialog_by_id(d, cx);
            }
        }
        cx.notify();
    }
}

/// Why a job has failed, and what it has left out.
pub fn report(job: &Job, window: &mut Window, cx: &mut App) {
    let log = job.log();
    let failed = match job.state() {
        JobState::Failed(e) => Some(e.to_string()),
        _ => None,
    };
    let title = match failed {
        Some(_) => job.title.clone(),
        None => t!("job-warnings", title = job.title.clone()),
    };
    let more = log.len().saturating_sub(30);
    let more = (more > 0).then(|| t!("and-more", count = more as i64));
    let gap = (failed.is_some() && !log.is_empty()).then(String::new);
    let lines = failed.into_iter().chain(gap).chain(log.into_iter().take(30)).chain(more);
    form::message(title, lines.collect::<Vec<_>>().join("\n"), window, cx);
}

/// Both files in the window for comparing, while the question stays open.
fn compare(files: Option<[(VfsRef, VfsPath); 2]>, window: &mut Window, cx: &mut App) {
    let Some(files) = files else { return };
    let work = blocking(move || {
        let entry = |(v, p): (VfsRef, VfsPath)| -> VfsResult<_> {
            let e = FileEntry::new(p.clone(), v.metadata(&p)?);
            Ok((v, e))
        };
        let [a, b] = files;
        Ok([entry(a)?, entry(b)?])
    });
    window
        .spawn(cx, async move |cx| {
            let r = work.await;
            let _ = cx.update(|window, cx| match r {
                Ok(files) => crate::compare::open_files(files, cx),
                Err(e) => notify_error(e, window, cx),
            });
        })
        .detach();
}

/// Let the user answer what the job is waiting for.
pub fn ask(job: Arc<Job>, window: &mut Window, cx: &mut App) {
    let Some((n, q)) = job.question() else { return };
    let cancel = job.clone();
    let mut both = None;
    let form = Form::new(job.title.clone())
        .width(620.)
        .on_cancel(move |_, _| cancel.answer(n, Answer::Cancel));
    let form = match q {
        Question::Conflict { source, target, suggested_name, can_append, changed } => {
            let view = Conflict::new(target.clone(), source.clone(), cx);
            let why = if changed { t!("conflict-changed") } else { t!("conflict-exists") };
            let form = form
                .width(720.)
                .columns(3)
                .field(form::note(why))
                .field(form::view(view))
                .button("overwrite", t!("overwrite"))
                .button("skip", t!("skip"));
            // An archive that is being written cannot take another name.
            let form = match suggested_name.is_empty() {
                true => form
                    .button("overwrite-all", t!("overwrite-all"))
                    .button("skip-all", t!("skip-all")),
                false => {
                    let suggested = suggested_name.clone();
                    let form = form
                        .field(form::text("name", t!("conflict-new-name"), suggested_name))
                        .select_stem()
                        .button("rename", t!("rename"))
                        // Whoever types a name does not mean to overwrite.
                        .enter(move |v| match v.text("name") == suggested {
                            true => "overwrite",
                            false => "rename",
                        });
                    match changed {
                        true => form,
                        false => form
                            .button("overwrite-all", t!("overwrite-all"))
                            .button("skip-all", t!("skip-all"))
                            .button("rename-all", t!("rename-all"))
                            .button("overwrite-older", t!("overwrite-older"))
                            .button("overwrite-smaller", t!("overwrite-smaller"))
                            .button("overwrite-larger", t!("overwrite-larger")),
                    }
                }
            };
            let form = match can_append {
                true => form.button("append", t!("append")),
                false => form,
            };
            both = target
                .place
                .zip(source.place)
                .map(|(Place(a), Place(b))| [(a, target.path.clone()), (b, source.path.clone())]);
            match both {
                Some(_) => form.button("compare", t!("cmd-compare-content")),
                None => form,
            }
        }
        Question::Error { error } => form
            .field(form::note(error.to_string()))
            .button("retry", t!("retry"))
            .button("skip", t!("skip"))
            .button("skip-all", t!("skip-all")),
    };
    let asking = job.clone();
    let view = form.open(window, cx, move |id, v, window, cx| {
        let a = match id {
            "compare" => {
                compare(both.clone(), window, cx);
                return Err(String::new());
            }
            "append" => Answer::Append,
            "overwrite-smaller" => Answer::OverwriteSmallerAll,
            "overwrite-larger" => Answer::OverwriteLargerAll,
            "overwrite" => Answer::Overwrite,
            "overwrite-all" => Answer::OverwriteAll,
            "overwrite-older" => Answer::OverwriteOlderAll,
            "skip" => Answer::Skip,
            "skip-all" => Answer::SkipAll,
            "rename" => {
                let name = v.text("name");
                uc_ops::transfer::check_name(&name).map_err(|e| e.to_string())?;
                Answer::Rename(name)
            }
            "rename-all" => Answer::AutoRenameAll,
            _ => Answer::Retry,
        };
        job.answer(n, a);
        Ok(())
    });
    // The answer may also come from another window, or the job is cancelled.
    let view = view.downgrade();
    window
        .spawn(cx, async move |cx| {
            while asking.question().is_some_and(|q| q.0 == n) {
                cx.background_executor().timer(TICK).await;
                if view.upgrade().is_none() {
                    return;
                }
            }
            let _ = cx.update(|window, cx| view.update(cx, |f, cx| f.dismiss(window, cx)));
        })
        .detach();
}

fn progress_dialog(
    app: Entity<Commander>,
    job: Arc<Job>,
    window: &mut Window,
    cx: &mut App,
) -> component::dialog::DialogId {
    let title = SharedString::from(job.title.clone());
    window.open_dialog(cx, move |d, _, cx| {
        // Repaint with every tick.
        app.read(cx);
        let id = job.id;
        let (cancel, stop, bg) = (job.clone(), job.clone(), app.clone());
        d.title(title.clone())
            .w(px(560.))
            .overlay_closable(false)
            .close_button(false)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, _| {
                cancel.cancel();
                false
            })
            .child(transfers::progress(&job, cx))
            .child(
                h_flex()
                    .pt_3()
                    .gap_2()
                    .justify_end()
                    .child(transfers::pause_button(&job))
                    .child(
                        Button::new("background")
                            .small()
                            .primary()
                            .label(t!("background"))
                            .on_click(move |_, _, cx| {
                                in_main(&bg, cx, move |a, w, cx| a.to_background(id, w, cx))
                            }),
                    )
                    .child(
                        Button::new("cancel")
                            .small()
                            .label(t!("cancel"))
                            .on_click(move |_, _, _| stop.cancel()),
                    ),
            )
    })
}
