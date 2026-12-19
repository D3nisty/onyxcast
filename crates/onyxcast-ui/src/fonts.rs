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

/// Windows' CJK UI fonts, simplified Chinese first (it covers the most Han
/// characters), then traditional Chinese, Japanese and Korean.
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
