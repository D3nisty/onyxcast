//! Windows' display language, for the "System" language setting
//! (`docs/concept.md` §5.17). OS plumbing kept here so that `unsafe` code
//! stays in the engine crates (§8.3).

use windows_sys::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};

/// Longest locale name Windows returns, with its terminating NUL
/// (`LOCALE_NAME_MAX_LENGTH`).
const LOCALE_NAME_MAX_LENGTH: usize = 85;

/// The user's Windows display language as a locale name, e.g. `"de-DE"`;
/// `None` if Windows doesn't say.
pub fn user_ui_language() -> Option<String> {
    // SAFETY: takes no arguments and only reads the user's settings.
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    if lang_id == 0 {
        return None;
    }
    let mut buffer = [0u16; LOCALE_NAME_MAX_LENGTH];
    // SAFETY: the buffer is valid for writes of its full length, which is
    // what we pass; a LANGID is a valid LCID with the default sort order.
    let len = unsafe {
        LCIDToLocaleName(
            u32::from(lang_id),
            buffer.as_mut_ptr(),
            LOCALE_NAME_MAX_LENGTH as i32,
            0,
        )
    };
    // The length counts the NUL.
    let len = usize::try_from(len).ok().filter(|&n| n > 1)? - 1;
    String::from_utf16(&buffer[..len]).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_a_plausible_locale_name() {
        // Whatever the machine's language: a name such as "en-US".
        if let Some(name) = super::user_ui_language() {
            assert!(name.len() >= 2, "{name}");
            assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        }
    }
}
