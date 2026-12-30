//! From key events of the toolkit to the chords of `uc_core::keymap`.

use crate::prelude::*;
use uc_core::keymap::{Chord, Os};

pub fn chord(k: &Keystroke) -> Chord {
    let m = k.modifiers;
    let key = match k.key.as_str() {
        "add" => "num+".into(),
        "subtract" => "num-".into(),
        "multiply" => "num*".into(),
        "divide" => "num/".into(),
        // Only Linux tells the numeric keypad apart from the main keys.
        "+" | "-" | "*" if Os::CURRENT != Os::Linux => {
            format!("num{}", k.key)
        }
        " " => "space".into(),
        "return" => "enter".into(),
        k => k.to_lowercase(),
    };
    Chord { ctrl: m.control, alt: m.alt, shift: m.shift, cmd: m.platform, key }
}

/// Text the key would type, unless it is a shortcut.
pub fn typed(k: &Keystroke) -> Option<&str> {
    let m = k.modifiers;
    // AltGr arrives as Ctrl+Alt on Windows and types characters there.
    if m.platform || m.control != m.alt {
        return None;
    }
    k.key_char.as_deref().filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
}

/// Shortcut as the user of this system knows it.
pub fn label(c: &Chord) -> String {
    c.label(Os::CURRENT)
}

/// The library binds a few keys for whole windows. Inside a panel they belong
/// to the keymap of the user.
pub fn init(cx: &mut App) {
    let keys = [
        "tab",
        "shift-tab",
        "ctrl-c",
        "cmd-c",
        "ctrl-x",
        "cmd-x",
        "ctrl-v",
        "cmd-v",
        "shift-f10",
        "ctrl-tab",
        "ctrl-shift-tab",
    ];
    cx.bind_keys(keys.map(|k| KeyBinding::new(k, NoAction, Some("UcPanel"))));
}
