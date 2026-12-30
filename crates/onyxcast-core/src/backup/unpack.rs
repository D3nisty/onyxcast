//! Looking into a backup, and unpacking it beside the files in use.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;
use zip::ZipArchive;
use zip::result::ZipError;

use super::swap::{self, Marker};
use super::{
    BIGGEST_ALL, BackupContents, BackupError, CHUNK, FORMAT, FREE_ROOM, KIND, MANIFEST, MEDIA,
    MOST_FILES, MOST_TIMES, Manifest, Steps, is_media_entry, is_readable, is_safe_path, limit,
    names_files, takes, text,
};

/// The most of a manifest that is read.
const BIGGEST_MANIFEST: u64 = 16 * super::MIB;

/// A zip that was looked through.
struct Opened {
    zip: ZipArchive<BufReader<File>>,
    manifest: Manifest,
    files: Vec<Found>,
    contents: BackupContents,
}

/// A file in it that belongs in a backup.
struct Found {
    index: usize,
    entry: String,
    size: u64,
}

/// What is in `file`, if it is a backup this version can read. Nothing is
/// unpacked yet.
pub fn read_backup(file: &Path) -> Result<BackupContents, BackupError> {
    Ok(open(file)?.contents)
}

fn reading(err: &std::io::Error) -> BackupError {
    log::warn!("backup: cannot read: {err}");
    match err.kind() {
        // Also a wrong checksum.
        ErrorKind::InvalidData
        | ErrorKind::InvalidInput
        | ErrorKind::UnexpectedEof
        | ErrorKind::Other => BackupError::Damaged,
        _ => BackupError::Read,
    }
}

fn zip_error(err: ZipError) -> BackupError {
    match err {
        ZipError::Io(err) => reading(&err),
        err => {
            log::warn!("backup: {err}");
            BackupError::Damaged
        }
    }
}

fn open(file: &Path) -> Result<Opened, BackupError> {
    let mut source = File::open(file).map_err(|_| BackupError::Read)?;
    let mut start = [0; 2];
    if source.read_exact(&mut start).is_err() || &start != b"PK" {
        return Err(BackupError::NotABackup);
    }
    let bytes = source.metadata().map_err(|_| BackupError::Read)?.len();
    let mut zip = ZipArchive::new(BufReader::new(source)).map_err(zip_error)?;
    if zip.len() > MOST_FILES {
        return Err(BackupError::Suspicious);
    }
    let manifest = manifest(&mut zip)?;
    let files = look_through(&mut zip, bytes)?;
    let contents = contents(&manifest, &files);
    Ok(Opened {
        zip,
        manifest,
        files,
        contents,
    })
}

fn manifest(zip: &mut ZipArchive<BufReader<File>>) -> Result<Manifest, BackupError> {
    let entry = match zip.by_name(MANIFEST) {
        Ok(entry) => entry,
        // Some other zip.
        Err(ZipError::FileNotFound) => return Err(BackupError::NotABackup),
        Err(err) => return Err(zip_error(err)),
    };
    let mut bytes = Vec::new();
    (entry.take(BIGGEST_MANIFEST + 1).read_to_end(&mut bytes)).map_err(|e| reading(&e))?;
    if bytes.len() as u64 > BIGGEST_MANIFEST {
        return Err(BackupError::Suspicious);
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| BackupError::Damaged)?;
    if value.get("kind").and_then(Value::as_str) != Some(KIND) {
        return Err(BackupError::NotABackup);
    }
    // Before the rest is read: a newer one may look different.
    match value.get("format").and_then(Value::as_u64) {
        Some(format) if format > u64::from(FORMAT) => return Err(BackupError::Newer),
        Some(format) if format == u64::from(FORMAT) => {}
        _ => return Err(BackupError::Damaged),
    }
    serde_json::from_value(value).map_err(|_| BackupError::Damaged)
}

/// Checks every name and size, and picks out what belongs in a backup. `bytes`
/// is the zip's own size.
fn look_through(
    zip: &mut ZipArchive<BufReader<File>>,
    bytes: u64,
) -> Result<Vec<Found>, BackupError> {
    let room = (bytes.saturating_mul(MOST_TIMES).saturating_add(FREE_ROOM)).min(BIGGEST_ALL * 2);
    let mut files = Vec::new();
    let mut names = HashSet::new();
    let mut all = 0_u64;
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(zip_error)?;
        let name = entry.name();
        let path = name.strip_suffix('/').unwrap_or(name);
        // One such name, and somebody means harm: nothing of it is taken.
        if !is_safe_path(path) || entry.is_symlink() || entry.encrypted() {
            log::warn!("backup: refused for the kind or name of a file in it");
            return Err(BackupError::Suspicious);
        }
        all = all.saturating_add(entry.size());
        if all > room {
            log::warn!("backup: refused, it would unpack to {all} bytes or more");
            return Err(BackupError::Suspicious);
        }
        // Folders are made as they are needed. Anything unknown stays where
        // it is.
        if entry.is_dir() || !(takes(path) || is_media_entry(path)) {
            continue;
        }
        // Windows and most Macs would write both into one file.
        if entry.size() > limit(path) || !names.insert(path.to_lowercase()) {
            log::warn!("backup: refused, a file is too big or in it twice");
            return Err(BackupError::Suspicious);
        }
        files.push(Found {
            index,
            entry: path.to_owned(),
            size: entry.size(),
        });
    }
    Ok(files)
}

