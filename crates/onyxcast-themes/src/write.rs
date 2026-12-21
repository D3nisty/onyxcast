//! Writing a theme the user designed in the theme editor
//! (`docs/concept.md` §4.3): every token, so it doesn't change when a
//! built-in theme it started from changes.

use crate::library::{ROOT_THEME, SCHEMA_VERSION};
use crate::tokens::{Tokens, quoted};

/// The text of a `theme.toml` with every token of `tokens`.
pub fn theme_file(id: &str, name: &str, tokens: &Tokens) -> String {
    let mut out = format!(
        "# Made with Onyxcast's theme editor (Settings → Appearance).\n\
         [theme]\nid = {}\nname = {}\nextends = {}\nschema = {SCHEMA_VERSION}\n",
        quoted(id),
        quoted(name),
        quoted(ROOT_THEME),
    );
    let mut section = "";
    for (key, value) in tokens.written() {
        let (group, rest) = key.split_once('.').unwrap_or(("", key));
        if group != section {
            out.push_str(&format!("\n[{group}]\n"));
            section = group;
        }
        out.push_str(&format!("{rest} = {value}\n"));
    }
    out
}

/// A theme id from a name: lowercase letters, digits and dashes; `taken`
/// ids get "-2", "-3"… added.
pub fn theme_id(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut base = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.ends_with('-') && !base.is_empty() {
            base.push('-');
        }
    }
    let base = match base.trim_end_matches('-') {
        "" => "my-theme".to_owned(),
        b => b.to_owned(),
    };
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !taken(id))
        .expect("some number is free")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Color, DEFAULT_THEME, Library, Origin};

    #[test]
    fn written_themes_load_back_the_same() {
        let library = Library::built_in();
        let mut tokens = library.resolve(DEFAULT_THEME).tokens;
        tokens.accent = Color::parse("#12345680").unwrap();
        tokens.family_ui = r#"Comic "Sans" \ MS"#.into();
        tokens.size_md = 14.5;
        let dir = std::env::temp_dir().join(format!("onyxcast-theme-test-{}", std::process::id()));
        let folder = dir.join("mine");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("theme.toml"),
            theme_file("mine", "Mine", &tokens),
        )
        .unwrap();
        let loaded = Library::load(Some(&dir));
        let resolved = loaded.resolve("mine");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(resolved.info.origin, Origin::File(_)));
        assert_eq!(resolved.info.name, "Mine");
        assert!(
            resolved.diagnostics.is_empty(),
            "{:?}",
            resolved.diagnostics
        );
        assert_eq!(resolved.tokens, tokens);
    }

    #[test]
    fn ids_are_slugs_and_unique() {
        assert_eq!(theme_id("Mein Thema!", |_| false), "mein-thema");
        assert_eq!(theme_id("  ", |_| false), "my-theme");
        assert_eq!(
            theme_id("Dark", |id| id == "dark" || id == "dark-2"),
            "dark-3"
        );
    }
}
