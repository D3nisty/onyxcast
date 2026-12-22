//! Sending a test picture to a server to measure the upload.
//!
//! Everything in it is made for the test: a small picture of colour bars in
//! a view of its own and an audio feed of pure silence. Neither the scene
//! nor the microphone can get into it, whatever the program shows.

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::source_recording::SourceView;
use crate::{Context, Data, Encoder, Error, Output, Scene, Service, Source};

/// What a stream key ends with when the service must not show the stream.
/// Twitch documents it as "disables live viewing of the stream".
pub const TEST_FLAG: &str = "?bandwidthtest=true";

const WIDTH: u32 = 640;
const HEIGHT: u32 = 360;
/// The bars, as 0xAABBGGRR.
const BARS: [u32; 8] = [
    0xffff_ffff,
    0xff00_ffff,
    0xffff_ff00,
    0xff00_ff00,
    0xffff_00ff,
    0xff00_00ff,
    0xffff_0000,
    0xff20_2020,
];

/// An audio pipeline that plays nothing.
struct SilentAudio {
    raw: NonNull<sys::audio_t>,
    generation: u64,
}

/// Leaves the buffers as libobs cleared them.
unsafe extern "C" fn silence(
    _: *mut c_void,
    start: u64,
    _end: u64,
    time: *mut u64,
    _mixers: u32,
    _mixes: *mut sys::audio_output_data,
) -> bool {
    // SAFETY: libobs passes a valid out-parameter.
    unsafe { *time = start };
    true
}

impl SilentAudio {
    fn new() -> Result<Self, Error> {
        let mut info = sys::audio_output_info {
            name: c"Onyxcast silence".as_ptr(),
            samples_per_sec: 48_000,
            format: sys::AUDIO_FORMAT_FLOAT_PLANAR,
            speakers: sys::SPEAKERS_STEREO,
            input_callback: Some(silence),
            input_param: ptr::null_mut(),
        };
        let mut raw = ptr::null_mut();
        // SAFETY: both pointers are valid for the call; the name is static
        // and the callback needs no data.
        let code = unsafe { sys::audio_output_open(&raw mut raw, &raw mut info) };
        match NonNull::new(raw) {
            Some(raw) if code == 0 => Ok(Self {
                raw,
                generation: current_generation(),
            }),
            _ => Err(Error::CreateFailed {
                kind: "audio pipeline",
                id: "silence".into(),
            }),
        }
    }
}

impl Drop for SilentAudio {
    fn drop(&mut self) {
        let raw = self.raw.as_ptr();
        // SAFETY: we own the pipeline; its encoder was dropped before it
        // (field order of UploadTest).
        release_if_alive(self.generation, "SilentAudio", || unsafe {
            sys::audio_output_close(raw);
        });
    }
}

/// A running or finished upload test. Dropping it releases everything.
pub struct UploadTest {
    // Field order is drop order: the output uses the encoders, which use
    // the pipelines.
    output: Output,
    _service: Service,
    _video: Encoder,
    _audio: Encoder,
    _silence: SilentAudio,
    _view: SourceView,
    _picture: Scene,
    _bars: Vec<Source>,
}

impl UploadTest {
    /// The output that sends (counters, stop, errors).
    pub fn output(&self) -> &Output {
        &self.output
    }

    pub fn output_mut(&mut self) -> &mut Output {
        &mut self.output
    }
}

/// Whether a stream key makes the service hide the stream.
pub fn is_test_key(key: &str) -> bool {
    key.strip_suffix(TEST_FLAG)
        .is_some_and(|k| !k.is_empty() && !k.contains(['?', '&', '#', '/']))
}

impl Context {
    /// Prepares sending a test picture of `kbps` to `server`; start it with
    /// [`Output::start`]. Refuses any `key` without the [`TEST_FLAG`], so
    /// that no test can ever be seen by viewers.
    pub fn create_upload_test(
        &self,
        server: &str,
        key: &str,
        kbps: u32,
    ) -> Result<UploadTest, Error> {
        if !is_test_key(key) {
            return Err(Error::NotATestKey);
        }
        let name = "Upload test";
        let picture = self.create_private_scene(name)?;
        let mut bars = Vec::new();
        let width = WIDTH / BARS.len() as u32;
        for (i, color) in BARS.iter().enumerate() {
            let settings = Data::new()
                .set_int("color", i64::from(*color))
                .set_int("width", i64::from(width))
                .set_int("height", i64::from(HEIGHT));
            let bar = self.create_private_source("color_source_v3", name, &settings)?;
            let item = picture.add(&bar)?;
            item.place(
                (i as u32 * width) as f32,
                0.0,
                crate::align::LEFT | crate::align::TOP,
            );
            bars.push(bar);
        }
        let source = picture.as_source().ok_or_else(|| Error::CreateFailed {
            kind: "scene",
            id: name.into(),
        })?;
        let view = SourceView::new(&source, name, Some((WIDTH, HEIGHT)))?;
        drop(source);

        // CBR pads the stream up to the bitrate, so even a still picture
        // fills the line. The fastest preset: only the size counts.
        let video = view.create_encoder(
            "obs_x264",
            name,
            &Data::new()
                .set_string("rate_control", "CBR")
                .set_int("bitrate", i64::from(kbps))
                .set_int("keyint_sec", 2)
                .set_int("bf", 0)
                .set_string("preset", "ultrafast"),
        )?;
        let silence = SilentAudio::new()?;
        // Made for the main audio, then moved to the silence before
        // anything can start it.
        let audio =
            self.create_audio_encoder("ffmpeg_aac", name, &Data::new().set_int("bitrate", 32), 0)?;
        // SAFETY: the encoder is live and idle; the pipeline outlives it.
        unsafe { sys::obs_encoder_set_audio(audio.as_ptr(), silence.raw.as_ptr()) };

        let service = self.create_service(
            "rtmp_custom",
            name,
            &Data::new()
                .set_string("server", server)
                .set_string("key", key),
        )?;
        // What the line can't take has to queue up rather than be dropped:
        // the bytes that got through are the result.
        let output = self.create_output(
            "rtmp_output",
            name,
            &Data::new()
                .set_int("drop_threshold_ms", 60_000)
                .set_int("pframe_drop_threshold_ms", 60_000),
        )?;
        output.set_video_encoder(&video);
        output.set_audio_encoder(&audio, 0);
        output.set_service(&service);
        output.set_reconnect(0, 0);
        output.set_delay(0, false);
        Ok(UploadTest {
            output,
            _service: service,
            _video: video,
            _audio: audio,
            _silence: silence,
            _view: view,
            _picture: picture,
            _bars: bars,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::is_test_key;

    #[test]
    fn only_a_flagged_key_is_a_test_key() {
        assert!(is_test_key("live_1_abc?bandwidthtest=true"));
        for key in [
            "",
            "live_1_abc",
            "?bandwidthtest=true",
            "live_1_abc?bandwidthtest=false",
            "live_1_abc?bandwidthtest=true&x=1",
            "live_1_abc&bandwidthtest=true",
            "live_1_abc#?bandwidthtest=true",
            "live_1_abc?a=b?bandwidthtest=true",
            "live_1_abc?bandwidthtest=true ",
            "live_1_abc?BandwidthTest=true",
        ] {
            assert!(!is_test_key(key), "{key}");
        }
    }
}
