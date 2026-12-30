//! Packing: which files there are, and writing them into one.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::{
    BIGGEST_ALL, BackupError, CHUNK, FILES, FOLDERS, FORMAT, KIND, MANIFEST, MEDIA, MOST_FILES,
    Manifest, PRIVATE, Packed, Steps, entry_of, is_media, is_readable, is_safe_name, is_safe_path,
    limit, names_files, takes, text,
};
use crate::missing::paths_in;

/// How deep the app's folders are looked through.
const DEEPEST: usize = 4;

/// A file that isn't in the backup though it is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    pub path: String,
    pub why: LeftOutWhy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOutWhy {
    /// A folder, for example of a slide show.
    Folder,
    TooBig,
    /// Neither picture, video, sound nor text.
    Kind,
    /// It can't be read, or not as what it should be.
    Unreadable,
    /// Its name isn't possible on every system.
    Name,
}

/// What a backup would have in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Survey {
    /// The files the scenes use, and their size together.
    pub media: usize,
    pub media_bytes: u64,
    /// Those of them that would be left out.
    pub left_out: Vec<LeftOut>,
}

/// A backup that was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedBackup {
    pub bytes: u64,
    pub left_out: Vec<LeftOut>,
}

#[derive(Default)]
struct Plan {
    own: Vec<Own>,
    media: Vec<Media>,
    /// Paths in the settings that mean one of the own files.
    named: Vec<(String, String)>,
    left_out: Vec<LeftOut>,
}

/// One of the app's own files.
struct Own {
    entry: String,
    path: PathBuf,
    size: u64,
    /// What is packed, if it was read already.
    content: Option<Vec<u8>>,
}

/// A file the scenes use.
struct Media {
    /// As the settings have it, in each spelling.
    names: Vec<String>,
    entry: String,
    path: PathBuf,
    size: u64,
}

/// Counts the files the scenes, alerts and the soundboard use. Can take a
/// while: they can be on a drive that sleeps. `None`: stopped.
pub fn survey_backup(app_dir: &Path, stop: &dyn Fn() -> bool) -> Option<Survey> {
    let plan = plan(app_dir, true, stop)?;
    Some(Survey {
        media: plan.media.len(),
        media_bytes: plan.media.iter().map(|m| m.size).sum(),
        left_out: plan.left_out,
    })
}

fn plan(app_dir: &Path, with_media: bool, stop: &dyn Fn() -> bool) -> Option<Plan> {
    let mut plan = Plan::default();
    for name in FILES {
        add_own(&mut plan, app_dir, &app_dir.join(name));
    }
    for name in FOLDERS {
        walk(&mut plan, app_dir, &app_dir.join(name), DEEPEST, stop);
    }
    let mut named = Vec::new();
    let mut seen = HashSet::new();
    for own in plan.own.iter().filter(|own| names_files(&own.entry)) {
        let content = own.content.as_deref().and_then(text);
        for path in content.map(|t| paths(&own.entry, t)).unwrap_or_default() {
            if seen.insert(path.clone()) {
                named.push(path);
            }
        }
    }
    let mut places = Places::default();
    for name in named {
        if stop() {
            return None;
        }
        add_named(&mut plan, &mut places, app_dir, name, with_media);
    }
    (!stop()).then_some(plan)
}

/// The full paths in one of the app's files.
fn paths(entry: &str, text: &str) -> Vec<String> {
    let value: Option<Value> = if entry.ends_with(".toml") {
        (text.parse::<toml::Table>().ok()).and_then(|t| serde_json::to_value(t).ok())
    } else {
        serde_json::from_str(text).ok()
    };
    value.map(|v| paths_in(&v)).unwrap_or_default()
}

fn walk(plan: &mut Plan, app_dir: &Path, folder: &Path, deeper: usize, stop: &dyn Fn() -> bool) {
    let mut found: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    found.sort();
    for path in found {
        if stop() {
            return;
        }
        if path.is_dir() {
            if deeper > 1 {
                walk(plan, app_dir, &path, deeper - 1, stop);
            }
        } else {
            add_own(plan, app_dir, &path);
        }
    }
}

fn add_own(plan: &mut Plan, app_dir: &Path, path: &Path) {
    let Some(entry) = entry_of(app_dir, path).filter(|entry| takes(entry)) else {
        return;
    };
    let Ok(about) = std::fs::metadata(path) else {
        return;
    };
    if !about.is_file() {
        return;
    }
    let mut leave = |why| {
        plan.left_out.push(LeftOut {
            path: path.display().to_string(),
            why,
        });
    };
    if !is_safe_path(&entry) {
        return leave(LeftOutWhy::Name);
    }
    if about.len() > limit(&entry) || plan.own.len() >= MOST_FILES / 2 {
        return leave(LeftOutWhy::TooBig);
    }
    // These are read now: they are small, and the scenes' files are in them.
    let content = if entry.ends_with(".toml") || entry.ends_with(".json") {
        match std::fs::read(path) {
            Ok(content) if is_readable(&entry, &content) => Some(without_secrets(&entry, content)),
            _ => return leave(LeftOutWhy::Unreadable),
        }
    } else {
        None
    };
    plan.own.push(Own {
        entry,
        path: path.to_owned(),
        size: (content.as_ref()).map_or(about.len(), |content| content.len() as u64),
        content,
    });
}

