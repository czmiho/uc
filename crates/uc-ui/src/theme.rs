//! Colours of the file panels. The widgets around them use the theme of the
//! component library, adjusted to the same palette.

use crate::prelude::*;
use uc_core::{
    FileEntry, FileKind,
    config::{ListColors, ThemeChoice, rgb_of},
};

#[derive(Clone, Copy)]
pub struct Colors {
    pub panel: Hsla,
    pub stripe: Hsla,
    pub text: Hsla,
    pub dim: Hsla,
    pub selected: Hsla,
    pub cursor: Hsla,
    pub cursor_text: Hsla,
    pub bar: Hsla,
    pub border: Hsla,
    pub active: Hsla,
    pub active_text: Hsla,
    pub dir: Hsla,
    pub link: Hsla,
    pub exec: Hsla,
    pub archive: Hsla,
    pub error: Hsla,
    pub added: Hsla,
    pub removed: Hsla,
    pub changed: Hsla,
    pub mark: Hsla,
    /// For pictures.
    pub blue: Hsla,
    pub gold: Hsla,
}

fn c(rgb_value: u32) -> Hsla {
    rgb(rgb_value).into()
}

pub fn colors(cx: &App) -> Colors {
    if cx.theme().is_dark() {
        Colors {
            panel: c(0x1e1f22),
            stripe: c(0x232428),
            text: c(0xd6d8dc),
            dim: c(0x8b9099),
            selected: c(0xffb454),
            cursor: c(0x2f5b9c),
            cursor_text: c(0xffffff),
            bar: c(0x2b2d31),
            border: c(0x3c3f45),
            active: c(0x2f5b9c),
            active_text: c(0xffffff),
            dir: c(0xe8eaed),
            link: c(0x6cc3d5),
            exec: c(0x86c47a),
            archive: c(0xc79bea),
            error: c(0xf2777a),
            added: c(0x1f3d2a),
            removed: c(0x47262a),
            changed: c(0x3b3a20),
            mark: c(0x8a6d1f),
            blue: c(0x6ea8fe),
            gold: c(0xe0b050),
        }
    } else {
        Colors {
            panel: c(0xffffff),
            stripe: c(0xf7f8fa),
            text: c(0x101010),
            dim: c(0x6b7078),
            selected: c(0xd40000),
            cursor: c(0xcfe3ff),
            cursor_text: c(0x000000),
            bar: c(0xf0f0f0),
            border: c(0xc4c7cc),
            active: c(0x2a5caa),
            active_text: c(0xffffff),
            dir: c(0x000000),
            link: c(0x006a80),
            exec: c(0x0b6b1b),
            archive: c(0x7a2fa0),
            error: c(0xb00020),
            added: c(0xd9f5dd),
            removed: c(0xfddede),
            changed: c(0xfff6cc),
            mark: c(0xffd84d),
            blue: c(0x1f6fd0),
            gold: c(0xb87400),
        }
    }
}

impl Colors {
    /// With what the user has chosen for the lists of files.
    pub fn with(mut self, own: &ListColors) -> Self {
        let [text, background, stripe, marked, cursor] = own.all().map(|s| rgb_of(s).map(c));
        if let Some(t) = text {
            (self.text, self.dir, self.dim) = (t, t, t.opacity(0.7));
        }
        if let Some(b) = background {
            (self.panel, self.stripe) = (b, b);
        }
        self.stripe = stripe.unwrap_or(self.stripe);
        self.selected = marked.unwrap_or(self.selected);
        if let Some(b) = cursor {
            let Rgba { r, g, b: blue, .. } = b.to_rgb();
            let light = 0.3 * r + 0.59 * g + 0.11 * blue > 0.5;
            (self.cursor, self.cursor_text) = (b, c(if light { 0x000000 } else { 0xffffff }));
        }
        self
    }

    pub fn of_entry(&self, e: &FileEntry) -> Hsla {
        let base = match e.meta.kind {
            FileKind::Symlink { .. } => self.link,
            FileKind::Dir => self.dir,
            FileKind::File
                if uc_archive::ArchiveKind::from_name(&e.name.to_string_lossy()).is_some() =>
            {
                self.archive
            }
            FileKind::File if e.meta.is_executable() => self.exec,
            FileKind::File => self.text,
            _ => self.link,
        };
        if e.meta.hidden { base.opacity(0.6) } else { base }
    }
}

/// `system` is what the window or the application says about the system.
pub fn apply(choice: ThemeChoice, system: WindowAppearance, cx: &mut App) {
    let mode = match choice {
        ThemeChoice::System => system.into(),
        ThemeChoice::Light => component::ThemeMode::Light,
        ThemeChoice::Dark => component::ThemeMode::Dark,
    };
    // The title bars of macOS belong to the theme as well.
    cx.set_window_appearance(match choice {
        ThemeChoice::System => None,
        ThemeChoice::Light => Some(WindowAppearance::Light),
        ThemeChoice::Dark => Some(WindowAppearance::Dark),
    });
    Theme::change(mode, None, cx);
    let p = colors(cx);
    Theme::update(cx, |t| {
        t.font_size = px(13.);
        t.mono_font_size = px(13.);
        t.radius = px(3.);
        t.radius_lg = px(5.);
        t.background = p.bar;
        t.foreground = p.text;
        t.border = p.border;
        t.input = p.border;
        t.primary = p.active;
        t.primary_hover = p.active.opacity(0.9);
        t.primary_active = p.active.opacity(0.8);
        t.primary_foreground = p.active_text;
        t.button_primary = p.active;
        t.button_primary_hover = p.active.opacity(0.9);
        t.button_primary_active = p.active.opacity(0.8);
        t.button_primary_foreground = p.active_text;
        t.popover = p.panel;
        t.popover_foreground = p.text;
    });
    cx.refresh_windows();
}
