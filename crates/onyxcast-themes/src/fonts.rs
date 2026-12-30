//! The font files a theme brings along (`docs/concept.md` §4.2): `.ttf`,
//! `.otf` and `.ttc` files in the folder `fonts` next to its `theme.toml`.
//! This finds, reads, checks and copies them; the UI gives them to Slint.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ttf_parser::{Face, Tag, fonts_in_collection};

use crate::library::{Diagnostic, warning};

/// The folder in a theme's folder.
const FOLDER: &str = "fonts";
/// The biggest font file taken: Chinese and Japanese fonts have about 20 MB.
/// Fonts in use stay in memory.
const MAX_FILE: u64 = 32 * MIB;
/// How much one theme's font files may have together.
const MAX_THEME: u64 = 64 * MIB;
/// How many font files one theme may bring: a family in every weight,
/// upright and italic, is 18.
const MAX_FILES: usize = 32;
const MIB: u64 = 1024 * 1024;

/// A theme's font file. Another size or time means it has changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFile {
    pub path: PathBuf,
    pub size: u64,
    modified: Option<SystemTime>,
}

/// The font files of every theme in `dir`, the user's theme folder, and
/// what is wrong with those left out. Folders without a `theme.toml` don't
/// count.
pub fn font_files(dir: &Path) -> (Vec<FontFile>, Vec<Diagnostic>) {
    let mut files = Vec::new();
    let mut problems = Vec::new();
    let mut themes: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("theme.toml").is_file())
        .collect();
    themes.sort();
    for theme in themes {
        files.extend(fonts_of(&theme, &mut problems));
    }
    (files, problems)
}

/// The font files in one theme's folder, sorted by name.
fn fonts_of(theme: &Path, problems: &mut Vec<Diagnostic>) -> Vec<FontFile> {
    let mut paths = files_in(&theme.join(FOLDER), &["ttf", "otf", "ttc"], problems);
    if paths.len() > MAX_FILES {
        problems.push(warning(
            &theme.join(FOLDER).display().to_string(),
            format!("more than {MAX_FILES} font files; the rest is ignored"),
        ));
        paths.truncate(MAX_FILES);
    }
    let mut total = 0;
    let mut files = Vec::new();
    for path in paths {
        let source = path.display().to_string();
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) => {
                problems.push(warning(&source, err.to_string()));
                continue;
            }
        };
        let size = meta.len();
        if size > MAX_FILE {
            let max = MAX_FILE / MIB;
            problems.push(warning(&source, format!("bigger than {max} MB; ignored")));
        } else if total + size > MAX_THEME {
            let max = MAX_THEME / MIB;
            problems.push(warning(
                &source,
                format!("the theme's fonts are bigger than {max} MB together; ignored"),
            ));
        } else {
            total += size;
            files.push(FontFile {
                path,
                size,
                modified: meta.modified().ok(),
            });
        }
    }
    files
}

/// The files with one of these `extensions` in `folder`, sorted by name.
fn files_in(folder: &Path, extensions: &[&str], problems: &mut Vec<Diagnostic>) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        // Most themes bring no fonts.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            problems.push(warning(&folder.display().to_string(), err.to_string()));
            return Vec::new();
        }
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| extensions.iter().any(|x| e.eq_ignore_ascii_case(x)))
        })
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

/// Reads a font file, which may have grown since it was found.
pub fn read_font(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_FILE {
        return Err(std::io::Error::other("the file has become too big"));
    }
    Ok(data)
}

