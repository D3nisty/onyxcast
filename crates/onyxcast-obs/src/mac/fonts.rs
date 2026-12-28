//! The installed font families (`../fonts.rs`), for macOS.

use objc2_core_foundation::CFString;
use objc2_core_text::CTFontManagerCopyAvailableFontFamilyNames;

/// The installed font families by name, sorted, without those only the
/// system may use (their names start with a dot).
pub fn font_families() -> Vec<String> {
    // SAFETY: gives an array of strings.
    let names = unsafe { CTFontManagerCopyAvailableFontFamilyNames() };
    // SAFETY: as above.
    let names = unsafe { names.cast_unchecked::<CFString>() };
    let mut names: Vec<String> = (names.iter())
        .map(|name| name.to_string())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Those libobs' text source can draw with: FreeType reads all kinds.
pub fn drawable_font_families() -> Vec<String> {
    font_families()
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists_the_fonts_of_macos() {
        let families = super::font_families();
        assert!(
            families.iter().any(|f| f == "Helvetica Neue"),
            "{families:?}"
        );
        assert!(families.iter().all(|f| !f.starts_with('.')));
        assert!(families.is_sorted());
    }
}
