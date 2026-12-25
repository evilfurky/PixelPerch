//! Languages: the words PixelPerch shows, in the language chosen in Settings
//! (`general.language`), or Windows' own when it is "system".
//!
//! # Marking a string
//!
//! The English text is the key. Every word the user sees goes through one
//! of these, always with a string literal, so the test in `keys` can find
//! it by reading the source:
//!
//! - `tr("Wi-Fi")` gives the text in the current language (`&'static str`
//!   for a literal). Use it where the text is drawn or made.
//! - `trf("Volume {}%", &[&pct])` fills each `{}` with the next value, in
//!   order. A translation may move the `{}` within its sentence, or write
//!   `{0}`, `{1}` to put them in another order.
//! - `k!("Thin line")` only marks a key and gives the literal back. Use it
//!   in tables, consts and statics, where a function can't be called; the
//!   code that draws the text translates it with `tr(value)`.
//!
//! Keys have no tab, no line break and no space at either end: a line of a
//! language file holds one. Text from Windows, apps, files and devices, the
//! product name, config keys and log messages are not translated.
//!
//! # Files
//!
//! `src/i18n/lang/<code>.txt`, UTF-8, one entry per line:
//! `English text<TAB>Translated text`. Lines starting with `#` are comments.
//! `keys.txt` lists every key, sorted; `NP_WRITE_KEYS=1 cargo test keys`
//! writes it again after strings change in the code.

#[cfg(test)]
mod keys;
mod pack;

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// Marks `$s` as a key to translate later with `tr`; gives it back as it is.
macro_rules! k {
    ($s:literal) => {
        $s
    };
}

/// A language PixelPerch can show.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(u8)]
pub enum Lang {
    En,
    PtBr,
    ZhCn,
    Es,
    Fr,
    De,
    Hi,
    Ja,
    Ko,
    Ru,
    Vi,
    Tr,
    He,
}

impl Lang {
    pub const ALL: [Lang; 13] = [Lang::En, Lang::PtBr, Lang::ZhCn, Lang::Es, Lang::Fr, Lang::De, Lang::Hi, Lang::Ja, Lang::Ko, Lang::Ru, Lang::Vi, Lang::Tr, Lang::He];

    /// Its value for `general.language`.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::PtBr => "pt-BR",
            Lang::ZhCn => "zh-CN",
            Lang::Es => "es",
            Lang::Fr => "fr",
            Lang::De => "de",
            Lang::Hi => "hi",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
            Lang::Ru => "ru",
            Lang::Vi => "vi",
            Lang::Tr => "tr",
            Lang::He => "he",
        }
    }

    /// Its name in its own language (never translated).
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::PtBr => "Português (Brasil)",
            Lang::ZhCn => "简体中文",
            Lang::Es => "Español",
            Lang::Fr => "Français",
            Lang::De => "Deutsch",
            Lang::Hi => "हिन्दी",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
            Lang::Ru => "Русский",
            Lang::Vi => "Tiếng Việt",
            Lang::Tr => "Türkçe",
            Lang::He => "עברית",
        }
    }

    /// The locale DirectWrite is told, so it picks the right glyph forms
    /// (Chinese, Japanese and Korean share characters) and shapes Devanagari.
    pub fn locale(self) -> &'static str {
        match self {
            Lang::En => "en-us",
            Lang::PtBr => "pt-BR",
            Lang::ZhCn => "zh-CN",
            Lang::Es => "es-ES",
            Lang::Fr => "fr-FR",
            Lang::De => "de-DE",
            Lang::Hi => "hi-IN",
            Lang::Ja => "ja-JP",
            Lang::Ko => "ko-KR",
            Lang::Ru => "ru-RU",
            Lang::Vi => "vi-VN",
            Lang::Tr => "tr-TR",
            Lang::He => "he-IL",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.code().eq_ignore_ascii_case(code))
    }

    /// The translations file. Built in packed (build.rs), unpacked when its
    /// language is first shown.
    fn file(self) -> &'static str {
        let packed: &[u8] = match self {
            Lang::En => return "",
            Lang::PtBr => include_bytes!(concat!(env!("OUT_DIR"), "/pt-BR.packed")),
            Lang::ZhCn => include_bytes!(concat!(env!("OUT_DIR"), "/zh-CN.packed")),
            Lang::Es => include_bytes!(concat!(env!("OUT_DIR"), "/es.packed")),
            Lang::Fr => include_bytes!(concat!(env!("OUT_DIR"), "/fr.packed")),
            Lang::De => include_bytes!(concat!(env!("OUT_DIR"), "/de.packed")),
            Lang::Hi => include_bytes!(concat!(env!("OUT_DIR"), "/hi.packed")),
            Lang::Ja => include_bytes!(concat!(env!("OUT_DIR"), "/ja.packed")),
            Lang::Ko => include_bytes!(concat!(env!("OUT_DIR"), "/ko.packed")),
            Lang::Ru => include_bytes!(concat!(env!("OUT_DIR"), "/ru.packed")),
            Lang::Vi => include_bytes!(concat!(env!("OUT_DIR"), "/vi.packed")),
            Lang::Tr => include_bytes!(concat!(env!("OUT_DIR"), "/tr.packed")),
            Lang::He => include_bytes!(concat!(env!("OUT_DIR"), "/he.packed")),
        };
        match pack::unpack(packed).map(String::from_utf8) {
            Some(Ok(text)) => text.leak(),
            _ => {
                crate::log::debug("the translations can't be unpacked: English it is");
                ""
            }
        }
    }

    fn from_u8(v: u8) -> Lang {
        Lang::ALL.get(v as usize).copied().unwrap_or(Lang::En)
    }
}

