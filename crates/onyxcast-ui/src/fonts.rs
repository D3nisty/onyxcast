//! The fonts Slint draws the UI with besides the installed ones: fallbacks
//! for CJK text and the font files of the user's themes ([`ThemeFonts`]).
//!
//! CJK text (`docs/concept.md` §3.4, QA F49):
//!
//! Slint's software renderer shapes text with parley: the theme's family
//! (Segoe UI), then the system UI fonts, then one fallback family per
//! script that fontique asks DirectWrite for. For Han that one family can
//! lack simplified characters: on a German Windows it is Yu Gothic UI, and
//! the Service list drew "哔哩哔哩直播" without 哔. So each CJK script gets the Windows CJK fonts appended after the
//! system's own pick: the system's font still draws what it has, the others
//! fill its gaps. Nothing is bundled; fonts that aren't installed are
//! skipped.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use onyxcast_themes::{FontFile, check_font, font_files, read_font};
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

/// The font of the built-in theme "Onyx Cards", under the SIL Open Font
/// License (`assets/fonts/OFL.txt`). Its digits are equally wide
/// (`tools/tabular-digits.mjs`).
pub(crate) fn add_own_font() {
    let font: &'static [u8] = include_bytes!("../assets/fonts/SofiaSansSemiCondensed.ttf");
    let mut collection = slint::fontique_012::shared_collection();
    let added = collection.register_fonts(fontique::Blob::new(Arc::new(font)), None);
    if added.is_empty() {
        log::error!("the font that comes with Onyxcast can't be used");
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

/// The most that the font files of all themes may have together: they stay
/// in memory.
const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// One face of a font family, by what fontique tells them apart.
#[derive(Debug, Clone, PartialEq)]
struct FontFace {
    /// In lower case: fontique doesn't tell names apart by it either.
    family: String,
    width: fontique::FontWidth,
    style: fontique::FontStyle,
    weight: fontique::FontWeight,
}

/// A font file that was looked at.
struct Known {
    file: FontFile,
    /// As the font spells them; none if it can't be used.
    families: Vec<String>,
    faces: Vec<FontFace>,
    /// What Slint draws with; `None` if it doesn't use this file.
    data: Option<fontique::Blob<u8>>,
}

/// The font files that the user's themes bring along (`docs/concept.md`
/// §4.2), in Slint's font collection: a theme can name their families like
/// installed ones.
#[derive(Default)]
pub(crate) struct ThemeFonts {
    known: Vec<Known>,
    /// Every family that came from here, in lower case; the others in the
    /// collection are installed.
    ours: HashSet<String>,
    /// Problems already in the log.
    told: HashSet<String>,
}

impl ThemeFonts {
    /// Brings Slint's fonts in line with the files in `dir`, the user's
    /// theme folder: new ones are added, changed ones replaced, those gone
    /// taken out. Says whether anything changed. Call once Slint's platform
    /// is up, before the theme that names them is applied.
    pub(crate) fn update(&mut self, dir: &Path) -> bool {
        let mut collection = slint::fontique_012::shared_collection();
        self.update_in(dir, &mut collection)
    }

    /// The families the themes' files have.
    pub(crate) fn families(&self) -> impl Iterator<Item = &str> {
        (self.known.iter()).flat_map(|k| k.families.iter().map(String::as_str))
    }

    fn update_in(&mut self, dir: &Path, collection: &mut fontique::Collection) -> bool {
        let (files, problems) = font_files(dir);
        for problem in problems {
            self.tell(problem.to_string());
        }
        let mut changed = self.forget_all_but(&files, collection);
        for file in files {
            if !self.known.iter().any(|k| k.file == file) {
                changed |= self.add(file, collection);
            }
        }
        changed
    }

    /// Forgets the files that are gone or have changed. Says whether Slint
    /// had one of them.
    fn forget_all_but(
        &mut self,
        files: &[FontFile],
        collection: &mut fontique::Collection,
    ) -> bool {
        let used = |k: &Known| k.data.is_some();
        let stays = |k: &Known| files.contains(&k.file);
        if !self.known.iter().any(|k| used(k) && !stays(k)) {
            self.known.retain(stays);
            return false;
        }
        // Fontique only takes out every font with the same family and
        // style, also another file's: so all go, and the rest comes back.
        for face in self.known.iter().filter(|k| used(k)).flat_map(|k| &k.faces) {
            if let Some(family) = collection.family_id(&face.family) {
                collection.unregister_font(family, face.width, face.style, face.weight);
            }
        }
        // Files that weren't needed may be now: they are looked at again.
        self.known.retain(|k| used(k) && stays(k));
        for data in self.known.iter().filter_map(|k| k.data.clone()) {
            collection.register_fonts(data, None);
        }
        true
    }

    /// Looks at a new file and gives it to Slint if it is of use. Says
    /// whether it did.
    fn add(&mut self, file: FontFile, collection: &mut fontique::Collection) -> bool {
        let name = file.path.display().to_string();
        let bytes: u64 = (self.known.iter().filter(|k| k.data.is_some()))
            .map(|k| k.file.size)
            .sum();
        if bytes + file.size > MAX_BYTES {
            let max = MAX_BYTES / (1024 * 1024);
            self.tell(format!(
                "font not used: {name}: all themes' fonts are bigger than {max} MB together"
            ));
            return false;
        }
        let data = match read_font(&file.path) {
            Ok(data) => data,
            Err(err) => {
                // Perhaps it is still being copied: tried again next time.
                self.tell(format!("font not read: {name}: {err}"));
                return false;
            }
        };
        let mut known = Known {
            file,
            families: Vec::new(),
            faces: Vec::new(),
            data: None,
        };
        if let Err(why) = check_font(&data) {
            self.tell(format!("font not used: {name}: {why}"));
            self.known.push(known);
            return false;
        }
        let data = fontique::Blob::new(Arc::new(data));
        (known.families, known.faces) = contents(data.clone());
        if known.faces.is_empty() {
            self.tell(format!("font not used: {name}: it has no name"));
            self.known.push(known);
            return false;
        }
        // An installed family stays as it is: a theme's would take its place
        // everywhere, the icons' included.
        let installed = (known.faces.iter())
            .any(|f| !self.ours.contains(&f.family) && collection.family_id(&f.family).is_some());
        // Such as the same file in a copy of a theme.
        let there = (known.faces.iter()).all(|face| {
            self.known.iter().any(|k| {
                k.data.is_some()
                    && k.file.path.parent() != known.file.path.parent()
                    && k.faces.contains(face)
            })
        });
        let wanted = !installed && !there;
        if wanted {
            log::info!("theme font {}: {name}", known.families.join(", "));
            collection.register_fonts(data.clone(), None);
            (self.ours).extend(known.faces.iter().map(|f| f.family.clone()));
            known.data = Some(data);
        } else {
            log::debug!("theme font already there: {name}");
        }
        self.known.push(known);
        wanted
    }

    /// Logs a problem, once: the themes are read again at every change.
    fn tell(&mut self, problem: String) {
        if !self.told.contains(&problem) {
            log::warn!("theme {problem}");
            self.told.insert(problem);
        }
    }
}

/// The families in a font file, sorted, and their faces.
fn contents(data: fontique::Blob<u8>) -> (Vec<String>, Vec<FontFace>) {
    let mut alone = fontique::Collection::new(fontique::CollectionOptions {
        shared: false,
        system_fonts: false,
    });
    let mut families = Vec::new();
    let mut faces = Vec::new();
    for (id, fonts) in alone.register_fonts(data, None) {
        let Some(name) = alone.family_name(id) else {
            continue;
        };
        faces.extend(fonts.iter().map(|font| FontFace {
            family: name.to_lowercase(),
            width: font.width(),
            style: font.style(),
            weight: font.weight(),
        }));
        families.push(name.to_owned());
    }
    families.sort();
    (families, faces)
}

#[cfg(test)]
mod tests {
    use super::fallback_chain;

    const FONT: &[u8] = include_bytes!("../assets/icons/onyxcast-icons.ttf");
    const FAMILY: &str = "Onyxcast Icons";

    /// How many fonts of [`FAMILY`] there are to draw with.
    fn faces(collection: &mut super::fontique::Collection) -> usize {
        (collection.family_by_name(FAMILY)).map_or(0, |f| f.fonts().len())
    }

    #[test]
    fn the_fonts_of_themes_come_and_go() {
        use super::{ThemeFonts, fontique};
        let dir = std::env::temp_dir().join(format!("onyxcast-ui-fonts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let font = |theme: &str| dir.join(theme).join("fonts").join("icons.ttf");
        for theme in ["a", "b"] {
            std::fs::create_dir_all(dir.join(theme).join("fonts")).unwrap();
            std::fs::write(dir.join(theme).join("theme.toml"), "").unwrap();
        }
        let options = fontique::CollectionOptions {
            shared: true,
            system_fonts: false,
        };
        let mut collection = fontique::Collection::new(options);
        let mut fonts = ThemeFonts::default();
        assert!(!fonts.update_in(&dir, &mut collection));

        // A broken file is left out and does no harm.
        std::fs::write(font("a"), &FONT[..FONT.len() / 2]).unwrap();
        assert!(!fonts.update_in(&dir, &mut collection));
        assert_eq!(fonts.families().count(), 0);
        assert_eq!(faces(&mut collection), 0);

        // Mended; the same font in another theme isn't needed twice.
        std::fs::write(font("a"), FONT).unwrap();
        std::fs::write(font("b"), FONT).unwrap();
        assert!(fonts.update_in(&dir, &mut collection));
        assert_eq!(fonts.families().collect::<Vec<_>>(), [FAMILY, FAMILY]);
        assert_eq!(faces(&mut collection), 1);
        assert!(!fonts.update_in(&dir, &mut collection), "nothing is new");

        // Without the first theme, the other one's font takes over.
        std::fs::remove_file(dir.join("a").join("theme.toml")).unwrap();
        assert!(fonts.update_in(&dir, &mut collection));
        assert_eq!(fonts.families().collect::<Vec<_>>(), [FAMILY]);
        assert_eq!(faces(&mut collection), 1);

        // A changed file takes the place of the old one.
        let mut longer = FONT.to_vec();
        longer.extend([0; 4]);
        std::fs::write(font("b"), longer).unwrap();
        assert!(fonts.update_in(&dir, &mut collection));
        assert_eq!(faces(&mut collection), 1);

        std::fs::remove_file(font("b")).unwrap();
        assert!(fonts.update_in(&dir, &mut collection));
        assert_eq!(fonts.families().count(), 0);
        assert_eq!(faces(&mut collection), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_installed_font_stays() {
        use super::{Arc, ThemeFonts, fontique};
        let dir = std::env::temp_dir().join(format!("onyxcast-ui-font-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a").join("fonts")).unwrap();
        std::fs::write(dir.join("a").join("theme.toml"), "").unwrap();
        std::fs::write(dir.join("a").join("fonts").join("icons.ttf"), FONT).unwrap();
        let mut collection = fontique::Collection::new(fontique::CollectionOptions {
            shared: true,
            system_fonts: false,
        });
        collection.register_fonts(fontique::Blob::new(Arc::new(FONT)), None);
        let mut fonts = ThemeFonts::default();
        assert!(!fonts.update_in(&dir, &mut collection));
        assert_eq!(faces(&mut collection), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
