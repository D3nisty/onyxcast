//! Files that sources, filters and transitions name but that are gone
//! (`docs/concept.md` §5.48): found in their settings, whatever plugin they
//! are from, and exchanged for another file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// How deep the search for moved files looks into a folder, and at how many
/// files and folders at most: someone may pick a whole drive.
const DEEPEST: usize = 8;
const MOST_ENTRIES: usize = 200_000;

/// A file or folder the scene collection needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedFile {
    /// As the settings have it.
    pub path: String,
    /// What needs it: sources, `Source › Filter`, transitions.
    pub used_by: Vec<String>,
}

/// Whether a setting is the full path of a file or folder on this PC, or on
/// a Mac also of one on the PC its scenes came from.
/// Relative ones, addresses, command lines and devices
/// (`…:\\?\usb#vid_…`) aren't.
fn is_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let slash = |b: u8| b == b'/' || b == b'\\';
    let drive = bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && slash(bytes[2])
        && !slash(bytes[3]);
    let share =
        bytes.len() > 4 && slash(bytes[0]) && slash(bytes[1]) && bytes[2].is_ascii_alphanumeric();
    let windows =
        (drive || share) && !text.contains(['\n', '\r', '\0', '"', '<', '>', '|', '*', '?']);
    windows || (cfg!(target_os = "macos") && is_mac_path(text))
}

/// Paths look like the end of an address there (`/live/1`): so the first
/// folder has to exist, as `/Users` and `/Volumes` do for every file.
fn is_mac_path(text: &str) -> bool {
    let Some((first, rest)) = text.strip_prefix('/').and_then(|t| t.split_once('/')) else {
        return false;
    };
    !first.is_empty()
        && !rest.is_empty()
        && !rest.starts_with('/')
        && !text.contains(['\n', '\r', '\0'])
        && Path::new("/").join(first).is_dir()
}

