//! Several qualities of one picture in one stream (`docs/concept.md`
//! §5.29): encoders that scale the picture themselves and start together, so
//! that their keyframes are at the same frames.

use std::ffi::CStr;
use std::ptr::NonNull;

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::data::cstring;
use crate::{Context, Data, Encoder, Error, Output};

/// Encoders that start and stop together. libobs only lets the first frame
/// through once all of them run, and gives them the same timestamps, so an
/// encoder in a group can't serve an output that lacks the others.
pub struct EncoderGroup {
    raw: NonNull<sys::obs_encoder_group_t>,
    generation: u64,
}

impl Drop for EncoderGroup {
    fn drop(&mut self) {
        let raw = self.raw.as_ptr();
        // SAFETY: ours to destroy, once. With encoders still running libobs
        // puts it off until the last one stopped.
        release_if_alive(self.generation, "EncoderGroup", || unsafe {
            sys::obs_encoder_group_destroy(raw);
        });
    }
}

/// How an encoder wants the picture. The names are libobs' own
/// (`OBS_SCALE_BICUBIC`, `VIDEO_CS_709`, …), as Twitch sends them; `None`
/// takes bicubic scaling, NV12, Rec. 709 and the partial range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackPicture {
    pub width: u32,
    pub height: u32,
    /// Encodes every n-th frame; 0 and 1 mean all of them.
    pub every: u32,
    pub scaling: Option<String>,
    pub format: Option<String>,
    pub colors: Option<String>,
    pub range: Option<String>,
}

type Parsed = (
    sys::obs_scale_type,
    sys::video_format,
    sys::video_colorspace,
    sys::video_range_type,
);

impl TrackPicture {
    /// The names as libobs' numbers; `None` for one that isn't offered. 8
    /// bits in standard range is all H.264 streams have.
    fn parsed(&self) -> Option<Parsed> {
        let scaling = match self.scaling.as_deref() {
            None | Some("OBS_SCALE_DISABLE" | "OBS_SCALE_BICUBIC") => sys::OBS_SCALE_BICUBIC,
            Some("OBS_SCALE_POINT") => sys::OBS_SCALE_POINT,
            Some("OBS_SCALE_BILINEAR") => sys::OBS_SCALE_BILINEAR,
            Some("OBS_SCALE_LANCZOS") => sys::OBS_SCALE_LANCZOS,
            Some("OBS_SCALE_AREA") => sys::OBS_SCALE_AREA,
            Some(_) => return None,
        };
        let format = match self.format.as_deref() {
            None | Some("VIDEO_FORMAT_NONE" | "VIDEO_FORMAT_NV12") => sys::VIDEO_FORMAT_NV12,
            Some(_) => return None,
        };
        let colors = match self.colors.as_deref() {
            None | Some("VIDEO_CS_DEFAULT" | "VIDEO_CS_709") => sys::VIDEO_CS_709,
            Some("VIDEO_CS_601") => sys::VIDEO_CS_601,
            Some("VIDEO_CS_SRGB") => sys::VIDEO_CS_SRGB,
            Some(_) => return None,
        };
        let range = match self.range.as_deref() {
            None | Some("VIDEO_RANGE_DEFAULT" | "VIDEO_RANGE_PARTIAL") => sys::VIDEO_RANGE_PARTIAL,
            Some("VIDEO_RANGE_FULL") => sys::VIDEO_RANGE_FULL,
            Some(_) => return None,
        };
        Some((scaling, format, colors, range))
    }
}

impl Context {
    pub fn create_encoder_group(&self) -> Option<EncoderGroup> {
        // SAFETY: libobs is running while `self` lives.
        let raw = NonNull::new(unsafe { sys::obs_encoder_group_create() })?;
        Some(EncoderGroup {
            raw,
            generation: current_generation(),
        })
    }

    /// Creates a video encoder of the main picture that scales it to
    /// `picture`'s size on the graphics card and belongs to `group`.
    pub fn create_track_encoder(
        &self,
        id: &str,
        name: &str,
        settings: &Data,
        group: &EncoderGroup,
        picture: &TrackPicture,
    ) -> Result<Encoder, Error> {
        let failed = || Error::CreateFailed {
            kind: "video encoder",
            id: id.into(),
        };
        let (scaling, format, colors, range) = picture.parsed().ok_or_else(failed)?;
        let encoder = self.create_video_encoder(id, name, settings)?;
        let raw = encoder.as_ptr();
        // SAFETY: the encoder is live and doesn't run yet, the group is
        // live and libobs links the two.
        let ok = unsafe {
            sys::obs_encoder_set_scaled_size(raw, picture.width, picture.height);
            sys::obs_encoder_set_gpu_scale_type(raw, scaling);
            sys::obs_encoder_set_preferred_video_format(raw, format);
            sys::obs_encoder_set_preferred_color_space(raw, colors);
            sys::obs_encoder_set_preferred_range(raw, range);
            (picture.every < 2 || sys::obs_encoder_set_frame_rate_divisor(raw, picture.every))
                && sys::obs_encoder_set_group(raw, group.raw.as_ptr())
        };
        ok.then_some(encoder).ok_or_else(failed)
    }

    /// The codec an encoder type makes, e.g. `h264`; `None` if there is no
    /// such type here.
    pub fn encoder_codec(&self, id: &str) -> Option<String> {
        let id = cstring(id);
        // SAFETY: libobs is running; the string is static in the encoder's
        // plugin and copied at once.
        unsafe {
            let codec = sys::obs_get_encoder_codec(id.as_ptr());
            (!codec.is_null()).then(|| CStr::from_ptr(codec).to_string_lossy().into_owned())
        }
    }
}

impl Output {
    /// Attaches a video encoder as video track `track` (0-based), for
    /// outputs that carry several.
    pub fn set_video_track(&self, encoder: &Encoder, track: usize) {
        // SAFETY: both are live; the output takes its own reference.
        unsafe { sys::obs_output_set_video_encoder2(self.as_ptr(), encoder.as_ptr(), track) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_scaling_and_colours() {
        let picture = TrackPicture::default();
        let usual = (
            sys::OBS_SCALE_BICUBIC,
            sys::VIDEO_FORMAT_NV12,
            sys::VIDEO_CS_709,
            sys::VIDEO_RANGE_PARTIAL,
        );
        assert_eq!(picture.parsed(), Some(usual));
        let picture = TrackPicture {
            scaling: Some("OBS_SCALE_LANCZOS".into()),
            range: Some("VIDEO_RANGE_FULL".into()),
            ..TrackPicture::default()
        };
        assert_eq!(
            picture.parsed().map(|p| (p.0, p.3)),
            Some((sys::OBS_SCALE_LANCZOS, sys::VIDEO_RANGE_FULL))
        );
        let hdr = TrackPicture {
            colors: Some("VIDEO_CS_2100_PQ".into()),
            ..TrackPicture::default()
        };
        assert_eq!(hdr.parsed(), None);
    }
}
