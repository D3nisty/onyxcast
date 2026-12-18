//! The kinds of sources the UI can add, and how each one is set up.

use onyxcast_obs::{Context, Data, Source};

/// The libobs type id of the chat source; the UI registers the type
/// (see [`crate::CoreConfig::frame_sources`]).
pub const CHAT_SOURCE: &str = "onyxcast_chat";

/// A kind of source the user can add. Each one starts with sensible
/// settings, which the user then changes in the Properties panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// The primary monitor.
    Display,
    /// One application window.
    Window,
    /// Any fullscreen game.
    Game,
    /// The first video capture device (webcam, capture card).
    Camera,
    /// A picture file.
    Image,
    /// A video or sound file.
    Media,
    /// A solid colour filling the canvas.
    Color,
    /// A line of text.
    Text,
    /// A web page (CEF): stream widgets, alerts, overlays.
    Browser,
    /// A microphone or other recording device.
    AudioInput,
    /// What a playback device plays (e.g. one app's headset).
    AudioOutput,
    /// The Twitch chat, drawn by Onyxcast (no browser).
    Chat,
}

impl SourceKind {
    /// Every kind, in the order the UI offers them.
    pub const ALL: [SourceKind; 12] = [
        SourceKind::Display,
        SourceKind::Window,
        SourceKind::Game,
        SourceKind::Camera,
        SourceKind::Image,
        SourceKind::Media,
        SourceKind::Color,
        SourceKind::Text,
        SourceKind::Browser,
        SourceKind::AudioInput,
        SourceKind::AudioOutput,
        SourceKind::Chat,
    ];

    /// The name shown to the user and used for new sources.
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Display => "Display Capture",
            SourceKind::Window => "Window Capture",
            SourceKind::Game => "Game Capture",
            SourceKind::Camera => "Video Capture Device",
            SourceKind::Image => "Image",
            SourceKind::Media => "Media Source",
            SourceKind::Color => "Color",
            SourceKind::Text => "Text",
            SourceKind::Browser => "Browser",
            SourceKind::AudioInput => "Audio Input Capture",
            SourceKind::AudioOutput => "Audio Output Capture",
            SourceKind::Chat => "Chat",
        }
    }

    /// A short stable name for scripts, e.g. `"audio_input"`.
    pub fn id(self) -> &'static str {
        match self {
            SourceKind::Display => "display",
            SourceKind::Window => "window",
            SourceKind::Game => "game",
            SourceKind::Camera => "camera",
            SourceKind::Image => "image",
            SourceKind::Media => "media",
            SourceKind::Color => "color",
            SourceKind::Text => "text",
            SourceKind::Browser => "browser",
            SourceKind::AudioInput => "audio_input",
            SourceKind::AudioOutput => "audio_output",
            SourceKind::Chat => "chat",
        }
    }

    /// The kind whose [`SourceKind::id`] is `id`.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }

    /// A few words on what the kind is for, shown when adding a source.
    pub fn hint(self) -> &'static str {
        match self {
            SourceKind::Display => "a whole monitor",
            SourceKind::Window => "apps, browsers, Steam",
            SourceKind::Game => "fullscreen games",
            SourceKind::Camera => "webcam, capture card",
            SourceKind::Image => "picture file",
            SourceKind::Media => "video or sound file",
            SourceKind::Color => "solid background",
            SourceKind::Text => "caption",
            SourceKind::Browser => "web page, widgets, alerts",
            SourceKind::AudioInput => "microphone",
            SourceKind::AudioOutput => "desktop sound",
            SourceKind::Chat => "Twitch chat on stream",
        }
    }

    /// Whether new sources of this kind are scaled to fit the canvas.
    /// Text, images and audio keep their natural size in the top-left corner.
    pub(crate) fn fills_canvas(self) -> bool {
        !matches!(
            self,
            SourceKind::Text
                | SourceKind::Image
                | SourceKind::AudioInput
                | SourceKind::AudioOutput
                | SourceKind::Chat
        )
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
            SourceKind::Window => "window_capture",
            SourceKind::Game => "game_capture",
            SourceKind::Camera => "dshow_input",
            SourceKind::Image => "image_source",
            SourceKind::Media => "ffmpeg_source",
            SourceKind::Color => "color_source_v3",
            SourceKind::Text => "text_gdiplus_v3",
            SourceKind::Browser => "browser_source",
            SourceKind::AudioInput => "wasapi_input_capture",
            SourceKind::AudioOutput => "wasapi_output_capture",
            SourceKind::Chat => CHAT_SOURCE,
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
            // As big as the canvas, as stream widgets expect; blank until the
            // user enters an address in Properties.
            SourceKind::Browser => Data::new()
                .set_string("url", "about:blank")
                .set_int("width", i64::from(width))
                .set_int("height", i64::from(height)),
            // Loop files by default: most media on a stream is a background.
            SourceKind::Media => Data::new().set_bool("looping", true),
            SourceKind::AudioInput | SourceKind::AudioOutput => {
                Data::new().set_string("device_id", "default")
            }
            // Windows Graphics Capture: "Automatic" picks BitBlt for most
            // windows, which freezes on DirectX games.
            SourceKind::Window => {
                Data::new().set_int("method", crate::collections::WINDOW_CAPTURE_WGC)
            }
            SourceKind::Display | SourceKind::Camera | SourceKind::Image | SourceKind::Chat => {
                Data::new()
            }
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
            SourceKind::Window => {
                // Start with the first real app window, so something shows;
                // the user picks the right one in Properties.
                let windows = list_choices(&source, "window");
                if let Some(first) = windows
                    .iter()
                    .find(|(_, value)| is_app_window(value))
                    .or_else(|| windows.first())
                {
                    source.update(&Data::new().set_string("window", &first.1));
                }
            }
            _ => {}
        }
        Ok(source)
    }
}

/// Whether a window_capture value (`title:class:exe`) is an ordinary app
/// window: not Onyxcast itself and not a hidden shell window such as the
/// Windows search box, which captures as nothing.
fn is_app_window(value: &str) -> bool {
    let mut parts = value.rsplitn(3, ':');
    let exe = parts.next().unwrap_or_default().to_ascii_lowercase();
    let class = parts.next().unwrap_or_default();
    class != "Windows.UI.Core.CoreWindow"
        && !matches!(
            exe.as_str(),
            "onyxcast.exe" | "searchhost.exe" | "shellexperiencehost.exe" | "textinputhost.exe"
        )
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

#[cfg(test)]
mod tests {
    use super::{SourceKind, is_app_window};

    #[test]
    fn kind_ids_round_trip() {
        for kind in SourceKind::ALL {
            assert_eq!(SourceKind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(SourceKind::from_id("Display"), None);
    }

    #[test]
    fn app_windows() {
        assert!(is_app_window("Steam:SDL_app:steamwebhelper.exe"));
        assert!(is_app_window(
            "a: title with: colons:Chrome_WidgetWin_1:opera.exe"
        ));
        assert!(!is_app_window(
            "Suche:Windows.UI.Core.CoreWindow:SearchHost.exe"
        ));
        assert!(!is_app_window("Onyxcast:Window Class:onyxcast.exe"));
    }
}