/// The value of `general.language` that follows Windows.
pub const SYSTEM: &str = "system";

/// The language shown now. Read from any thread: errors and tips are made
/// on worker threads too.
static CURRENT: AtomicU8 = AtomicU8::new(Lang::En as u8);

pub fn current() -> Lang {
    Lang::from_u8(CURRENT.load(Ordering::Relaxed))
}

/// Shows `lang` from now on; whether it is another one than before.
pub fn set(lang: Lang) -> bool {
    CURRENT.swap(lang as u8, Ordering::Relaxed) != lang as u8
}

/// Follows `general.language` (`system`, a code, or anything else, which
/// means `system`); whether the language changed.
pub fn apply(setting: &str) -> bool {
    set(resolve(setting, &windows_language()))
}

/// The language "Same as Windows" means on this PC.
pub fn windows_lang() -> Lang {
    from_locale(&windows_language()).unwrap_or(Lang::En)
}

/// The language for `setting`, with Windows showing `windows`.
pub fn resolve(setting: &str, windows: &str) -> Lang {
    Lang::from_code(setting).unwrap_or_else(|| from_locale(windows).unwrap_or(Lang::En))
}

/// The closest language we have for a Windows locale name ("pt-PT",
/// "zh-Hans-CN", "de-AT"…); none when we don't have it.
pub fn from_locale(name: &str) -> Option<Lang> {
    let lower = name.trim().to_ascii_lowercase().replace('_', "-");
    let mut parts = lower.split('-');
    let lang = parts.next()?;
    let rest: Vec<&str> = parts.collect();
    Some(match lang {
        "en" => Lang::En,
        "pt" => Lang::PtBr,
        // Traditional Chinese is another script: English rather than the wrong one.
        "zh" if !rest.contains(&"hans") && rest.iter().any(|p| matches!(*p, "hant" | "tw" | "hk" | "mo")) => return None,
        "zh" => Lang::ZhCn,
        "es" => Lang::Es,
        "fr" => Lang::Fr,
        "de" => Lang::De,
        "hi" => Lang::Hi,
        "ja" => Lang::Ja,
        "ko" => Lang::Ko,
        "ru" => Lang::Ru,
        "vi" => Lang::Vi,
        "tr" => Lang::Tr,
        // "iw" is Hebrew's old code, which some systems still give.
        "he" | "iw" => Lang::He,
        _ => return None,
    })
}

