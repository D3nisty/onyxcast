//! The kinds of sources the UI can add, and how each one is set up.

use onyxcast_obs::{Context, Data, Source};

/// A kind of source the user can add. Each one starts with sensible
/// settings; editing source properties comes in a later phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// The primary monitor.
    Display,
    /// Any fullscreen game.
    Game,
    /// The first video capture device (webcam, capture card).
    Camera,
    /// A solid colour filling the canvas.
    Color,
    /// A line of text.
    Text,
}

impl SourceKind {
    /// Every kind, in the order the UI offers them.
    pub const ALL: [SourceKind; 5] = [
        SourceKind::Display,
        SourceKind::Game,
        SourceKind::Camera,
        SourceKind::Color,
        SourceKind::Text,
    ];

    /// The name shown to the user and used for new sources.
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Display => "Display Capture",
            SourceKind::Game => "Game Capture",
            SourceKind::Camera => "Video Capture Device",
            SourceKind::Color => "Color",
            SourceKind::Text => "Text",
        }
    }

    /// Whether new sources of this kind are scaled to fit the canvas.
    /// Text keeps its natural size in the top-left corner.
    pub(crate) fn fills_canvas(self) -> bool {
        self != SourceKind::Text
    }

    /// The kind whose libobs type is `type_id` (unversioned), if any.
    pub(crate) fn from_type_id(type_id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| {
            let own = k.type_id();
            own == type_id
                || own
                    .strip_suffix(char::is_numeric)
                    .and_then(|s| s.strip_suffix("_v"))
                    == Some(type_id)
        })
    }

    /// The libobs source type id.
    fn type_id(self) -> &'static str {
        match self {
            SourceKind::Display => "monitor_capture",
            SourceKind::Game => "game_capture",
            SourceKind::Camera => "dshow_input",
            SourceKind::Color => "color_source_v3",
            SourceKind::Text => "text_gdiplus_v3",
        }
    }

    /// Creates a source of this kind called `name` on a canvas of
    /// `width`×`height`, with its starting settings applied.
    pub(crate) fn create(
        self,
        ctx: &Context,
        name: &str,
        (width, height): (u32, u32),
    ) -> Result<Source, String> {
        let settings = match self {
            SourceKind::Game => Data::new().set_string("capture_mode", "any_fullscreen"),
            SourceKind::Color => Data::new()
                // 0xAABBGGRR: the accent colour #7C5CFF.
                .set_int("color", 0xFFFF_5C7C)
                .set_int("width", i64::from(width))
                .set_int("height", i64::from(height)),
            SourceKind::Text => Data::new()
                .set_string("text", "Onyxcast")
                .set_int("color", 0xFFFF_FFFF),
            SourceKind::Display | SourceKind::Camera => Data::new(),
        };
        let source = ctx
            .create_source(self.type_id(), name, &settings)
            .map_err(|e| e.to_string())?;
        match self {
            SourceKind::Display => {
                // monitor_capture starts with no display selected. Pick the
                // primary one, at virtual position 0,0 (labels look like
                // "MSI G321CQP: 2560x1440 @ 0,0 (Primary Monitor)"; the
                // suffix is localised, the position is not).
                let displays = list_choices(&source, "monitor_id");
                let primary = displays
                    .iter()
                    .find(|(label, _)| label.contains(" @ 0,0"))
                    .or_else(|| displays.first())
                    .ok_or("no display found to capture")?;
                source.update(&Data::new().set_string("monitor_id", &primary.1));
            }
            SourceKind::Camera => {
                let devices = list_choices(&source, "video_device_id");
                let first = devices.first().ok_or("no video capture device found")?;
                source.update(&Data::new().set_string("video_device_id", &first.1));
            }
            _ => {}
        }
        Ok(source)
    }
}

/// `(label, value)` of a list property, without placeholder entries.
fn list_choices(source: &Source, property: &str) -> Vec<(String, String)> {
    source
        .list_items(property)
        .into_iter()
        .filter(|item| !item.value.is_empty() && item.value != "DUMMY")
        .map(|item| (item.label, item.value))
        .collect()
}
