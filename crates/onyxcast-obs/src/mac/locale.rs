//! The user's language, for the "System" language setting
//! (`docs/concept.md` §5.17).

use objc2_foundation::NSLocale;

/// The language the user likes best, as a locale name, e.g. `"de-DE"`.
pub fn user_ui_language() -> Option<String> {
    let first = NSLocale::preferredLanguages().firstObject()?;
    Some(first.to_string()).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_a_plausible_locale_name() {
        let name = super::user_ui_language().unwrap();
        assert!(name.len() >= 2, "{name}");
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }
}