/// A browser dock's address moves to the password store when it is read, but
/// one from an older version can still be in the file.
fn without_secrets(entry: &str, content: Vec<u8>) -> Vec<u8> {
    if entry != "settings.toml" {
        return content;
    }
    let table = text(&content).and_then(|t| t.parse::<toml::Table>().ok());
    let Some(mut table) = table else {
        return content;
    };
    let mut found = false;
    let docks = (table.get_mut("browser_docks")).and_then(toml::Value::as_array_mut);
    for dock in docks.into_iter().flatten() {
        found |= (dock.as_table_mut()).is_some_and(|dock| dock.remove("url").is_some());
    }
    match toml::to_string_pretty(&table) {
        Ok(text) if found => text.into_bytes(),
        _ => content,
    }
}

/// Gives the scenes' files their places in the zip: those of one folder stay
/// together, and keep their names.
#[derive(Default)]
struct Places {
    /// By the path with slashes: which of the plan's media it is.
    files: HashMap<String, usize>,
    folders: HashMap<PathBuf, usize>,
    taken: HashSet<String>,
    next: usize,
}

impl Places {
    fn entry(&mut self, path: &Path, name: &str) -> String {
        let folder = path.parent().unwrap_or(path).to_owned();
        let known = self.folders.get(&folder).copied();
        let mut number = known.unwrap_or(self.next);
        let mut entry = format!("{MEDIA}/{number:04}/{name}");
        if known.is_none() || self.taken.contains(&entry.to_lowercase()) {
            number = self.next;
            self.next += 1;
            self.folders.insert(folder, number);
            entry = format!("{MEDIA}/{number:04}/{name}");
        }
        self.taken.insert(entry.to_lowercase());
        entry
    }
}

/// A name every system takes.
fn safe_name(name: &str) -> String {
    let mut safe: String = (name.chars())
        .map(|c| {
            if c.is_control() || r#"\/:*?"<>|"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if !is_safe_name(&safe) {
        let extension = super::extension(&safe).unwrap_or_default();
        safe = format!("file.{extension}");
    }
    safe
}

fn add_named(plan: &mut Plan, places: &mut Places, app_dir: &Path, name: String, with_media: bool) {
    let path = PathBuf::from(&name);
    let own = (plan.own.iter())
        .find(|own| own.path == path)
        .map(|own| own.entry.clone());
    if let Some(entry) = own {
        plan.named.push((name, entry));
        return;
    }
    if !with_media {
        return;
    }
    let same = name.replace('\\', "/");
    if let Some(&at) = places.files.get(&same) {
        plan.media[at].names.push(name);
        return;
    }
    // One that is gone has a window of its own (§5.48).
    let Ok(about) = std::fs::metadata(&path) else {
        return;
    };
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    // Whatever names it.
    if PRIVATE
        .iter()
        .any(|name| path.starts_with(app_dir.join(name)))
    {
        return;
    }
    let all: u64 = plan.media.iter().map(|m| m.size).sum();
    let why = if about.is_dir() {
        Some(LeftOutWhy::Folder)
    } else if !is_media(&file) {
        Some(LeftOutWhy::Kind)
    } else if about.len() > super::BIGGEST
        || all + about.len() > BIGGEST_ALL
        || plan.media.len() >= MOST_FILES / 2 - 1
    {
        Some(LeftOutWhy::TooBig)
    } else {
        None
    };
    if let Some(why) = why {
        plan.left_out.push(LeftOut { path: name, why });
        return;
    }
    places.files.insert(same, plan.media.len());
    plan.media.push(Media {
        entry: places.entry(&path, &safe_name(&file)),
        names: vec![name],
        path,
        size: about.len(),
    });
}

/// `file` with the ending of a zip. The dialog asked about a file of the name
/// it gave, not about this one: a free name then.
pub fn zip_file(file: &Path) -> PathBuf {
    if (file.extension()).is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
        return file.to_owned();
    }
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let mut free = file.with_file_name(format!("{name}.zip"));
    let mut number = 2;
    while free.exists() {
        free = file.with_file_name(format!("{name} ({number}).zip"));
        number += 1;
    }
    free
}

