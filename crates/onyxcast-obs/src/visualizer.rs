//! The audio visualizer (`docs/concept.md` §5.58): bars, a curve, a wave or
//! a ring that move with the sound. A source of [`crate::FrameSourceType`]
//! with `gpu` says once how it looks ([`crate::FrameSink::visualize`]);
//! from then on each video frame hears the latest sound and the graphics
//! card paints it. Nothing happens while nobody sees it.

use std::ffi::CStr;
use std::sync::{Mutex, PoisonError};

use onyxcast_obs_sys as sys;

use crate::hearing::{Ear, KEPT, Sound};
use crate::shared_effect::{SharedEffect, argb, param};
use crate::spectrum::{Spectrum, mirrored};

/// The most heights there are: one each for as many bars, or points.
const MOST: usize = 256;
/// Of a curve, which is drawn softly through them, and of a wave.
const CURVE_POINTS: usize = 40;
const WAVE_POINTS: usize = MOST;
/// So often it looks whether its source is there, or another one, in
/// video frames.
const LOOK_EVERY: u32 = 30;

/// How it looks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Shape {
    /// Bars from the ground up.
    #[default]
    Bars,
    /// Bars up and down from the middle.
    Middle,
    /// Bars of blocks, as on an old stereo.
    Blocks,
    /// A mountain.
    Curve,
    /// The wave itself.
    Wave,
    /// Bars around a hole.
    Ring,
}

impl Shape {
    pub const ALL: [Self; 6] = [
        Self::Bars,
        Self::Middle,
        Self::Blocks,
        Self::Curve,
        Self::Wave,
        Self::Ring,
    ];

    /// Its technique in `visualizer.effect`.
    fn technique(self) -> &'static CStr {
        match self {
            Self::Bars => c"Bars",
            Self::Middle => c"Middle",
            Self::Blocks => c"Blocks",
            Self::Curve => c"Curve",
            Self::Wave => c"Wave",
            Self::Ring => c"Ring",
        }
    }
}

/// What it shows; colours are 0xAABBGGRR, like OBS.
#[derive(Debug, Clone, PartialEq)]
pub struct Visualizer {
    pub shape: Shape,
    pub sound: Sound,
    pub width: u32,
    pub height: u32,
    pub bars: u32,
    /// How much of its place a bar leaves free, 0 to 1.
    pub gap: f32,
    pub rounded: bool,
    /// The bass is in the middle, the treble at both ends. A ring always
    /// has it so.
    pub mirrored: bool,
    pub first: u32,
    pub second: u32,
    /// In pixels.
    pub line: f32,
    pub glow: f32,
    /// The size of a ring's hole, 0 to 1.
    pub hole: f32,
    /// How high it gets; 1 is all of the room for the loudest pitch.
    pub strength: f32,
    /// How long it takes to come down, in seconds.
    pub fall: f32,
}

impl Visualizer {
    fn count(&self) -> usize {
        match self.shape {
            Shape::Curve => CURVE_POINTS,
            Shape::Wave => WAVE_POINTS,
            _ => (self.bars as usize).clamp(2, MOST),
        }
    }

    /// The heights for the picture, after `dt` seconds.
    fn heights(&self, spectrum: &mut Spectrum, samples: &[f32], rate: u32, dt: f32) -> Vec<f32> {
        let count = self.count();
        let strong = |height: &f32| (height * self.strength).clamp(-1.0, 1.0);
        if self.shape == Shape::Wave {
            let wave = spectrum.wave(samples, count, dt);
            return wave.iter().map(strong).collect();
        }
        let twice = self.mirrored || self.shape == Shape::Ring;
        let pitches = if twice { count.div_ceil(2) } else { count };
        let pitches = spectrum.pitches(samples, rate, pitches, self.fall, dt);
        if twice {
            mirrored(pitches, count).map(|h| strong(&h)).collect()
        } else {
            pitches.iter().map(strong).collect()
        }
    }
}

/// What one source has while it is seen.
#[derive(Default)]
pub(crate) struct Stage(Mutex<Option<Act>>);

