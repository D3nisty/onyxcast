//! What the visualizer hears (`docs/concept.md` §5.58): the latest moment
//! of the stream's sound, or of one source's.
//!
//! It never holds on to a source: one that is removed has to go at once, so
//! its name is free again. A callback of libobs' therefore gets no pointer
//! but a number, and finds nobody under it once the listener is gone.

use std::collections::BTreeMap;
use std::ffi::{CString, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use onyxcast_obs_sys as sys;

use crate::context::current_generation;

/// How much of the sound is kept, in samples.
pub(crate) const KEPT: usize = 4096;
/// Nothing for so long is silence: a file that ended sends no more.
const GONE_NS: u64 = 200_000_000;

/// The track of the mix that viewers hear.
static STREAM_TRACK: AtomicUsize = AtomicUsize::new(0);

/// Says which track (0 to 5) the stream sends, for [`Sound::Stream`].
pub fn set_stream_track(track: usize) {
    STREAM_TRACK.store(track.min(5), Ordering::Relaxed);
}

/// What to listen to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Sound {
    /// Everything viewers hear.
    #[default]
    Stream,
    /// What is on one of libobs' output channels: the mixer's own ones,
    /// whose sources change with their device.
    Output(u32),
    /// The source with this UUID.
    Source(CString),
}

/// Before the number of an output channel; a UUID has no colon.
const OUTPUT: &str = "output:";

impl Sound {
    /// As settings keep it; empty is the stream.
    pub fn from_setting(text: &str) -> Self {
        if text.is_empty() {
            return Self::Stream;
        }
        if let Some(channel) = text.strip_prefix(OUTPUT) {
            return channel.parse().map_or(Self::Stream, Self::Output);
        }
        CString::new(text).map_or(Self::Stream, Self::Source)
    }

    /// The source it is now, as a new reference; null without one.
    ///
    /// # Safety
    /// libobs is running.
    unsafe fn find(&self) -> *mut sys::obs_source_t {
        // SAFETY: the caller's; both give a new reference or null.
        let source = unsafe {
            match self {
                Self::Stream => return std::ptr::null_mut(),
                Self::Output(channel) => sys::obs_get_output_source(*channel),
                Self::Source(uuid) => sys::obs_get_source_by_uuid(uuid.as_ptr()),
            }
        };
        // SAFETY: the source is live, held by the new reference.
        unsafe {
            if !source.is_null() && sys::obs_source_removed(source) {
                sys::obs_source_release(source);
                return std::ptr::null_mut();
            }
        }
        source
    }
}

/// The sources with sound there are now: how [`Sound::from_setting`] takes
/// each, and its name. The mixer's own channels come first.
pub fn sounds() -> Vec<(String, String)> {
    if current_generation() == 0 {
        return Vec::new();
    }
    let mut found = Found::default();
    for channel in 1..=6 {
        // SAFETY: libobs is running; the new reference is let go again.
        unsafe {
            let source = sys::obs_get_output_source(channel);
            if !source.is_null() {
                let name = crate::objects::owned_str(sys::obs_source_get_name(source));
                found.list.push((format!("{OUTPUT}{channel}"), name));
                found.known.push(source);
                sys::obs_source_release(source);
            }
        }
    }
    // SAFETY: libobs is running; `found` outlives the call.
    unsafe { sys::obs_enum_sources(Some(each_source), (&raw mut found).cast()) };
    found.list
}

#[derive(Default)]
struct Found {
    list: Vec<(String, String)>,
    /// Only compared.
    known: Vec<*mut sys::obs_source_t>,
}

unsafe extern "C" fn each_source(param: *mut c_void, source: *mut sys::obs_source_t) -> bool {
    // SAFETY: param is `sounds`' list; the source is live for the call.
    unsafe {
        let found = &mut *param.cast::<Found>();
        let has_sound = sys::obs_source_get_output_flags(source) & sys::OBS_SOURCE_AUDIO != 0
            && sys::obs_source_audio_active(source);
        if has_sound && !found.known.contains(&source) {
            let text = |raw| crate::objects::owned_str(raw);
            let uuid = text(sys::obs_source_get_uuid(source));
            found
                .list
                .push((uuid, text(sys::obs_source_get_name(source))));
        }
    }
    true
}

