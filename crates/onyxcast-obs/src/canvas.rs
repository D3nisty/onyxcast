//! A second canvas: another picture with a size of its own, rendered next
//! to the main one (`obs_canvas_t`, libobs 31.1 and later).
//!
//! Scenes made on a canvas have its size and its coordinates, which plain
//! private scenes and `obs_view_t` can't do: those always take the main
//! canvas's. What is on the canvas's channels is rendered every frame for
//! as long as the canvas exists, so only keep one that is needed.
//!
//! The canvas carries no sound of its own (it lacks libobs' `MIX_AUDIO`
//! and `ACTIVATE` flags): outputs that show it send the main mix. Were it
//! to activate its sources like the main one does, libobs would mix every
//! source on both canvases past the scene's crossfades. Two things follow:
//! sources that only this canvas shows aren't active (see
//! [`ActiveSource`]), and a transition on it never ends by itself, as it
//! waits for its sound to end (the caller sets it to its target).
//!
//! `obs_reset_video` must not run while one exists: libobs would give it
//! back a pipeline with the old frame rate.

use std::ptr::{self, NonNull};

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::data::cstring;
use crate::{AsSource, Context, Data, Encoder, Error, Scene, Source};

/// A canvas next to the main one. Several handles can share it
/// ([`Canvas::new_ref`]); it goes with the last. Drop its scenes and its
/// encoders first.
pub struct Canvas {
    raw: NonNull<sys::obs_canvas_t>,
    generation: u64,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        let raw = self.raw.as_ptr();
        // SAFETY: we own one reference, released only while the core that
        // made it runs.
        release_if_alive(self.generation, "Canvas", || unsafe {
            sys::obs_canvas_release(raw);
        });
    }
}

/// `size` as a canvas has it: libobs wants a width it can divide by 4 and
/// an even height for the encoders' colour format.
pub fn canvas_size((width, height): (u32, u32)) -> (u32, u32) {
    ((width.max(4) + 3) & !3, (height.max(2) + 1) & !1)
}

impl Canvas {
    pub(crate) fn as_ptr(&self) -> *mut sys::obs_canvas_t {
        self.raw.as_ptr()
    }

    /// Another handle to the same canvas.
    pub fn new_ref(&self) -> Option<Canvas> {
        // SAFETY: the canvas is live; the result is a new reference or null.
        let raw = unsafe { sys::obs_canvas_get_ref(self.as_ptr()) };
        NonNull::new(raw).map(|raw| Canvas {
            raw,
            generation: self.generation,
        })
    }

    /// A new, empty scene on this canvas. Its name only has to be unique
    /// here; [`Context::source_exists`] and saving don't see it.
    pub fn create_scene(&self, name: &str) -> Result<Scene, Error> {
        let cname = cstring(name);
        // SAFETY: the canvas is live and the name valid for the call; the
        // scene comes with one reference, which the handle owns.
        let raw = unsafe { sys::obs_canvas_scene_create(self.as_ptr(), cname.as_ptr()) };
        Scene::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "scene",
            id: name.into(),
        })
    }

    /// Puts a source, scene or transition on a channel (0 is the lowest);
    /// `None` clears it.
    pub fn set_channel(&self, channel: u32, source: Option<&dyn AsSource>) {
        let raw = source.map_or(ptr::null_mut(), |s| s.source_ptr());
        // SAFETY: the canvas is live, raw null or a live source of which
        // libobs takes its own reference.
        unsafe { sys::obs_canvas_set_channel(self.as_ptr(), channel, raw) };
    }
}

impl Context {
    /// Creates a canvas of `size` (see [`canvas_size`]) with the main
    /// one's frame rate and colours.
    pub fn create_canvas(&self, name: &str, size: (u32, u32)) -> Result<Canvas, Error> {
        self.new_canvas(name, Some(canvas_size(size)))
    }

    /// Creates a canvas just like the main one: its size, the size its
    /// output is scaled to, frame rate and colours.
    pub fn create_main_like_canvas(&self, name: &str) -> Result<Canvas, Error> {
        self.new_canvas(name, None)
    }

