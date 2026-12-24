//! Onyxcast's translations (`docs/concept.md` §5.17).
//!
//! English is the source language. All texts, from `.slint` files and from
//! Rust, are in one gettext catalog per language:
//! `crates/onyxcast-ui/translations/<lang>/LC_MESSAGES/onyxcast-ui-slint.po`.
//! Slint bundles it at build time for `@tr(…)`; this crate embeds the same
//! file for texts shown from Rust:
//!
//! ```
//! use onyxcast_i18n::{tr, trn};
//! let label: &'static str = tr!("Scenes");
//! let notice: String = tr!("Could not rename {0}: {1}", "Cam", "in use");
//! let count: String = trn!("{n} source", "{n} sources", 3);
//! ```
//!
//! Placeholders work as in Slint's `@tr`: `{}` takes the next argument,
//! `{0}`, `{1}` a given one, `{n}` the count of a plural, `{{` and `}}` are
//! braces. Logs stay English: don't wrap log lines.
//!
//! `cargo xtask i18n` updates the catalogs from the sources.

use std::collections::HashMap;
use std::fmt::{Display, Write as _};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

pub mod extract;
pub mod po;

/// The German catalog, as Slint bundles it too.
pub const GERMAN_PO: &str =
    include_str!("../../onyxcast-ui/translations/de/LC_MESSAGES/onyxcast-ui-slint.po");

/// A language the UI is shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Language {
    #[default]
    English,
    German,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::English, Self::German];

    /// The catalog folder's name, as `slint::select_bundled_translation`
    /// takes it; English, the source language, has no catalog.
    pub fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::German => "de",
        }
    }

    /// The locale libobs and its plugins show their texts in.
    pub fn obs_locale(self) -> &'static str {
        match self {
            Self::English => "en-US",
            Self::German => "de-DE",
        }
    }

    /// The language for a Windows or BCP 47 locale name such as `de-AT`:
    /// German for any German locale, else English.
    pub fn from_locale(locale: &str) -> Self {
        let base = locale
            .split(['-', '_', '.', '@'])
            .next()
            .unwrap_or_default();
        if base.eq_ignore_ascii_case("de") {
            Self::German
        } else {
            Self::English
        }
    }

    /// The language's own name, which stays untranslated in the setting.
    pub fn native_name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::German => "Deutsch",
        }
    }

    fn catalog(self) -> Option<&'static Catalog> {
        match self {
            Self::English => None,
            Self::German => {
                static GERMAN: OnceLock<Catalog> = OnceLock::new();
                Some(GERMAN.get_or_init(|| Catalog::parse(GERMAN_PO)))
            }
        }
    }
}

/// The language setting (`language` in `settings.toml`).
/// Reads and writes as `"system"`, `"en"` or `"de"`; anything else reads
/// as `System`, so an unknown language doesn't make the settings invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LanguageSetting {
    /// Follow Windows' display language: German for German, else English.
    #[default]
    System,
    English,
    German,
}

impl LanguageSetting {
    /// In the order the setting offers them.
    pub const ALL: [Self; 3] = [Self::System, Self::English, Self::German];

    /// `"system"`, `"en"` or `"de"`, as `settings.toml` has it.
    pub fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::English => "en",
            Self::German => "de",
        }
    }

    /// The setting for a code; unknown codes follow the system.
    pub fn from_code(code: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|s| s.code().eq_ignore_ascii_case(code.trim()))
            .unwrap_or_default()
    }

    /// The language to show, given Windows' display language (e.g.
    /// `"de-DE"`; `None` if unknown).
    pub fn resolve(self, system_locale: Option<&str>) -> Language {
        match self {
            Self::System => system_locale.map_or(Language::English, Language::from_locale),
            Self::English => Language::English,
            Self::German => Language::German,
        }
    }

    /// What the setting's choice reads: "System (Deutsch)" etc. in the
    /// current language; the languages by their own names.
    pub fn label(self, system: Language) -> String {
        match self {
            Self::System => tr!("System ({0})", system.native_name()),
            Self::English => Language::English.native_name().to_owned(),
            Self::German => Language::German.native_name().to_owned(),
        }
    }
}

