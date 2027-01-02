//! A backup of everything the user made, in one zip file, and reading it in
//! again, also on another PC (`docs/concept.md` §5.63).
//!
//! - [`save_backup`] packs the files (`backup/pack.rs`).
//! - [`read_backup`] looks into a file, [`stage_backup`] unpacks it beside
//!   the files in use (`backup/unpack.rs`): the running app has those open
//!   and writes them again as it quits.
//! - [`finish_restore`] exchanges them as the app starts, before anything is
//!   loaded (`backup/swap.rs`).
//!
//! The file may come from anybody: nothing in it is believed. What may be in
//! it is a list ([`takes`]), the same for packing and unpacking.

mod pack;
mod swap;
#[cfg(test)]
mod tests;
mod unpack;

pub use pack::{LeftOut, LeftOutWhy, SavedBackup, Survey, save_backup, survey_backup, zip_file};
pub use swap::{Restored, cancel_restore, finish_restore, pending_restore};
pub use unpack::{read_backup, stage_backup};

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Profile, Settings};

/// Raised only when an older Onyxcast would misread the file; it then
/// refuses it.
const FORMAT: u32 = 1;
const KIND: &str = "onyxcast-backup";
/// Says what the zip is ([`Manifest`]).
const MANIFEST: &str = "onyxcast-backup.json";
/// The folder for the files the scenes use: in the zip, and in the app's
/// folder, where each restored backup gets a folder of its own in it.
const MEDIA: &str = "media";

/// Folders in the app's folder nothing is ever taken from: the browser with
/// its cookies, downloads, logs, the speech recognition.
const PRIVATE: [&str; 4] = ["plugin_config", "cache", "logs", "speech"];

/// What the user made in the app's folder. Anything not in here stays out:
/// besides [`PRIVATE`] that is [`MEDIA`], whose files count as files the
/// scenes use, and what restoring leaves (`backup/swap.rs`).
const FILES: [&str; 9] = [
    "settings.toml",
    "mixer-filters.json",
    "score.toml",
    "supporters.toml",
    "raid_history.toml",
    "stream_reports.toml",
    "lol_matches.toml",
    "points.toml",
    "wishes.toml",
];
/// The folders; [`takes`] says what of each.
const FOLDERS: [&str; 7] = [
    "scenes",
    "profiles",
    "layouts",
    "themes",
    "plugins",
    "plugin_data",
    "sounds",
];

/// Files the scenes use are only packed and unpacked if they are pictures,
/// videos, sounds or texts: a filter can name a program library as well, and
/// a file from somebody else must not bring one.
const PICTURES: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "gif", "bmp", "tga", "webp", "psd", "svg", "tif", "tiff", "ico",
    "avif", "heic", "exr", "hdr", "dds",
];
const VIDEOS: &[&str] = &[
    "mp4", "m4v", "mkv", "mov", "webm", "avi", "flv", "ts", "mts", "m2ts", "mpg", "mpeg", "wmv",
    "ogv", "3gp",
];
const SOUNDS: &[&str] = &[
    "mp3", "wav", "ogg", "oga", "opus", "flac", "m4a", "aac", "wma", "aif", "aiff", "mka", "ac3",
    "mid",
];
const TEXTS: &[&str] = &[
    "txt", "md", "srt", "csv", "json", "html", "htm", "css", "cube", "effect", "shader", "hlsl",
    "rnnn",
];

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

/// The biggest single file, and all together.
const BIGGEST: u64 = 2 * GIB;
const BIGGEST_ALL: u64 = 100 * GIB;
/// The biggest of the app's own files, which are read whole.
const BIGGEST_OWN: u64 = 64 * MIB;
/// The most files in a zip.
const MOST_FILES: usize = 20_000;
/// Unpacked, a zip may have this much, and so many times its own size more:
/// far beyond what our own files come to, whose media isn't compressed.
const FREE_ROOM: u64 = 256 * MIB;
const MOST_TIMES: u64 = 200;

/// Copied at a time.
const CHUNK: usize = 256 * KIB as usize;

/// Why a backup can't be saved or read in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    /// The file or folder can't be read.
    Read,
    /// It is something else.
    NotABackup,
    /// A newer Onyxcast made it.
    Newer,
    /// Cut off or damaged.
    Damaged,
    /// This file in it can't be read by this version.
    Unreadable(String),
    /// It has names or sizes no backup of ours has.
    Suspicious,
    /// The file or folder can't be written.
    Write,
    /// The drive is full.
    Full,
    Cancelled,
}

impl BackupError {
    fn writing(err: &io::Error) -> Self {
        log::warn!("backup: cannot write: {err}");
        match err.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::Full,
            _ => Self::Write,
        }
    }
}

/// What a zip says of itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Manifest {
    kind: String,
    format: u32,
    /// The version that made it.
    #[serde(default)]
    app: String,
    /// When, in local time.
    #[serde(default)]
    made: String,
    /// `windows` or `macos`.
    #[serde(default)]
    system: String,
    /// Which paths in the files mean which file of the zip.
    #[serde(default)]
    media: Vec<Packed>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Packed {
    /// As the settings have it.
    path: String,
    entry: String,
    size: u64,
}