/// Whether text can be drawn with a font file. Slint takes a font by its
/// name table alone and panics later when the rest is unusable, so
/// everything it needs is looked at before.
pub fn check_font(data: &[u8]) -> Result<(), String> {
    let faces = fonts_in_collection(data).unwrap_or(1);
    if faces == 0 {
        return Err("no font in it".to_owned());
    }
    for index in 0..faces {
        let face = Face::parse(data, index).map_err(|e| format!("not a usable font: {e}"))?;
        let raw = face.raw_face();
        // A file still being copied, or a broken download.
        let whole = raw
            .table_records
            .into_iter()
            .all(|t| u64::from(t.offset) + u64::from(t.length) <= data.len() as u64);
        if !whole {
            return Err("the file is cut off".to_owned());
        }
        let has = |tag| raw.table(Tag::from_bytes(tag)).is_some();
        if !has(b"cmap") || !has(b"hmtx") {
            return Err("not a usable font: it has no characters".to_owned());
        }
        let outlines = [b"glyf", b"CFF ", b"CFF2", b"CBDT", b"sbix"];
        if !outlines.into_iter().any(has) {
            return Err("not a usable font: it has no shapes".to_owned());
        }
    }
    Ok(())
}

/// Copies the fonts of the theme in the folder `from` to the one in `to`,
/// with the texts next to them: a font's licence usually has to go along.
/// Gives back what couldn't be copied.
pub fn copy_fonts(from: &Path, to: &Path) -> Vec<Diagnostic> {
    let mut problems = Vec::new();
    let mut files: Vec<PathBuf> = (fonts_of(from, &mut problems).into_iter())
        .map(|f| f.path)
        .collect();
    if files.is_empty() {
        return problems;
    }
    let texts = files_in(&from.join(FOLDER), &["txt", "md"], &mut problems);
    files.extend(
        (texts.into_iter())
            .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() <= MIB))
            .take(MAX_FILES),
    );
    let folder = to.join(FOLDER);
    if let Err(err) = std::fs::create_dir_all(&folder) {
        problems.push(warning(&folder.display().to_string(), err.to_string()));
        return problems;
    }
    for file in files {
        let Some(name) = file.file_name() else {
            continue;
        };
        if let Err(err) = std::fs::copy(&file, folder.join(name)) {
            let source = file.display().to_string();
            problems.push(warning(&source, format!("not copied: {err}")));
        }
    }
    problems
}

