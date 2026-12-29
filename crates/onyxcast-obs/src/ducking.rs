//! Ducking (`docs/concept.md` §5.55): music and game sound get quieter by
//! themselves while the streamer speaks.
//!
//! Two parts that only share the moment a voice was last heard. A
//! [`VoiceWatch`] listens to a microphone the way the mix gets it: after its
//! filters, and not while it is muted or its push-to-talk key is up. An
//! audio filter of our own on each source to be turned down
//! ([`Source::set_ducking`]) fades it down while that moment is recent and
//! back up when it isn't, so nothing stays quiet because a mic went away.
//!
//! OBS does this with a compressor per source that names the mic as its
//! side chain; it takes four numbers to set and follows every noise.

use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::objects::owned_str;
use crate::voice_gate::{Detector, planes_mut};
use crate::{Context, Source};

/// The filter's type id.
pub const DUCKING_FILTER: &str = "onyxcast_ducking";

/// How long a sound has to be loud before it counts as a voice: a key
/// press or a mouse click is shorter.
const VOICE_S: f32 = 0.05;
/// How long it stays quiet after the last voice (the detector holds a
/// quarter of a second itself): over the pauses between words.
const HOLD_NS: u64 = 500_000_000;
/// The whole way down and back up.
const DOWN_S: f32 = 0.15;
const UP_S: f32 = 0.8;

/// When a voice was last heard on any watched microphone, on libobs' clock;
/// 0: never. One for the process, as there is one libobs in it.
static SPOKE_AT: AtomicU64 = AtomicU64::new(0);

/// Whether a voice heard at `at` still counts at `now`. The two come from
/// different threads, so `at` may be a little ahead.
fn still_speaking(at: u64, now: u64) -> bool {
    at != 0 && now.saturating_sub(at) < HOLD_NS
}

/// Tells speaking from a short noise.
#[derive(Debug, Default)]
struct Ear {
    detector: Detector,
    /// For how long it was loud since the voice began.
    loud_s: f32,
}

impl Ear {
    /// Whether someone speaks in this packet.
    fn hears<P: AsRef<[f32]>>(&mut self, planes: &[P], rate: u32) -> bool {
        let Some(heard) = self.detector.hear(planes, rate, None) else {
            return false;
        };
        if !heard.open {
            self.loud_s = 0.0;
        } else if heard.db >= heard.threshold_db {
            self.loud_s += heard.seconds;
        }
        heard.open && self.loud_s >= VOICE_S
    }
}

/// Listens for a voice on a microphone while it lives.
pub struct VoiceWatch {
    source: Source,
    generation: u64,
    /// The reference handed to the callback; reclaimed in Drop.
    param: *const Mutex<Ear>,
}

