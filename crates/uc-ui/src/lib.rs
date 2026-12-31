//! The desktop user interface. Everything here is shared by all systems; what
//! differs between them is hidden in `uc-io` and in the GUI toolkit.

mod attributes;
mod clip;
mod commander;
mod compare;
mod conflict;
mod connect;
mod dialogs;
mod form;
mod hotlist;
mod icons;
mod jobs;
mod keys;
mod lister;
#[cfg(target_os = "macos")]
mod mac;
mod marks;
mod menus;
mod open_with;
mod pane;
mod rename;
mod search;
mod settings;
mod sync;
mod theme;
mod thumbs;
mod toolbar;
mod totals;
mod transfers;
mod trashcan;
mod tree;
mod updates;
mod util;
mod volumes;
mod watch;
mod widgets;

pub use commander::{Commander, Start};

#[cfg(test)]
mod tests;

mod prelude {
    pub use crate::{
        theme::{Colors, colors},
        util::*,
        widgets::*,
    };
    pub use gpui_kit::{
        assets::IconName,
        component::{
            self, ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, Theme,
            WindowExt as _,
            button::{Button, ButtonVariants as _},
            checkbox::Checkbox,
            h_flex,
            input::{Input, InputEvent, InputState},
            menu::{PopupMenu, PopupMenuItem},
            notification::Notification,
            progress::Progress,
            radio::Radio,
            scroll::ScrollableElement as _,
            v_flex,
        },
        prelude::*,
        *,
    };
    pub use uc_i18n::t;
}

use prelude::*;
use uc_core::VfsErrorKind;
use uc_core::config::{self, Config, State};

const APP_ID: &str = "win.miho.ultimatecommander";

/// Call once before any window opens.
pub fn init(config: &Config, cx: &mut App) {
    gpui_kit::init(cx);
    keys::init(cx);
    uc_i18n::set_language(&config.language);
    let _ = uc_core::error::DESCRIBE.set(describe);
    theme::apply(config.theme, cx.window_appearance(), cx);
}

fn describe(kind: VfsErrorKind) -> Option<String> {
    use VfsErrorKind as K;
    // There the message says it already.
    if uc_i18n::language() == uc_i18n::DEFAULT {
        return None;
    }
    Some(match kind {
        K::NotFound => t!("error-not-found"),
        K::PermissionDenied => t!("error-permission"),
        K::AlreadyExists => t!("error-exists"),
        K::NoSpace => t!("error-no-space"),
        K::NotADirectory => t!("error-not-dir"),
        K::IsADirectory => t!("error-is-dir"),
        K::DirectoryNotEmpty => t!("error-not-empty"),
        K::InvalidName => t!("error-name"),
        K::Unsupported => t!("error-unsupported"),
        K::Cancelled => t!("error-cancelled"),
        K::Auth => t!("error-login"),
        K::Connection => t!("error-connection"),
        K::NoDevice => t!("error-disk-gone"),
        // Too many different things.
        K::CrossDevice | K::InvalidInput | K::Io => return None,
    })
}

pub fn run() {
    uc_io::keep_less_memory();
    uc_io::allow_more_files();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(|cx| {
        let dir = config::config_dir();
        uc_i18n::load_dir(&dir.join("locales"));
        // A broken file must survive: it is reported and not written over.
        let loaded = config::load::<Config>(&dir.join("config.toml"));
        let problem = loaded.as_ref().err().map(|e| e.to_string());
        let config = loaded.unwrap_or_default();
        let state: State = config::load(&dir.join("state.toml")).unwrap_or_default();
        init(&config, cx);
        let bounds = match state.window {
            Some([x, y, w, h]) if w > 300. && h > 200. => {
                let b = Bounds { origin: point(px(x), px(y)), size: size(px(w), px(h)) };
                // The display may be gone or smaller now.
                match cx.displays().iter().find(|d| d.bounds().contains(&b.center())) {
                    Some(d) => WindowBounds::Windowed(below_title(b, d.visible_bounds())),
                    None => centered(w, h, cx),
                }
            }
            _ => centered(1200., 760., cx),
        };
        let start = Start {
            dir,
            config,
            config_problem: problem,
            state,
            paths: std::env::args_os().skip(1).map(Into::into).collect(),
        };
        let options = WindowOptions {
            window_min_size: Some(size(px(640.), px(400.))),
            ..window_options(bounds, "Ultimate Commander")
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| Commander::new(start, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

/// Window in the middle of the main display.
fn centered(w: f32, h: f32, cx: &App) -> WindowBounds {
    let size = size(px(w), px(h));
    WindowBounds::Windowed(match cx.primary_display() {
        Some(d) => fit(size, d.visible_bounds()),
        None => Bounds::centered(None, size, cx),
    })
}

/// Middle of the free part of a display.
fn fit(wanted: Size<Pixels>, display: Bounds<Pixels>) -> Bounds<Pixels> {
    let room = size(display.size.width, display.size.height - px(40.));
    below_title(Bounds::centered_at(display.center(), wanted.min(&room)), display)
}

/// Windows puts the title bar above the given place, where it must not leave the
/// display.
fn below_title(mut b: Bounds<Pixels>, display: Bounds<Pixels>) -> Bounds<Pixels> {
    if cfg!(windows) {
        b.origin.y = b.origin.y.max(display.top() + px(32.));
    }
    b
}

fn window_options(bounds: WindowBounds, title: &str) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(bounds),
        titlebar: Some(TitlebarOptions {
            title: Some(title.to_string().into()),
            ..Default::default()
        }),
        app_id: Some(APP_ID.into()),
        ..Default::default()
    }
}

/// Window of a tool such as the viewer or the search.
fn tool_window<V: Render>(
    title: &str,
    w: f32,
    h: f32,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) {
    gpui_kit::open_window(window_options(centered(w, h, cx), title), cx, build)
        .detach_and_log_err(cx);
}

#[cfg(test)]
mod window_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn title_bar_stays_on_the_display() {
        // 1280 × 800 with a task bar of 48.
        let free = Bounds { origin: point(px(0.), px(0.)), size: size(px(1280.), px(752.)) };
        let b = fit(size(px(1200.), px(760.)), free);
        // The title bar is above it.
        let top = if cfg!(windows) { 32. } else { 20. };
        assert_eq!(b.origin, point(px(40.), px(top)));
        assert_eq!(b.size, size(px(1200.), px(712.)));
        let b = fit(size(px(400.), px(312.)), free);
        assert_eq!((b.origin, b.size), (point(px(440.), px(220.)), size(px(400.), px(312.))));
    }
}