/// Every path in `settings`, once each.
pub(crate) fn paths_in(settings: &Value) -> Vec<String> {
    fn walk(value: &Value, found: &mut Vec<String>) {
        match value {
            Value::String(text) if is_path(text) && !found.contains(text) => {
                found.push(text.clone());
            }
            Value::Array(list) => list.iter().for_each(|v| walk(v, found)),
            Value::Object(map) => map.values().for_each(|v| walk(v, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    walk(settings, &mut found);
    found
}

/// The top-level settings that change when paths are exchanged as `moved`
/// says (old to new), with all they hold; `None` when none does.
pub(crate) fn exchanged(settings: &Value, moved: &HashMap<String, String>) -> Option<Value> {
    fn walk(value: &mut Value, moved: &HashMap<String, String>) -> bool {
        match value {
            Value::String(text) => match moved.get(text.as_str()) {
                Some(new) => {
                    text.clone_from(new);
                    true
                }
                None => false,
            },
            // All of them: no stopping at the first.
            Value::Array(list) => list.iter_mut().fold(false, |any, v| walk(v, moved) | any),
            Value::Object(map) => map.values_mut().fold(false, |any, v| walk(v, moved) | any),
            _ => false,
        }
    }
    let mut changed = Map::new();
    for (key, value) in settings.as_object()? {
        let mut value = value.clone();
        if walk(&mut value, moved) {
            changed.insert(key.clone(), value);
        }
    }
    (!changed.is_empty()).then_some(Value::Object(changed))
}

/// The last part of a path, as Windows compares names.
fn file_name(path: &str) -> Option<String> {
    let name = path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()?;
    (!name.is_empty()).then(|| name.to_lowercase())
}

/// How many folders from the end two paths share: of several files of the
/// same name the one from the most similar place wins.
fn alike(a: &str, b: &Path) -> usize {
    let b = b.to_string_lossy().to_lowercase();
    let a = a.to_lowercase();
    let (a, b) = (a.rsplit(['/', '\\']), b.rsplit(['/', '\\']));
    a.zip(b).take_while(|(a, b)| a == b).count()
}

/// Looks in `folder` and the folders in it for files named like `wanted`.
/// Old path to new. Stops early when `stop` says so. Can take a while.
pub fn find_moved(
    folder: &Path,
    wanted: &[String],
    stop: &dyn Fn() -> bool,
) -> HashMap<String, PathBuf> {
    let mut by_name: HashMap<String, Vec<&String>> = HashMap::new();
    for path in wanted {
        if let Some(name) = file_name(path) {
            by_name.entry(name).or_default().push(path);
        }
    }
    let mut found: HashMap<String, (usize, PathBuf)> = HashMap::new();
    let mut folders = std::collections::VecDeque::from([(folder.to_owned(), 0)]);
    let mut seen = 0;
    while let Some((folder, depth)) = folders.pop_front() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MOST_ENTRIES || stop() {
                break;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            for &old in by_name.get(&name).into_iter().flatten() {
                let score = alike(old, &path);
                if found.get(old).is_none_or(|(best, _)| score > *best) {
                    found.insert(old.clone(), (score, path.clone()));
                }
            }
            // `file_type` doesn't follow links, so no circles.
            if depth < DEEPEST && entry.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push_back((path, depth + 1));
            }
        }
        if seen > MOST_ENTRIES || stop() {
            break;
        }
    }
    (found.into_iter())
        .map(|(old, (_, new))| (old, new))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_full_paths_count() {
        for path in [
            "C:/Bilder/Übergang.png",
            r"D:\a.mp4",
            r"\\nas\clips\a.mp4",
            "//nas/clips/a.mp4",
            "C:/Folder",
        ] {
            assert!(is_path(path), "{path}");
        }
        for text in [
            "",
            "C:",
            "C:/",
            "logo.png",
            "https://example.com/a.png",
            "file:///C:/a.html",
            r"Webcam:\\?\usb#vid_046d&pid_0825",
            r"\\.\DISPLAY1",
            r"\\?\DISPLAY#GSM5B7F",
            "body { background: url(C:/a.png); }",
            "C:/a.png|C:/b.png",
        ] {
            assert!(!is_path(text), "{text}");
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn paths_of_a_mac() {
        for path in ["/Users/a/Übergang.png", "/Volumes/Clips/Why?.mp4"] {
            assert!(is_path(path), "{path}");
        }
        for text in ["/", "/Users", "/live/1", "/Users/", "/Users/a\n/b"] {
            assert!(!is_path(text), "{text}");
        }
    }

    #[test]
    fn finds_paths_wherever_they_are() {
        let settings = json!({
            "file": "C:/a.png",
            "playlist": [
                { "value": "C:/b.mp3", "hidden": false },
                { "value": "https://example.com/c.mp3" },
                { "value": "C:/a.png" }
            ],
            "font": { "face": "Arial", "size": 20 },
            "speed": 100
        });
        assert_eq!(paths_in(&settings), ["C:/a.png", "C:/b.mp3"]);
    }

    #[test]
    fn exchanges_only_what_moved() {
        let settings = json!({
            "file": "C:/a.png",
            "other": "C:/b.png",
            "playlist": [{ "value": "C:/a.png" }, { "value": "C:/c.mp3" }, { "value": "C:/d.mp3" }]
        });
        let moved = HashMap::from([
            ("C:/a.png".to_owned(), "D:/a.png".to_owned()),
            ("C:/d.mp3".to_owned(), "D:/d.mp3".to_owned()),
        ]);
        let changed = exchanged(&settings, &moved).expect("a change");
        let expected = json!({
            "file": "D:/a.png",
            "playlist": [{ "value": "D:/a.png" }, { "value": "C:/c.mp3" }, { "value": "D:/d.mp3" }]
        });
        assert_eq!(changed, expected);
        assert_eq!(exchanged(&json!({ "file": "C:/x.png" }), &moved), None);
        assert_eq!(exchanged(&Value::Null, &moved), None);
    }

    #[test]
    fn finds_moved_files_by_name_and_place() {
        let dir = std::env::temp_dir().join(format!("onyxcast-moved-{}", std::process::id()));
        for folder in ["New/Alerts", "New/Intro"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        for file in [
            "New/Alerts/sound.MP3",
            "New/Intro/sound.mp3",
            "New/logo.png",
        ] {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        let wanted = [
            "C:/Old/Intro/Sound.mp3".to_owned(),
            r"C:\Old\Alerts\sound.mp3".to_owned(),
            "C:/Old/logo.png".to_owned(),
            "C:/Old/not there.png".to_owned(),
        ];
        let found = find_moved(&dir, &wanted, &|| false);
        assert_eq!(found.len(), 3);
        assert!(found[&wanted[0]].ends_with("New/Intro/sound.mp3"));
        assert!(found[&wanted[1]].ends_with("New/Alerts/sound.MP3"));
        assert!(found[&wanted[2]].ends_with("New/logo.png"));
        assert!(find_moved(&dir, &wanted, &|| true).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