    fn new_canvas(&self, name: &str, size: Option<(u32, u32)>) -> Result<Canvas, Error> {
        let failed = || Error::CreateFailed {
            kind: "canvas",
            id: name.into(),
        };
        let cname = cstring(name);
        // SAFETY: a plain C struct of numbers and a pointer, for which all
        // zeroes is a valid value.
        let mut ovi: sys::obs_video_info = unsafe { std::mem::zeroed() };
        // SAFETY: libobs is running while `self` lives; ovi is a valid
        // out-parameter, and obs_canvas_create copies it.
        let raw = unsafe {
            if !sys::obs_get_video_info(&mut ovi) {
                return Err(failed());
            }
            if let Some((width, height)) = size {
                ovi.base_width = width;
                ovi.base_height = height;
                ovi.output_width = width;
                ovi.output_height = height;
            }
            sys::obs_canvas_create(cname.as_ptr(), &mut ovi, sys::EPHEMERAL as u32)
        };
        let canvas = Canvas {
            raw: NonNull::new(raw).ok_or_else(failed)?,
            generation: current_generation(),
        };
        // libobs makes a canvas without a picture when that fails.
        // SAFETY: the canvas is live.
        if unsafe { sys::obs_canvas_get_video(canvas.as_ptr()) }.is_null() {
            return Err(failed());
        }
        Ok(canvas)
    }

    /// Creates a video encoder fed by `canvas` instead of the main picture.
    /// Drop it before the canvas.
    pub fn create_canvas_encoder(
        &self,
        canvas: &Canvas,
        id: &str,
        name: &str,
        settings: &Data,
    ) -> Result<Encoder, Error> {
        let encoder = self.create_video_encoder(id, name, settings)?;
        // SAFETY: both are live, and the encoder isn't running yet.
        unsafe {
            sys::obs_encoder_set_video(
                encoder.as_ptr(),
                sys::obs_canvas_get_video(canvas.as_ptr()),
            );
        }
        Ok(encoder)
    }
}

/// Keeps a source active although nothing but a [`Canvas`] shows it: media
/// only plays while it is active. Its sound still goes nowhere unless the
/// main picture shows it too.
pub struct ActiveSource {
    source: Source,
    generation: u64,
}

impl ActiveSource {
    pub fn new(source: &Source) -> Option<Self> {
        let source = source.new_ref()?;
        // SAFETY: the source is live, and Drop undoes this.
        unsafe { sys::obs_source_inc_active(source.as_ptr()) };
        Some(Self {
            source,
            generation: current_generation(),
        })
    }
}

impl Drop for ActiveSource {
    fn drop(&mut self) {
        let raw = self.source.as_ptr();
        // SAFETY: the source is live (we hold a reference) and was
        // activated in new.
        release_if_alive(self.generation, "ActiveSource", || unsafe {
            sys::obs_source_dec_active(raw);
        });
    }
}

/// Whether a source belongs to the main canvas, or to none (everything but
/// scenes and groups).
///
/// # Safety
/// `source` must be live.
pub(crate) unsafe fn on_main_canvas(source: *mut sys::obs_source_t) -> bool {
    // SAFETY: per the contract; the canvas comes with a new reference,
    // released here.
    unsafe {
        let canvas = sys::obs_source_get_canvas(source);
        if canvas.is_null() {
            return true;
        }
        let main = sys::obs_canvas_get_flags(canvas) & sys::MAIN as u32 != 0;
        sys::obs_canvas_release(canvas);
        main
    }
}

#[cfg(test)]
mod tests {
    use super::canvas_size;

    #[test]
    fn sizes_suit_the_encoders() {
        assert_eq!(canvas_size((1080, 1920)), (1080, 1920));
        assert_eq!(canvas_size((1082, 1919)), (1084, 1920));
        assert_eq!(canvas_size((0, 0)), (4, 2));
    }
}
