//! The font families installed in Windows, for the theme editor's font
//! choice (`docs/concept.md` §4.3). OS plumbing kept here so that `unsafe`
//! code stays in the engine crates (§8.3).

use std::collections::BTreeSet;

use windows_sys::Win32::Foundation::LPARAM;
use windows_sys::Win32::Graphics::Gdi::{
    DEFAULT_CHARSET, EnumFontFamiliesExW, GetDC, LOGFONTW, ReleaseDC, TEXTMETRICW,
};

/// The installed font families by name, sorted, without the vertical
/// (`@`) variants of East Asian fonts.
pub fn font_families() -> Vec<String> {
    let mut names = BTreeSet::<String>::new();
    // SAFETY: a null window gives the screen's device context, released
    // below; the LOGFONTW is zeroed (any face, any style) apart from the
    // character set; the callback only runs during the call and gets back
    // the pointer to `names`, which outlives it.
    unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if dc.is_null() {
            return Vec::new();
        }
        let mut font: LOGFONTW = std::mem::zeroed();
        font.lfCharSet = DEFAULT_CHARSET;
        EnumFontFamiliesExW(
            dc,
            &font,
            Some(collect),
            &mut names as *mut BTreeSet<String> as LPARAM,
            0,
        );
        ReleaseDC(std::ptr::null_mut(), dc);
    }
    names.into_iter().collect()
}

/// Adds one family's name to the set behind `param`.
unsafe extern "system" fn collect(
    font: *const LOGFONTW,
    _metrics: *const TEXTMETRICW,
    _kind: u32,
    param: LPARAM,
) -> i32 {
    // SAFETY: Windows passes a valid LOGFONTW for the call's duration, and
    // `param` is the set `font_families` passed, alive during the call.
    let (font, names) = unsafe { (&*font, &mut *(param as *mut BTreeSet<String>)) };
    let len = (font.lfFaceName.iter())
        .position(|c| *c == 0)
        .unwrap_or(font.lfFaceName.len());
    let name = String::from_utf16_lossy(&font.lfFaceName[..len]);
    if !name.is_empty() && !name.starts_with('@') {
        names.insert(name);
    }
    1
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists_windows_fonts() {
        let families = super::font_families();
        assert!(families.iter().any(|f| f == "Segoe UI"), "{families:?}");
        assert!(families.iter().all(|f| !f.starts_with('@')));
    }
}