/// Writes a backup of `app_dir` to `file`, with the files the scenes use if
/// `with_media`. `app` is this version, `made` the local time. `step` hears
/// how much is done (0 to 1) and stops it with `false`. The file is there
/// only once it is complete; one that was there before stays until then.
pub fn save_backup(
    app_dir: &Path,
    file: &Path,
    with_media: bool,
    (app, made): (&str, &str),
    step: &mut dyn FnMut(f32) -> bool,
) -> Result<SavedBackup, BackupError> {
    let plan = {
        let step = std::cell::RefCell::new(&mut *step);
        plan(app_dir, with_media, &|| !(step.borrow_mut())(0.0))
    };
    let plan = plan.ok_or(BackupError::Cancelled)?;
    let mut part = file.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let out = File::create(&part).map_err(|e| BackupError::writing(&e))?;
    let saved = write(plan, out, (app, made), step).and_then(|left_out| {
        std::fs::rename(&part, file).map_err(|e| BackupError::writing(&e))?;
        let bytes = std::fs::metadata(file).map_or(0, |about| about.len());
        Ok(SavedBackup { bytes, left_out })
    });
    if saved.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    saved
}

fn zip_error(err: zip::result::ZipError) -> BackupError {
    match err {
        zip::result::ZipError::Io(err) => BackupError::writing(&err),
        err => {
            log::warn!("backup: cannot write: {err}");
            BackupError::Write
        }
    }
}

fn write(
    mut plan: Plan,
    out: File,
    (app, made): (&str, &str),
    step: &mut dyn FnMut(f32) -> bool,
) -> Result<Vec<LeftOut>, BackupError> {
    let own: u64 = plan.own.iter().map(|own| own.size).sum();
    let media: u64 = plan.media.iter().map(|m| m.size).sum();
    let mut steps = Steps {
        step,
        done: 0,
        all: own + media,
    };
    let mut zip = ZipWriter::new(BufWriter::new(out));
    let mut manifest = Manifest {
        kind: KIND.into(),
        format: FORMAT,
        app: app.into(),
        made: made.into(),
        system: std::env::consts::OS.into(),
        media: Vec::new(),
    };
    for own in &plan.own {
        // Sounds are packed already, as are the scenes' files.
        let method = if own.entry.starts_with("sounds/") {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        let size = match &own.content {
            Some(content) => {
                (zip.start_file(own.entry.as_str(), options(method))).map_err(zip_error)?;
                zip.write_all(content)
                    .map_err(|e| BackupError::writing(&e))?;
                steps.add(own.size)?;
                Some(own.size)
            }
            None => add_file(&mut zip, &own.entry, &own.path, method, &mut steps)?,
        };
        let Some(size) = size else {
            plan.left_out.push(LeftOut {
                path: own.path.display().to_string(),
                why: LeftOutWhy::Unreadable,
            });
            continue;
        };
        for (path, entry) in plan.named.iter().filter(|(_, entry)| *entry == own.entry) {
            manifest.media.push(Packed {
                path: path.clone(),
                entry: entry.clone(),
                size,
            });
        }
    }
    for media in plan.media {
        let stored = CompressionMethod::Stored;
        let Some(size) = add_file(&mut zip, &media.entry, &media.path, stored, &mut steps)? else {
            plan.left_out.push(LeftOut {
                path: media.path.display().to_string(),
                why: LeftOutWhy::Unreadable,
            });
            continue;
        };
        for path in media.names {
            manifest.media.push(Packed {
                path,
                entry: media.entry.clone(),
                size,
            });
        }
    }
    let manifest = serde_json::to_vec_pretty(&manifest).map_err(|_| BackupError::Write)?;
    (zip.start_file(MANIFEST, options(CompressionMethod::Deflated))).map_err(zip_error)?;
    (zip.write_all(&manifest)).map_err(|e| BackupError::writing(&e))?;
    let out = zip.finish().map_err(zip_error)?;
    let mut out = (out.into_inner()).map_err(|e| BackupError::writing(e.error()))?;
    // A file that was given up can have left something behind the end.
    (out.stream_position())
        .and_then(|end| out.set_len(end))
        .and_then(|()| out.sync_all())
        .map_err(|e| BackupError::writing(&e))?;
    Ok(plan.left_out)
}

fn options(method: CompressionMethod) -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(method)
}

/// Copies a file into the zip: how long it was, or `None` if it can't be
/// read (it isn't in the zip then).
fn add_file(
    zip: &mut ZipWriter<BufWriter<File>>,
    entry: &str,
    path: &Path,
    method: CompressionMethod,
    steps: &mut Steps,
) -> Result<Option<u64>, BackupError> {
    let mut from = match File::open(path) {
        Ok(from) => from.take(limit(entry) + 1),
        Err(err) => {
            log::warn!("backup: a file can't be read: {err}");
            return Ok(None);
        }
    };
    zip.start_file(entry, options(method)).map_err(zip_error)?;
    let mut buffer = vec![0; CHUNK];
    let mut size = 0;
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                log::warn!("backup: a file can't be read: {err}");
                zip.abort_file().map_err(zip_error)?;
                return Ok(None);
            }
        };
        (zip.write_all(&buffer[..read])).map_err(|e| BackupError::writing(&e))?;
        size += read as u64;
        steps.add(read as u64)?;
    }
    if size > limit(entry) {
        // It grew meanwhile.
        zip.abort_file().map_err(zip_error)?;
        return Ok(None);
    }
    Ok(Some(size))
}
