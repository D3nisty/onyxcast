//! A source's own sound as something an encoder can take: for a file of a
//! clip that nobody else hears (`docs/concept.md` §5.42).
//!
//! libobs' encoders otherwise get one of the six tracks of the main mix, and
//! those belong to the stream and the recordings. So this opens a second
//! `audio_t` beside the main one, and its samples come from the source's
//! capture callback.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard, PoisonError};

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::{Context, Data, Encoder, Error, Source, clock_ns};

/// So much later the encoder gets the sound, with its time from then: a
/// busy player may hand it out late.
const LATER_NS: u64 = 300_000_000;
/// Pieces whose times are off by less belong to each other, as libobs has it.
const JOINED_NS: u64 = 70_000_000;
/// So much is kept.
const KEPT_SECS: usize = 5;
/// The frames of one step of an `audio_t`.
const STEP: usize = sys::AUDIO_OUTPUT_FRAMES as usize;

/// Samples by the time they are to be heard.
#[derive(Debug)]
struct Timeline {
    rate: u32,
    /// Sample 0 is at this time.
    origin: u64,
    planes: Vec<VecDeque<f32>>,
    /// The number of the first sample kept.
    first: i64,
    /// The time the source should give the next piece.
    next: Option<u64>,
}

impl Timeline {
    fn new(rate: u32, channels: usize, origin: u64) -> Self {
        Self {
            rate: rate.max(1),
            origin,
            planes: vec![VecDeque::new(); channels],
            first: 0,
            next: None,
        }
    }

    fn len(&self) -> usize {
        self.planes.first().map_or(0, VecDeque::len)
    }

    fn number_at(&self, ns: u64) -> i64 {
        let since = i128::from(ns) - i128::from(self.origin);
        // To the nearest: a time is cut to whole nanoseconds.
        (since * i128::from(self.rate) + 500_000_000).div_euclid(1_000_000_000) as i64
    }

    /// Adds a piece the source gave the time `stamp`, on a clock of its own.
    /// The first one, and one after a jump, belongs to `now`; the others
    /// follow each other.
    fn push(&mut self, stamp: u64, now: u64, frames: usize, sample: impl Fn(usize, usize) -> f32) {
        let follows = self.next.is_some_and(|n| n.abs_diff(stamp) < JOINED_NS);
        if !follows {
            let at = self.number_at(now);
            let end = self.first + self.len() as i64;
            let kept = (self.rate as usize * KEPT_SECS) as i64;
            if self.len() == 0 || at <= self.first || at - end > kept {
                self.planes.iter_mut().for_each(VecDeque::clear);
                self.first = at;
            } else {
                let length = (at - self.first) as usize;
                for plane in &mut self.planes {
                    plane.resize(length, 0.0);
                }
            }
        }
        let long = frames as u64 * 1_000_000_000 / u64::from(self.rate);
        // Counted from its own time, or small gaps would add up.
        self.next = Some(stamp + long);
        for (channel, plane) in self.planes.iter_mut().enumerate() {
            plane.extend((0..frames).map(|i| {
                let value = sample(channel, i);
                if value.is_finite() { value } else { 0.0 }
            }));
        }
        let over = (self.len()).saturating_sub(self.rate as usize * KEPT_SECS);
        self.forget(over);
    }

    fn forget(&mut self, count: usize) {
        for plane in &mut self.planes {
            plane.drain(..count.min(plane.len()));
        }
        self.first += count as i64;
    }

    /// Writes the samples from `at` on; what isn't there is silence. What
    /// lies before them is forgotten.
    fn read(&mut self, at: u64, frames: usize, mut out: impl FnMut(usize, usize, f32)) {
        let from = self.number_at(at);
        for (channel, plane) in self.planes.iter().enumerate() {
            for i in 0..frames {
                let place = usize::try_from(from + i as i64 - self.first).ok();
                let value = place.and_then(|p| plane.get(p)).copied();
                out(channel, i, value.unwrap_or(0.0));
            }
        }
        if let Ok(over) = usize::try_from(from - self.first) {
            self.forget(over.min(self.len()));
        }
    }
}

