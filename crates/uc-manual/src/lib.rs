//! The user manual: one HTML file for each language, written when the
//! application is built and installed with it.
//!
//! `template.html` is the page, `locales/<language>/manual.html` the text.
//! Names of commands, menus and settings are not written there, only their
//! keys (`{{cmd-copy}}`), and shortcuts as `{{key:copy}}`: the manual then
//! says what the application says.

use std::{borrow::Cow, io, path::Path};
use uc_core::{
    config::Keys,
    keymap::{Command, Keymap, Os},
};

const TEMPLATE: &str = include_str!("../template.html");

macro_rules! texts {
    ($($tag:literal)+) => {
        &[$(($tag, include_str!(concat!("../../../locales/", $tag, "/manual.html")))),+]
    };
}

/// Language and text.
const TEXTS: &[(&str, &str)] = texts! {
    "id-ID"
    "cs-CZ"
    "de-DE"
    "en-US"
    "es-ES"
    "fr-FR"
    "it-IT"
    "pl-PL"
    "pt-BR"
    "uk-UA"
    "hi-IN"
    "bn-BD"
    "zh-CN"
    "ja-JP"
};

const SYSTEMS: [(Os, &str); 3] = [(Os::Linux, "linux"), (Os::Windows, "windows"), (Os::Mac, "mac")];

/// By the name Cargo uses.
pub fn system(target_os: &str) -> Os {
    match target_os {
        "windows" => Os::Windows,
        "macos" => Os::Mac,
        _ => Os::Linux,
    }
}

/// Dialogs lead to these places. Systems drop the end of `manual.html#place`
/// when they open a file, so each place has a page that leads to it.
pub const PLACES: [&str; 2] = ["google-drive", "onedrive"];

/// Write `<language>.html` for all languages, and `<language>.<place>.html`. Changes the current language.
pub fn write(dir: &Path, os: Os) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for (tag, text) in TEXTS {
        uc_i18n::set_language(tag);
        std::fs::write(dir.join(format!("{tag}.html")), render(tag, text, os).0)?;
        for place in PLACES {
            let to = format!("{tag}.html#{place}");
            let page = format!(
                "<!DOCTYPE html><html lang=\"{tag}\"><head><meta charset=\"utf-8\">\
                 <title>Ultimate Commander</title>\
                 <meta http-equiv=\"refresh\" content=\"0;url={to}\"></head>\
                 <body><a href=\"{to}\">Ultimate Commander</a></body></html>\n"
            );
            std::fs::write(dir.join(format!("{tag}.{place}.html")), page)?;
        }
    }
    Ok(())
}

/// The page and the placeholders without a meaning.
fn render(tag: &str, text: &str, os: Os) -> (String, Vec<String>) {
    let keys = Keys::default();
    let maps = SYSTEMS.map(|(os, name)| {
        (os, name, Keymap::build(keys.profile, os, keys.strict_ctrl, &keys.overrides).0)
    });
    let source = TEMPLATE.replacen("{{content}}", text, 1);
    let (mut out, mut bad) = (String::with_capacity(source.len() * 5 / 4), Vec::new());
    let mut rest = source.as_str();
    while let Some((before, after)) = rest.split_once("{{") {
        out += before;
        let Some((name, after)) = after.split_once("}}") else {
            bad.push(after.chars().take(20).collect());
            out += "{{";
            rest = after;
            continue;
        };
        rest = after;
        let value: Option<Cow<str>> = match name {
            "lang" => Some(tag.into()),
            "os" => SYSTEMS.iter().find(|s| s.0 == os).map(|s| s.1.into()),
            "version" => Some(env!("CARGO_PKG_VERSION").into()),
            _ => match name.split_once(':') {
                Some(("key", id)) => id.parse().ok().map(|c| shortcuts(c, 9, &maps).into()),
                // In sentences the first one is enough.
                Some(("key1", id)) => id.parse().ok().map(|c| shortcuts(c, 1, &maps).into()),
                _ => application_text(name).map(Into::into),
            },
        };
        out += &value.unwrap_or_else(|| {
            bad.push(name.into());
            escape(name).into()
        });
    }
    out += rest;
    (out, bad)
}

fn application_text(name: &str) -> Option<String> {
    let (key, plain) = match name.split_once('|') {
        Some((key, "plain")) => (key, true),
        Some(_) => return None,
        None => (name, false),
    };
    let text = uc_i18n::t!(key);
    if text == key {
        return None;
    }
    let text = if key.starts_with("menu-") { uc_i18n::without_letter(&text) } else { text };
    Some(escape(if plain { without_ending(&text) } else { &text }))
}

