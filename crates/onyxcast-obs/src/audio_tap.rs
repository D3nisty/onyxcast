//! Listens to one audio source: its sound after its filters, as the mix
//! gets it, handed to another thread in mono (the live captions'
//! recognition, `docs/concept.md` §5.33).

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use onyxcast_obs_sys as sys;

use crate::Source;
use crate::context::{current_generation, release_if_alive};

/// How much sound is worth waking the listener for, and how much is kept
/// for one that can't keep up.
const WAKE_MS: usize = 100;
const KEEP_MS: usize = 10_000;

/// Some mono sound.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundPiece {
    /// When it began, on libobs' clock ([`crate::clock_ns`]).
    pub at: u64,
    pub samples: Vec<f32>,
}

/// Sound on its way from libobs' audio thread to the one that listens.
#[derive(Debug, Default)]
pub struct SoundQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

#[derive(Debug, Default)]
struct QueueState {
    pieces: VecDeque<SoundPiece>,
    samples: usize,
    closed: bool,
}

impl SoundQueue {
    /// What has come in since the last call, waiting up to `timeout` for
    /// a tenth of a second of it. `None` once the queue is closed and
    /// empty.
    pub fn take(&self, rate: u32, timeout: Duration) -> Option<Vec<SoundPiece>> {
        let enough = samples(rate, WAKE_MS);
        let state = self.state.lock().ok()?;
        let (mut state, _) = (self.ready)
            .wait_timeout_while(state, timeout, |s| !s.closed && s.samples < enough)
            .ok()?;
        if state.closed && state.pieces.is_empty() {
            return None;
        }
        state.samples = 0;
        Some(state.pieces.drain(..).collect())
    }

    /// Ends the listening thread's wait for good.
    pub fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
        }
        self.ready.notify_all();
    }

    /// Adds a piece; the oldest ones go when nobody takes them.
    pub fn push(&self, rate: u32, piece: SoundPiece) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.closed {
            return;
        }
        state.samples += piece.samples.len();
        state.pieces.push_back(piece);
        while state.samples > samples(rate, KEEP_MS)
            && let Some(old) = state.pieces.pop_front()
        {
            state.samples -= old.samples.len();
        }
        if state.samples >= samples(rate, WAKE_MS) {
            self.ready.notify_one();
        }
    }
}

fn samples(rate: u32, ms: usize) -> usize {
    rate as usize * ms / 1000
}

/// Listens to a source while it lives.
pub struct AudioTap {
    source: Source,
    generation: u64,
    /// The reference handed to the callback; reclaimed in Drop.
    param: *const SoundQueue,
}

impl AudioTap {
    /// Puts what `source` plays into `queue`. A muted source, or one whose
    /// fader is all the way down, gives silence.
    pub fn new(source: &Source, queue: Arc<SoundQueue>) -> Option<Self> {
        let source = source.new_ref()?;
        let param = Arc::into_raw(queue);
        // SAFETY: the source is live, held by our reference until Drop has
        // removed the callback; param stays valid until then.
        unsafe {
            sys::obs_source_add_audio_capture_callback(
                source.as_ptr(),
                Some(on_audio),
                param.cast_mut().cast(),
            );
        }
        Some(Self {
            source,
            generation: current_generation(),
            param,
        })
    }

    /// Whether this listens to `source`.
    pub fn is_on(&self, source: &Source) -> bool {
        self.source.as_ptr() == source.as_ptr()
    }
}

impl Drop for AudioTap {
    fn drop(&mut self) {
        let mut removed = false;
        release_if_alive(self.generation, "AudioTap", || {
            // SAFETY: the source is live. Removing takes the lock libobs
            // holds while it calls back, so the callback isn't running and
            // never runs again.
            unsafe {
                sys::obs_source_remove_audio_capture_callback(
                    self.source.as_ptr(),
                    Some(on_audio),
                    self.param.cast_mut().cast(),
                );
            }
            removed = true;
        });
        if removed {
            // SAFETY: the callback's reference, from Arc::into_raw in new.
            drop(unsafe { Arc::from_raw(self.param) });
        }
    }
}

unsafe extern "C" fn on_audio(
    param: *mut c_void,
    source: *mut sys::obs_source_t,
    audio: *const sys::audio_data,
    muted: bool,
) {
    // SAFETY: param is the queue we registered; audio and source are live
    // for the call, and libobs' audio output exists while sources play.
    let (queue, packet, channels, rate, volume, offset) = unsafe {
        let output = sys::obs_get_audio();
        (
            &*param.cast::<SoundQueue>(),
            &*audio,
            sys::audio_output_get_channels(output),
            sys::audio_output_get_sample_rate(output),
            sys::obs_source_get_volume(source),
            sys::obs_source_get_sync_offset(source),
        )
    };
    let frames = packet.frames as usize;
    let mut planes: Vec<&[f32]> = Vec::with_capacity(channels);
    if !muted && volume > 0.0 {
        for &plane in packet.data.iter().take(channels) {
            if plane.is_null() {
                break;
            }
            // SAFETY: libobs' audio is planar float; each plane of the
            // packet holds `frames` samples for the call.
            planes.push(unsafe { std::slice::from_raw_parts(plane.cast::<f32>(), frames) });
        }
    }
    // Most sources stamp their sound with libobs' clock, but they don't
    // have to: libobs only corrects that for its own mix.
    let now = crate::clock_ns();
    let at = if packet.timestamp.abs_diff(now) < 2_000_000_000 {
        packet.timestamp
    } else {
        now.saturating_sub(packet.frames as u64 * 1_000_000_000 / u64::from(rate.max(1)))
    };
    // The mix gets it later by the sync offset, and so do the subtitles.
    let at = at.saturating_add_signed(offset);
    queue.push(
        rate,
        SoundPiece {
            at,
            samples: mix_down(&planes, frames),
        },
    );
}

/// The mean of all channels; silence without any.
fn mix_down(planes: &[&[f32]], frames: usize) -> Vec<f32> {
    let share = 1.0 / planes.len().max(1) as f32;
    let mut mono = vec![0.0; frames];
    for plane in planes {
        for (out, sample) in mono.iter_mut().zip(*plane) {
            *out += sample * share;
        }
    }
    mono
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(at: u64, samples: usize) -> SoundPiece {
        SoundPiece {
            at,
            samples: vec![0.5; samples],
        }
    }

    #[test]
    fn channels_become_one() {
        assert_eq!(
            mix_down(&[&[1.0, 0.0], &[0.0, -1.0]], 2),
            [0.5, -0.5].to_vec()
        );
        assert_eq!(mix_down(&[], 3), [0.0; 3].to_vec());
    }

    #[test]
    fn a_listener_that_is_late_loses_the_oldest() {
        let queue = SoundQueue::default();
        for at in 0..12 {
            queue.push(1000, piece(at, 1000));
        }
        let got = queue.take(1000, Duration::ZERO).unwrap();
        assert_eq!((got.len(), got[0].at), (10, 2));
        assert_eq!(queue.take(1000, Duration::ZERO), Some(Vec::new()));
        queue.close();
        queue.push(1000, piece(0, 1000));
        assert_eq!(queue.take(1000, Duration::from_secs(9)), None);
    }
}
