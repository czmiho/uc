//! Background Transfer Manager: all jobs with their controls.

use crate::{
    commander::Commander,
    form::{self, Form},
    jobs,
    prelude::*,
};
use std::sync::Arc;
use uc_core::format::{duration, human_size};
use uc_ops::{Job, JobState};

/// Bar and numbers of one job.
pub fn progress(job: &Job, cx: &App) -> impl IntoElement + use<> {
    let p = job.progress();
    let c = colors(cx);
    let mut line = t!(
        "progress-files",
        done = p.files_done as i64,
        total = p.files_total as i64,
        bytes = human_size(p.bytes_done),
        all = human_size(p.bytes_total)
    );
    if p.speed > 0. {
        line += &format!("   {}/s", human_size(p.speed as u64));
    }
    line += &format!("   {}", duration(p.elapsed));
    if let Some(e) = p.eta() {
        line += &format!("   {}", t!("progress-left", time = duration(e)));
    }
    v_flex()
        .gap_2()
        .child(div().h(px(18.)).truncate().child(p.current.clone()))
        .child(
            h_flex()
                .gap_2()
                .child(
                    Progress::new(("progress", job.id as usize))
                        .value(p.fraction() * 100.)
                        .flex_1(),
                )
                .child(
                    div().w(px(44.)).text_right().child(format!("{:.0} %", p.fraction() * 100.)),
                ),
        )
        .child(div().text_sm().text_color(c.dim).child(line))
}

pub fn pause_button(job: &Arc<Job>) -> Button {
    let paused = job.is_paused();
    let job = job.clone();
    Button::new(("pause", job.id as usize))
        .small()
        .label(if paused { t!("resume") } else { t!("pause") })
        .on_click(move |_, window, _| {
            job.set_paused(!paused);
            window.refresh();
        })
}

struct Transfers {
    app: Entity<Commander>,
    focus: FocusHandle,
    _observe: Subscription,
}

pub fn open(app: Entity<Commander>, cx: &mut App) {
    crate::tool_window(&t!("cmd-transfers"), 760., 420., cx, move |window, cx| {
        cx.new(|cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Transfers { _observe: cx.observe(&app, |_, _, cx| cx.notify()), app, focus }
        })
    });
}

fn state_text(j: &Job) -> String {
    match j.state() {
        _ if j.is_paused() => t!("state-paused"),
        JobState::Queued => t!("state-queued"),
        JobState::Running => t!("state-running"),
        JobState::Waiting => t!("state-waiting"),
        JobState::Done => t!("state-done"),
        JobState::Failed(e) => t!("state-failed", error = e.to_string()),
        JobState::Cancelled => t!("state-cancelled"),
    }
}

/// `500k`, `2M`, bytes without a unit, nothing for no limit.
fn parse_speed(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase();
    if s.is_empty() {
        return Some(0);
    }
    let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let unit = match s[digits..].trim().trim_end_matches("/s") {
        "k" | "kb" => 1 << 10,
        "m" | "mb" => 1 << 20,
        "" | "b" => 1,
        _ => return None,
    };
    s[..digits].parse::<u64>().ok()?.checked_mul(unit)
}

fn speed_text(n: u64) -> String {
    match n {
        0 => String::new(),
        n if n.is_multiple_of(1 << 20) => format!("{}M", n >> 20),
        n if n.is_multiple_of(1 << 10) => format!("{}K", n >> 10),
        n => n.to_string(),
    }
}

fn limit_dialog(job: Arc<Job>, window: &mut Window, cx: &mut App) {
    let now = speed_text(job.speed_limit());
    Form::new(t!("speed-limit"))
        .field(form::text("limit", t!("speed-limit-help"), now))
        .button("ok", t!("ok"))
        .open(window, cx, move |_, v, _, _| {
            job.set_speed_limit(parse_speed(&v.text("limit")).ok_or_else(|| t!("invalid-value"))?);
            Ok(())
        });
}

