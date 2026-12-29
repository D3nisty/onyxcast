//! The kinds of sources the UI can add, and how each one is set up.

use onyxcast_i18n::tr;
use onyxcast_obs::{Context, Data, PLAYLIST_SOURCE, SPOUT_SOURCE, Source};

use crate::platform;

/// The libobs type id of the chat source; the UI registers the type
/// (see [`crate::CoreConfig::frame_sources`]).
pub const CHAT_SOURCE: &str = "onyxcast_chat";
/// The libobs type id of the live captions (registered by the UI).
pub const CAPTIONS_SOURCE: &str = "onyxcast_captions";
/// The libobs type id of the Now Playing source (registered by the UI).
pub const NOW_PLAYING_SOURCE: &str = "onyxcast_now_playing";
/// The libobs type id of the PNGTuber source (registered by the UI).
pub const PNGTUBER_SOURCE: &str = "onyxcast_pngtuber";
/// The libobs type id of the countdown and stopwatch (registered by the UI).
pub const TIMER_SOURCE: &str = "onyxcast_timer";
/// The libobs type id of the stream labels (registered by the UI).
pub const LABEL_SOURCE: &str = "onyxcast_label";
/// The libobs type id of the end credits (registered by the UI).
pub const CREDITS_SOURCE: &str = "onyxcast_credits";
/// The libobs type id of the win/loss counter (registered by the UI).
pub const COUNTER_SOURCE: &str = "onyxcast_counter";
/// The libobs type id of the League of Legends match history (registered by
/// the UI).
pub const LOL_SOURCE: &str = "onyxcast_lol_history";
/// The libobs type id of the sub train (registered by the UI).
pub const TRAIN_SOURCE: &str = "onyxcast_train";
/// The libobs type id of the spin wheel (registered by the UI).
pub const WHEEL_SOURCE: &str = "onyxcast_wheel";
/// The libobs type id of the jar (registered by the UI).
pub const JAR_SOURCE: &str = "onyxcast_jar";
/// The libobs type id of the backgrounds and frames (registered by the UI).
pub const SCENERY_SOURCE: &str = "onyxcast_scenery";
/// The libobs type id of the audio visualizer (registered by the UI).
pub const VISUALIZER_SOURCE: &str = "onyxcast_visualizer";

/// A kind of source the user can add. Each one starts with sensible
/// settings, which the user then changes in the Properties panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// The primary monitor.
    Display,
    /// One application window.
    Window,
    /// Any fullscreen game; on a Mac one app with all its windows.
    Game,
    /// The first video capture device (webcam, capture card).
    Camera,
    /// A picture file.
    Image,
    /// Pictures one after another.
    Slideshow,
    /// A video or sound file.
    Media,
    /// Videos and music one after another.
    Playlist,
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
    /// Only the sound of one app or game, without its picture (Windows 10
    /// 2004 or later).
    AppAudio,
    /// The Twitch chat, drawn by Onyxcast (no browser).
    Chat,
    /// What the streamer says, as text.
    Captions,
    /// The song playing in Spotify, YouTube Music, Apple Music, …
    NowPlaying,
    /// A picture that talks when the mic hears the streamer.
    PngTuber,
    /// VTube Studio or another Spout2 sender (Syphon on a Mac), with
    /// transparency.
    VTubeStudio,
    /// A countdown or a stopwatch.
    Timer,
    /// Who followed, subscribed or tipped last.
    Label,
    /// Everyone who supported the stream, rolling by.
    Credits,
    /// Won and lost games.
    Counter,
    /// The user's last League of Legends games.
    LolHistory,
    /// Grows with every sub, as long as they keep coming.
    Train,
    /// Fields of the user's own, and chance says which one.
    Wheel,
    /// Something falls into it with every follower, sub or tip.
    Jar,
    /// A moving background, or a frame around a camera or a game.
    Scenery,
    /// Bars or waves that move with the sound.
    Visualizer,
}