impl Serialize for LanguageSetting {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.code())
    }
}

impl<'de> Deserialize<'de> for LanguageSetting {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let code = String::deserialize(deserializer)?;
        Ok(Self::from_code(&code))
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Makes `tr!` and friends answer in `language` from now on, on every
/// thread. Slint's own texts switch with `slint::select_bundled_translation`
/// (the UI does both).
pub fn set_language(language: Language) {
    let value = match language {
        Language::English => 0,
        Language::German => 1,
    };
    CURRENT.store(value, Ordering::Relaxed);
}

/// The language `tr!` answers in.
pub fn language() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Language::German,
        _ => Language::English,
    }
}

/// The parsed messages of one language.
struct Catalog {
    singular: HashMap<(String, String), String>,
    plural: HashMap<(String, String), Vec<String>>,
}

impl Catalog {
    fn parse(text: &str) -> Self {
        let parsed = po::parse(text).unwrap_or_else(|err| {
            // Tests catch this; a release must not die over a catalog.
            debug_assert!(false, "bad catalog: {err}");
            po::Catalog::default()
        });
        let mut catalog = Self {
            singular: HashMap::new(),
            plural: HashMap::new(),
        };
        for entry in parsed.entries {
            if !entry.is_translated() {
                continue;
            }
            let key = (entry.context, entry.msgid);
            if entry.plural.is_empty() {
                if let Some(text) = entry.msgstr.into_iter().next() {
                    catalog.singular.insert(key, text);
                }
            } else {
                catalog.plural.insert(key, entry.msgstr);
            }
        }
        catalog
    }
}

/// `msgid` in `language`, or `msgid` itself if it has no translation.
pub fn translate_in<'a>(language: Language, context: &str, msgid: &'a str) -> &'a str {
    language
        .catalog()
        .and_then(|c| c.singular.get(&(context.to_owned(), msgid.to_owned())))
        .map_or(msgid, String::as_str)
}

/// `msgid` in the current language. Prefer the [`tr!`] macro, which
/// `cargo xtask i18n` finds.
pub fn translate<'a>(context: &str, msgid: &'a str) -> &'a str {
    translate_in(language(), context, msgid)
}

/// The singular or plural form for `n` in `language`.
pub fn translate_plural_in<'a>(
    language: Language,
    context: &str,
    singular: &'a str,
    plural: &'a str,
    n: i64,
) -> &'a str {
    // English and German both have one form for 1, another for the rest.
    let form = usize::from(n != 1);
    if let Some(forms) = language
        .catalog()
        .and_then(|c| c.plural.get(&(context.to_owned(), singular.to_owned())))
        && let Some(text) = forms.get(form)
    {
        return text;
    }
    if form == 0 { singular } else { plural }
}

/// The plural form for `n` in the current language. Prefer [`trn!`].
pub fn translate_plural<'a>(context: &str, singular: &'a str, plural: &'a str, n: i64) -> &'a str {
    translate_plural_in(language(), context, singular, plural, n)
}

/// `value` with `places` decimals as `language` writes numbers: a decimal
/// comma in German ("0,0 dB"). For what the UI shows only; settings files
/// and logs keep the decimal point.
pub fn decimal_in(language: Language, value: f64, places: usize) -> String {
    // `+ 0.0` turns -0.0 into 0.0, so nothing shows "-0.0".
    let text = format!("{:.places$}", value + 0.0);
    let text = if text.starts_with('-') && text[1..].chars().all(|c| c == '0' || c == '.') {
        text[1..].to_owned()
    } else {
        text
    };
    match language {
        Language::English => text,
        Language::German => text.replace('.', ","),
    }
}

/// [`decimal_in`] the UI language.
pub fn decimal(value: f64, places: usize) -> String {
    decimal_in(language(), value, places)
}

