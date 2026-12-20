//! Screenshots of the program, saved as PNG next to the recordings
//! (`docs/concept.md` §5.5), named as OBS names them.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use onyxcast_i18n::tr;
use onyxcast_obs::LocalTime;

use super::Engine;
use crate::profile;

impl Engine<'_> {
    /// Saves the program's last frame; a notice names the file or the
    /// problem. Encoding runs here, which holds the core for a moment.
    pub(super) fn screenshot(&self) {
        match self.save_screenshot() {
            Ok(path) => {
                log::info!("screenshot saved to {}", path.display());
                self.notice(tr!("Screenshot saved to {0}", path.display()));
            }
            Err(err) => self.notice(tr!("The screenshot failed: {0}", err)),
        }
    }

    fn save_screenshot(&self) -> Result<PathBuf, String> {
        let shot = self.ctx.screenshot().map_err(|e| e.to_string())?;
        let dir = profile::recordings_dir(&self.profile, &self.fallback_recordings_dir);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let now = onyxcast_obs::local_time(SystemTime::now()).unwrap_or_default();
        let path = free_path(&dir, &screenshot_name(now));
        shot.save_png(&path)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(path)
    }
}

/// `Screenshot YYYY-MM-DD hh-mm-ss`, without the extension.
fn screenshot_name(t: LocalTime) -> String {
    format!(
        "Screenshot {:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

/// `dir\<name>.png`, or `<name> (2).png` and so on when that is taken (two
/// screenshots in one second).
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(format!("{name}.png"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{name} ({n}).png")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_like_obs() {
        let t = LocalTime {
            year: 2026,
            month: 3,
            day: 7,
            hour: 9,
            minute: 5,
            second: 2,
        };
        assert_eq!(screenshot_name(t), "Screenshot 2026-03-07 09-05-02");
    }

    #[test]
    fn taken_names_get_a_number() {
        let dir = std::env::temp_dir().join(format!("onyxcast-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let name = "Screenshot 2026-03-07 09-05-02";
        let first = free_path(&dir, name);
        assert_eq!(first, dir.join(format!("{name}.png")));
        std::fs::write(&first, b"x").unwrap();
        let second = free_path(&dir, name);
        assert_eq!(second, dir.join(format!("{name} (2).png")));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