/// The `installed` font families and the themes' `own`, each once: names
/// don't differ by upper and lower case. Sorted as the installed ones are.
pub fn all_families(
    installed: &[String],
    own: impl IntoIterator<Item = impl Into<String>>,
) -> Vec<String> {
    let mut seen: HashSet<String> = installed.iter().map(|f| f.to_lowercase()).collect();
    let mut all = installed.to_vec();
    for family in own {
        let family = family.into();
        if seen.insert(family.to_lowercase()) {
            all.push(family);
        }
    }
    all.sort();
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    const FONT: &[u8] = include_bytes!("../../onyxcast-ui/assets/icons/onyxcast-icons.ttf");

    /// An empty folder for one test.
    fn folder(test: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("onyxcast-fonts-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A theme's folder with a folder for fonts.
    fn theme(dir: &Path, name: &str) -> PathBuf {
        let theme = dir.join(name);
        std::fs::create_dir_all(theme.join(FOLDER)).unwrap();
        std::fs::write(theme.join("theme.toml"), "[theme]\nschema = 1\n").unwrap();
        theme
    }

    fn names(files: &[FontFile]) -> Vec<String> {
        (files.iter())
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn finds_the_fonts_of_themes_only() {
        let dir = folder("find");
        let mine = theme(&dir, "mine").join(FOLDER);
        for name in ["b.TTF", "a.otf", "c.ttc", "OFL.txt", "d.woff2"] {
            std::fs::write(mine.join(name), "x").unwrap();
        }
        std::fs::create_dir_all(mine.join("folder.ttf")).unwrap();
        // Next to the theme, not in its folder for fonts.
        std::fs::write(dir.join("mine").join("e.ttf"), "x").unwrap();
        // No theme (any more).
        std::fs::create_dir_all(dir.join("gone").join(FOLDER)).unwrap();
        std::fs::write(dir.join("gone").join(FOLDER).join("f.ttf"), "x").unwrap();
        // A theme without fonts is no problem.
        std::fs::create_dir_all(dir.join("plain")).unwrap();
        std::fs::write(dir.join("plain").join("theme.toml"), "").unwrap();

        let (files, problems) = font_files(&dir);
        assert_eq!(names(&files), ["a.otf", "b.TTF", "c.ttc"]);
        assert!(problems.is_empty(), "{problems:?}");

        // The same again, until a file changes.
        assert_eq!(font_files(&dir).0, files);
        std::fs::write(mine.join("a.otf"), "longer").unwrap();
        let (now, _) = font_files(&dir);
        assert_ne!(now[0], files[0]);
        assert_eq!(now[1..], files[1..]);

        assert!(font_files(&dir.join("missing")).0.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn too_much_is_left_out_and_said() {
        let dir = folder("limits");
        let big = theme(&dir, "big").join(FOLDER);
        for (name, size) in [
            ("a.ttf", MAX_FILE),
            ("b.ttf", MAX_FILE + 1),
            ("c.ttf", MAX_FILE),
            ("d.ttf", 1),
        ] {
            let file = std::fs::File::create(big.join(name)).unwrap();
            file.set_len(size).unwrap();
        }
        let (files, problems) = font_files(&dir);
        assert_eq!(names(&files), ["a.ttf", "c.ttf"]);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].source.ends_with("b.ttf"), "{problems:?}");
        assert!(problems[1].source.ends_with("d.ttf"), "{problems:?}");
        assert!(read_font(&big.join("b.ttf")).is_err());
        assert_eq!(read_font(&big.join("d.ttf")).unwrap(), [0]);
        std::fs::remove_dir_all(dir.join("big")).unwrap();

        let many = theme(&dir, "many").join(FOLDER);
        for i in 0..=MAX_FILES {
            std::fs::write(many.join(format!("{i:02}.ttf")), "x").unwrap();
        }
        let (files, problems) = font_files(&dir);
        assert_eq!(files.len(), MAX_FILES);
        assert_eq!(problems.len(), 1, "{problems:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn broken_fonts_are_refused() {
        assert_eq!(check_font(FONT), Ok(()));
        assert!(check_font(b"").is_err());
        assert!(check_font(b"this is no font").is_err());
        assert!(check_font(&[0; 4096]).is_err());
        // Cut off anywhere, e.g. while it is still being copied.
        for part in 1..20 {
            assert!(check_font(&FONT[..FONT.len() * part / 20]).is_err());
        }
        // A collection without a font.
        assert!(check_font(b"ttcf\0\x01\0\0\0\0\0\0").is_err());
        // A font without characters.
        let mut font = FONT.to_vec();
        let at = font.windows(4).position(|w| w == b"cmap").unwrap();
        font[at..at + 4].copy_from_slice(b"cmaq");
        assert!(check_font(&font).is_err());
    }

    #[test]
    fn a_copy_has_fonts_of_its_own() {
        let dir = folder("copy");
        let from = theme(&dir, "from");
        let to = dir.join("to");
        std::fs::create_dir_all(&to).unwrap();
        // Nothing to copy: no empty folder either.
        assert!(copy_fonts(&from, &to).is_empty());
        assert!(!to.join(FOLDER).exists());

        std::fs::write(from.join(FOLDER).join("a.ttf"), FONT).unwrap();
        std::fs::write(from.join(FOLDER).join("OFL.txt"), "licence").unwrap();
        std::fs::write(from.join(FOLDER).join("notes.exe"), "x").unwrap();
        let problems = copy_fonts(&from, &to);
        assert!(problems.is_empty(), "{problems:?}");
        std::fs::remove_dir_all(&from).unwrap();
        assert_eq!(read_font(&to.join(FOLDER).join("a.ttf")).unwrap(), FONT);
        assert!(to.join(FOLDER).join("OFL.txt").is_file());
        assert!(!to.join(FOLDER).join("notes.exe").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn families_are_listed_once() {
        let installed = ["Arial".to_owned(), "Segoe UI".to_owned()];
        assert_eq!(
            all_families(&installed, ["Inter", "SEGOE ui", "inter"]),
            ["Arial", "Inter", "Segoe UI"]
        );
        assert_eq!(all_families(&installed, [""; 0]), installed);
    }
}
