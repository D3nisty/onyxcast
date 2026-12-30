//! Exchanging the app's files for those of a backup, as the app starts.
//!
//! The unpacked backup waits in the folder [`STAGED`], with a [`Marker`] that
//! is written last. The exchange only renames, within one folder of one
//! drive. Before it begins, a [`Journal`] says where the present files go; so
//! whatever ends it half-way, an error or the power, the next look finds out
//! what was moved already and moves it back. Removing the marker is what
//! makes it final.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::unpack::clear;
use super::{BackupContents, FILES, FOLDERS, MEDIA};

/// Where a backup waits for the next start, and while it is unpacked.
pub(super) const STAGED: &str = "restore";
pub(super) const PART: &str = "restore.part";
/// In there: the app's own files.
pub(super) const OWN: &str = "own";
const MARKER: &str = "ready.json";
const JOURNAL: &str = "swap.json";
/// The present files go to a folder of this name and the date.
const BEFORE: &str = "before-restore-";

/// Says that a backup is complete, and what is in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Marker {
    pub(super) contents: BackupContents,
    /// The files and folders of [`OWN`].
    pub(super) names: Vec<String>,
    /// The new folder for the scenes' files, in the app's [`MEDIA`].
    pub(super) media: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Journal {
    /// The folder the present files go to.
    before: String,
}

/// What became of a backup that waited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restored {
    Done {
        contents: BackupContents,
        /// Where the files from before are; `None` if there were none.
        before: Option<PathBuf>,
    },
    /// Everything is as it was; the backup no longer waits.
    Failed,
    /// It isn't, and some of the files are still in this folder. The next
    /// start tries again to put them back.
    Stuck { before: PathBuf },
}

impl Marker {
    pub(super) fn write(&self, folder: &Path) -> io::Result<()> {
        write_json(&folder.join(MARKER), self)
    }
}

/// Complete or not at all.
fn write_json(file: &Path, value: &impl Serialize) -> io::Result<()> {
    let text = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    let part = file.with_extension("json.part");
    let mut out = std::fs::File::create(&part)?;
    io::Write::write_all(&mut out, &text)?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&part, file)
}

fn read_json<T: for<'a> Deserialize<'a>>(file: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

/// `name`, or with a number if `folder` has it already.
pub(super) fn free_name(folder: &Path, name: &str) -> String {
    let mut free = name.to_owned();
    let mut number = 2;
    while folder.join(&free).symlink_metadata().is_ok() {
        free = format!("{name}-{number}");
        number += 1;
    }
    free
}

/// The backup that is read in at the next start.
pub fn pending_restore(app_dir: &Path) -> Option<BackupContents> {
    let marker: Marker = read_json(&app_dir.join(STAGED).join(MARKER))?;
    Some(marker.contents)
}

/// The backup doesn't wait any more; the app's files stay as they are.
pub fn cancel_restore(app_dir: &Path) -> io::Result<()> {
    let staged = app_dir.join(STAGED);
    // First, so half of it is never taken for all.
    match std::fs::remove_file(staged.join(MARKER)) {
        Err(err) if err.kind() != ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    clear(&staged)
}

/// Exchanges the app's files for those of a backup that waits. Call it as
/// the app starts, before any of them is read. `date` is today's
/// (`2026-12-30`). `None`: nothing waited.
pub fn finish_restore(app_dir: &Path, date: &str) -> Option<Restored> {
    finish(app_dir, date, &rename)
}

type Rename<'a> = &'a dyn Fn(&Path, &Path) -> io::Result<()>;

/// A virus scanner or the search may hold a file for a moment.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(err) if tries < 15 && err.kind() != ErrorKind::NotFound => {
                log::info!("backup: a file is busy: {err}");
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            other => return other,
        }
    }
}

