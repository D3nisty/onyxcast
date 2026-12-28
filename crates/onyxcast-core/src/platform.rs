//! What differs between Windows and macOS above libobs: what the systems'
//! plugins call their sources and encoders, how these are set up, and where
//! files live. Everything else in this crate is the same on both.

use std::path::PathBuf;

#[cfg(target_os = "macos")]
pub(crate) use mac::*;
use onyxcast_obs::Data;
#[cfg(windows)]
pub(crate) use win::*;

/// Constant quality for H.264 files with [`H264`]; `quality` counts like
/// x264's CRF.
pub(crate) fn h264_file(quality: i64) -> Data {
    file_encoder(H264, quality)
}

/// The folder with each program's settings (`%APPDATA%`,
/// `~/Library/Application Support`).
pub(crate) fn settings_dir() -> Option<PathBuf> {
    let base = std::env::var_os(if cfg!(windows) { "APPDATA" } else { "HOME" })?;
    let base = PathBuf::from(base);
    Some(if cfg!(windows) {
        base
    } else {
        base.join("Library").join("Application Support")
    })
}

/// Where OBS Studio keeps its settings.
pub(crate) fn obs_dir() -> Option<PathBuf> {
    settings_dir().map(|dir| dir.join("obs-studio"))
}

/// A path from libobs, which writes slashes everywhere, as the system does.
pub(crate) fn own_path(path: &str) -> PathBuf {
    if cfg!(windows) {
        path.replace('/', "\\").into()
    } else {
        path.into()
    }
}

/// The user's folder for videos, or their home folder without one. Never
/// the current folder: an app opened from the Finder has `/`.
pub(crate) fn videos_dir() -> Option<PathBuf> {
    let (home, videos) = if cfg!(windows) {
        ("USERPROFILE", "Videos")
    } else {
        ("HOME", "Movies")
    };
    let home = PathBuf::from(std::env::var_os(home)?);
    let dir = home.join(videos);
    Some(if dir.is_dir() { dir } else { home })
}

/// Where plugins for all users of the computer are.
pub(crate) fn shared_plugins_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        PathBuf::from(std::env::var_os("ProgramData")?)
    } else {
        PathBuf::from("/Library/Application Support")
    };
    Some(base.join("onyxcast").join("plugins"))
}

#[cfg(windows)]
mod win {
    use onyxcast_obs::Data;

    pub(crate) const DISPLAY: &str = "monitor_capture";
    pub(crate) const WINDOW: &str = "window_capture";
    pub(crate) const GAME: &str = "game_capture";
    pub(crate) const CAMERA: &str = "dshow_input";
    /// [`CAMERA`]'s setting that says which one.
    pub(crate) const CAMERA_DEVICE: &str = "video_device_id";
    pub(crate) const AUDIO_INPUT: &str = "wasapi_input_capture";
    pub(crate) const AUDIO_OUTPUT: &str = "wasapi_output_capture";
    pub(crate) const APP_AUDIO: &str = "wasapi_process_output_capture";

    /// The graphics card's H.264 encoder.
    pub(crate) const H264: &str = "obs_nvenc_h264_tex";
    /// What the user knows it as.
    pub(crate) const H264_LABEL: &str = "NVENC H.264";
    /// libobs' encoders for a codec, the first one there is used: NVIDIA,
    /// AMD, Intel. A plugin only offers what the card in this PC can do.
    pub(crate) const HEVC: &[&str] = &["obs_nvenc_hevc_tex", "h265_texture_amf", "obs_qsv11_hevc"];
    pub(crate) const AV1: &[&str] = &["obs_nvenc_av1_tex", "av1_texture_amf", "obs_qsv11_av1"];
    /// What the ids of encoders on the graphics card contain.
    pub(crate) const HARDWARE: &[&str] = &["nvenc", "amf", "qsv"];

    /// OBS Studio's program, and its source for the desktop's sound.
    pub(crate) const OBS_PROGRAM: &str = "obs64.exe";
    pub(crate) const OBS_DESKTOP_AUDIO: &str = AUDIO_OUTPUT;