/// The latest samples, in mono.
#[derive(Debug)]
struct Ring {
    samples: Vec<f32>,
    /// Where the next one goes.
    next: usize,
    /// When the last ones came, on libobs' clock.
    heard: u64,
}

impl Ring {
    fn new() -> Self {
        Self {
            samples: vec![0.0; KEPT],
            next: 0,
            heard: 0,
        }
    }

    fn push(&mut self, samples: impl Iterator<Item = f32>, now: u64) {
        for sample in samples {
            // One broken sample would spoil everything made of it.
            self.samples[self.next] = if sample.is_finite() { sample } else { 0.0 };
            self.next = (self.next + 1) % KEPT;
        }
        self.heard = now;
    }

    /// The samples from the oldest to the latest; silence once nothing
    /// comes any more.
    fn copy_to(&self, out: &mut Vec<f32>, now: u64) {
        out.clear();
        if now.saturating_sub(self.heard) > GONE_NS {
            out.resize(KEPT, 0.0);
            return;
        }
        out.extend_from_slice(&self.samples[self.next..]);
        out.extend_from_slice(&self.samples[..self.next]);
    }
}

type Listeners = BTreeMap<usize, Arc<Mutex<Ring>>>;
static LISTENERS: Mutex<Listeners> = Mutex::new(BTreeMap::new());
static NEXT: AtomicUsize = AtomicUsize::new(1);

fn listeners() -> std::sync::MutexGuard<'static, Listeners> {
    LISTENERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whom it listens to.
enum Target {
    Track(usize),
    /// Without keeping it alive.
    Source(*mut sys::obs_weak_source_t),
}

/// Listens while it lives.
///
/// Unlike other handles it does not ask whether libobs still runs: it
/// belongs to a source, which libobs itself takes down. It does so while
/// [`Context`](crate::Context) waits for that with the lock such a question
/// needs, so asking would hang the end of the app.
pub(crate) struct Ear {
    id: usize,
    ring: Arc<Mutex<Ring>>,
    target: Target,
}

// SAFETY: the weak reference may be used from any thread; libobs counts it
// atomically.
unsafe impl Send for Ear {}

impl Ear {
    fn new(target: Target) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let ring = Arc::new(Mutex::new(Ring::new()));
        listeners().insert(id, ring.clone());
        Self { id, ring, target }
    }

    /// The one that hears `sound`: `ear` itself if it still does. `None`
    /// while there is no such source.
    ///
    /// # Safety
    /// libobs is running, and is so until the ear is dropped.
    pub(crate) unsafe fn follow(ear: Option<Self>, sound: &Sound) -> Option<Self> {
        if *sound == Sound::Stream {
            let track = STREAM_TRACK.load(Ordering::Relaxed);
            if let Some(Self {
                target: Target::Track(now),
                ..
            }) = &ear
                && *now == track
            {
                return ear;
            }
            drop(ear);
            let ear = Self::new(Target::Track(track));
            // SAFETY: libobs is running; without a conversion the sound
            // comes as the mix has it. The parameter is only a number.
            unsafe {
                sys::obs_add_raw_audio_callback(track, std::ptr::null(), Some(on_mix), ear.param());
            }
            return Some(ear);
        }
        // SAFETY: libobs is running; the new reference to the source is let
        // go below, when nothing uses it any more.
        unsafe {
            let source = sound.find();
            if source.is_null() {
                return None;
            }
            let same = ear.as_ref().is_some_and(|ear| match ear.target {
                Target::Source(weak) => sys::obs_weak_source_references_source(weak, source),
                Target::Track(_) => false,
            });
            let ear = if same {
                ear
            } else {
                drop(ear);
                let ear = Self::new(Target::Source(sys::obs_source_get_weak_source(source)));
                sys::obs_source_add_audio_capture_callback(source, Some(on_source), ear.param());
                Some(ear)
            };
            sys::obs_source_release(source);
            ear
        }
    }

    fn param(&self) -> *mut c_void {
        std::ptr::without_provenance_mut(self.id)
    }

    /// The latest sound, always [`KEPT`] samples.
    pub(crate) fn hear(&self, out: &mut Vec<f32>) {
        let ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        ring.copy_to(out, crate::clock_ns());
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        listeners().remove(&self.id);
        // SAFETY: libobs is running, as `follow` was promised. The callback
        // is taken off where it was put; a source that is gone took it along.
        unsafe {
            match self.target {
                Target::Track(track) => {
                    sys::obs_remove_raw_audio_callback(track, Some(on_mix), self.param());
                }
                Target::Source(weak) => {
                    let source = sys::obs_weak_source_get_source(weak);
                    if !source.is_null() {
                        sys::obs_source_remove_audio_capture_callback(
                            source,
                            Some(on_source),
                            self.param(),
                        );
                        sys::obs_source_release(source);
                    }
                    sys::obs_weak_source_release(weak);
                }
            }
        }
    }
}