impl SourceKind {
    /// Every kind, in the order the UI offers them.
    pub const ALL: [SourceKind; 29] = [
        SourceKind::Display,
        SourceKind::Window,
        SourceKind::Game,
        SourceKind::Camera,
        SourceKind::Image,
        SourceKind::Slideshow,
        SourceKind::Media,
        SourceKind::Playlist,
        SourceKind::Color,
        SourceKind::Text,
        SourceKind::Browser,
        SourceKind::AudioInput,
        SourceKind::AudioOutput,
        SourceKind::AppAudio,
        SourceKind::Chat,
        SourceKind::Captions,
        SourceKind::NowPlaying,
        SourceKind::PngTuber,
        SourceKind::VTubeStudio,
        SourceKind::Timer,
        SourceKind::Label,
        SourceKind::Credits,
        SourceKind::Counter,
        SourceKind::LolHistory,
        SourceKind::Train,
        SourceKind::Wheel,
        SourceKind::Jar,
        SourceKind::Scenery,
        SourceKind::Visualizer,
    ];

    /// The name shown to the user and used for new sources.
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Display => tr!("Display Capture"),
            SourceKind::Window => tr!("Window Capture"),
            SourceKind::Game => tr!("Game Capture"),
            SourceKind::Camera => tr!("Video Capture Device"),
            SourceKind::Image => tr!("Image"),
            SourceKind::Slideshow => tr!("Image Slide Show"),
            SourceKind::Media => tr!("Media Source"),
            SourceKind::Playlist => tr!("Playlist"),
            SourceKind::Color => tr!("Color"),
            SourceKind::Text => tr!("Text"),
            SourceKind::Browser => tr!("Browser"),
            SourceKind::AudioInput => tr!("Audio Input Capture"),
            SourceKind::AudioOutput => tr!("Audio Output Capture"),
            SourceKind::AppAudio => tr!("Application Audio Capture"),
            SourceKind::Chat => tr!("Chat"),
            SourceKind::Captions => tr!("Live Captions"),
            SourceKind::NowPlaying => tr!("Now Playing"),
            SourceKind::PngTuber => tr!("PNGTuber"),
            SourceKind::VTubeStudio => tr!("VTube Studio"),
            SourceKind::Timer => tr!("Countdown & Stopwatch"),
            SourceKind::Label => tr!("Stream Label"),
            SourceKind::Credits => tr!("End Credits"),
            SourceKind::Counter => tr!("Win/Loss Counter"),
            SourceKind::LolHistory => tr!("LoL Match History"),
            SourceKind::Train => tr!("Sub Train"),
            SourceKind::Wheel => tr!("Spin Wheel"),
            SourceKind::Jar => tr!("The Jar"),
            SourceKind::Scenery => tr!("Background & Frame"),
            SourceKind::Visualizer => tr!("Audio Visualizer"),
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
            SourceKind::Slideshow => "slideshow",
            SourceKind::Media => "media",
            SourceKind::Playlist => "playlist",
            SourceKind::Color => "color",
            SourceKind::Text => "text",
            SourceKind::Browser => "browser",
            SourceKind::AudioInput => "audio_input",
            SourceKind::AudioOutput => "audio_output",
            SourceKind::AppAudio => "app_audio",
            SourceKind::Chat => "chat",
            SourceKind::Captions => "captions",
            SourceKind::NowPlaying => "now_playing",
            SourceKind::PngTuber => "pngtuber",
            SourceKind::VTubeStudio => "vtube_studio",
            SourceKind::Timer => "timer",
            SourceKind::Label => "label",
            SourceKind::Credits => "credits",
            SourceKind::Counter => "counter",
            SourceKind::LolHistory => "lol_history",
            SourceKind::Train => "train",
            SourceKind::Wheel => "wheel",
            SourceKind::Jar => "jar",
            SourceKind::Scenery => "scenery",
            SourceKind::Visualizer => "visualizer",
        }
    }

    /// The kind whose [`SourceKind::id`] is `id`.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }

    /// A few words on what the kind is for, shown when adding a source.
    pub fn hint(self) -> &'static str {
        match self {
            SourceKind::Display => tr!("a whole monitor"),
            SourceKind::Window => tr!("apps, browsers, Steam"),
            SourceKind::Game if cfg!(target_os = "macos") => {
                tr!("a game or app with all its windows")
            }
            SourceKind::Game => tr!("fullscreen games"),
            SourceKind::Camera => tr!("webcam, capture card"),
            SourceKind::Image => tr!("picture file"),
            SourceKind::Slideshow => tr!("pictures one after another"),
            SourceKind::Media => tr!("video or sound file"),
            SourceKind::Playlist => tr!("videos and music one after another"),
            SourceKind::Color => tr!("solid background"),
            SourceKind::Text => tr!("caption"),
            SourceKind::Browser => tr!("web page, widgets, alerts"),
            SourceKind::AudioInput => tr!("microphone"),
            SourceKind::AudioOutput => tr!("desktop sound"),
            SourceKind::AppAudio => tr!("only the sound of a window or game"),
            SourceKind::Chat => tr!("Twitch chat on stream"),
            SourceKind::Captions => tr!("what you say, as text"),
            SourceKind::NowPlaying => tr!("the song playing, with its cover"),
            SourceKind::PngTuber => tr!("a picture that talks with your mic"),
            SourceKind::VTubeStudio if cfg!(target_os = "macos") => {
                tr!("your avatar via Syphon, transparent")
            }
            SourceKind::VTubeStudio => tr!("your avatar via Spout2, transparent"),
            SourceKind::Timer => tr!("time until the start, or running"),
            SourceKind::Label => tr!("latest follower, sub or tip"),
            SourceKind::Credits => tr!("everyone who supported this stream"),
            SourceKind::Counter => tr!("games won and lost, and the win rate"),
            SourceKind::LolHistory => tr!("your last League of Legends games"),
            SourceKind::Train => tr!("grows with every sub, against the clock"),
            SourceKind::Wheel => tr!("chance decides what you do next"),
            SourceKind::Jar => tr!("fills up with every follower, sub and tip"),
            SourceKind::Scenery => tr!("moving backgrounds, frames for your camera"),
            SourceKind::Visualizer => tr!("bars that move with your music"),
        }
    }

    /// Whether new sources of this kind are scaled to fit the canvas.
    /// Text, images and audio keep their natural size in the top-left
    /// corner; so do colours and backgrounds (they start at the canvas size,
    /// and their Width and Height then size them, as in OBS).
    pub(crate) fn fills_canvas(self) -> bool {
        !matches!(
            self,
            SourceKind::Text
                | SourceKind::Image
                | SourceKind::Color
                | SourceKind::AudioInput
                | SourceKind::AudioOutput
                | SourceKind::AppAudio
                | SourceKind::Chat
                | SourceKind::Captions
                | SourceKind::NowPlaying
                | SourceKind::PngTuber
                | SourceKind::VTubeStudio
                | SourceKind::Timer
                | SourceKind::Label
                | SourceKind::Credits
                | SourceKind::Counter
                | SourceKind::LolHistory
                | SourceKind::Train
                | SourceKind::Wheel
                | SourceKind::Jar
                | SourceKind::Scenery
                | SourceKind::Visualizer
        )
    }

    /// Whether the property `name` sets the source's own size, which a
    /// bounding box would hide: the item's box gives way to a plain scale
    /// first (a colour fitted to the canvas by an older version, say).
    pub(crate) fn is_size_property(self, name: &str) -> bool {
        matches!(
            self,
            SourceKind::Color | SourceKind::Scenery | SourceKind::Visualizer
        ) && matches!(name, "width" | "height")
    }

    /// The kind `source` is of, if any. Kinds that share a libobs type, as
    /// on a Mac, are told apart by what the source captures.
    pub(crate) fn of(source: &Source) -> Option<Self> {
        let first = Self::from_type_id(&source.type_id())?;
        if platform::capture_type(first).is_none() {
            return Some(first);
        }
        let captures = Some(source.setting_int("type"));
        (Self::ALL.into_iter())
            .find(|k| k.type_id() == first.type_id() && platform::capture_type(*k) == captures)
            .or(Some(first))
    }

    /// The kind whose libobs type is `type_id` (unversioned), if any; the
    /// first one if several share it.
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
    pub(crate) fn type_id(self) -> &'static str {
        match self {
            SourceKind::Display => platform::DISPLAY,
            SourceKind::Window => platform::WINDOW,
            SourceKind::Game => platform::GAME,
            SourceKind::Camera => platform::CAMERA,
            SourceKind::Image => "image_source",
            SourceKind::Slideshow => "slideshow_v2",
            SourceKind::Media => "ffmpeg_source",
            SourceKind::Playlist => PLAYLIST_SOURCE,
            SourceKind::Color => "color_source_v3",
            SourceKind::Text => "text_gdiplus_v3",
            SourceKind::Browser => "browser_source",
            SourceKind::AudioInput => platform::AUDIO_INPUT,
            SourceKind::AudioOutput => platform::AUDIO_OUTPUT,
            SourceKind::AppAudio => platform::APP_AUDIO,
            SourceKind::Chat => CHAT_SOURCE,
            SourceKind::Captions => CAPTIONS_SOURCE,
            SourceKind::NowPlaying => NOW_PLAYING_SOURCE,
            SourceKind::PngTuber => PNGTUBER_SOURCE,
            SourceKind::VTubeStudio => SPOUT_SOURCE,
            SourceKind::Timer => TIMER_SOURCE,
            SourceKind::Label => LABEL_SOURCE,
            SourceKind::Credits => CREDITS_SOURCE,
            SourceKind::Counter => COUNTER_SOURCE,
            SourceKind::LolHistory => LOL_SOURCE,
            SourceKind::Train => TRAIN_SOURCE,
            SourceKind::Wheel => WHEEL_SOURCE,
            SourceKind::Jar => JAR_SOURCE,
            SourceKind::Scenery => SCENERY_SOURCE,
            SourceKind::Visualizer => VISUALIZER_SOURCE,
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
            // As big as the canvas: it starts as a background.
            SourceKind::Scenery => Data::new()
                .set_int("width", i64::from(width))
                .set_int("height", i64::from(height)),
            // A band over half of the canvas.
            SourceKind::Visualizer => Data::new()
                .set_int("width", i64::from(width / 2))
                .set_int("height", i64::from(height / 5)),
            // A column as high as the canvas for the names to roll through.
            SourceKind::Credits => Data::new()
                .set_int("width", i64::from(width / 2))
                .set_int("height", i64::from(height)),
            // No window chosen: the user picks one in Properties.
            SourceKind::Display
            | SourceKind::Camera
            | SourceKind::Image
            | SourceKind::Slideshow
            | SourceKind::Playlist
            | SourceKind::AppAudio
            | SourceKind::Chat
            | SourceKind::Captions
            | SourceKind::NowPlaying
            | SourceKind::PngTuber
            | SourceKind::VTubeStudio
            | SourceKind::Timer
            | SourceKind::Label
            | SourceKind::Counter
            | SourceKind::LolHistory
            | SourceKind::Train
            | SourceKind::Wheel
            | SourceKind::Jar => Data::new(),
        };
        let settings = match platform::capture_type(self) {
            Some(captures) => settings.set_int("type", captures),
            None => settings,
        };
        let source = ctx
            .create_source(self.type_id(), name, &settings)
            .map_err(|e| e.to_string())?;
        match self {
            #[cfg(target_os = "macos")]
            SourceKind::Display => {
                let primary = onyxcast_obs::monitors().into_iter().next();
                let primary = primary.ok_or("no display found to capture")?;
                source.update(&Data::new().set_string("display_uuid", &primary.device));
            }
            #[cfg(windows)]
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
                let devices = list_choices(&source, platform::CAMERA_DEVICE);
                let first = devices.first().ok_or("no video capture device found")?;
                source.update(&Data::new().set_string(platform::CAMERA_DEVICE, &first.1));
            }
            // A window capture starts with no window chosen, so nothing
            // private shows before the user picks one in Properties.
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

#[cfg(test)]
mod tests {
    use super::SourceKind;

    #[test]
    fn colours_keep_their_own_size() {
        assert!(!SourceKind::Color.fills_canvas());
        assert!(SourceKind::Display.fills_canvas());
        assert!(SourceKind::Browser.fills_canvas());
        assert!(SourceKind::Color.is_size_property("width"));
        assert!(SourceKind::Color.is_size_property("height"));
        assert!(!SourceKind::Color.is_size_property("color"));
        assert!(!SourceKind::Browser.is_size_property("width"));
    }

    #[test]
    fn kind_ids_round_trip() {
        for kind in SourceKind::ALL {
            assert_eq!(SourceKind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(SourceKind::from_id("Display"), None);
        // Saved with and without the version.
        for id in ["slideshow", "slideshow_v2"] {
            assert_eq!(SourceKind::from_type_id(id), Some(SourceKind::Slideshow));
        }
    }
}
