//! The language of the interface: English, German, Spanish, French,
//! Portuguese, Russian and Chinese. The English text is the key: [`t`] gives
//! its translation in the current language, [`tf`] also fills its `{}`
//! places. The translations are in `assets/lang/<code>.lng`, built into the
//! program. The language comes from the saved state, or from the system
//! locale at the first start, and can be changed in the header bar.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    De,
    Es,
    Fr,
    Pt,
    Ru,
    Zh,
}

impl Lang {
    /// In the order of the language menu (that of firmware-config-rs).
    pub const ALL: [Lang; 7] = [
        Lang::En,
        Lang::De,
        Lang::Es,
        Lang::Fr,
        Lang::Pt,
        Lang::Ru,
        Lang::Zh,
    ];

    /// The value in the settings and the name of the translation file.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::De => "de",
            Lang::Es => "es",
            Lang::Fr => "fr",
            Lang::Pt => "pt",
            Lang::Ru => "ru",
            Lang::Zh => "zh",
        }
    }

    /// The short label in the title bar.
    pub fn short(self) -> &'static str {
        match self {
            Lang::En => "EN",
            Lang::De => "DE",
            Lang::Es => "ES",
            Lang::Fr => "FR",
            Lang::Pt => "PT",
            Lang::Ru => "RU",
            Lang::Zh => "中文",
        }
    }

    /// The name in its own language (the items of the language menu).
    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::De => "Deutsch",
            Lang::Es => "Español",
            Lang::Fr => "Français",
            Lang::Pt => "Português",
            Lang::Ru => "Русский",
            Lang::Zh => "中文",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        let code = code.trim().to_ascii_lowercase();
        Lang::ALL.into_iter().find(|l| l.code() == code)
    }

    /// The language of the system locale (`LANGUAGE`, `LC_ALL`,
    /// `LC_MESSAGES`, `LANG`, the first one set).
    pub fn from_env() -> Lang {
        ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .find(|v| !v.is_empty())
            .map(|v| Self::from_locale(&v))
            .unwrap_or(Lang::En)
    }

    /// `ru_RU.UTF-8` → Russian; `LANGUAGE` may list several (`de:en`).
    fn from_locale(value: &str) -> Lang {
        let first = value.split(':').next().unwrap_or_default();
        let code: String = first
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        Lang::from_code(&code).unwrap_or(Lang::En)
    }

    fn index(self) -> usize {
        Lang::ALL.iter().position(|&l| l == self).unwrap_or(0)
    }

    /// The translation file (none for English).
    fn file(self) -> &'static str {
        match self {
            Lang::En => "",
            Lang::De => include_str!("../assets/lang/de.lng"),
            Lang::Es => include_str!("../assets/lang/es.lng"),
            Lang::Fr => include_str!("../assets/lang/fr.lng"),
            Lang::Pt => include_str!("../assets/lang/pt.lng"),
            Lang::Ru => include_str!("../assets/lang/ru.lng"),
            Lang::Zh => include_str!("../assets/lang/zh.lng"),
        }
    }

    /// The English → translation table, read once.
    fn table(self) -> &'static HashMap<String, &'static str> {
        static TABLES: [OnceLock<HashMap<String, &'static str>>; 7] =
            [const { OnceLock::new() }; 7];
        TABLES[self.index()].get_or_init(|| {
            parse(self.file(), self.code())
                .into_iter()
                .map(|(en, text)| (en, &*Box::leak(text.into_boxed_str())))
                .collect()
        })
    }
}

static LANG: AtomicU8 = AtomicU8::new(0);

pub fn lang() -> Lang {
    Lang::ALL[(LANG.load(Ordering::Relaxed) as usize).min(Lang::ALL.len() - 1)]
}

pub fn set_lang(lang: Lang) {
    LANG.store(lang.index() as u8, Ordering::Relaxed);
}