/// What both callbacks share.
struct Shared(Mutex<Timeline>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Timeline> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The sound of one source, for encoders ([`ClipSound::create_encoder`]),
/// which have to go before it. It is what the source plays, before its
/// volume.
pub struct ClipSound {
    audio: NonNull<sys::audio_t>,
    source: Source,
    shared: *mut Shared,
    generation: u64,
}

impl Context {
    /// Begins to listen to `source`.
    pub fn listen_to_clip(&self, source: &Source) -> Result<ClipSound, Error> {
        let failed = || Error::CreateFailed {
            kind: "sound",
            id: "clip".into(),
        };
        let source = source.new_ref().ok_or_else(failed)?;
        // SAFETY: libobs is running while `self` lives, with the audio it
        // was started with; its info is only read here.
        let (rate, speakers, channels) = unsafe {
            let main = sys::obs_get_audio();
            let info = sys::audio_output_get_info(main)
                .as_ref()
                .ok_or_else(failed)?;
            (
                info.samples_per_sec,
                info.speakers,
                sys::audio_output_get_channels(main),
            )
        };
        let timeline = Timeline::new(rate, channels, clock_ns());
        let shared = Box::into_raw(Box::new(Shared(Mutex::new(timeline))));
        let mut info = sys::audio_output_info {
            name: c"Onyxcast clip".as_ptr(),
            samples_per_sec: rate,
            format: sys::AUDIO_FORMAT_FLOAT_PLANAR,
            speakers,
            input_callback: Some(hand_out),
            input_param: shared.cast(),
        };
        let mut audio = std::ptr::null_mut();
        // SAFETY: info is complete and copied; its name is static, and
        // `shared` lives until the audio is closed.
        let code = unsafe { sys::audio_output_open(&mut audio, &mut info) };
        let Some(audio) = NonNull::new(audio).filter(|_| code == 0) else {
            // SAFETY: nothing else has it: no thread was started.
            drop(unsafe { Box::from_raw(shared) });
            return Err(failed());
        };
        // SAFETY: the source is live, held by our reference until Drop has
        // removed the callback; `shared` lives until after that.
        unsafe {
            sys::obs_source_add_audio_capture_callback(
                source.as_ptr(),
                Some(on_audio),
                shared.cast(),
            );
        }
        Ok(ClipSound {
            audio,
            source,
            shared,
            generation: current_generation(),
        })
    }
}

impl ClipSound {
    /// An AAC encoder fed by it. Drop it first.
    pub fn create_encoder(&self, ctx: &Context, name: &str, kbps: i64) -> Result<Encoder, Error> {
        let settings = Data::new().set_int("bitrate", kbps);
        let encoder = ctx.create_audio_encoder("ffmpeg_aac", name, &settings, 0)?;
        // SAFETY: both are live, and the encoder isn't running yet.
        unsafe { sys::obs_encoder_set_audio(encoder.as_ptr(), self.audio.as_ptr()) };
        Ok(encoder)
    }
}

impl Drop for ClipSound {
    fn drop(&mut self) {
        let mut gone = false;
        release_if_alive(self.generation, "ClipSound", || {
            // SAFETY: the source is live. Removing takes the lock libobs
            // holds while it calls back, and closing waits for the audio's
            // thread, so neither callback runs any more afterwards.
            unsafe {
                sys::obs_source_remove_audio_capture_callback(
                    self.source.as_ptr(),
                    Some(on_audio),
                    self.shared.cast(),
                );
                sys::audio_output_close(self.audio.as_ptr());
            }
            gone = true;
        });
        if gone {
            // SAFETY: from Box::into_raw, and both users of it are gone.
            drop(unsafe { Box::from_raw(self.shared) });
        }
    }
}

/// The source plays.
unsafe extern "C" fn on_audio(
    param: *mut c_void,
    _source: *mut sys::obs_source_t,
    audio: *const sys::audio_data,
    muted: bool,
) {
    // SAFETY: param is ours; the packet is live for the call.
    let (shared, packet) = unsafe { (&*param.cast::<Shared>(), &*audio) };
    let frames = packet.frames as usize;
    // Silence where a plane is missing.
    let plane = |channel: usize| -> &[f32] {
        match packet.data.get(channel) {
            Some(data) if !data.is_null() && !muted => {
                // SAFETY: libobs' audio is planar float; each plane of the
                // packet holds `frames` samples for the call.
                unsafe { std::slice::from_raw_parts(data.cast::<f32>(), frames) }
            }
            _ => &[],
        }
    };
    let planes: [&[f32]; sys::MAX_AUDIO_CHANNELS as usize] = std::array::from_fn(plane);
    shared
        .lock()
        .push(packet.timestamp, clock_ns(), frames, |channel, i| {
            (planes.get(channel).and_then(|p| p.get(i))).map_or(0.0, |s| *s)
        });
}

/// The `audio_t` wants its next step.
unsafe extern "C" fn hand_out(
    param: *mut c_void,
    start: u64,
    _end: u64,
    stamp: *mut u64,
    _tracks: u32,
    mixes: *mut sys::audio_output_data,
) -> bool {
    // SAFETY: param is ours; the first mix has a buffer of a step for each
    // of the audio's channels, and as many has the timeline.
    unsafe {
        let shared = &*param.cast::<Shared>();
        let at = start.saturating_sub(LATER_NS);
        *stamp = at;
        let planes = (*mixes).data;
        shared.lock().read(at, STEP, |channel, i, value| {
            if let Some(plane) = planes.get(channel).filter(|p| !p.is_null()) {
                plane.add(i).write(value);
            }
        });
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    fn read(line: &mut Timeline, at_ms: u64, frames: usize) -> Vec<f32> {
        let mut out = vec![9.0; frames];
        line.read(at_ms * MS, frames, |channel, i, value| {
            if channel == 0 {
                out[i] = value;
            }
        });
        out
    }

    #[test]
    fn pieces_follow_each_other_whenever_they_come() {
        // One sample each millisecond; the source has a clock of its own.
        let mut line = Timeline::new(1000, 2, 1000 * MS);
        line.push(5 * MS, 1010 * MS, 3, |_, i| i as f32 + 1.0);
        line.push(8 * MS, 1021 * MS, 3, |_, i| i as f32 + 4.0);
        assert_eq!(
            read(&mut line, 1008, 10),
            [0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 0.0, 0.0]
        );
        // What was read is gone, and what comes late has its place.
        line.push(11 * MS, 1030 * MS, 1, |_, _| 7.0);
        assert_eq!(read(&mut line, 1015, 3), [6.0, 7.0, 0.0]);
    }

    #[test]
    fn a_jump_begins_where_it_is_heard() {
        let mut line = Timeline::new(1000, 1, 0);
        line.push(0, 100 * MS, 50, |_, _| 1.0);
        // Forward in the file, while the old piece wasn't through yet.
        line.push(9000 * MS, 120 * MS, 10, |_, _| 2.0);
        let heard = read(&mut line, 100, 40);
        assert_eq!(heard[..20], [1.0; 20]);
        assert_eq!(heard[20..30], [2.0; 10]);
        assert_eq!(heard[30..], [0.0; 10]);
        // After a pause.
        line.push(20_000 * MS, 1000 * MS, 5, |_, _| 3.0);
        assert_eq!(read(&mut line, 999, 3), [0.0, 3.0, 3.0]);
    }

    #[test]
    fn nobody_listening_costs_no_memory() {
        let mut line = Timeline::new(1000, 1, 0);
        for i in 0..100 {
            line.push(i * 100 * MS, i * 100 * MS, 100, |_, _| i as f32);
        }
        assert_eq!(line.len(), 1000 * KEPT_SECS);
        assert_eq!(read(&mut line, 9_950, 1), [99.0]);
        line.push(10_000 * MS, 10_000 * MS, 1, |_, _| f32::NAN);
        assert_eq!(read(&mut line, 10_000, 1), [0.0]);
    }
}
