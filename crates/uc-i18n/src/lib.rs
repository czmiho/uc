//! Texts of the application in the user's language.
//!
//! `locales/<language>/main.ftl` is compiled in. Files of the same layout in
//! the user's configuration directory extend or override it, so a translation
//! can be tried out without building anything. A text missing in a language
//! falls back to English.

pub use fluent_bundle::FluentValue;
use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use parking_lot::RwLock;
use std::{collections::BTreeMap, path::Path, sync::LazyLock};
use unic_langid::LanguageIdentifier;

pub const DEFAULT: &str = "en-US";

macro_rules! built_in {
    ($($tag:literal $name:literal)+) => {
        &[$(($tag, $name, include_str!(concat!("../../../locales/", $tag, "/main.ftl")))),+]
    };
}

/// Tag, name in the language itself and the texts.
pub const BUILT_IN: &[(&str, &str, &str)] = built_in! {
    "id-ID" "Bahasa Indonesia"
    "cs-CZ" "Čeština"
    "de-DE" "Deutsch"
    "en-US" "English"
    "es-ES" "Español"
    "fr-FR" "Français"
    "it-IT" "Italiano"
    "pl-PL" "Polski"
    "pt-BR" "Português (Brasil)"
    "uk-UA" "Українська"
    "hi-IN" "हिन्दी"
    "bn-BD" "বাংলা"
    "zh-CN" "简体中文"
    "ja-JP" "日本語"
};

type Bundle = FluentBundle<FluentResource>;

struct State {
    sources: BTreeMap<String, Vec<String>>,
    language: String,
    current: Bundle,
    english: Bundle,
}

fn bundle(language: &str, sources: &[String]) -> Bundle {
    let id: LanguageIdentifier = language.parse().unwrap_or_default();
    let mut b = FluentBundle::new_concurrent(vec![id]);
    // The marks would show up as boxes in fonts without them.
    b.set_use_isolating(false);
    for s in sources {
        // The parser keeps the good messages of a file with mistakes.
        let r = FluentResource::try_new(s.clone()).unwrap_or_else(|(r, _)| r);
        b.add_resource_overriding(r);
    }
    b
}

static STATE: LazyLock<RwLock<State>> = LazyLock::new(|| {
    let sources: BTreeMap<_, _> =
        BUILT_IN.iter().map(|(l, _, s)| (l.to_string(), vec![s.to_string()])).collect();
    let english = || bundle(DEFAULT, &sources[DEFAULT]);
    RwLock::new(State { language: DEFAULT.into(), current: english(), english: english(), sources })
});

/// Load `<dir>/<language>/*.ftl`. Call before [`set_language`].
pub fn load_dir(dir: &Path) {
    let mut st = STATE.write();
    for lang in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = lang.file_name().to_string_lossy().into_owned();
        if name.parse::<LanguageIdentifier>().is_err() {
            continue;
        }
        for f in std::fs::read_dir(lang.path()).into_iter().flatten().flatten() {
            if f.path().extension().is_some_and(|e| e == "ftl")
                && let Ok(s) = std::fs::read_to_string(f.path())
            {
                st.sources.entry(name.clone()).or_default().push(s);
            }
        }
    }
}

/// Tags and names of all languages, those from the user's directory last.
pub fn languages() -> Vec<(String, String)> {
    let mut all: Vec<_> =
        BUILT_IN.iter().map(|(tag, name, _)| (tag.to_string(), name.to_string())).collect();
    let st = STATE.read();
    let built_in = |tag: &String| BUILT_IN.iter().any(|b| b.0 == tag);
    all.extend(st.sources.keys().filter(|t| !built_in(t)).map(|t| (t.clone(), t.clone())));
    all
}

pub fn language() -> String {
    STATE.read().language.clone()
}

/// Locale that the system uses for dates, which need not be the one of texts.
pub fn date_locale() -> String {
    let set = |n| std::env::var(n).ok().filter(|v| !v.is_empty());
    let unix = cfg!(all(unix, not(target_os = "macos")));
    unix.then(|| ["LC_ALL", "LC_TIME", "LANG"].into_iter().find_map(set))
        .flatten()
        .or_else(sys_locale::get_locale)
        .unwrap_or_default()
}