struct Act {
    ear: Option<Ear>,
    sound: Sound,
    /// Video frames until it looks for its source again.
    look_in: u32,
    spectrum: Spectrum,
    samples: Vec<f32>,
    /// When the last video frame was, in nanoseconds.
    frame: u64,
    texture: *mut sys::gs_texture_t,
    /// How many heights the texture has.
    count: usize,
}

// SAFETY: the texture pointer is only used inside the graphics context,
// which libobs lets one thread hold at a time; the Mutex orders access.
unsafe impl Send for Act {}

impl Stage {
    /// Nobody sees it any more: no listening, no memory.
    pub(crate) fn clear(&self) {
        let act = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(act) = act
            && !act.texture.is_null()
        {
            // SAFETY: the texture was made in the graphics context and
            // nobody has it any more; obs_enter_graphics takes the context.
            unsafe {
                sys::obs_enter_graphics();
                sys::gs_texture_destroy(act.texture);
                sys::obs_leave_graphics();
            }
        }
    }

    /// Draws it.
    ///
    /// # Safety
    /// In the graphics context, while a source is being rendered.
    pub(crate) unsafe fn draw(&self, look: &Visualizer) {
        let mut act = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let act = act.get_or_insert_with(|| Act {
            ear: None,
            sound: look.sound.clone(),
            look_in: 0,
            spectrum: Spectrum::new(),
            samples: Vec::with_capacity(KEPT),
            frame: 0,
            texture: std::ptr::null_mut(),
            count: 0,
        });
        // SAFETY: the caller's.
        unsafe {
            let now = sys::obs_get_video_frame_time();
            // Once a video frame, however many windows show it.
            if now != act.frame {
                let dt = now.saturating_sub(act.frame) as f32 / 1e9;
                act.frame = now;
                act.play(look, dt.min(0.1));
            }
            if !act.texture.is_null() {
                EFFECT.with(|raw, params| params.draw(raw, look, act));
            }
        }
    }
}

impl Act {
    /// Hears the latest sound and puts its heights into the texture.
    ///
    /// # Safety
    /// In the graphics context.
    unsafe fn play(&mut self, look: &Visualizer, dt: f32) {
        if self.sound != look.sound {
            self.sound = look.sound.clone();
            self.look_in = 0;
        }
        if self.look_in == 0 {
            self.look_in = LOOK_EVERY;
            // SAFETY: libobs is running: it draws.
            self.ear = unsafe { Ear::follow(self.ear.take(), &self.sound) };
        }
        self.look_in -= 1;
        match &self.ear {
            Some(ear) => ear.hear(&mut self.samples),
            None => {
                self.samples.clear();
                self.samples.resize(KEPT, 0.0);
            }
        }
        // SAFETY: libobs' audio output exists while it runs.
        let rate = unsafe { sys::audio_output_get_sample_rate(sys::obs_get_audio()) };
        let heights = look.heights(&mut self.spectrum, &self.samples, rate, dt);
        // One number for each: red, as a whole float.
        let pixels: Vec<f32> = heights.iter().flat_map(|h| [*h, 0.0, 0.0, 1.0]).collect();
        // SAFETY: the caller's; `pixels` holds `count` times four floats,
        // and libobs copies them.
        unsafe {
            let bytes = pixels.as_ptr().cast::<u8>();
            if self.texture.is_null() || self.count != heights.len() {
                if !self.texture.is_null() {
                    sys::gs_texture_destroy(self.texture);
                }
                self.count = heights.len();
                self.texture = sys::gs_texture_create(
                    self.count as u32,
                    1,
                    sys::GS_RGBA32F,
                    1,
                    &mut bytes.cast(),
                    sys::GS_DYNAMIC,
                );
            } else {
                sys::gs_texture_set_image(self.texture, bytes, self.count as u32 * 16, false);
            }
        }
    }
}

/// What the shader wants to know.
pub(crate) struct Params {
    size: *mut sys::gs_eparam_t,
    heights: *mut sys::gs_eparam_t,
    colors: [*mut sys::gs_eparam_t; 2],
    /// Count, gap, rounded, line, glow, hole.
    numbers: [*mut sys::gs_eparam_t; 6],
}

pub(crate) static EFFECT: SharedEffect<Params> = SharedEffect::new(
    c"onyxcast visualizer.effect",
    include_str!("visualizer.effect"),
    Params::new,
);