fn contents(manifest: &Manifest, files: &[Found]) -> BackupContents {
    // From the file, so of any length and kind.
    let shown = |text: &str| -> String {
        (text.chars().filter(|c| !c.is_control()))
            .take(40)
            .collect()
    };
    let mut contents = BackupContents {
        made: shown(&manifest.made),
        app: shown(&manifest.app),
        other_system: manifest.system != std::env::consts::OS,
        ..BackupContents::default()
    };
    for file in files {
        match file.entry.split('/').collect::<Vec<_>>()[..] {
            ["scenes", name] => {
                let name = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
                contents.collections.push(name.into());
            }
            ["profiles", name, _] => contents.profiles.push(name.into()),
            ["plugins", name, "plugin.toml"] => contents.plugins.push(name.into()),
            [MEDIA, ..] => {
                contents.media += 1;
                contents.media_bytes += file.size;
            }
            _ => {}
        }
    }
    for names in [
        &mut contents.collections,
        &mut contents.profiles,
        &mut contents.plugins,
    ] {
        names.sort_by_key(|name| name.to_lowercase());
    }
    contents
}

/// `folder` and the parts of an entry's path.
fn place(folder: &Path, entry: &str) -> PathBuf {
    entry
        .split('/')
        .fold(folder.to_owned(), |to, part| to.join(part))
}

/// `path` with the kind of slashes `like` has: sources save plain ones, the
/// settings Windows' own.
fn spelled(path: &Path, like: &str) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) && (like.contains('/') || !like.contains('\\')) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// Which files of the scenes to unpack, and what becomes of the paths in the
/// settings. A file that is still where it was, and as big, is used there.
fn moves(
    opened: &Opened,
    app_dir: &Path,
    media_dir: &Path,
) -> (HashSet<String>, HashMap<String, String>) {
    let sizes: HashMap<&str, u64> = (opened.files.iter())
        .map(|file| (file.entry.as_str(), file.size))
        .collect();
    let mut wanted = HashSet::new();
    let mut moved = HashMap::new();
    for packed in &opened.manifest.media {
        let Some(&size) = sizes.get(packed.entry.as_str()) else {
            continue;
        };
        let new = if let Some(rest) = packed.entry.strip_prefix(MEDIA) {
            let there = std::fs::metadata(&packed.path);
            if there.is_ok_and(|about| about.is_file() && about.len() == size) {
                continue;
            }
            wanted.insert(packed.entry.clone());
            place(media_dir, rest.trim_start_matches('/'))
        } else {
            place(app_dir, &packed.entry)
        };
        moved.insert(packed.path.clone(), spelled(&new, &packed.path));
    }
    (wanted, moved)
}

/// Unpacks `file` beside the files of `app_dir` in use, and checks all of it:
/// [`finish_restore`](super::finish_restore) exchanges them at the next
/// start. One that waited already is replaced. `stamp` (date and time) names
/// the folder for the scenes' files; `step` as for
/// [`save_backup`](super::save_backup).
pub fn stage_backup(
    app_dir: &Path,
    file: &Path,
    stamp: &str,
    step: &mut dyn FnMut(f32) -> bool,
) -> Result<BackupContents, BackupError> {
    let opened = open(file)?;
    let part = app_dir.join(swap::PART);
    let staged = clear(&part)
        .and_then(|()| std::fs::create_dir_all(&part))
        .map_err(|e| BackupError::writing(&e))
        .and_then(|()| unpack(opened, app_dir, &part, stamp, step))
        .and_then(|contents| {
            let ready = app_dir.join(swap::STAGED);
            (clear(&ready).and_then(|()| std::fs::rename(&part, ready)))
                .map_err(|e| BackupError::writing(&e))?;
            Ok(contents)
        });
    if staged.is_err() {
        let _ = clear(&part);
    }
    staged
}