/// An empty tag means the language of the system.
pub fn set_language(tag: &str) {
    let wanted =
        if tag.is_empty() { sys_locale::get_locale().unwrap_or_default() } else { tag.to_string() };
    // `cs_CZ.UTF-8`, `de_DE@euro`
    let wanted = wanted.split(['.', '@']).next().unwrap_or("").replace('_', "-");
    let mut st = STATE.write();
    let base = |s: &str| {
        let s = s.to_lowercase();
        // Traditional Chinese is not a variant of the simplified one.
        let traditional = ["zh-tw", "zh-hk", "zh-mo", "zh-hant"].iter().any(|t| s.starts_with(t));
        if traditional { "zh-hant".into() } else { s.split('-').next().unwrap_or("").to_string() }
    };
    let found = st
        .sources
        .keys()
        .find(|l| l.eq_ignore_ascii_case(&wanted))
        .or_else(|| st.sources.keys().find(|l| base(l) == base(&wanted)))
        .cloned()
        .unwrap_or_else(|| DEFAULT.into());
    st.current = bundle(&found, &st.sources[&found]);
    st.language = found;
}

pub fn translate(key: &str, args: &[(&'static str, FluentValue<'static>)]) -> String {
    let st = STATE.read();
    let args: FluentArgs = args.iter().cloned().collect();
    for b in [&st.current, &st.english] {
        if let Some(p) = b.get_message(key).and_then(|m| m.value()) {
            return b.format_pattern(p, Some(&args), &mut Vec::new()).into_owned();
        }
    }
    key.to_string()
}

/// `&Help` and `帮助(&H)` without what belongs to the menu only.
pub fn without_letter(title: &str) -> String {
    match title.split_once("(&") {
        Some((name, _)) => name.trim_end().into(),
        None => title.replace('&', ""),
    }
}