impl Params {
    /// # Safety
    /// In the graphics context; the effect is live.
    unsafe fn new(raw: *mut sys::gs_effect_t) -> Self {
        // SAFETY: the caller's.
        let param = |name| unsafe { param(raw, name) };
        Self {
            size: param(c"size"),
            heights: param(c"heights"),
            colors: [param(c"first"), param(c"second")],
            numbers: [
                param(c"count"),
                param(c"gap"),
                param(c"rounded"),
                param(c"line_width"),
                param(c"glow"),
                param(c"hole"),
            ],
        }
    }

    /// # Safety
    /// In the graphics context, while a source is being rendered.
    unsafe fn draw(&self, raw: *mut sys::gs_effect_t, look: &Visualizer, act: &Act) {
        let size = sys::vec2 {
            __bindgen_anon_1: sys::vec2__bindgen_ty_1 {
                ptr: [look.width as f32, look.height as f32],
            },
        };
        // Some of the room is left, however small the picture is.
        let glow = look.glow.min(look.width.min(look.height) as f32 / 4.0);
        let numbers = [
            act.count as f32,
            look.gap.clamp(0.0, 0.95),
            if look.rounded { 1.0 } else { 0.0 },
            look.line,
            glow,
            look.hole.clamp(0.0, 0.95),
        ];
        // SAFETY: in the graphics context; the parameters belong to the
        // effect and libobs copies the values. The loop ends after the
        // technique's passes.
        unsafe {
            sys::gs_effect_set_vec2(self.size, &size);
            sys::gs_effect_set_texture(self.heights, act.texture);
            for (param, color) in self.colors.iter().zip([look.first, look.second]) {
                sys::gs_effect_set_color(*param, argb(color));
            }
            for (param, value) in self.numbers.iter().zip(numbers) {
                sys::gs_effect_set_float(*param, value);
            }
            // The colours are as stored, not in linear light.
            let before = sys::gs_framebuffer_srgb_enabled();
            sys::gs_enable_framebuffer_srgb(false);
            while sys::gs_effect_loop(raw, look.shape.technique().as_ptr()) {
                sys::gs_draw_sprite(std::ptr::null_mut(), 0, look.width, look.height);
            }
            sys::gs_enable_framebuffer_srgb(before);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shape_has_a_technique() {
        let code = include_str!("visualizer.effect");
        for shape in Shape::ALL {
            let name = shape.technique().to_str().unwrap();
            assert!(code.contains(&format!("technique {name} ")), "{name}");
        }
    }

    #[test]
    fn heights_fit_the_shape() {
        let mut look = Visualizer {
            shape: Shape::Bars,
            sound: Sound::Stream,
            width: 640,
            height: 160,
            bars: 31,
            gap: 0.3,
            rounded: true,
            mirrored: false,
            first: 0xFFFF_FFFF,
            second: 0xFFFF_FFFF,
            line: 4.0,
            glow: 0.0,
            hole: 0.6,
            strength: 1.0,
            fall: 0.2,
        };
        let sound: Vec<f32> = (0..KEPT).map(|i| (i as f32 * 0.02).sin() * 0.3).collect();
        for shape in Shape::ALL {
            for mirrored in [false, true] {
                (look.shape, look.mirrored) = (shape, mirrored);
                let mut spectrum = Spectrum::new();
                let mut heights = Vec::new();
                for _ in 0..10 {
                    heights = look.heights(&mut spectrum, &sound, 48_000, 0.016);
                }
                assert_eq!(heights.len(), look.count(), "{shape:?}");
                let top = heights.iter().copied().fold(0.0, f32::max);
                assert!((0.9..=1.0).contains(&top), "{shape:?}: {top}");
                let same = heights.iter().eq(heights.iter().rev());
                let twice = mirrored || shape == Shape::Ring;
                assert_eq!(same, twice && shape != Shape::Wave, "{shape:?}");
            }
        }
        look.shape = Shape::Bars;
        look.strength = 0.5;
        let mut spectrum = Spectrum::new();
        let half = look.heights(&mut spectrum, &sound, 48_000, 10.0);
        assert!(half.iter().all(|h| *h <= 0.5));
    }
}