impl Render for Transfers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let (manager, list) = {
            let a = self.app.read(cx);
            (a.jobs.clone(), a.jobs.jobs())
        };
        let m = manager.clone();
        v_flex()
            .id("transfers")
            .size_full()
            .bg(c.bar)
            .text_color(c.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, window, _| {
                if e.keystroke.key == "escape" {
                    window.remove_window();
                }
            }))
            .child(h_flex().p_2().justify_end().child(
                Button::new("clear").small().label(t!("clear-finished")).on_click(cx.listener(
                    move |_, _, _, cx| {
                        m.clear_finished();
                        cx.notify();
                    },
                )),
            ))
            .child(
                v_flex()
                    .id("jobs")
                    .flex_1()
                    .overflow_y_scroll()
                    .bg(c.panel)
                    .when(list.is_empty(), |d| {
                        d.child(div().p_4().text_color(c.dim).child(t!("no-jobs")))
                    })
                    .children(list.into_iter().map(|j| {
                        let n = j.id as usize;
                        let state = j.state();
                        let (live, waiting) = (!state.is_finished(), state == JobState::Waiting);
                        let queued = state == JobState::Queued;
                        let step = |id: &'static str, icon, tip, up| {
                            let (m, id_) = (manager.clone(), j.id);
                            icon_button((id, n), icon, tip).on_click(cx.listener(
                                move |_, _, _, cx| {
                                    m.move_job(id_, up);
                                    cx.notify();
                                },
                            ))
                        };
                        let (limit, cancel, answer) = (j.clone(), j.clone(), j.clone());
                        let (warned, told) = (j.warned(), j.clone());
                        let (m, id) = (manager.clone(), j.id);
                        v_flex()
                            .p_3()
                            .gap_2()
                            .border_b_1()
                            .border_color(c.border)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::BOLD)
                                            .truncate()
                                            .child(j.title.clone()),
                                    )
                                    .child(div().text_color(c.dim).child(state_text(&j))),
                            )
                            .child(progress(&j, cx))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .when(waiting, |d| {
                                        d.child(
                                            Button::new(("decide", n))
                                                .small()
                                                .primary()
                                                .label(t!("decide"))
                                                .on_click(move |_, window, cx| {
                                                    jobs::ask(answer.clone(), window, cx)
                                                }),
                                        )
                                    })
                                    .when(warned > 0, |d| {
                                        d.child(
                                            Button::new(("warnings", n))
                                                .small()
                                                .label(format!("{} {warned}", t!("warnings")))
                                                .on_click(move |_, window, cx| {
                                                    jobs::report(&told, window, cx)
                                                }),
                                        )
                                    })
                                    .when(queued, |d| {
                                        d.child(step("up", IconName::ArrowUp, t!("move-up"), true))
                                            .child(step(
                                                "down",
                                                IconName::ArrowDown,
                                                t!("move-down"),
                                                false,
                                            ))
                                            .child(
                                                Button::new(("now", n))
                                                    .small()
                                                    .label(t!("start-now"))
                                                    .on_click(cx.listener(move |_, _, _, cx| {
                                                        m.start_now(id);
                                                        cx.notify();
                                                    })),
                                            )
                                    })
                                    .when(live, |d| {
                                        d.child(pause_button(&j))
                                            .child(
                                                Button::new(("limit", n))
                                                    .small()
                                                    .label(match j.speed_limit() {
                                                        0 => t!("speed-limit"),
                                                        l => format!(
                                                            "{}: {}/s",
                                                            t!("speed-limit"),
                                                            human_size(l)
                                                        ),
                                                    })
                                                    .on_click(move |_, w, cx| {
                                                        limit_dialog(limit.clone(), w, cx)
                                                    }),
                                            )
                                            .child(
                                                Button::new(("cancel", n))
                                                    .small()
                                                    .label(t!("cancel"))
                                                    .on_click(move |_, _, _| cancel.cancel()),
                                            )
                                    }),
                            )
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_speed, speed_text};

    #[test]
    fn speeds() {
        assert_eq!(parse_speed("0"), Some(0));
        assert_eq!(parse_speed("2 MB/s"), Some(2 << 20));
        assert_eq!(parse_speed("fast"), None);
        // What the dialog offers means the same when it is confirmed.
        for (s, n) in [("", 0), ("1000", 1000), ("500K", 500 << 10), ("2M", 2 << 20)] {
            assert_eq!((parse_speed(s), speed_text(n).as_str()), (Some(n), s));
        }
    }
}