/// The text in the current language (English when it has no translation).
pub fn t(en: &'static str) -> &'static str {
    t_in(lang(), en)
}

/// [`t`] with its `{}` places filled in order.
pub fn tf(en: &'static str, args: &[&dyn std::fmt::Display]) -> String {
    fill(t(en), args)
}

/// The text in `lang` (English when it has no translation).
pub fn t_in(lang: Lang, en: &'static str) -> &'static str {
    match lang {
        Lang::En => en,
        l => l.table().get(en).copied().unwrap_or(en),
    }
}

/// [`t_in`] with its `{}` places filled in order.
pub fn tf_in(lang: Lang, en: &'static str, args: &[&dyn std::fmt::Display]) -> String {
    fill(t_in(lang, en), args)
}

fn fill(template: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = String::new();
    let mut args = args.iter();
    let mut parts = template.split("{}").peekable();
    while let Some(part) = parts.next() {
        out.push_str(part);
        if parts.peek().is_some()
            && let Some(a) = args.next()
        {
            out.push_str(&a.to_string());
        }
    }
    out
}

/// The pairs of a `.lng` file: `EN:>` the English text, then `XX:>` its
/// translation (`XX` the code in capitals); `\n` is a line break, `\\` a
/// backslash; lines starting with `#` and empty lines are skipped.
fn parse(text: &str, code: &str) -> Vec<(String, String)> {
    let tag = format!("{}:>", code.to_ascii_uppercase());
    let mut out = Vec::new();
    let mut en: Option<String> = None;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(s) = line.strip_prefix("EN:>") {
            en = Some(unescape(s));
        } else if let Some(s) = line.strip_prefix(&tag)
            && let Some(e) = en.take()
        {
            out.push((e, unescape(s)));
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn locale_and_codes() {
        assert_eq!(Lang::from_locale("ru_RU.UTF-8"), Lang::Ru);
        assert_eq!(Lang::from_locale("de_DE.UTF-8"), Lang::De);
        assert_eq!(Lang::from_locale("zh_CN.UTF-8"), Lang::Zh);
        assert_eq!(Lang::from_locale("pt_BR"), Lang::Pt);
        assert_eq!(Lang::from_locale("fr:en"), Lang::Fr);
        assert_eq!(Lang::from_locale("en_US.UTF-8"), Lang::En);
        assert_eq!(Lang::from_locale("C.UTF-8"), Lang::En);
        assert_eq!(Lang::from_locale("ja_JP.UTF-8"), Lang::En);
        assert_eq!(Lang::from_code("RU"), Some(Lang::Ru));
        assert_eq!(Lang::from_code("xx"), None);
    }

    #[test]
    fn placeholders() {
        assert_eq!(fill("a {} b {}", &[&1, &"x"]), "a 1 b x");
        assert_eq!(fill("no places", &[&1]), "no places");
        assert_eq!(unescape(r"a\nb\\c"), "a\nb\\c");
    }

    /// Every language translates the same texts as Russian (the reference),
    /// once each, with as many `{}` places, and nothing is left empty.
    #[test]
    fn translation_files_are_complete() {
        let reference: Vec<(String, String)> = parse(Lang::Ru.file(), "ru");
        let keys: HashSet<&str> = reference.iter().map(|(e, _)| e.as_str()).collect();
        assert!(keys.len() > 100);
        for lang in Lang::ALL.into_iter().filter(|&l| l != Lang::En) {
            let pairs = parse(lang.file(), lang.code());
            let mut seen = HashSet::new();
            for (en, text) in &pairs {
                assert!(seen.insert(en.as_str()), "{lang:?}: twice: {en}");
                assert!(keys.contains(en.as_str()), "{lang:?}: unknown: {en}");
                assert!(!text.trim().is_empty(), "{lang:?}: empty: {en}");
                assert_eq!(
                    en.matches("{}").count(),
                    text.matches("{}").count(),
                    "{lang:?}: places: {en}"
                );
            }
            for k in &keys {
                assert!(seen.contains(k), "{lang:?}: missing: {k}");
            }
        }
    }

    /// The texts of the program's code have translations (a sample of each
    /// part: window, menus, dialogs, jobs, errors).
    #[test]
    fn code_texts_are_in_the_files() {
        let keys: HashSet<String> = parse(Lang::Ru.file(), "ru")
            .into_iter()
            .map(|(e, _)| e)
            .collect();
        // Every literal passed to `tr(` / `tf(` in the sources, plus the
        // labels of the const tables that are translated where they are shown.
        let mut texts: Vec<String> = [
            include_str!("app.rs"),
            include_str!("worker.rs"),
            include_str!("udev.rs"),
            include_str!("wlink_log.rs"),
            include_str!("state.rs"),
        ]
        .into_iter()
        .flat_map(literals)
        .collect();
        texts.extend(crate::wlink_log::TEMPLATES.iter().map(|s| s.to_string()));
        texts.extend(
            [
                "High",
                "Medium",
                "Low",
                "Debug interface",
                "Erase through SWD/SDI",
                "Probe cuts target power first",
                "Needs the nRST line connected",
                "Raw binary",
                "No answer from the chip, retrying…",
                "yes",
                "no",
            ]
            .map(String::from),
        );
        assert!(texts.len() > 100, "only {} texts found", texts.len());
        for en in texts {
            assert!(keys.contains(&en), "missing translation: {en}");
        }
    }

    /// String literals that directly follow `tr(` or `tf(`.
    fn literals(src: &str) -> Vec<String> {
        let mut out = Vec::new();
        for start in ["tr(", "tf("] {
            for (i, _) in src.match_indices(start) {
                let before = src[..i].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let rest = src[i + start.len()..].trim_start();
                let Some(body) = rest.strip_prefix('"') else {
                    continue;
                };
                let mut text = String::new();
                let mut chars = body.chars();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => text.push(chars.next().unwrap_or('\\')),
                        c => text.push(c),
                    }
                }
                out.push(text);
            }
        }
        out
    }
}