/// What is in a backup, for the question before it replaces everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupContents {
    /// When it was made, in the local time of then (`2026-12-30 14:03`).
    pub made: String,
    /// The version that made it.
    pub app: String,
    /// It was made on the other system (Windows, macOS).
    pub other_system: bool,
    pub collections: Vec<String>,
    pub profiles: Vec<String>,
    pub plugins: Vec<String>,
    /// Files the scenes use, and their size together.
    pub media: usize,
    pub media_bytes: u64,
}

/// How much is done, for the caller.
struct Steps<'a> {
    step: &'a mut dyn FnMut(f32) -> bool,
    done: u64,
    all: u64,
}

impl Steps<'_> {
    fn add(&mut self, bytes: u64) -> Result<(), BackupError> {
        self.done += bytes;
        let part = self.done as f64 / self.all.max(1) as f64;
        if (self.step)(part.min(1.0) as f32) {
            Ok(())
        } else {
            Err(BackupError::Cancelled)
        }
    }
}

fn extension(name: &str) -> Option<String> {
    let (stem, extension) = name.rsplit_once('.')?;
    (!stem.is_empty()).then(|| extension.to_ascii_lowercase())
}

fn is_media(name: &str) -> bool {
    extension(name).is_some_and(|e| {
        [PICTURES, VIDEOS, SOUNDS, TEXTS]
            .iter()
            .any(|list| list.contains(&e.as_str()))
    })
}

/// Whether a file of the app's folder belongs in a backup. `path` starts
/// there and has slashes, as in the zip.
fn takes(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let extension = parts.last().and_then(|name| extension(name));
    let is = |list: &[&str]| extension.as_deref().is_some_and(|e| list.contains(&e));
    match parts[..] {
        [file] => FILES.contains(&file),
        ["scenes", _] => is(&["json"]),
        ["profiles", _, file] => file == "profile.toml",
        ["layouts" | "plugin_data", _] => is(&["toml"]),
        ["themes", _, _] => is(&["toml", "txt", "md", "png", "jpg", "jpeg", "svg"]),
        ["themes", _, "fonts", _] => is(&["ttf", "otf", "ttc", "txt", "md"]),
        // Scripts without access to files or the network (§7.2).
        ["plugins", _, _] | ["plugins", _, _, _] => is(&["toml", "rhai", "txt", "md"]),
        // The app makes these two itself.
        ["sounds", "default-alert.wav"] | ["sounds", "speech", ..] => false,
        ["sounds", _] | ["sounds", _, _] | ["sounds", _, _, _] => is(SOUNDS),
        _ => false,
    }
}

/// Whether `path` is a place for one of the scenes' files in the zip:
/// `media/<number>/<name>`.
fn is_media_entry(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let [MEDIA, number, name] = parts[..] else {
        return false;
    };
    number.len() <= 6 && number.bytes().all(|b| b.is_ascii_digit()) && is_media(name)
}

/// The most a file may have.
fn limit(entry: &str) -> u64 {
    if entry.starts_with("sounds/") || is_media_entry(entry) {
        BIGGEST
    } else {
        BIGGEST_OWN
    }
}

/// Whether a name of a file or folder is one on every system, and means
/// nothing else there: no way up, no drive, no device.
fn is_safe_name(name: &str) -> bool {
    let device = name.split('.').next().unwrap_or_default().trim_end();
    let device = device.to_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|d| {
        device
            .strip_prefix(d)
            .is_some_and(|n| n.chars().count() == 1 && n.contains(|c| "0123456789¹²³".contains(c)))
    });
    !name.is_empty()
        && name.encode_utf16().count() <= 200
        && !name.ends_with(['.', ' '])
        && !name.contains(|c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c))
        && !numbered
        && !["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&device.as_str())
}

/// The same for a whole path in the zip.
fn is_safe_path(path: &str) -> bool {
    path.split('/').count() <= 16 && path.split('/').all(is_safe_name)
}

/// Text of one of the app's files, without the mark some editors begin with.
fn text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(text))
}

/// Whether this version can read one of the app's files: those that can't be
/// read aren't packed, and a backup with one is refused, instead of silently
/// starting with nothing.
fn is_readable(entry: &str, bytes: &[u8]) -> bool {
    let Some(kind) = extension(entry).filter(|e| e == "toml" || e == "json") else {
        return true;
    };
    let Some(text) = text(bytes) else {
        return false;
    };
    match entry {
        "settings.toml" => toml::from_str::<Settings>(text).is_ok(),
        _ if entry.starts_with("profiles/") => toml::from_str::<Profile>(text).is_ok(),
        _ if kind == "json" => matches!(serde_json::from_str(text), Ok(Value::Object(_))),
        _ => text.parse::<toml::Table>().is_ok(),
    }
}

/// Files that name others by their full path.
fn names_files(entry: &str) -> bool {
    matches!(entry, "settings.toml" | "mixer-filters.json") || entry.starts_with("scenes/")
}

/// A path as the zip has it: from the app's folder on, with slashes.
fn entry_of(app_dir: &Path, path: &Path) -> Option<String> {
    let rest = path.strip_prefix(app_dir).ok()?;
    let parts: Option<Vec<&str>> = rest.iter().map(|part| part.to_str()).collect();
    parts.map(|parts| parts.join("/"))
}