unsafe extern "C" fn on_mix(param: *mut c_void, _track: usize, audio: *mut sys::audio_data) {
    // SAFETY: the packet is live for the call.
    unsafe { take(param, &*audio, false) };
}

unsafe extern "C" fn on_source(
    param: *mut c_void,
    _source: *mut sys::obs_source_t,
    audio: *const sys::audio_data,
    muted: bool,
) {
    // SAFETY: the packet is live for the call.
    unsafe { take(param, &*audio, muted) };
}

/// Keeps a packet for the listener with this number, if it is still there.
///
/// # Safety
/// `packet` is planar float sound in the mix' format.
unsafe fn take(param: *mut c_void, packet: &sys::audio_data, muted: bool) {
    let Some(ring) = listeners().get(&param.addr()).cloned() else {
        return;
    };
    let frames = packet.frames as usize;
    let plane = |index: usize| {
        let data = packet.data[index];
        // SAFETY: the caller's; each plane there is holds `frames` samples.
        (!data.is_null() && !muted)
            .then(|| unsafe { std::slice::from_raw_parts(data.cast_const().cast::<f32>(), frames) })
    };
    let now = crate::clock_ns();
    let mut ring = ring.lock().unwrap_or_else(PoisonError::into_inner);
    // The mix is stereo (`Context::reset_audio`).
    match (plane(0), plane(1)) {
        (Some(left), Some(right)) => {
            ring.push(left.iter().zip(right).map(|(l, r)| (l + r) * 0.5), now);
        }
        (Some(only), None) => ring.push(only.iter().copied(), now),
        _ => ring.push(std::iter::repeat_n(0.0, frames), now),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_are_kept_as_text() {
        assert_eq!(Sound::from_setting(""), Sound::Stream);
        assert_eq!(Sound::from_setting("output:3"), Sound::Output(3));
        assert_eq!(Sound::from_setting("output:x"), Sound::Stream);
        let uuid = "6b1f0a52-0000-4000-8000-000000000000";
        let source = Sound::Source(CString::new(uuid).unwrap());
        assert_eq!(Sound::from_setting(uuid), source);
    }

    #[test]
    fn the_latest_moment_is_kept() {
        let mut ring = Ring::new();
        let mut out = Vec::new();
        ring.push((0..KEPT + 10).map(|i| i as f32), 1_000);
        ring.copy_to(&mut out, 2_000);
        assert_eq!(out.len(), KEPT);
        assert_eq!((out[0], out[KEPT - 1]), (10.0, (KEPT + 9) as f32));
        ring.push([f32::NAN].into_iter(), 3_000);
        ring.copy_to(&mut out, 3_000);
        assert_eq!(out[KEPT - 1], 0.0);
        // Nothing comes any more.
        ring.copy_to(&mut out, 3_001 + GONE_NS);
        assert!(out.len() == KEPT && out.iter().all(|s| *s == 0.0));
    }
}
