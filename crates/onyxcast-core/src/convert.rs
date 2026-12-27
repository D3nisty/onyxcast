//! Older recordings as MP4 (`docs/concept.md` §5.46): which there are, and
//! making one of them into an MP4 beside it, without encoding it again.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use onyxcast_obs::{RemuxError, free_disk_space, remux};

use crate::engine::recording::free_path;

/// The endings of recordings that some programs and devices can't open.
const OTHERS: [&str; 4] = ["mkv", "flv", "ts", "mov"];

/// A recording that isn't an MP4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldRecording {
    pub file: PathBuf,
    pub bytes: u64,
    /// When it was written.
    pub at: SystemTime,
}

/// Why there is no MP4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertError {
    /// It can't be read, or the folder can't be written to.
    Open,
    /// It broke off: a damaged file, or something that MP4 can't hold.
    Broken,
    /// The drive has no room for it.
    Full,
    Cancelled,
}

/// The recordings in `folder` without an MP4 of the same name beside them,
/// newest first. With `before` only what was begun by then, so none that is
/// still being written. Reads the disk.
pub fn old_recordings(folder: &Path, before: Option<SystemTime>) -> Vec<OldRecording> {
    let mut found: Vec<_> = (std::fs::read_dir(folder).into_iter().flatten().flatten())
        .filter(|entry| {
            let ending = entry.path().extension().unwrap_or_default().to_owned();
            OTHERS.iter().any(|o| ending.eq_ignore_ascii_case(o))
        })
        .filter_map(|entry| {
            let about = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            let begun = about.created().ok();
            if before.is_some_and(|before| begun.is_none_or(|begun| begun >= before)) {
                return None;
            }
            Some(OldRecording {
                file: entry.path(),
                bytes: about.len(),
                at: about.modified().ok()?,
            })
        })
        .filter(|old| old.bytes > 0 && !old.file.with_extension("mp4").exists())
        .collect();
    found.sort_by(|a, b| (b.at, &b.file).cmp(&(a.at, &a.file)));
    found
}

/// Makes `file` into an MP4 beside it, which gets its name (or that with a
/// number), and returns that. The file itself stays. `progress` gets how
/// much is done, from 0 to 1, and ends it by returning `false`. Blocks.
pub fn convert_to_mp4(
    file: &Path,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<PathBuf, ConvertError> {
    let bytes = std::fs::metadata(file)
        .map_err(|_| ConvertError::Open)?
        .len();
    let folder = file.parent().ok_or(ConvertError::Open)?;
    // 0: it can't be told.
    let free = free_disk_space(folder);
    if free > 0 && free <= bytes {
        return Err(ConvertError::Full);
    }
    // Under another name until it is whole, so half a file is never taken
    // for the recording.
    let unfinished = free_path(file.with_extension("unfinished.mp4"), Path::exists);
    remux(file, &unfinished, progress).map_err(|err| match err {
        RemuxError::Open => ConvertError::Open,
        RemuxError::Broken => ConvertError::Broken,
        RemuxError::Cancelled => ConvertError::Cancelled,
    })?;
    let done = free_path(file.with_extension("mp4"), Path::exists);
    if let Err(err) = std::fs::rename(&unfinished, &done) {
        log::warn!("cannot name a converted recording: {err}");
        let _ = std::fs::remove_file(&unfinished);
        return Err(ConvertError::Open);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recordings_without_an_mp4_are_found() {
        let dir = std::env::temp_dir().join(format!("onyxcast-convert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "a.mkv",
            "b.MKV",
            "b.mp4",
            "c.flv",
            "d.txt",
            "e.mp4",
            "f - Vertical.mkv",
        ] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        std::fs::write(dir.join("empty.mkv"), "").unwrap();
        std::fs::create_dir_all(dir.join("folder.mkv")).unwrap();
        let names = |before| {
            let mut names: Vec<_> = (old_recordings(&dir, before).iter())
                .map(|old| old.file.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(None), ["a.mkv", "c.flv", "f - Vertical.mkv"]);
        // Begun after a recording started: perhaps its own files.
        assert!(names(Some(SystemTime::UNIX_EPOCH)).is_empty());
        assert!(old_recordings(&dir.join("nowhere"), None).is_empty());

        // Not a video: nothing is left behind.
        let failed = convert_to_mp4(&dir.join("a.mkv"), &mut |_| true);
        assert_eq!(failed, Err(ConvertError::Open));
        assert!(!dir.join("a.mp4").exists() && !dir.join("a.unfinished.mp4").exists());
        let missing = convert_to_mp4(&dir.join("z.mkv"), &mut |_| true);
        assert_eq!(missing, Err(ConvertError::Open));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
