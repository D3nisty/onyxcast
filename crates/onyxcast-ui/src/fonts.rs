//! Fallback fonts for CJK text in the UI (`docs/concept.md` §3.4, QA F49).
//!
//! Slint's software renderer shapes text with parley: the theme's family
//! (Segoe UI), then the system UI fonts, then one fallback family per
//! script that fontique asks DirectWrite for. For Han that one family can
//! lack simplified characters: on a German Windows it is Yu Gothic UI, and
//! the Service list drew "哔哩哔哩直播" without 哔. So each CJK script gets the Windows CJK fonts appended after the
//! system's own pick: the system's font still draws what it has, the others
//! fill its gaps. Nothing is bundled; fonts that aren't installed are
//! skipped.

use slint::fontique_012::fontique;

/// The CJK scripts (ISO 15924): Han, Hiragana, Katakana, Hangul, Bopomofo.
const CJK_SCRIPTS: [[u8; 4]; 5] = [*b"Hani", *b"Hira", *b"Kana", *b"Hang", *b"Bopo"];

/// The same of macOS.
#[cfg(target_os = "macos")]
const CJK_FAMILIES: [&str; 5] = [
    "PingFang SC",
    "Hiragino Sans GB",
    "PingFang TC",
    "Hiragino Sans",
    "Apple SD Gothic Neo",
];

/// Windows' CJK UI fonts, simplified Chinese first (it covers the most Han
/// characters), then traditional Chinese, Japanese and Korean.
#[cfg(windows)]
const CJK_FAMILIES: [&str; 9] = [
    "Microsoft YaHei UI",
    "Microsoft YaHei",
    "Microsoft JhengHei UI",
    "Microsoft JhengHei",
    "Yu Gothic UI",
    "Meiryo UI",
    "Malgun Gothic",
    "SimSun",
    "MS Gothic",
];

/// `system` (the fallback the system picked), then `ours` without the ones
/// already in it.
fn fallback_chain<T: PartialEq + Copy>(system: &[T], ours: &[T]) -> Vec<T> {
    let mut chain = system.to_vec();
    for &family in ours {
        if !chain.contains(&family) {
            chain.push(family);
        }
    }
    chain
}

/// The icons of the UI where Windows' own icon font is missing, at the same
/// code points (`assets/icons/build.py`).
#[cfg(target_os = "macos")]
pub(crate) const ICONS: &str = "Onyxcast Icons";

/// Adds the icons to Slint's font collection; when to call it is as with
/// [`add_cjk_fallbacks`].
#[cfg(target_os = "macos")]
pub(crate) fn add_icons() {
    let font: &'static [u8] = include_bytes!("../assets/icons/onyxcast-icons.ttf");
    let mut collection = slint::fontique_012::shared_collection();
    let added = collection.register_fonts(fontique::Blob::new(std::sync::Arc::new(font)), None);
    if added.is_empty() {
        log::error!("the icons can't be drawn");
    }
}

/// Adds the CJK fallbacks to Slint's font collection. Call once Slint's
/// platform is up (after the first window is created), before text shows.
pub(crate) fn add_cjk_fallbacks() {
    let mut collection = slint::fontique_012::shared_collection();
    let ours: Vec<fontique::FamilyId> = (CJK_FAMILIES.iter())
        .filter_map(|name| collection.family_id(name))
        .collect();
    if ours.is_empty() {
        log::info!("no CJK fonts installed: CJK text may show missing glyphs");
        return;
    }
    for script in CJK_SCRIPTS {
        let key = fontique::FallbackKey::new(fontique::Script::from_bytes(script), None);
        let system: Vec<fontique::FamilyId> = collection.fallback_families(key).collect();
        let chain = fallback_chain(&system, &ours);
        collection.set_fallbacks(key, chain.into_iter());
    }
    log::debug!("CJK fallback fonts: {} families", ours.len());
}

#[cfg(test)]
mod tests {
    use super::fallback_chain;

    #[test]
    fn the_system_pick_stays_first() {
        assert_eq!(fallback_chain(&[3], &[1, 2, 3, 4]), [3, 1, 2, 4]);
        assert_eq!(fallback_chain::<u8>(&[], &[1, 2]), [1, 2]);
        assert_eq!(fallback_chain(&[5], &[]), [5]);
    }

    /// Whatever the UI names is drawn, and nothing else is shipped.
    #[test]
    fn every_icon_is_in_the_font() {
        let font = include_bytes!("../assets/icons/onyxcast-icons.ttf");
        let font = ttf_parser::Face::parse(font, 0).unwrap();
        let mut used = std::collections::BTreeSet::new();
        for folder in ["ui", "src"] {
            let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(folder);
            for file in std::fs::read_dir(folder).unwrap().flatten() {
                let path = file.path();
                // Keys have code points of their own there.
                let keys = [
                    "draw.rs",
                    "interact.rs",
                    "audio_push.rs",
                    "settings_window.rs",
                ];
                if !path.is_file() || keys.iter().any(|k| path.ends_with(k)) {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for part in text.split("\\u{").skip(1) {
                    let code = part.split('}').next().unwrap();
                    let code = u32::from_str_radix(code, 16).unwrap_or(0);
                    if (0xE000..=0xF8FF).contains(&code) {
                        used.insert(code);
                    }
                }
            }
        }
        assert!(used.len() > 90, "{}", used.len());
        for code in used {
            let there = char::from_u32(code).and_then(|c| font.glyph_index(c));
            assert!(there.is_some(), "{code:X}: add it to assets/icons/build.py");
        }
    }

    /// The names are the ones fontique knows the installed fonts by.
    #[test]
    fn windows_cjk_fonts_are_found() {
        use super::fontique;
        let windows = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
        if !std::path::Path::new(&windows)
            .join("Fonts")
            .join("msyh.ttc")
            .is_file()
        {
            return;
        }
        let mut collection = fontique::Collection::new(fontique::CollectionOptions {
            shared: false,
            system_fonts: true,
        });
        assert!(collection.family_id("Microsoft YaHei UI").is_some());
    }
}