impl VoiceWatch {
    pub fn new(microphone: &Source) -> Option<Self> {
        let source = microphone.new_ref()?;
        let param = Arc::into_raw(Arc::new(Mutex::new(Ear::default())));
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
}

impl Drop for VoiceWatch {
    fn drop(&mut self) {
        let mut removed = false;
        release_if_alive(self.generation, "VoiceWatch", || {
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
    // SAFETY: param is the ear we registered; audio and source are live for
    // the call, and libobs' audio output exists while sources play.
    let (ear, packet, channels, rate, reaches_mix) = unsafe {
        let output = sys::obs_get_audio();
        (
            &*param.cast::<Mutex<Ear>>(),
            &*audio,
            sys::audio_output_get_channels(output),
            sys::audio_output_get_sample_rate(output),
            // In no track or with its fader all the way down, viewers don't
            // hear it: nothing has to make room.
            sys::obs_source_get_volume(source) > 0.0
                && sys::obs_source_get_audio_mixers(source) != 0,
        )
    };
    let mut planes: Vec<&[f32]> = Vec::with_capacity(channels);
    for &plane in packet.data.iter().take(channels) {
        if plane.is_null() {
            break;
        }
        // SAFETY: libobs' audio is planar float; each plane of the packet
        // holds `frames` samples for the call.
        planes.push(unsafe {
            std::slice::from_raw_parts(plane.cast::<f32>(), packet.frames as usize)
        });
    }
    // Also while muted, so that it knows the room's noise by the first word.
    let speaks = (ear.lock()).is_ok_and(|mut ear| ear.hears(&planes, rate));
    if speaks && !muted && reaches_mix {
        SPOKE_AT.store(crate::clock_ns(), Ordering::Relaxed);
    }
}

/// The way down and back up.
#[derive(Debug)]
struct Fade {
    /// 0: as loud as ever, 1: as quiet as it gets.
    depth: f32,
    /// What the last sample was multiplied by.
    gain: f32,
}

impl Default for Fade {
    fn default() -> Self {
        Self {
            depth: 0.0,
            gain: 1.0,
        }
    }
}

impl Fade {
    /// Turns one packet down by up to `by_db`.
    fn process(&mut self, planes: &mut [&mut [f32]], rate: u32, speaking: bool, by_db: f32) {
        let frames = planes.first().map_or(0, |p| p.len());
        if frames == 0 || rate == 0 {
            return;
        }
        let seconds = frames as f32 / rate as f32;
        self.depth = if speaking {
            (self.depth + seconds / DOWN_S).min(1.0)
        } else {
            (self.depth - seconds / UP_S).max(0.0)
        };
        let from = self.gain;
        // Even steps in dB sound even; within a packet a line is close
        // enough.
        let to = 10f32.powf(-by_db * self.depth / 20.0);
        self.gain = to;
        if from == 1.0 && to == 1.0 {
            return;
        }
        let step = (to - from) / frames as f32;
        for plane in planes {
            for (i, sample) in plane.iter_mut().enumerate() {
                *sample *= from + step * (i + 1) as f32;
            }
        }
    }
}

/// One filter instance.
#[derive(Default)]
struct Instance {
    /// By how many dB, as the bits of an `f32`.
    by_db: AtomicU32,
    fade: Mutex<Fade>,
}

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// Registers the filter type. Call once after startup.
fn register(name: &str) {
    let name = Box::leak(cstring(name).into_boxed_c_str());
    let id = Box::leak(cstring(DUCKING_FILTER).into_boxed_c_str());
    let info = sys::obs_source_info {
        id: id.as_ptr(),
        type_: sys::OBS_SOURCE_TYPE_FILTER,
        // Not offered in filter lists: the app adds it itself.
        output_flags: sys::OBS_SOURCE_AUDIO | sys::OBS_SOURCE_CAP_DISABLED,
        get_name: Some(get_name),
        create: Some(create),
        destroy: Some(destroy),
        filter_audio: Some(filter_audio),
        type_data: name.as_ptr().cast_mut().cast(),
        ..Default::default()
    };
    // SAFETY: libobs is running (the caller's contract); info is valid for
    // the call and libobs copies it; the id and name strings are leaked.
    unsafe { sys::obs_register_source_s(&info, std::mem::size_of::<sys::obs_source_info>()) };
}

unsafe extern "C" fn get_name(type_data: *mut c_void) -> *const c_char {
    type_data.cast_const().cast()
}

unsafe extern "C" fn create(
    _settings: *mut sys::obs_data_t,
    _source: *mut sys::obs_source_t,
) -> *mut c_void {
    Box::into_raw(Box::new(Instance::default())).cast()
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    // SAFETY: made by Box::into_raw in `create`; libobs destroys it once.
    drop(unsafe { Box::from_raw(data.cast::<Instance>()) });
}

unsafe extern "C" fn filter_audio(
    data: *mut c_void,
    audio: *mut sys::obs_audio_data,
) -> *mut sys::obs_audio_data {
    // SAFETY: data is our Instance, used shared; audio is live and only
    // ours for the call.
    let (instance, (mut planes, rate)) =
        unsafe { (&*data.cast::<Instance>(), planes_mut(&mut *audio)) };
    let speaking = still_speaking(SPOKE_AT.load(Ordering::Relaxed), crate::clock_ns());
    let by_db = f32::from_bits(instance.by_db.load(Ordering::Relaxed));
    if let Ok(mut fade) = instance.fade.lock() {
        fade.process(&mut planes, rate, speaking, by_db);
    }
    audio
}

impl Source {
    /// Turns the source down by `by_db` dB while a [`VoiceWatch`] hears
    /// someone speak; `None`: no longer. The filter stays with the source,
    /// not with the caller, and is never saved. Cheap if nothing changes.
    pub fn set_ducking(&self, by_db: Option<f32>) {
        let filter = match (self.ducking_filter(), by_db) {
            (Some(filter), None) => return self.remove_filter(&filter),
            (None, None) => return,
            (Some(filter), Some(_)) => filter,
            (None, Some(_)) => {
                let id = cstring(DUCKING_FILTER);
                // SAFETY: libobs is running while sources live; the name is
                // valid for the call; the result is a new reference or null.
                let filter = Source::from_owned(unsafe {
                    sys::obs_source_create_private(id.as_ptr(), id.as_ptr(), std::ptr::null_mut())
                });
                let Some(filter) = filter else {
                    return log::error!("a source can't be turned down while someone speaks");
                };
                // SAFETY: both are live; libobs takes its own reference.
                unsafe { sys::obs_source_filter_add(self.as_ptr(), filter.as_ptr()) };
                filter
            }
        };
        // SAFETY: the filter is live and of our type, so its data is the
        // Instance made in `create` (or null), alive as long as the filter.
        let instance = unsafe {
            sys::obs_obj_get_data(filter.as_ptr().cast())
                .cast::<Instance>()
                .as_ref()
        };
        if let (Some(instance), Some(by_db)) = (instance, by_db) {
            (instance.by_db).store(by_db.max(0.0).to_bits(), Ordering::Relaxed);
        }
    }

    fn ducking_filter(&self) -> Option<Source> {
        unsafe extern "C" fn look(
            _: *mut sys::obs_source_t,
            child: *mut sys::obs_source_t,
            param: *mut c_void,
        ) {
            // SAFETY: `param` is the option below, alive for the call;
            // `child` is a live filter lent for the callback.
            unsafe {
                if owned_str(sys::obs_source_get_id(child)) == DUCKING_FILTER {
                    *param.cast::<Option<Source>>() = Source::from_borrowed(child);
                }
            }
        }
        let mut found = None;
        // SAFETY: the source is live; the callback only runs during the call.
        unsafe {
            sys::obs_source_enum_filters(self.as_ptr(), Some(look), (&raw mut found).cast());
        }
        found
    }
}

impl Context {
    /// Registers the filter behind [`Source::set_ducking`] with its name in
    /// the UI's language.
    pub fn register_ducking(&self, name: &str) {
        // libobs is running while `self` lives.
        register(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    /// 10 ms, as WASAPI and Core Audio hand sound over.
    const FRAMES: usize = 480;

    /// A packet of two channels at `db` (a square wave).
    fn packet(db: f32) -> [Vec<f32>; 2] {
        let a = 10f32.powf(db / 20.0);
        std::array::from_fn(|_| {
            (0..FRAMES)
                .map(|i| if i % 2 == 0 { a } else { -a })
                .collect()
        })
    }

    /// Whether the last of `ms` at `db` counts as speaking.
    fn hear(ear: &mut Ear, db: f32, ms: usize) -> bool {
        (0..ms / 10).fold(false, |_, _| ear.hears(&packet(db), RATE))
    }

    /// What `ms` of sound at full level come out as, in dB, at the end.
    fn play(fade: &mut Fade, speaking: bool, by_db: f32, ms: usize) -> f32 {
        let mut last = fade.gain;
        for _ in 0..ms / 10 {
            let mut sound = [vec![1.0; FRAMES], vec![1.0; FRAMES]];
            let mut planes: Vec<&mut [f32]> = sound.iter_mut().map(Vec::as_mut_slice).collect();
            fade.process(&mut planes, RATE, speaking, by_db);
            // Never a jump one could hear as a click.
            for &sample in &sound[0] {
                assert!((sample - last).abs() < 0.01, "{last} to {sample}");
                last = sample;
            }
            assert_eq!(sound[0], sound[1]);
        }
        20.0 * last.log10()
    }

    #[test]
    fn a_voice_counts_but_a_click_does_not() {
        let mut ear = Ear::default();
        assert!(!hear(&mut ear, -65.0, 1000));
        // A key press.
        assert!(!hear(&mut ear, -20.0, 30));
        assert!(!hear(&mut ear, -65.0, 500));
        // Further ones don't add up.
        assert!(!hear(&mut ear, -20.0, 30));
        assert!(!hear(&mut ear, -65.0, 500));
        assert!(hear(&mut ear, -20.0, 60));
        // It goes on a moment after a word, then it is over.
        assert!(hear(&mut ear, -65.0, 100));
        assert!(!hear(&mut ear, -65.0, 500));
    }

    #[test]
    fn a_noisy_room_is_no_voice() {
        let mut ear = Ear::default();
        assert!(!hear(&mut ear, -45.0, 9000));
        assert!(hear(&mut ear, -20.0, 100));
        // A mic that is gated or switched off hands over silence.
        let mut ear = Ear::default();
        assert!(!ear.hears(&[vec![0.0; FRAMES]], RATE));
        assert!(!ear.hears::<Vec<f32>>(&[], RATE));
    }

    #[test]
    fn down_fast_and_back_up_slowly() {
        let mut fade = Fade::default();
        assert_eq!(play(&mut fade, false, 12.0, 100), 0.0);
        let on_the_way = play(&mut fade, true, 12.0, 70);
        assert!((-8.0..-3.0).contains(&on_the_way), "{on_the_way}");
        assert!((play(&mut fade, true, 12.0, 100) + 12.0).abs() < 0.01);
        assert!((play(&mut fade, true, 12.0, 1000) + 12.0).abs() < 0.01);
        let on_the_way = play(&mut fade, false, 12.0, 400);
        assert!((-7.0..-5.0).contains(&on_the_way), "{on_the_way}");
        assert_eq!(play(&mut fade, false, 12.0, 500), 0.0);
    }

    #[test]
    fn sound_nobody_speaks_over_stays_as_it_is() {
        let mut fade = Fade::default();
        let mut sound = [0.3f32, -0.7, 0.123_456_79];
        fade.process(&mut [&mut sound], RATE, false, 30.0);
        assert_eq!(sound, [0.3, -0.7, 0.123_456_79]);
        fade.process(&mut [], RATE, true, 30.0);
        fade.process(&mut [&mut sound], 0, true, 30.0);
        assert_eq!(fade.gain, 1.0);
    }

    #[test]
    fn a_voice_is_over_by_itself() {
        assert!(!still_speaking(0, 100));
        assert!(still_speaking(1_000, 1_000));
        // The other thread was a little faster.
        assert!(still_speaking(1_005, 1_000));
        assert!(still_speaking(1_000, HOLD_NS));
        assert!(!still_speaking(1_000, 1_000 + HOLD_NS));
    }
}