/// Removes a folder of ours, if it is there.
pub(super) fn clear(folder: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(folder) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn unpack(
    mut opened: Opened,
    app_dir: &Path,
    part: &Path,
    stamp: &str,
    step: &mut dyn FnMut(f32) -> bool,
) -> Result<BackupContents, BackupError> {
    let media_name = swap::free_name(&app_dir.join(MEDIA), stamp);
    let media_dir = app_dir.join(MEDIA).join(&media_name);
    let (wanted, moved) = moves(&opened, app_dir, &media_dir);
    let files: Vec<Found> = std::mem::take(&mut opened.files)
        .into_iter()
        .filter(|file| takes(&file.entry) || wanted.contains(&file.entry))
        .collect();
    let mut steps = Steps {
        step,
        done: 0,
        all: files.iter().map(|file| file.size).sum(),
    };
    steps.add(0)?;
    let mut names: Vec<String> = Vec::new();
    for file in &files {
        let is_own = takes(&file.entry);
        let to = if is_own {
            place(&part.join(swap::OWN), &file.entry)
        } else {
            place(part, &file.entry)
        };
        if let Some(folder) = to.parent() {
            std::fs::create_dir_all(folder).map_err(|e| BackupError::writing(&e))?;
        }
        unpack_file(&mut opened.zip, file, &to, &mut steps)?;
        if is_own {
            check(&file.entry, &to, &moved)?;
            let name = file.entry.split('/').next().unwrap_or_default();
            if !names.iter().any(|n| n == name) {
                names.push(name.to_owned());
            }
        }
    }
    let marker = Marker {
        contents: opened.contents.clone(),
        names,
        media: (!wanted.is_empty()).then_some(media_name),
    };
    (marker.write(part)).map_err(|e| BackupError::writing(&e))?;
    Ok(opened.contents)
}

/// Never writes over a file, nor more than the zip said there is.
fn unpack_file(
    zip: &mut ZipArchive<BufReader<File>>,
    file: &Found,
    to: &Path,
    steps: &mut Steps,
) -> Result<(), BackupError> {
    let entry = zip.by_index(file.index).map_err(zip_error)?;
    let mut from = entry.take(file.size + 1);
    let out = (OpenOptions::new().write(true).create_new(true))
        .open(to)
        .map_err(|e| BackupError::writing(&e))?;
    let mut out = BufWriter::new(out);
    let mut buffer = vec![0; CHUNK];
    let mut size = 0;
    loop {
        // At the end it compares the checksum.
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(reading(&err)),
        };
        size += read as u64;
        if size > file.size {
            return Err(BackupError::Damaged);
        }
        (out.write_all(&buffer[..read])).map_err(|e| BackupError::writing(&e))?;
        steps.add(read as u64)?;
    }
    if size != file.size {
        return Err(BackupError::Damaged);
    }
    out.flush().map_err(|e| BackupError::writing(&e))
}

/// Refuses a file this version can't read, and writes the new paths into
/// one that names files.
fn check(entry: &str, file: &Path, moved: &HashMap<String, String>) -> Result<(), BackupError> {
    if !(entry.ends_with(".toml") || entry.ends_with(".json")) {
        return Ok(());
    }
    let bytes = std::fs::read(file).map_err(|e| reading(&e))?;
    if !is_readable(entry, &bytes) {
        return Err(BackupError::Unreadable(entry.to_owned()));
    }
    if moved.is_empty() || !names_files(entry) {
        return Ok(());
    }
    let Some(new) = text(&bytes).and_then(|text| rewritten(entry, text, moved)) else {
        return Ok(());
    };
    std::fs::write(file, new).map_err(|e| BackupError::writing(&e))
}

/// `text` with its paths exchanged; `None` if none of them moved.
fn rewritten(entry: &str, text: &str, moved: &HashMap<String, String>) -> Option<String> {
    fn exchange(text: &mut String, moved: &HashMap<String, String>) -> bool {
        match moved.get(text.as_str()) {
            Some(new) if new != text => {
                text.clone_from(new);
                true
            }
            _ => false,
        }
    }
    fn in_json(value: &mut Value, moved: &HashMap<String, String>) -> bool {
        match value {
            Value::String(text) => exchange(text, moved),
            Value::Array(list) => list
                .iter_mut()
                .fold(false, |any, v| in_json(v, moved) | any),
            Value::Object(map) => (map.values_mut()).fold(false, |any, v| in_json(v, moved) | any),
            _ => false,
        }
    }
    fn in_toml(value: &mut toml::Value, moved: &HashMap<String, String>) -> bool {
        use toml::Value;
        match value {
            Value::String(text) => exchange(text, moved),
            Value::Array(list) => list
                .iter_mut()
                .fold(false, |any, v| in_toml(v, moved) | any),
            Value::Table(map) => {
                (map.iter_mut()).fold(false, |any, (_, v)| in_toml(v, moved) | any)
            }
            _ => false,
        }
    }
    if entry.ends_with(".toml") {
        let mut value = toml::Value::Table(text.parse().ok()?);
        in_toml(&mut value, moved).then(|| toml::to_string_pretty(&value).ok())?
    } else {
        let mut value = serde_json::from_str(text).ok()?;
        in_json(&mut value, moved).then(|| serde_json::to_string_pretty(&value).ok())?
    }
}