pub(super) fn finish(app_dir: &Path, date: &str, rename: Rename) -> Option<Restored> {
    // Left over from a crash while one was unpacked.
    let _ = clear(&app_dir.join(PART));
    let staged = app_dir.join(STAGED);
    if !staged.is_dir() {
        return None;
    }
    let Some(marker) = read_json::<Marker>(&staged.join(MARKER)) else {
        // It was done or cancelled, only not all of it went.
        let _ = clear(&staged);
        return None;
    };
    let swap = Swap {
        app_dir,
        staged: &staged,
        marker: &marker,
        rename,
    };
    if let Some(journal) = read_json::<Journal>(&staged.join(JOURNAL)) {
        log::warn!("backup: restoring was cut short last time; starting over");
        if let Err(err) = swap.back(&journal) {
            log::error!("backup: cannot put the files back: {err}");
            let before = app_dir.join(journal.before);
            return Some(Restored::Stuck { before });
        }
    }
    let journal = Journal {
        before: free_name(app_dir, &format!("{BEFORE}{date}")),
    };
    let before = app_dir.join(&journal.before);
    let done = write_json(&staged.join(JOURNAL), &journal)
        .and_then(|()| swap.forth(&journal))
        .and_then(|()| std::fs::remove_file(staged.join(MARKER)));
    if let Err(err) = done {
        log::error!("backup: cannot be restored: {err}");
        if let Err(err) = swap.back(&journal) {
            log::error!("backup: cannot put the files back: {err}");
            return Some(Restored::Stuck { before });
        }
        if let Err(err) = cancel_restore(app_dir) {
            log::warn!("backup: cannot remove what was unpacked: {err}");
        }
        return Some(Restored::Failed);
    }
    let _ = clear(&staged);
    // Nothing was there: a fresh install.
    let before = std::fs::remove_dir(&before).is_err().then_some(before);
    log::info!("a backup was restored");
    Some(Restored::Done {
        contents: marker.contents,
        before,
    })
}

struct Swap<'a> {
    app_dir: &'a Path,
    staged: &'a Path,
    marker: &'a Marker,
    rename: Rename<'a>,
}

/// Also something that can't be looked at counts as there.
fn is_there(path: &Path) -> bool {
    !matches!(path.symlink_metadata(), Err(err) if err.kind() == ErrorKind::NotFound)
}

impl Swap<'_> {
    /// From the unpacked backup, and where it goes.
    fn incoming(&self) -> Vec<(PathBuf, PathBuf)> {
        let own = self.staged.join(OWN);
        let known =
            |name: &&String| FILES.contains(&name.as_str()) || FOLDERS.contains(&name.as_str());
        let mut all: Vec<_> = (self.marker.names.iter().filter(known))
            .map(|name| (own.join(name), self.app_dir.join(name)))
            .collect();
        if let Some(name) = &self.marker.media {
            let to = self.app_dir.join(MEDIA).join(name);
            all.push((self.staged.join(MEDIA), to));
        }
        all
    }

    fn forth(&self, journal: &Journal) -> io::Result<()> {
        let before = self.app_dir.join(&journal.before);
        std::fs::create_dir(&before)?;
        if self.marker.media.is_some() {
            std::fs::create_dir_all(self.app_dir.join(MEDIA))?;
        }
        for name in FILES.iter().chain(&FOLDERS) {
            let from = self.app_dir.join(name);
            if is_there(&from) {
                (self.rename)(&from, &before.join(name))?;
            }
        }
        for (from, to) in self.incoming() {
            (self.rename)(&from, &to)?;
        }
        Ok(())
    }

    /// Undoes what [`Swap::forth`] came to. Can be called again if it fails.
    fn back(&self, journal: &Journal) -> io::Result<()> {
        for (from, to) in self.incoming().iter().rev() {
            // No longer waiting, so it is in place.
            if !is_there(from) && is_there(to) {
                (self.rename)(to, from)?;
            }
        }
        let before = self.app_dir.join(&journal.before);
        for name in FILES.iter().chain(&FOLDERS) {
            let (kept, place) = (before.join(name), self.app_dir.join(name));
            if !is_there(&kept) {
                continue;
            }
            if is_there(&place) {
                // The app ran without its files and made new ones.
                let other = free_name(&before, &format!("between-{name}"));
                (self.rename)(&place, &before.join(other))?;
            }
            (self.rename)(&kept, &place)?;
        }
        // Stays if anything is in it.
        let _ = std::fs::remove_dir(&before);
        match std::fs::remove_file(self.staged.join(JOURNAL)) {
            Err(err) if err.kind() != ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }
}