    /// Constant quality for one of the graphics card's encoders.
    pub(crate) fn file_encoder(encoder: &str, quality: i64) -> Data {
        let settings = Data::new()
            .set_string("rate_control", "CQP")
            .set_int("cqp", quality);
        if encoder.contains("nvenc") {
            settings.set_string("preset", "p5")
        } else if encoder.contains("amf") {
            settings.set_string("preset", "quality")
        } else {
            // Intel's older versions have one for each kind of frame.
            settings
                .set_int("qpi", quality)
                .set_int("qpp", quality)
                .set_int("qpb", quality)
        }
    }

    /// Adds what [`H264`] wants for a stream to the settings all encoders
    /// understand.
    pub(crate) fn h264_stream(settings: Data, _b_frames: i64) -> Data {
        settings.set_string("preset", "p5")
    }

    /// Which of the things a source type can capture `kind` means; every
    /// kind has a type of its own.
    pub(crate) fn capture_type(_kind: crate::SourceKind) -> Option<i64> {
        None
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use onyxcast_obs::Data;

    use crate::SourceKind;

    /// One type captures displays, windows and apps; its setting `type`
    /// says which ([`capture_type`]).
    pub(crate) const DISPLAY: &str = "screen_capture";
    pub(crate) const WINDOW: &str = DISPLAY;
    pub(crate) const GAME: &str = DISPLAY;
    pub(crate) const CAMERA: &str = "macos-avcapture";
    /// [`CAMERA`]'s setting that says which one.
    pub(crate) const CAMERA_DEVICE: &str = "device";
    pub(crate) const AUDIO_INPUT: &str = "coreaudio_input_capture";
    /// macOS doesn't let programs record what a device plays, only what
    /// the computer or an app plays: again one type for both. Onyxcast's own
    /// sound is left out, so nothing echoes.
    pub(crate) const AUDIO_OUTPUT: &str = "sck_audio_capture";
    pub(crate) const APP_AUDIO: &str = AUDIO_OUTPUT;

    /// Apple's H.264 encoder on the chip, as every Mac with Apple silicon
    /// has it.
    pub(crate) const H264: &str = "com.apple.videotoolbox.videoencoder.ave.avc";
    /// What the user knows it as.
    pub(crate) const H264_LABEL: &str = "Apple H.264";
    pub(crate) const HEVC: &[&str] = &["com.apple.videotoolbox.videoencoder.ave.hevc"];
    /// No Mac encodes AV1 so far.
    pub(crate) const AV1: &[&str] = &[];
    /// What the ids of encoders on the chip contain.
    pub(crate) const HARDWARE: &[&str] = &["videoencoder.ave"];

    /// OBS Studio's program, and its source for the desktop's sound.
    pub(crate) const OBS_PROGRAM: &str = "OBS";
    pub(crate) const OBS_DESKTOP_AUDIO: &str = "coreaudio_output_capture";

    /// Constant quality for one of Apple's encoders, which count from 0 to
    /// 100, best last. OBS takes 50 where it uses 23 with x264, and 70 for
    /// "indistinguishable" (16); so 3 for each step.
    pub(crate) fn file_encoder(_encoder: &str, quality: i64) -> Data {
        Data::new()
            .set_string("rate_control", "CRF")
            .set_int("quality", (50 + (23 - quality) * 3).clamp(10, 95))
            .set_int("keyint_sec", 2)
    }

    /// Adds what [`H264`] wants for a stream to the settings all encoders
    /// understand.
    pub(crate) fn h264_stream(settings: Data, b_frames: i64) -> Data {
        settings.set_bool("bframes", b_frames > 0)
    }

    /// Which of the things its type can capture `kind` means.
    pub(crate) fn capture_type(kind: SourceKind) -> Option<i64> {
        match kind {
            SourceKind::Display | SourceKind::AudioOutput => Some(0),
            SourceKind::Window | SourceKind::AppAudio => Some(1),
            SourceKind::Game => Some(2),
            _ => None,
        }
    }
}