/// The name of the language Windows shows ("en-US"), or of the user's
/// regional format when that can't be had.
fn windows_language() -> String {
    use windows::Win32::Globalization::{GetUserDefaultLocaleName, GetUserDefaultUILanguage, LCIDToLocaleName};
    let mut buf = [0u16; 85];
    unsafe {
        let n = LCIDToLocaleName(GetUserDefaultUILanguage() as u32, Some(&mut buf), 0);
        if n > 1 {
            return String::from_utf16_lossy(&buf[..n as usize - 1]);
        }
        let n = GetUserDefaultLocaleName(&mut buf);
        if n > 1 {
            return String::from_utf16_lossy(&buf[..n as usize - 1]);
        }
    }
    String::new()
}

/// The entries of a language file: English key to translation. Lines that
/// aren't `key<TAB>translation` are left out (the tests point them out).
pub fn parse(text: &str) -> HashMap<&str, &str> {
    text.strip_prefix('\u{FEFF}')
        .unwrap_or(text)
        .lines()
        .filter_map(entry)
        .collect()
}

/// One line of a language file as (key, translation).
fn entry(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_end_matches('\r');
    if line.starts_with('#') {
        return None;
    }
    let (key, text) = line.split_once('\t')?;
    (!key.is_empty() && !text.trim().is_empty() && !text.contains('\t')).then_some((key, text))
}

fn table(lang: Lang) -> &'static HashMap<&'static str, &'static str> {
    static TABLES: [OnceLock<HashMap<&'static str, &'static str>>; Lang::ALL.len()] = [const { OnceLock::new() }; Lang::ALL.len()];
    TABLES[lang as usize].get_or_init(|| parse(lang.file()))
}

/// `key` in the current language; `key` itself when there is no translation.
pub fn tr(key: &str) -> &str {
    match current() {
        Lang::En => key,
        lang => table(lang).get(key).copied().unwrap_or(key),
    }
}

/// `key` in the current language with its `{}` filled by `args`, in order.
pub fn trf(key: &str, args: &[&dyn Display]) -> String {
    let words: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    fill(tr(key), &words)
}