/// Fills a translated text's placeholders as Slint's `@tr` does: `{}` the
/// next argument, `{0}` a given one, `{n}` the count, `{{` and `}}` braces.
/// A placeholder without an argument stays as it is.
pub fn format(text: &str, args: &[&dyn Display], n: Option<i64>) -> String {
    let n = n.map(|n| integer_in(language(), n));
    let mut out = String::with_capacity(text.len() + 16);
    let mut next = 0;
    let mut rest = text;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push(tail.as_bytes()[0] as char);
            rest = &tail[2..];
            continue;
        }
        if let Some(after) = tail.strip_prefix('}') {
            out.push('}');
            rest = after;
            continue;
        }
        let Some(end) = tail.find('}') else {
            out.push_str(tail);
            rest = "";
            break;
        };
        let name = tail[1..end].trim();
        let value: Option<&dyn Display> = if name.is_empty() {
            next += 1;
            args.get(next - 1).copied()
        } else if name == "n" {
            n.as_ref().map(|n| n as &dyn Display)
        } else {
            name.parse::<usize>()
                .ok()
                .and_then(|i| args.get(i).copied())
        };
        match value {
            Some(value) => {
                let _ = write!(out, "{value}");
            }
            None => out.push_str(&tail[..=end]),
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

/// The placeholders a text uses, sorted (`{}` counted in order as `{0}`,
/// `{1}`, …), for checking that a translation keeps them.
pub fn placeholders(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut next = 0;
    let mut rest = text;
    while let Some(i) = rest.find(['{', '}']) {
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            rest = &tail[2..];
            continue;
        }
        if let Some(after) = tail.strip_prefix('}') {
            rest = after;
            continue;
        }
        let Some(end) = tail.find('}') else { break };
        let name = tail[1..end].trim();
        found.push(if name.is_empty() {
            next += 1;
            (next - 1).to_string()
        } else {
            name.to_owned()
        });
        rest = &tail[end + 1..];
    }
    found.sort();
    found
}

/// Translates a text shown to the user.
///
/// - `tr!("Scenes")` → `&'static str`
/// - `tr!("Could not add {0}: {1}", name, err)` → `String`
#[macro_export]
macro_rules! tr {
    ($msgid:literal) => {
        $crate::translate("", $msgid)
    };
    ($msgid:literal, $($arg:expr),+ $(,)?) => {
        $crate::format($crate::translate("", $msgid), &[$(&$arg as &dyn ::std::fmt::Display),+], None)
    };
}

/// Marks a text for translation without translating it (gettext's `N_`):
/// for tables in `const`s whose texts are translated later with
/// [`translate`]. `cargo xtask i18n` finds it like [`tr!`].
#[macro_export]
macro_rules! tr_noop {
    ($msgid:literal) => {
        $msgid
    };
}

/// Translates a text with a context, for words that translate differently
/// in different places: `trc!("verb", "Record")`.
#[macro_export]
macro_rules! trc {
    ($context:literal, $msgid:literal) => {
        $crate::translate($context, $msgid)
    };
    ($context:literal, $msgid:literal, $($arg:expr),+ $(,)?) => {
        $crate::format($crate::translate($context, $msgid), &[$(&$arg as &dyn ::std::fmt::Display),+], None)
    };
}

/// Translates a text with a count: `trn!("{n} source", "{n} sources", n)`,
/// optionally with more arguments after the count.
#[macro_export]
macro_rules! trn {
    ($singular:literal, $plural:literal, $n:expr $(, $arg:expr)* $(,)?) => {{
        let n = ($n) as i64;
        $crate::format(
            $crate::translate_plural("", $singular, $plural, n),
            &[$(&$arg as &dyn ::std::fmt::Display),*],
            Some(n),
        )
    }};
}

