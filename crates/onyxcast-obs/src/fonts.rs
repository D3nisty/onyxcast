//! The font families installed in Windows, for the theme editor's font
//! choice (`docs/concept.md` §4.3) and that of the alerts (§5.7). OS
//! plumbing kept here so that `unsafe` code stays in the engine crates
//! (§8.3).

use std::collections::BTreeSet;

use windows_sys::Win32::Foundation::LPARAM;
use windows_sys::Win32::Graphics::Gdi::{
    DEFAULT_CHARSET, EnumFontFamiliesExW, GetDC, LOGFONTW, NEWTEXTMETRICW, ReleaseDC, TEXTMETRICW,
    TRUETYPE_FONTTYPE,
};

/// The installed font families by name, sorted, without the vertical
/// (`@`) variants of East Asian fonts.
pub fn font_families() -> Vec<String> {
    list(false)
}

/// Those libobs' text source can draw with: GDI+ knows neither bitmap fonts
/// nor OpenType ones with PostScript outlines.
pub fn drawable_font_families() -> Vec<String> {
    list(true)
}

struct Found {
    names: BTreeSet<String>,
    only_drawable: bool,
}

/// `NTM_PS_OPENTYPE` in wingdi.h.
const POSTSCRIPT_OUTLINES: u32 = 0x0002_0000;

fn list(only_drawable: bool) -> Vec<String> {
    let mut found = Found {
        names: BTreeSet::new(),
        only_drawable,
    };
    // SAFETY: a null window gives the screen's device context, released
    // below; the LOGFONTW is zeroed (any face, any style) apart from the
    // character set; the callback only runs during the call and gets back
    // the pointer to `found`, which outlives it.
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
            &mut found as *mut Found as LPARAM,
            0,
        );
        ReleaseDC(std::ptr::null_mut(), dc);
    }
    found.names.into_iter().collect()
}

/// Adds one family's name to the set behind `param`.
unsafe extern "system" fn collect(
    font: *const LOGFONTW,
    metrics: *const TEXTMETRICW,
    kind: u32,
    param: LPARAM,
) -> i32 {
    // SAFETY: Windows passes a valid LOGFONTW for the call's duration, and
    // `param` is what `list` passed, alive during the call.
    let (font, found) = unsafe { (&*font, &mut *(param as *mut Found)) };
    if found.only_drawable {
        // SAFETY: for these fonts Windows passes the bigger metrics.
        let drawable = kind & TRUETYPE_FONTTYPE != 0
            && unsafe { (*metrics.cast::<NEWTEXTMETRICW>()).ntmFlags } & POSTSCRIPT_OUTLINES == 0;
        if !drawable {
            return 1;
        }
    }
    let len = (font.lfFaceName.iter())
        .position(|c| *c == 0)
        .unwrap_or(font.lfFaceName.len());
    let name = String::from_utf16_lossy(&font.lfFaceName[..len]);
    if !name.is_empty() && !name.starts_with('@') {
        found.names.insert(name);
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
        let drawable = super::drawable_font_families();
        assert!(drawable.iter().any(|f| f == "Segoe UI"), "{drawable:?}");
        assert!(drawable.iter().all(|f| families.contains(f)));
    }
}