/// `Pack…`, `Name:` and `Editor (empty: system default)` for use in a sentence.
fn without_ending(text: &str) -> &str {
    let end = |c: char| c.is_whitespace() || "….:：".contains(c);
    let text = text.trim_end_matches(end);
    match text.strip_suffix([')', '）']).and_then(|t| t.rfind(['(', '（'])) {
        Some(hint) if hint > 0 => text[..hint].trim_end_matches(end),
        _ => text,
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// At most so many shortcuts of a command, once for the systems that have the same ones.
fn shortcuts(command: Command, most: usize, maps: &[(Os, &str, Keymap)]) -> String {
    let mut variants: Vec<(String, Vec<&str>)> = Vec::new();
    for (os, name, map) in maps {
        let keys: Vec<_> = map
            .chords(command)
            .take(most)
            .map(|c| format!("<kbd>{}</kbd>", escape(&c.label(*os))))
            .collect();
        let keys =
            if keys.is_empty() { "<kbd class=\"none\">–</kbd>".into() } else { keys.join(" / ") };
        match variants.iter_mut().find(|v| v.0 == keys) {
            Some(v) => v.1.push(name),
            None => variants.push((keys, vec![name])),
        }
    }
    if variants.len() == 1 {
        return variants.remove(0).0;
    }
    let span = |(keys, on): &(String, Vec<&str>)| {
        format!("<span data-os=\"{}\">{keys}</span>", on.join(" "))
    };
    variants.iter().map(span).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The language belongs to the whole program.
    static LANGUAGE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Tags with ids, systems and placeholders in the order of the text. The
    /// words between them are the only thing that a translation may change.
    fn structure(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        for tag in text.split('<').skip(1).filter_map(|t| t.split('>').next()) {
            let name = tag.split_whitespace().next().unwrap_or("");
            if ["section", "h2", "h3", "table", "tr", "aside", "li"].contains(&name) {
                let of = |a: &str| Some(tag.split_once(a)?.1.split('"').next()?.to_string());
                let id = of(" id=\"").unwrap_or_default();
                let os = of("data-os=\"").unwrap_or_default();
                out.push(format!("{name} {id} {os}"));
            }
        }
        out
    }

    fn placeholders(text: &str) -> Vec<&str> {
        let mut all: Vec<_> =
            text.split("{{").skip(1).filter_map(|p| p.split("}}").next()).collect();
        all.sort();
        all
    }

    #[test]
    fn texts_are_complete() {
        let _language = LANGUAGE.lock();
        let english = TEXTS.iter().find(|t| t.0 == uc_i18n::DEFAULT).unwrap().1;
        for (tag, text) in TEXTS {
            uc_i18n::set_language(tag);
            for (os, name) in SYSTEMS {
                let (page, bad) = render(tag, text, os);
                assert!(bad.is_empty(), "{tag}: unknown {bad:?}");
                assert!(page.contains(&format!("data-os=\"{name}\"")));
                assert!(page.contains(&format!("lang=\"{tag}\"")));
                for outside in ["src=\"http", "href=\"//", "<link", "@import", "url(http"] {
                    assert!(!page.contains(outside), "{tag}: {outside}");
                }
            }
            for (n, (a, b)) in structure(english).iter().zip(structure(text)).enumerate() {
                assert_eq!(*a, b, "{tag}: element {n}");
            }
            assert_eq!(structure(english).len(), structure(text).len(), "{tag}");
            assert_eq!(placeholders(english), placeholders(text), "{tag}");
            let ids: Vec<_> =
                text.split(" id=\"").skip(1).filter_map(|i| i.split('"').next()).collect();
            for (n, id) in ids.iter().enumerate() {
                assert!(!ids[..n].contains(id), "{tag}: id {id} is there twice");
            }
            assert!(PLACES.iter().all(|p| ids.contains(p)), "{tag}");
            for link in text.split("href=\"#").skip(1).filter_map(|l| l.split('"').next()) {
                assert!(ids.contains(&link), "{tag}: a link to {link}");
            }
        }
        uc_i18n::set_language("en-US");
    }

    #[test]
    fn names_in_sentences() {
        let _language = LANGUAGE.lock();
        for (text, plain) in [
            ("Pack…", "Pack"),
            ("Name:", "Name"),
            ("Editor (empty: system default):", "Editor"),
            ("编辑器（留空：系统默认）：", "编辑器"),
            ("Mark all", "Mark all"),
        ] {
            assert_eq!(without_ending(text), plain);
        }
    }

    #[test]
    fn shortcuts_by_system() {
        let _language = LANGUAGE.lock();
        let text = "{{key:multi-rename}}|{{key:view}}|{{nonsense}}|{{key:x}}";
        let (page, bad) = render("en-US", text, Os::Linux);
        assert!(page.contains(
            "<span data-os=\"linux windows\"><kbd>Ctrl+M</kbd></span>\
             <span data-os=\"mac\"><kbd>⌘M</kbd></span>|<kbd>F3</kbd>|nonsense|key:x"
        ));
        assert_eq!(&bad[..2], ["nonsense", "key:x"]);
    }
}