/// `template` with each `{}` replaced by the next of `args`, and each
/// `{0}`, `{1}`… by that one. Other braces stay as they are.
pub fn fill(template: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(template.len() + args.iter().map(String::len).sum::<usize>());
    let mut next = 0;
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after.find('}').filter(|&c| after[..c].bytes().all(|b| b.is_ascii_digit()));
        match close {
            Some(c) => {
                let index = if c == 0 {
                    next += 1;
                    next - 1
                } else {
                    after[..c].parse().unwrap_or(usize::MAX)
                };
                match args.get(index) {
                    Some(a) => out.push_str(a),
                    None => out.push_str(&rest[open..open + c + 2]),
                }
                rest = &after[c + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// How many values `text` takes: its `{}`, `{0}`, `{1}`…
pub fn placeholders(text: &str) -> usize {
    let mut n = 0;
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(c) if after[..c].bytes().all(|b| b.is_ascii_digit()) => {
                n += 1;
                rest = &after[c + 1..];
            }
            _ => rest = after,
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_languages_map_to_the_closest_we_have() {
        assert_eq!(from_locale("en-US"), Some(Lang::En));
        assert_eq!(from_locale("en-GB"), Some(Lang::En));
        assert_eq!(from_locale("pt-PT"), Some(Lang::PtBr));
        assert_eq!(from_locale("pt-BR"), Some(Lang::PtBr));
        assert_eq!(from_locale("zh-CN"), Some(Lang::ZhCn));
        assert_eq!(from_locale("zh-SG"), Some(Lang::ZhCn));
        assert_eq!(from_locale("zh-Hans-HK"), Some(Lang::ZhCn));
        assert_eq!(from_locale("zh-TW"), None);
        assert_eq!(from_locale("zh-Hant-TW"), None);
        assert_eq!(from_locale("zh-HK"), None);
        assert_eq!(from_locale("es-MX"), Some(Lang::Es));
        assert_eq!(from_locale("fr-CA"), Some(Lang::Fr));
        assert_eq!(from_locale("de-AT"), Some(Lang::De));
        assert_eq!(from_locale("hi-IN"), Some(Lang::Hi));
        assert_eq!(from_locale("ja-JP"), Some(Lang::Ja));
        assert_eq!(from_locale("ko-KR"), Some(Lang::Ko));
        assert_eq!(from_locale("ru-RU"), Some(Lang::Ru));
        assert_eq!(from_locale("ru_UA"), Some(Lang::Ru));
        assert_eq!(from_locale("vi-VN"), Some(Lang::Vi));
        assert_eq!(from_locale("vi"), Some(Lang::Vi));
        assert_eq!(from_locale("tr-TR"), Some(Lang::Tr));
        assert_eq!(from_locale("he-IL"), Some(Lang::He));
        assert_eq!(from_locale("iw-IL"), Some(Lang::He));
        assert_eq!(from_locale("nl-NL"), None);
        assert_eq!(from_locale(""), None);
    }

    #[test]
    fn the_setting_picks_a_language_or_follows_windows() {
        assert_eq!(resolve("system", "ja-JP"), Lang::Ja);
        assert_eq!(resolve("system", "nl-NL"), Lang::En);
        assert_eq!(resolve("system", "zh-TW"), Lang::En);
        assert_eq!(resolve("de", "ja-JP"), Lang::De);
        assert_eq!(resolve("pt-BR", "en-US"), Lang::PtBr);
        assert_eq!(resolve("pt-br", "en-US"), Lang::PtBr);
        assert_eq!(resolve("klingon", "ko-KR"), Lang::Ko);
        assert_eq!(resolve("system", "vi-VN"), Lang::Vi);
        assert_eq!(resolve("vi", "en-US"), Lang::Vi);
        assert_eq!(resolve("system", "tr-TR"), Lang::Tr);
        assert_eq!(resolve("system", "he-IL"), Lang::He);
        assert_eq!(resolve("", "fr-FR"), Lang::Fr);
    }

    #[test]
    fn codes_round_trip_and_each_language_has_its_file() {
        for l in Lang::ALL {
            assert_eq!(Lang::from_code(l.code()), Some(l));
            assert_eq!(Lang::from_u8(l as u8), l);
            assert!(!l.native_name().is_empty() && !l.locale().is_empty());
        }
        assert_eq!(Lang::from_code("system"), None);
    }

    #[test]
    fn a_file_is_lines_of_key_tab_translation() {
        let t = parse("\u{FEFF}# comment\r\nWi-Fi\tWLAN\r\n\nNo tab here\nVolume {}%\tLautstärke {} %\n#Off\tAus\nEmpty\t \nTwo\ttabs\there\n\tNo key\n");
        assert_eq!(t.len(), 2, "{t:?}");
        assert_eq!(t.get("Wi-Fi"), Some(&"WLAN"));
        assert_eq!(t.get("Volume {}%"), Some(&"Lautstärke {} %"));
    }

    #[test]
    fn values_fill_the_placeholders_in_order_or_by_number() {
        let args = ["3".to_string(), "Music".to_string()];
        assert_eq!(fill("{} of {}", &args), "3 of Music");
        assert_eq!(fill("{1}: {0}", &args), "Music: 3");
        assert_eq!(fill("Volume {}%", &args[..1]), "Volume 3%");
        assert_eq!(fill("no values", &args), "no values");
        // Missing values and other braces stay as written.
        assert_eq!(fill("{} {} {}", &args), "3 Music {}");
        assert_eq!(fill("{x} {", &args), "{x} {");
        assert_eq!(fill("{5}", &args), "{5}");
    }

    #[test]
    fn placeholders_are_counted() {
        assert_eq!(placeholders("Volume {}%"), 1);
        assert_eq!(placeholders("{1} {0}"), 2);
        assert_eq!(placeholders("{x} {"), 0);
        assert_eq!(placeholders("none"), 0);
    }

    #[test]
    fn english_is_the_key_itself() {
        // The tests run in English; the global is never set to another here.
        assert_eq!(current(), Lang::En);
        assert_eq!(tr("Wi-Fi"), "Wi-Fi");
        assert_eq!(trf("Volume {}%", &[&40]), "Volume 40%");
    }
}