/// A whole number with the language's thousands separators: "12,345", in
/// German "12.345".
pub fn integer_in(language: Language, value: i64) -> String {
    let separator = match language {
        Language::English => ',',
        Language::German => '.',
    };
    let digits = value.unsigned_abs().to_string();
    let mut out = String::from(if value < 0 { "-" } else { "" });
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_numbers_in_groups_of_three() {
        assert_eq!(integer_in(Language::English, 0), "0");
        assert_eq!(integer_in(Language::German, 999), "999");
        assert_eq!(integer_in(Language::German, 1234), "1.234");
        assert_eq!(integer_in(Language::English, 1_234_567), "1,234,567");
        assert_eq!(integer_in(Language::English, -12_345), "-12,345");
    }

    #[test]
    fn decimals_in_the_language_s_way() {
        assert_eq!(decimal_in(Language::English, 0.0, 1), "0.0");
        assert_eq!(decimal_in(Language::German, 0.0, 1), "0,0");
        assert_eq!(decimal_in(Language::German, -6.25, 1), "-6,2");
        assert_eq!(decimal_in(Language::German, 0.274, 2), "0,27");
        assert_eq!(decimal_in(Language::English, 12.346, 2), "12.35");
        assert_eq!(decimal_in(Language::German, 1500.0, 0), "1500");
        // Never a "-0,0".
        assert_eq!(decimal_in(Language::German, -0.0, 1), "0,0");
        assert_eq!(decimal_in(Language::German, -0.04, 1), "0,0");
        assert_eq!(decimal_in(Language::English, -0.04, 1), "0.0");
    }

    #[test]
    fn formats_like_slint() {
        assert_eq!(format("{} and {}", &[&"a", &1], None), "a and 1");
        assert_eq!(format("{1} before {0}", &[&"a", &"b"], None), "b before a");
        assert_eq!(format("{n} files", &[], Some(3)), "3 files");
        assert_eq!(format("{{literal}} {}", &[&"x"], None), "{literal} x");
        assert_eq!(format("missing {2}", &[&"x"], None), "missing {2}");
    }

    #[test]
    fn lists_placeholders() {
        assert_eq!(placeholders("{} of {}"), ["0", "1"]);
        assert_eq!(placeholders("{1} von {0}"), ["0", "1"]);
        assert_eq!(placeholders("{n} Quellen {{x}}"), ["n"]);
    }

    #[test]
    fn languages_from_locales_and_settings() {
        assert_eq!(Language::from_locale("de-DE"), Language::German);
        assert_eq!(Language::from_locale("de-CH"), Language::German);
        assert_eq!(Language::from_locale("de"), Language::German);
        assert_eq!(Language::from_locale("en-GB"), Language::English);
        assert_eq!(Language::from_locale("fr-FR"), Language::English);
        assert_eq!(Language::from_locale(""), Language::English);
        assert_eq!(
            LanguageSetting::System.resolve(Some("de-AT")),
            Language::German
        );
        assert_eq!(LanguageSetting::System.resolve(None), Language::English);
        assert_eq!(
            LanguageSetting::English.resolve(Some("de-DE")),
            Language::English
        );
        assert_eq!(LanguageSetting::German.resolve(None), Language::German);
        assert_eq!(LanguageSetting::from_code("de"), LanguageSetting::German);
        assert_eq!(LanguageSetting::from_code("xx"), LanguageSetting::System);
    }

    #[test]
    fn setting_reads_and_writes_as_toml() {
        #[derive(Serialize, Deserialize)]
        struct File {
            language: LanguageSetting,
        }
        for setting in LanguageSetting::ALL {
            let text = toml::to_string(&File { language: setting }).unwrap();
            assert_eq!(text.trim(), format!("language = \"{}\"", setting.code()));
            let back: File = toml::from_str(&text).unwrap();
            assert_eq!(back.language, setting);
        }
        let unknown: File = toml::from_str("language = \"fr\"").unwrap();
        assert_eq!(unknown.language, LanguageSetting::System);
    }

    #[test]
    fn translates_from_the_catalog() {
        // English is the source: unchanged.
        assert_eq!(translate_in(Language::English, "", "Settings"), "Settings");
        // Unknown texts stay as they are.
        assert_eq!(
            translate_in(Language::German, "", "no such text ✓"),
            "no such text ✓"
        );
        assert_eq!(
            translate_in(Language::German, "", "Settings"),
            "Einstellungen"
        );
    }

    /// Every message of the German catalog is translated, and keeps the
    /// placeholders of its English text.
    #[test]
    fn german_catalog_is_complete_and_keeps_placeholders() {
        let catalog = po::parse(GERMAN_PO).expect("the German catalog parses");
        assert!(!catalog.entries.is_empty());
        let mut problems = Vec::new();
        for entry in &catalog.entries {
            if !entry.is_translated() {
                problems.push(format!("untranslated: {:?}", entry.msgid));
                continue;
            }
            if entry.plural.is_empty() {
                if placeholders(&entry.msgid) != placeholders(&entry.msgstr[0]) {
                    problems.push(format!(
                        "placeholders differ: {:?} → {:?}",
                        entry.msgid, entry.msgstr[0]
                    ));
                }
            } else {
                if entry.msgstr.len() != 2 {
                    problems.push(format!("needs 2 plural forms: {:?}", entry.msgid));
                }
                let english = placeholders(&entry.plural);
                for form in &entry.msgstr {
                    // The singular form may leave out {n} ("one source").
                    let mut german = placeholders(form);
                    let mut wanted = english.clone();
                    if !german.contains(&"n".to_owned()) {
                        wanted.retain(|p| p != "n");
                        german.retain(|p| p != "n");
                    }
                    if german != wanted {
                        problems.push(format!(
                            "placeholders differ: {:?} → {:?}",
                            entry.plural, form
                        ));
                    }
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// Every text in the sources is in the catalog: run `cargo xtask i18n`
    /// after adding or changing texts, then translate the new ones.
    #[test]
    fn catalog_has_every_text_of_the_sources() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let catalog = po::parse(GERMAN_PO).unwrap();
        let known: std::collections::HashSet<(&str, &str)> =
            catalog.entries.iter().map(po::Entry::key).collect();
        let missing: Vec<String> = sources::messages(&root)
            .into_iter()
            .filter(|m| !known.contains(&(m.context.as_str(), m.msgid.as_str())))
            .map(|m| format!("{} {:?}", m.reference, m.msgid))
            .collect();
        assert!(
            missing.is_empty(),
            "not in the catalog (run `cargo xtask i18n`):\n{}",
            missing.join("\n")
        );
    }
}

/// Walks the workspace for translatable texts (`cargo xtask i18n` and tests).
pub mod sources {
    use std::path::{Path, PathBuf};

    use crate::extract::{self, Message};

    /// Crates whose texts are not shown in the UI.
    const SKIPPED_CRATES: [&str; 1] = ["onyxcast-obs-sys"];

    /// The `.slint` files under `crates/onyxcast-ui/ui` and the `.rs` files
    /// of the crates' `src` folders, sorted.
    pub fn files(root: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        collect(&root.join("crates/onyxcast-ui/ui"), "slint", &mut files);
        if let Ok(crates) = std::fs::read_dir(root.join("crates")) {
            for krate in crates.flatten() {
                let name = krate.file_name().to_string_lossy().into_owned();
                if !SKIPPED_CRATES.contains(&name.as_str()) {
                    collect(&krate.path().join("src"), "rs", &mut files);
                }
            }
        }
        files.sort();
        files
    }

    fn collect(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, extension, out);
            } else if path.extension().is_some_and(|e| e == extension) {
                out.push(path);
            }
        }
    }

    /// Every translatable text of the workspace at `root`, in file order,
    /// with references relative to `root` and forward slashes.
    pub fn messages(root: &Path) -> Vec<Message> {
        let mut out = Vec::new();
        for path in files(root) {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let relative = relative.trim_start_matches("./");
            if path.extension().is_some_and(|e| e == "slint") {
                out.extend(extract::slint(relative, &text));
            } else {
                out.extend(extract::rust(relative, &text));
            }
        }
        out
    }
}
