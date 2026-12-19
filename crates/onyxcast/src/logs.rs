//! The log file (`docs/concept.md` §3.4): each start of the window writes
//! `%APPDATA%\Onyxcast\logs\onyxcast-<date>_<time>.log` besides stderr, so a
//! user who starts Onyxcast from Explorer has a log to send after a crash.
//! The last [`KEEP`] runs are kept. No secrets go in: see §5.6 and §5.15
//! for what is redacted.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// How many runs' logs are kept, this one included.
pub const KEEP: usize = 5;

const PREFIX: &str = "onyxcast-";
const SUFFIX: &str = ".log";

/// Writes every line to stderr and to the log file.
pub struct Tee {
    file: File,
}

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Stderr may be closed (no console); the file still gets the line.
        let _ = io::stderr().write_all(buf);
        self.file.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        self.file.flush()
    }
}

/// The log file's name for a run started at `stamp` (`YYYY-MM-DD_HH-MM-SS`,
/// so names sort by time).
pub fn file_name(stamp: &str) -> String {
    format!("{PREFIX}{stamp}{SUFFIX}")
}

/// Of the files in a logs folder, the logs to delete so that `keep - 1`
/// remain besides the one about to be written: the oldest first. Other
/// files are left alone.
pub fn stale_logs(names: &[String], keep: usize) -> Vec<String> {
    let mut logs: Vec<&String> = (names.iter())
        .filter(|n| n.starts_with(PREFIX) && n.ends_with(SUFFIX))
        .collect();
    logs.sort();
    let remove = logs.len().saturating_sub(keep.saturating_sub(1));
    logs.into_iter().take(remove).cloned().collect()
}

/// Opens a new log file in `dir` for a run started at `stamp`, after
/// deleting the oldest so at most [`KEEP`] remain with it.
pub fn open(dir: &Path, stamp: &str) -> io::Result<(Tee, PathBuf)> {
    fs::create_dir_all(dir)?;
    let names: Vec<String> = (fs::read_dir(dir)?.flatten())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    for name in stale_logs(&names, KEEP) {
        // A locked one just stays.
        let _ = fs::remove_file(dir.join(name));
    }
    let path = dir.join(file_name(stamp));
    let file = File::create(&path)?;
    Ok((Tee { file }, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_oldest_logs_go() {
        let all = names(&[
            "onyxcast-2026-12-19_10-00-00.log",
            "onyxcast-2026-12-17_10-00-00.log",
            "notes.txt",
            "onyxcast-2026-12-18_10-00-00.log",
            "onyxcast-2026-12-19_09-00-00.log",
            "onyxcast-2026-12-16_10-00-00.log",
            "onyxcast-2026-12-15_10-00-00.log",
        ]);
        // Six logs: two go, so four stay besides the new one.
        assert_eq!(
            stale_logs(&all, 5),
            [
                "onyxcast-2026-12-15_10-00-00.log",
                "onyxcast-2026-12-16_10-00-00.log"
            ]
        );
        assert!(stale_logs(&all[..3], 5).is_empty());
        assert_eq!(stale_logs(&all, 1).len(), 6);
    }

    #[test]
    fn a_folder_keeps_the_last_runs() {
        let dir = std::env::temp_dir().join(format!("onyxcast-logs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for second in 0..8 {
            let stamp = format!("2026-12-19_10-00-0{second}");
            let (mut tee, path) = open(&dir, &stamp).unwrap();
            assert_eq!(path.file_name().unwrap(), file_name(&stamp).as_str());
            // The file only, so the test keeps stderr quiet.
            tee.file.write_all(b"a line\n").unwrap();
        }
        let mut left: Vec<String> = (fs::read_dir(&dir).unwrap().flatten())
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left.len(), KEEP);
        assert_eq!(left[0], "onyxcast-2026-12-19_10-00-03.log");
        assert_eq!(
            fs::read_to_string(dir.join(&left[KEEP - 1])).unwrap(),
            "a line\n"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
