//! Small files of the widgets in `%APPDATA%\Onyxcast` (`docs/concept.md`
//! §5.37): read once at the start, written whenever they change.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Reads the file at `path`; without one it is the default. A damaged one
/// is kept as `.toml.broken`. If it can't be read, `path` becomes `None`:
/// the file may be fine, so it must not be written over.
///
/// What the file says never goes to the log.
pub(crate) fn load<T: DeserializeOwned + Default>(path: &mut Option<PathBuf>) -> T {
    let Some(at) = path.clone() else {
        return T::default();
    };
    match std::fs::read(&at) {
        Ok(bytes) => {
            let parsed = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|text| toml::from_str(text).ok());
            parsed.unwrap_or_else(|| {
                log::warn!("{} is damaged; starting a new one", at.display());
                let kept = at.with_extension("toml.broken");
                if let Err(err) = std::fs::rename(&at, &kept) {
                    log::warn!("cannot keep it as {}: {err}", kept.display());
                }
                T::default()
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => T::default(),
        Err(err) => {
            log::warn!("cannot read {}: {err}", at.display());
            *path = None;
            T::default()
        }
    }
}

/// Writes the file; a failure only goes to the log.
pub(crate) fn save<T: Serialize>(path: Option<&Path>, value: &T) {
    if let Some(path) = path
        && let Err(err) = write(path, value)
    {
        log::warn!("cannot save {}: {err}", path.display());
    }
}

/// A temporary file first, so a crash never leaves a half-written one.
fn write<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = toml::to_string_pretty(value).map_err(std::io::Error::other)?;
    let temp = path.with_extension("toml.tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)
}
