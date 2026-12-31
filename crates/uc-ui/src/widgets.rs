//! Controls that several windows use.

use crate::prelude::*;
use component::menu::DropdownMenu as _;
use std::rc::Rc;

/// Room for a date and time.
pub fn date_width() -> Pixels {
    let usual = match uc_core::format::date_style() {
        uc_core::format::DateStyle::American => px(148.),
        _ => px(126.),
    };
    if uc_core::format::has_seconds() { usual + px(20.) } else { usual }
}

/// Size of a file in a cell of this width, with units if the digits would not
/// fit. For the font of the element that is being drawn.
pub fn size_text(n: u64, before: &str, width: Pixels, bold: bool, window: &Window) -> String {
    let mut style = window.text_style();
    if bold {
        style.font_weight = FontWeight::SEMIBOLD;
    }
    let size = style.font_size.to_pixels(window.rem_size());
    let forms = uc_core::format::size_forms(n).map(|f| format!("{before}{f}"));
    let fits = |s: &String| {
        let runs = [style.to_run(s.len())];
        let line = window.text_system().shape_line(s.clone().into(), size, &runs, None);
        line.width <= width
    };
    let found = forms.iter().find(|f| fits(f)).unwrap_or(&forms[2]);
    found.clone()
}

/// Button that shows the chosen option and offers the others below it.
pub fn dropdown(
    id: &'static str,
    options: Vec<String>,
    selected: usize,
    pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label = options.get(selected).cloned().unwrap_or_default();
    menu_button(id, label, options, Some(selected), pick)
}

/// Button with a list of things to do or to fill in.
pub fn menu_button(
    id: &'static str,
    label: String,
    options: Vec<String>,
    selected: Option<usize>,
    pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let pick = Rc::new(pick);
    Button::new(id).small().outline().label(label).dropdown_caret(true).dropdown_menu(
        move |mut menu, _, _| {
            for (i, o) in options.iter().enumerate() {
                let pick = pick.clone();
                let item = PopupMenuItem::new(o.clone()).checked(Some(i) == selected);
                menu = menu.item(item.on_click(move |_, window, cx| pick(i, window, cx)));
            }
            menu.scrollable(true)
        },
    )
}

/// Let the user find directories in the dialog of the system.
pub fn folder_button(
    id: impl Into<ElementId>,
    input: &Entity<InputState>,
    multiple: bool,
) -> Button {
    let what = PathPromptOptions { files: false, directories: true, multiple, prompt: None };
    path_button(id, input, t!("choose-directory"), what)
}

/// The same for one file.
pub fn file_button(id: impl Into<ElementId>, input: &Entity<InputState>) -> Button {
    let what = PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
    path_button(id, input, t!("choose-file"), what)
}

fn path_button(
    id: impl Into<ElementId>,
    input: &Entity<InputState>,
    label: String,
    what: PathPromptOptions,
) -> Button {
    let input = input.clone();
    icon_button(id, IconName::FolderOpen, label).on_click(move |_, window, cx| {
        let paths = cx.prompt_for_paths(what.clone());
        let input = input.clone();
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(paths))) = paths.await else { return };
                let list: Vec<_> = paths.iter().map(|p| p.display().to_string()).collect();
                let _ =
                    input.update_in(cx, |i, window, cx| i.set_value(list.join(";"), window, cx));
            })
            .detach();
    })
}

/// Text field that remembers: earlier values are in a list next to it, and the
/// arrows go through them.
pub fn combo(id: &'static str, input: &Entity<InputState>, values: Vec<String>) -> Div {
    let field = Input::new(input).id(id).small();
    let row = h_flex().w_full().min_w_0().gap_0p5().child(div().flex_1().min_w_0().child(field));
    if values.is_empty() {
        return row;
    }
    let (values, target, by_key) = (Rc::new(values), input.clone(), input.clone());
    let all = values.clone();
    row.on_key_down(move |e: &KeyDownEvent, window, cx| {
        let step = match e.keystroke.key.as_str() {
            "down" if !e.keystroke.modifiers.modified() => 1,
            "up" if !e.keystroke.modifiers.modified() => -1,
            _ => return,
        };
        let now = by_key.read(cx).value();
        let at = all.iter().position(|v| **v == *now).map_or(-1, |i| i as isize);
        if let Some(v) = usize::try_from(at + step).ok().and_then(|i| all.get(i)) {
            by_key.update(cx, |i, cx| i.set_value(v.clone(), window, cx));
        }
        cx.stop_propagation();
    })
    .child(
        Button::new(SharedString::from(format!("{id}-history")))
            .small()
            .ghost()
            .icon(Icon::from(IconName::ChevronDown))
            .accessibility_label(t!("earlier-values"))
            .tooltip(t!("earlier-values"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for v in values.iter() {
                    let (v, target) = (v.clone(), target.clone());
                    menu =
                        menu.item(PopupMenuItem::new(v.clone()).on_click(move |_, window, cx| {
                            target.update(cx, |i, cx| i.set_value(v.clone(), window, cx))
                        }));
                }
                menu.scrollable(true)
            }),
    )
}
