//! Layout presets (`docs/concept.md` §5.3).
//!
//! Four presets are built in (Streaming, Recording, Minimal, Watch). Each preset
//! remembers how the user left it: changes are saved to
//! `%APPDATA%\Onyxcast\layouts\<id>.toml`, and resetting the layout deletes
//! that file to restore the built-in version. Any other `.toml` file in the
//! folder is an extra preset of the user's.

use std::path::{Path, PathBuf};

use onyxcast_i18n::tr;

use crate::dock::Layout;

pub(crate) const DEFAULT_PRESET: &str = "streaming";

/// A preset's name as the UI shows it: a built-in preset under its
/// built-in name in the current language, any other by its own name.
pub(crate) fn display_name(id: &str, name: &str) -> String {
    let shown = match (id, name) {
        ("streaming", "Streaming") => tr!("Streaming"),
        ("recording", "Recording") => tr!("Recording"),
        ("minimal", "Minimal") => tr!("Minimal"),
        ("watch", "Watch") => tr!("Watch"),
        _ => name,
    };
    shown.to_owned()
}

const BUILT_IN: [(&str, &str); 4] = [
    ("streaming", include_str!("../layouts/streaming.toml")),
    ("recording", include_str!("../layouts/recording.toml")),
    ("minimal", include_str!("../layouts/minimal.toml")),
    ("watch", include_str!("../layouts/watch.toml")),
];

/// A preset to choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PresetInfo {
    /// The file stem: `streaming` for `layouts\streaming.toml`.
    pub id: String,
    pub name: String,
}

pub(crate) struct Presets {
    /// `%APPDATA%\Onyxcast\layouts`; `None` keeps everything in memory.
    dir: Option<PathBuf>,
}

impl Presets {
    pub(crate) fn new(dir: Option<PathBuf>) -> Self {
        Self { dir }
    }

    /// The user's folder, `%APPDATA%\Onyxcast\layouts`.
    pub(crate) fn default_dir() -> Option<PathBuf> {
        onyxcast_core::app_dir().map(|dir| dir.join("layouts"))
    }

    pub(crate) fn built_in(id: &str) -> Option<Layout> {
        let (_, text) = BUILT_IN.iter().find(|(builtin, _)| *builtin == id)?;
        Some(Layout::from_toml(text).expect("built-in layouts are valid"))
    }

    /// The built-in presets, then the user's own ones by name.
    pub(crate) fn list(&self) -> Vec<PresetInfo> {
        let mut presets: Vec<PresetInfo> = BUILT_IN
            .iter()
            .map(|(id, _)| PresetInfo {
                id: (*id).to_owned(),
                name: Self::built_in(id)
                    .map(|l| display_name(id, &l.name))
                    .unwrap_or_default(),
            })
            .collect();
        let mut extra = Vec::new();
        for path in self.user_files() {
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if presets.iter().any(|p| p.id == id) {
                continue;
            }
            match read(&path) {
                Ok(layout) => extra.push(PresetInfo {
                    id: id.to_owned(),
                    name: layout.name,
                }),
                Err(err) => log::warn!("layout {}: {err}", path.display()),
            }
        }
        extra.sort_by(|a, b| a.name.cmp(&b.name));
        presets.extend(extra);
        presets
    }

    /// Loads a preset: the user's version if there is a valid one, otherwise
    /// the built-in one, otherwise the default preset. Also returns a
    /// problem to show the user, if any.
    pub(crate) fn load(&self, id: &str) -> (String, Layout, Option<String>) {
        let mut problem = None;
        if let Some(path) = self.path(id)
            && path.exists()
        {
            match read(&path) {
                Ok(layout) => return (id.to_owned(), layout, None),
                Err(err) => {
                    log::warn!("layout {}: {err}", path.display());
                    problem = Some(tr!("Layout file {0} is invalid: {1}", path.display(), err));
                }
            }
        }
        if let Some(layout) = Self::built_in(id) {
            return (id.to_owned(), layout, problem);
        }
        let problem = problem.or_else(|| Some(tr!("Layout “{0}” not found", id)));
        let layout = Self::built_in(DEFAULT_PRESET).expect("the default preset is built in");
        (DEFAULT_PRESET.to_owned(), layout, problem)
    }

    /// Saves the user's version of a preset.
    pub(crate) fn save(&self, id: &str, layout: &Layout) -> std::io::Result<()> {
        let Some(path) = self.path(id) else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let temp = path.with_extension("toml.tmp");
        std::fs::write(&temp, layout.to_toml())?;
        std::fs::rename(&temp, &path)
    }