/// `t!("key")` or `t!("key", count = 3, name = name)`.
#[macro_export]
macro_rules! t {
    ($key:expr) => { $crate::translate($key, &[]) };
    ($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::translate($key, &[$((stringify!($name), $crate::FluentValue::from($value))),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    /// Key -> variables used in its text.
    fn messages(src: &str) -> BTreeMap<String, BTreeSet<String>> {
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut key = String::new();
        for line in src.lines().filter(|l| !l.starts_with('#')) {
            if !line.starts_with([' ', '}'])
                && let Some((k, _)) = line.split_once(" =")
            {
                key = k.to_string();
                assert!(out.insert(key.clone(), BTreeSet::new()).is_none(), "{key} is there twice");
            }
            for v in line.split('$').skip(1) {
                let v = v.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap();
                out.get_mut(&key).unwrap().insert(v.to_string());
            }
        }
        out
    }

    fn english() -> BTreeMap<String, BTreeSet<String>> {
        messages(BUILT_IN.iter().find(|b| b.0 == DEFAULT).unwrap().2)
    }

    #[test]
    fn translations_match() {
        let english = english();
        for (lang, _, src) in BUILT_IN {
            assert!(FluentResource::try_new(src.to_string()).is_ok(), "{lang} has syntax errors");
            let other = messages(src);
            let missing: Vec<_> = english.keys().filter(|k| !other.contains_key(*k)).collect();
            let extra: Vec<_> = other.keys().filter(|k| !english.contains_key(*k)).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "{lang}: missing {missing:?}, extra {extra:?}"
            );
            for (k, v) in &other {
                assert_eq!(*v, english[k], "{lang}: variables of {k}");
            }
            // The menus open with Alt and the letter after `&`, a Latin one:
            // others cannot be typed that way.
            let menus: Vec<_> = src.lines().filter(|l| l.starts_with("menu-")).collect();
            let letters: BTreeSet<_> = menus
                .iter()
                .filter_map(|l| l.split_once('&')?.1.chars().next())
                .map(|c| c.to_ascii_lowercase())
                .filter(|c| c.is_alphabetic() && *c < '\u{250}')
                .collect();
            assert_eq!(letters.len(), menus.len(), "{lang}: letters of the menus {menus:?}");
        }
    }

    /// Every key used in the sources exists, and none is left over.
    #[test]
    fn sources_and_texts_agree() {
        let english = english();
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut text = String::new();
        let mut todo: Vec<_> = ["uc-ui", "uc-app", "uc-ops", "uc-archive", "uc-import"]
            .map(|c| crates.join(c).join("src"))
            .into();
        while let Some(d) = todo.pop() {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                if e.path().is_dir() {
                    todo.push(e.path());
                } else if e.path().extension().is_some_and(|x| x == "rs") {
                    text += &std::fs::read_to_string(e.path()).unwrap();
                }
            }
        }
        let mut bad = Vec::new();
        // `format!(` ends the same way.
        for call in text.replace("mat!(", "").split("t!(").skip(1) {
            if let Some(k) = call.trim_start().strip_prefix('"').and_then(|c| c.split('"').next())
                && !english.contains_key(k)
            {
                bad.push(k.to_string());
            }
        }
        assert!(bad.is_empty(), "no text for {bad:?}");
        // Names of commands are looked up by their identifiers.
        let keymap = std::fs::read_to_string(crates.join("uc-core/src/keymap.rs")).unwrap();
        let list = keymap.split("commands! {").nth(1).unwrap().split("\n}").next().unwrap();
        let commands: Vec<_> =
            list.split('"').skip(1).step_by(2).map(|id| format!("cmd-{id}")).collect();
        assert!(commands.len() > 50);
        let missing: Vec<_> = commands.iter().filter(|k| !english.contains_key(*k)).collect();
        assert!(missing.is_empty(), "no text for {missing:?}");
        let unused: Vec<_> = english
            .keys()
            .filter(|k| !commands.contains(k) && !text.contains(&format!("\"{k}\"")))
            .collect();
        assert!(unused.is_empty(), "unused texts {unused:?}");
    }

    #[test]
    fn languages_and_fallback() {
        let d = std::env::temp_dir().join(format!("uc-i18n-{}", std::process::id()));
        std::fs::create_dir_all(d.join("sv")).unwrap();
        std::fs::write(d.join("sv/x.ftl"), "cancel = Avbryt\n").unwrap();
        load_dir(&d);
        std::fs::remove_dir_all(&d).unwrap();
        set_language("cs");
        assert_eq!(language(), "cs-CZ");
        assert_eq!(t!("cancel"), "Zrušit");
        for (tag, n, text) in [
            ("cs-CZ", 1, "1 soubor"),
            ("cs-CZ", 3, "3 soubory"),
            ("cs-CZ", 5, "5 souborů"),
            ("pl-PL", 22, "22 pliki"),
            ("pl-PL", 12, "12 plików"),
            ("uk-UA", 21, "21 файл"),
            ("uk-UA", 11, "11 файлів"),
            ("fr-FR", 0, "0 fichier"),
            ("ja-JP", 1, "1 個のファイル"),
        ] {
            set_language(tag);
            assert_eq!(t!("files", count = n), text, "{tag}");
        }
        for (system, tag) in [
            ("de_AT.UTF-8", "de-DE"),
            ("pt-PT", "pt-BR"),
            ("zh_CN.UTF-8", "zh-CN"),
            ("zh-Hans-SG", "zh-CN"),
            ("zh-TW", "en-US"),
            ("zh-Hant-HK", "en-US"),
            ("ru-RU", "en-US"),
            ("C", "en-US"),
        ] {
            set_language(system);
            assert_eq!(language(), tag, "{system}");
        }
        assert_eq!(languages().last().unwrap().0, "sv");
        set_language("sv_SE.UTF-8");
        assert_eq!(t!("cancel"), "Avbryt");
        assert_eq!(t!("files", count = 5), "5 files");
        assert_eq!(t!("no-such-key"), "no-such-key");
        set_language("en-US");
    }
}
