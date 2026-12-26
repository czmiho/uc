//! Telling about a new version and what has changed since the installed one.
//! Nothing is downloaded or installed.

use crate::{commander::Commander, form::Form, prelude::*};
use component::text::TextView;
use std::{rc::Rc, time::Duration};
use uc_core::VfsResult;
use uc_net::releases::{self, Release};

/// `owner/name` on GitHub. Without it everything here is off: nothing is
/// asked, and neither the menu nor the settings mention it.
const REPOSITORY: Option<&str> = Some("czmiho/uc");

pub const INSTALLED: &str = env!("CARGO_PKG_VERSION");
const WEEK: i64 = 7 * 24 * 3600;

pub fn available() -> bool {
    REPOSITORY.is_some()
}

fn is_time(last: i64, now: i64) -> bool {
    // The clock may have been wrong.
    !(0..WEEK).contains(&(now - last))
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

impl Commander {
    /// Once a week, if the user wants it. Not at the start, which has enough
    /// to do.
    pub fn watch_updates(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !available() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let mut wait = Duration::from_secs(60);
            loop {
                cx.background_executor().timer(wait).await;
                let alive = this.update_here(cx, |a, window, cx| {
                    if a.config.check_updates && is_time(a.updates_checked, now()) {
                        a.check_updates(false, window, cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
                wait = Duration::from_secs(3600);
            }
        })
        .detach();
    }

    /// `asked` by the user, who then wants to hear about everything.
    pub fn check_updates(&mut self, asked: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = REPOSITORY else { return };
        let work = blocking(move || releases::newer(repository, INSTALLED));
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await;
            let _ = this.update_here(cx, |a, window, cx| a.checked(found, asked, window, cx));
        })
        .detach();
    }

    pub fn checked(
        &mut self,
        found: VfsResult<Vec<Release>>,
        asked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = match found {
            Ok(f) => f,
            Err(e) if asked => return notify_error(e, window, cx),
            // Next time.
            Err(_) => return,
        };
        self.updates_checked = now();
        self.save_state(Some(window), cx);
        match found.first() {
            None if asked => info(t!("version-newest", version = INSTALLED), window, cx),
            None => {}
            Some(_) if asked => show(found.into(), window, cx),
            Some(newest) => {
                // The user is doing something else, a dialog would be in the way.
                let text = announcement(newest);
                let found: Rc<[Release]> = found.into();
                let note = Notification::info(text).id::<Release>();
                // It stays, the next one only comes in a week.
                let note = note.autohide(false).action(move |_, _, cx| {
                    let found = found.clone();
                    Button::new("news").small().label(t!("version-news")).on_click(cx.listener(
                        move |n, _, window, cx| {
                            n.dismiss(window, cx);
                            show(found.clone(), window, cx);
                        },
                    ))
                });
                window.push_notification(note, cx);
            }
        }
    }
}

fn announcement(newest: &Release) -> String {
    t!("version-new", version = newest.version.to_string(), installed = INSTALLED)
}

/// Changes of all versions that the user does not have yet.
fn show(found: Rc<[Release]>, window: &mut Window, cx: &mut App) {
    let Some(newest) = found.first() else { return };
    let text = announcement(newest);
    let news = cx.new(|_| News(found));
    Form::new(t!("version-news"))
        .width(640.)
        .field(crate::form::note(text))
        .field(crate::form::view(news))
        .button("open", t!("version-page"))
        .cancel_label(t!("close"))
        .open(window, cx, |_, _, _, cx| {
            if let Some(r) = REPOSITORY {
                cx.open_url(&format!("https://github.com/{r}/releases/latest"));
            }
            Ok(())
        });
}

struct News(Rc<[Release]>);

impl Render for News {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        v_flex().gap_3().children(self.0.iter().enumerate().map(|(i, r)| {
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .pb_0p5()
                        .border_b_1()
                        .border_color(c.border)
                        .child(div().font_weight(FontWeight::BOLD).child(r.version.to_string()))
                        .child(div().text_sm().text_color(c.dim).child(r.date.clone())),
                )
                .child(
                    div()
                        .text_sm()
                        .child(TextView::markdown(("notes", i), r.notes.clone()).selectable(true)),
                )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn once_a_week() {
        let now = 1_800_000_000;
        assert!(is_time(0, now) && is_time(now - WEEK, now) && is_time(now + 10, now));
        assert!(!is_time(now, now) && !is_time(now - WEEK + 1, now));
    }
}