    /// Restores a built-in preset by deleting the user's version. Returns
    /// `None` for the user's own presets, which have nothing to go back to.
    pub(crate) fn reset(&self, id: &str) -> Option<Layout> {
        let layout = Self::built_in(id)?;
        if let Some(path) = self.path(id) {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => log::warn!("cannot delete {}: {err}", path.display()),
            }
        }
        Some(layout)
    }

    fn path(&self, id: &str) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join(format!("{id}.toml")))
    }

    fn user_files(&self) -> Vec<PathBuf> {
        let Some(entries) = self.dir.as_ref().and_then(|d| std::fs::read_dir(d).ok()) else {
            return Vec::new();
        };
        entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "toml"))
            .collect()
    }
}

fn read(path: &Path) -> Result<Layout, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    Layout::from_toml(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::{PanelId, Target, Zone};

    #[test]
    fn built_ins_are_complete() {
        for (id, _) in BUILT_IN {
            let layout = Presets::built_in(id).unwrap();
            // Watch is about other people's streams (§5.43).
            let streams = id != "watch";
            assert_eq!(layout.is_shown(PanelId::Preview), streams, "{id}");
            assert_eq!(layout.is_open(PanelId::Controls), streams, "{id}");
            assert!(layout.floating.is_empty(), "{id}");
        }
        let streaming = Presets::built_in("streaming").unwrap();
        // Every built-in panel but these, which are in the library only.
        for panel in PanelId::ALL {
            let open = !matches!(
                panel,
                PanelId::Transitions
                    | PanelId::TwitchActions
                    | PanelId::VerticalPreview
                    | PanelId::Camera
                    | PanelId::Multiview
                    | PanelId::Guests
                    | PanelId::Captions
                    | PanelId::Highlights
                    | PanelId::VideoRequests
                    | PanelId::Soundboard
                    | PanelId::Giveaway
                    | PanelId::VTube
                    | PanelId::GameOverlay
                    | PanelId::Drawing
                    | PanelId::Report
                    | PanelId::WatchChannels
                    | PanelId::WatchPlayer
                    | PanelId::WatchChat
            );
            assert_eq!(streaming.is_open(panel), open, "{panel:?}");
        }
    }

    /// QA F19: at the default window size every built-in preset gives each
    /// group at least its panels' minimum size (Controls all its rows).
    #[test]
    fn built_ins_fit_the_default_window() {
        use crate::dock::{DEFAULT_AREA, Rect, min_size_of};
        let area = Rect::new(0.0, 0.0, DEFAULT_AREA.0, DEFAULT_AREA.1);
        for (id, _) in BUILT_IN {
            let layout = Presets::built_in(id).unwrap();
            for group in layout.frame(area).groups {
                let (w, h) = min_size_of(&group.tabs.tabs);
                assert!(
                    group.rect.width >= w && group.rect.height >= h,
                    "{id}: {:?} is {}×{}, needs {w}×{h}",
                    group.tabs.tabs,
                    group.rect.width,
                    group.rect.height,
                );
            }
        }
        // Minimal: Controls beside the preview, at full height.
        let minimal = Presets::built_in("minimal").unwrap();
        let frame = minimal.frame(area);
        let controls = (frame.groups.iter())
            .find(|g| g.tabs.tabs.contains(&PanelId::Controls))
            .unwrap();
        assert_eq!(controls.rect.height, area.height);
    }

    #[test]
    fn user_versions_and_reset() {
        let dir = std::env::temp_dir().join(format!("onyxcast-layouts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let presets = Presets::new(Some(dir.clone()));
        assert_eq!(presets.list().len(), 4);

        // A changed preset loads back as changed.
        let (id, mut layout, problem) = presets.load("recording");
        assert_eq!((id.as_str(), problem), ("recording", None));
        layout.move_panel(PanelId::Controls, Target::Edge(Zone::Bottom));
        presets.save("recording", &layout).unwrap();
        // Saving rounds the sizes.
        let layout = Layout::from_toml(&layout.to_toml()).unwrap();
        assert_eq!(presets.load("recording").1, layout);

        // An extra preset of the user's shows up after the built-ins.
        let mut mine = layout.clone();
        mine.name = "Podcast".into();
        presets.save("podcast", &mine).unwrap();
        let list = presets.list();
        assert_eq!(
            list.last().unwrap(),
            &PresetInfo {
                id: "podcast".into(),
                name: "Podcast".into()
            }
        );
        assert_eq!(presets.reset("podcast"), None);

        // Reset deletes the user's version.
        assert_eq!(presets.reset("recording"), Presets::built_in("recording"));
        assert_eq!(
            presets.load("recording").1,
            Presets::built_in("recording").unwrap()
        );

        // A broken file falls back to the built-in version and says so.
        std::fs::write(dir.join("minimal.toml"), "root = [").unwrap();
        let (_, layout, problem) = presets.load("minimal");
        assert_eq!(layout, Presets::built_in("minimal").unwrap());
        assert!(problem.unwrap().contains("invalid"));
        // An unknown preset falls back to the default one.
        let (id, _, problem) = presets.load("gone");
        assert_eq!(id, DEFAULT_PRESET);
        assert!(problem.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
