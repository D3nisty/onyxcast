//! Hot reload: watches the user's theme folder and reports changes.

use std::path::Path;
use std::time::Duration;

use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{DebounceEventResult, DebouncedEventBatch, Debouncer, new_debouncer};

/// Editors often write a file in several steps; changes closer together
/// than this are reported once. Batching can delay a report by up to twice
/// this, which keeps a reload well under the 200 ms target.
const DEBOUNCE: Duration = Duration::from_millis(50);

/// Watches a theme folder until dropped.
pub struct ThemeWatcher {
    _debouncer: Debouncer<RecommendedWatcher>,
}

impl ThemeWatcher {
    /// Calls `on_change` on a background thread whenever anything below
    /// `dir` changes: a theme edited, added, renamed or removed. Creates
    /// `dir` if it doesn't exist. The callback should only schedule the
    /// reload, e.g. on the UI thread.
    pub fn new(dir: &Path, on_change: impl Fn() + Send + 'static) -> Result<Self, String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let mut debouncer =
            new_debouncer(DEBOUNCE, move |result: DebounceEventResult| match result {
                Ok(DebouncedEventBatch::Events(events)) if events.is_empty() => {}
                Ok(_) => on_change(),
                Err(err) => log::warn!("theme watcher: {err}"),
            })
            .map_err(|e| e.to_string())?;
        debouncer
            .watcher()
            .watch(dir, RecursiveMode::Recursive)
            .map_err(|e| format!("cannot watch {}: {e}", dir.display()))?;
        Ok(Self {
            _debouncer: debouncer,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::ThemeWatcher;

    #[test]
    fn reports_a_changed_theme_quickly() {
        let dir = std::env::temp_dir().join(format!("onyxcast-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mine")).unwrap();
        let (tx, rx) = mpsc::channel();
        let _watcher = ThemeWatcher::new(&dir, move || {
            let _ = tx.send(Instant::now());
        })
        .unwrap();

        let written = Instant::now();
        std::fs::write(dir.join("mine").join("theme.toml"), "[theme]\nschema = 1\n").unwrap();
        let seen = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("no change reported");
        let latency = seen - written;
        // The target is 200 ms; allow slack for loaded CI machines.
        assert!(latency < Duration::from_secs(1), "took {latency:?}");
        println!("theme change reported after {latency:?}");

        // A font too, in a folder that wasn't there at the start.
        while rx.recv_timeout(Duration::from_millis(500)).is_ok() {}
        let fonts = dir.join("mine").join("fonts");
        std::fs::create_dir(&fonts).unwrap();
        while rx.recv_timeout(Duration::from_millis(500)).is_ok() {}
        std::fs::write(fonts.join("a.ttf"), "x").unwrap();
        rx.recv_timeout(Duration::from_secs(5))
            .expect("no new font reported");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
