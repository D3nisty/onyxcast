//! Recording one source on its own ("ISO" recording): each camera to its
//! own file next to the program recording, for editing later.
//!
//! A libobs view (`obs_view_t`) renders only that source, at its own size,
//! into a second video pipeline (`obs_view_add2`); a video encoder of its
//! own encodes it, and an `ffmpeg_muxer` writes it together with the
//! program recording's audio encoders (shared, so audio is encoded once).

use std::ptr::{self, NonNull};

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::{Context, Data, Encoder, Error, Output, Source};

/// A view that renders one source into its own video pipeline.
pub(crate) struct SourceView {
    raw: NonNull<sys::obs_view_t>,
    video: NonNull<sys::video_t>,
    size: (u32, u32),
    generation: u64,
}

impl Drop for SourceView {
    fn drop(&mut self) {
        let raw = self.raw.as_ptr();
        // SAFETY: we own the view; its encoder and output were dropped
        // before it (field order of SourceRecording). Removing the view's
        // video before destroying it is the order libobs expects.
        release_if_alive(self.generation, "SourceView", || unsafe {
            sys::obs_view_remove(raw);
            sys::obs_view_set_source(raw, 0, ptr::null_mut());
            sys::obs_view_destroy(raw);
        });
    }
}

impl SourceView {
    /// Renders `source` at `size` (its own size if `None`, or the canvas
    /// size while it has none yet), at the main video's frame rate.
    pub(crate) fn new(
        source: &Source,
        name: &str,
        size: Option<(u32, u32)>,
    ) -> Result<Self, Error> {
        // SAFETY: a plain C struct of numbers and a pointer, for which all
        // zeroes is a valid value.
        let mut ovi: sys::obs_video_info = unsafe { std::mem::zeroed() };
        // SAFETY: libobs is running while `source` can be used; ovi is a
        // valid out-parameter.
        let got = unsafe { sys::obs_get_video_info(&mut ovi) };
        if !got {
            return Err(Error::CreateFailed {
                kind: "view",
                id: name.into(),
            });
        }
        let (width, height) = match size.unwrap_or_else(|| source.size()) {
            (0, _) | (_, 0) => (ovi.base_width, ovi.base_height),
            size => size,
        };
        let size = (even(width), even(height));
        ovi.base_width = size.0;
        ovi.base_height = size.1;
        ovi.output_width = size.0;
        ovi.output_height = size.1;

        // SAFETY: libobs is running; the view takes its own reference to
        // the source (obs_view_set_source), and obs_view_add2 copies ovi.
        unsafe {
            let raw = sys::obs_view_create();
            let Some(raw) = NonNull::new(raw) else {
                return Err(Error::CreateFailed {
                    kind: "view",
                    id: name.into(),
                });
            };
            sys::obs_view_set_source(raw.as_ptr(), 0, source.as_ptr());
            let video = sys::obs_view_add2(raw.as_ptr(), &mut ovi);
            let Some(video) = NonNull::new(video) else {
                sys::obs_view_set_source(raw.as_ptr(), 0, ptr::null_mut());
                sys::obs_view_destroy(raw.as_ptr());
                return Err(Error::CreateFailed {
                    kind: "view video",
                    id: name.into(),
                });
            };
            Ok(Self {
                raw,
                video,
                size,
                generation: current_generation(),
            })
        }
    }

    /// A video encoder fed by this view. It must be dropped before it.
    pub(crate) fn create_encoder(
        &self,
        encoder_id: &str,
        name: &str,
        settings: &Data,
    ) -> Result<Encoder, Error> {
        let (cid, cname) = (
            crate::data::cstring(encoder_id),
            crate::data::cstring(&format!("{name} Video")),
        );
        // SAFETY: libobs is running; the encoder is attached to the view's
        // video, which outlives it.
        let raw = unsafe {
            let raw = sys::obs_video_encoder_create(
                cid.as_ptr(),
                cname.as_ptr(),
                settings.as_ptr(),
                ptr::null_mut(),
            );
            if !raw.is_null() {
                sys::obs_encoder_set_video(raw, self.video.as_ptr());
            }
            raw
        };
        Encoder::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "video encoder",
            id: encoder_id.into(),
        })
    }
}

/// Rounds a size to what the video pipeline accepts: even, at least 2.
fn even(value: u32) -> u32 {
    (value.max(2) + 1) & !1
}

/// One source being recorded to its own file. Dropping it releases the
/// output, then its encoder, then the view, in that order.
pub struct SourceRecording {
    // Field order is drop order: the output and the encoder use the view's
    // video pipeline.
    output: Output,
    _video: Encoder,
    view: SourceView,
}

impl SourceRecording {
    /// The output writing the file (start, stop, pause, errors).
    pub fn output(&self) -> &Output {
        &self.output
    }

    pub fn output_mut(&mut self) -> &mut Output {
        &mut self.output
    }

    /// The size it records at.
    pub fn size(&self) -> (u32, u32) {
        self.view.size
    }
}

impl Context {
    /// Prepares recording `source` on its own: a view at the source's size
    /// (the canvas size while it has none yet), a video encoder
    /// `encoder_id` with `encoder_settings`, and an output of type
    /// `output_id` with `output_settings` that also takes the `audio`
    /// encoders (one per track, shared with another output). Start it with
    /// [`Output::start`] on [`SourceRecording::output`].
    #[allow(clippy::too_many_arguments)]
    pub fn create_source_recording(
        &self,
        source: &Source,
        name: &str,
        encoder_id: &str,
        encoder_settings: &Data,
        output_id: &str,
        output_settings: &Data,
        audio: &[Encoder],
    ) -> Result<SourceRecording, Error> {
        let view = SourceView::new(source, name, None)?;
        let video = view.create_encoder(encoder_id, name, encoder_settings)?;
        let output = self.create_output(output_id, name, output_settings)?;
        output.set_video_encoder(&video);
        for (track, encoder) in audio.iter().enumerate() {
            output.set_audio_encoder(encoder, track);
        }
        Ok(SourceRecording {
            output,
            _video: video,
            view,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::even;

    #[test]
    fn sizes_are_even() {
        assert_eq!(even(1920), 1920);
        assert_eq!(even(1081), 1082);
        assert_eq!(even(0), 2);
        assert_eq!(even(1), 2);
    }
}
