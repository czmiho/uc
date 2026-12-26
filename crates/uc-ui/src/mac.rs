//! The menu at the top of the screen, which every program on macOS has. The
//! commands of the panels stay in the window as on other systems.

use crate::{
    commander::{Commander, command_name, in_main},
    prelude::*,
};
use uc_core::keymap::Command;

actions!(uc, [ShowAbout, ShowSettings, HideProgram, HideOthers, ShowAll, QuitProgram]);

pub fn init(app: &Entity<Commander>, cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-,", ShowSettings, None),
        KeyBinding::new("cmd-h", HideProgram, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", QuitProgram, None),
    ]);
    fn command<A: Action>(app: &Entity<Commander>, c: Command, cx: &mut App) {
        let app = app.clone();
        cx.on_action(move |_: &A, cx| in_main(&app, cx, move |a, w, cx| a.run(c, w, cx)));
    }
    command::<ShowAbout>(app, Command::About, cx);
    command::<ShowSettings>(app, Command::Settings, cx);
    command::<QuitProgram>(app, Command::Quit, cx);
    cx.on_action(|_: &HideProgram, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
}

/// Again after a change of the language.
pub fn set_menu(cx: &App) {
    let mut menu = Menu::new("Ultimate Commander");
    menu.items = vec![
        MenuItem::action(command_name(Command::About), ShowAbout),
        MenuItem::separator(),
        MenuItem::action(command_name(Command::Settings), ShowSettings),
        MenuItem::separator(),
        MenuItem::os_submenu(t!("mac-services"), SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action(t!("mac-hide"), HideProgram),
        MenuItem::action(t!("mac-hide-others"), HideOthers),
        MenuItem::action(t!("mac-show-all"), ShowAll),
        MenuItem::separator(),
        MenuItem::action(command_name(Command::Quit), QuitProgram),
    ];
    cx.set_menus([menu]);
}
