//! Voice activation for a microphone, as Discord's "input sensitivity"
//! (`docs/concept.md` §5.20): an audio filter that lets the mic through
//! only while its level is above a threshold, set by hand or found
//! automatically from the room's noise floor.
//!
//! Unlike libobs' noise gate it reports the level *before* the gate, so a
//! meter can show where the voice is against the threshold, and it tells
//! whether it is open (a PNGTuber talks then). The filter is private to
//! the app: it is not offered in the Filters window and not saved with
//! the mic's filters.

use std::collections::VecDeque;
use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use onyxcast_obs_sys as sys;

use crate::presence::Presence;
use crate::{Context, Error, Source};

/// The filter's type id.
pub const VOICE_GATE_FILTER: &str = "onyxcast_voice_gate";

/// The threshold's range in dBFS (the mixer's meter scale).
pub const GATE_MIN_DB: f32 = -60.0;
pub const GATE_MAX_DB: f32 = 0.0;

/// How the threshold is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GateMode {
    /// Everything passes; the level is still measured.
    #[default]
    Off,
    /// Above the noise floor by [`AUTO_MARGIN_DB`].
    Auto,
    /// The threshold set by hand.
    Manual,
}

/// How far above the noise floor the automatic threshold sits.
pub const AUTO_MARGIN_DB: f32 = 14.0;
/// The automatic threshold stays in this range.
const AUTO_RANGE: (f32, f32) = (-55.0, -25.0);
/// The noise floor is the quietest moment of this window: speech always
/// has pauses, so the floor follows the room (a fan switched on) within
/// seconds but not the voice.
const FLOOR_WINDOW_S: f32 = 8.0;
/// Below the threshold by this much before closing, so a level near the
/// threshold doesn't flutter.
const HYSTERESIS_DB: f32 = 4.0;
/// Fades in and out, and how long it stays open after the voice drops.
const ATTACK_S: f32 = 0.005;
const HOLD_S: f32 = 0.25;
const RELEASE_S: f32 = 0.12;
/// How fast the reported level falls (dB/s), like a meter.
const LEVEL_FALL: f32 = 40.0;

/// What the filter and its readers share.
#[derive(Debug)]
pub struct GateLevels {
    mode: AtomicU8,
    manual_db: AtomicU32,
    /// The threshold in use (manual, or the automatic one).
    threshold_db: AtomicU32,
    /// The level before the gate, falling like a meter.
    input_db: AtomicU32,
    open: AtomicBool,
    /// Whether the mic gives anything at all.
    presence: Mutex<Presence>,
}

impl Default for GateLevels {
    fn default() -> Self {
        Self {
            mode: AtomicU8::new(0),
            manual_db: AtomicU32::new((-40.0f32).to_bits()),
            threshold_db: AtomicU32::new((-40.0f32).to_bits()),
            input_db: AtomicU32::new(GATE_MIN_DB.to_bits()),
            open: AtomicBool::new(false),
            presence: Mutex::new(Presence::new(Instant::now())),
        }
    }
}

fn load(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}

fn store(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Ordering::Relaxed);
}

impl GateLevels {
    pub fn mode(&self) -> GateMode {
        match self.mode.load(Ordering::Relaxed) {
            1 => GateMode::Auto,
            2 => GateMode::Manual,
            _ => GateMode::Off,
        }
    }

    /// The threshold in use, in dBFS.
    pub fn threshold_db(&self) -> f32 {
        load(&self.threshold_db)
    }

    /// The mic's level before the gate, in dBFS.
    pub fn input_db(&self) -> f32 {
        load(&self.input_db)
    }

    /// Whether the voice is above the threshold (also while off: what the
    /// gate would do).
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    /// How long the mic has given nothing at all, not even a room's noise;
    /// `None` if that can't be told (see [`Presence`]). Its mute button and
    /// push-to-talk come later and don't count.
    pub fn nothing_for(&self) -> Option<Duration> {
        self.presence.lock().ok()?.nothing_for(Instant::now())
    }

    fn set(&self, mode: GateMode, manual_db: f32) {
        let mode = match mode {
            GateMode::Off => 0,
            GateMode::Auto => 1,
            GateMode::Manual => 2,
        };
        self.mode.store(mode, Ordering::Relaxed);
        let manual = manual_db.clamp(GATE_MIN_DB, GATE_MAX_DB);
        store(&self.manual_db, manual);
        if mode == 2 {
            store(&self.threshold_db, manual);
        }
    }
}

/// Tells a voice from the room, packet by packet; also for
/// [`crate::VoiceWatch`].
#[derive(Debug, Default)]
pub(crate) struct Detector {
    /// Samples left to stay open.
    hold: u32,
    /// Recent packet levels, for the noise floor.
    recent: VecDeque<f32>,
}

/// What a [`Detector`] made of one packet.
pub(crate) struct Heard {
    /// How long it is.
    pub seconds: f32,
    /// Its level.
    pub db: f32,
    pub threshold_db: f32,
    /// Whether it belongs to a voice, or came just after one.
    pub open: bool,
}

impl Detector {
    /// Listens to a packet of planar float audio, against the threshold
    /// `by_hand` or the automatic one. `None` for an empty packet.
    pub(crate) fn hear<P: AsRef<[f32]>>(
        &mut self,
        planes: &[P],
        rate: u32,
        by_hand: Option<f32>,
    ) -> Option<Heard> {
        let frames = planes.first().map_or(0, |p| p.as_ref().len());
        if frames == 0 || rate == 0 {
            return None;
        }
        let seconds = frames as f32 / rate as f32;
        // RMS over all channels: steadier than the peak, closer to loudness.
        let mut sum = 0.0f64;
        for plane in planes {
            sum += (plane.as_ref().iter())
                .map(|&s| f64::from(s) * f64::from(s))
                .sum::<f64>();
        }
        let rms = (sum / (frames * planes.len()) as f64).sqrt() as f32;
        let db = if rms > 1e-6 {
            (20.0 * rms.log10()).max(-100.0)
        } else {
            -100.0
        };

        let window = ((FLOOR_WINDOW_S / seconds) as usize).max(1);
        self.recent.push_back(db);
        while self.recent.len() > window {
            self.recent.pop_front();
        }
        let threshold_db = by_hand.unwrap_or_else(|| {
            let floor_db = self.recent.iter().copied().fold(f32::INFINITY, f32::min);
            (floor_db + AUTO_MARGIN_DB).clamp(AUTO_RANGE.0, AUTO_RANGE.1)
        });

        let was_open = self.hold > 0;
        if db >= threshold_db || (was_open && db >= threshold_db - HYSTERESIS_DB) {
            self.hold = (HOLD_S * rate as f32) as u32;
        } else {
            self.hold = self.hold.saturating_sub(frames as u32);
        }
        Some(Heard {
            seconds,
            db,
            threshold_db,
            open: self.hold > 0,
        })
    }
}

/// The gate's state on the audio thread.
#[derive(Debug)]
pub(crate) struct Dsp {
    gain: f32,
    detector: Detector,
    level_db: f32,
}

impl Default for Dsp {
    fn default() -> Self {
        Self {
            gain: 1.0,
            detector: Detector::default(),
            level_db: GATE_MIN_DB,
        }
    }
}

impl Dsp {
    /// Gates one packet of planar float audio in place and updates `shared`.
    pub(crate) fn process(&mut self, planes: &mut [&mut [f32]], rate: u32, shared: &GateLevels) {
        let frames = planes.first().map_or(0, |p| p.len());
        let mode = shared.mode();
        let by_hand = match mode {
            GateMode::Manual => Some(load(&shared.manual_db)),
            GateMode::Auto => None,
            GateMode::Off => Some(shared.threshold_db()),
        };
        let Some(heard) = self.detector.hear(planes, rate, by_hand) else {
            return;
        };
        self.level_db = (heard.db)
            .max(self.level_db - LEVEL_FALL * heard.seconds)
            .max(GATE_MIN_DB);
        store(&shared.input_db, self.level_db);
        if let Ok(mut presence) = shared.presence.lock() {
            presence.hear(heard.db, Instant::now());
        }
        if mode == GateMode::Auto {
            store(&shared.threshold_db, heard.threshold_db);
        }
        let open = heard.open;
        shared.open.store(open, Ordering::Relaxed);

        if mode == GateMode::Off {
            self.gain = 1.0;
            return;
        }
        let target = if open { 1.0 } else { 0.0 };
        if self.gain == target {
            if target == 0.0 {
                for plane in planes.iter_mut() {
                    plane.fill(0.0);
                }
            }
            return;
        }
        let up = 1.0 / (ATTACK_S * rate as f32);
        let down = 1.0 / (RELEASE_S * rate as f32);
        let mut gain = self.gain;
        for i in 0..frames {
            gain = if gain < target {
                (gain + up).min(target)
            } else {
                (gain - down).max(target)
            };
            for plane in planes.iter_mut() {
                plane[i] *= gain;
            }
        }
        self.gain = gain;
    }
}

/// One filter instance.
struct Instance {
    shared: Arc<GateLevels>,
    dsp: Mutex<Dsp>,
}

/// Registers the filter type. Call once after startup.
pub(crate) fn register(name: &str) {
    let name = Box::leak(cstring(name).into_boxed_c_str());
    let id = Box::leak(cstring(VOICE_GATE_FILTER).into_boxed_c_str());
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

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

unsafe extern "C" fn get_name(type_data: *mut c_void) -> *const c_char {
    type_data.cast_const().cast()
}

unsafe extern "C" fn create(
    _settings: *mut sys::obs_data_t,
    _source: *mut sys::obs_source_t,
) -> *mut c_void {
    let instance = Box::new(Instance {
        shared: Arc::new(GateLevels::default()),
        dsp: Mutex::new(Dsp::default()),
    });
    Box::into_raw(instance).cast()
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    // SAFETY: made by Box::into_raw in `create`; libobs destroys it once.
    drop(unsafe { Box::from_raw(data.cast::<Instance>()) });
}

/// The channels of the packet an audio filter was given, and the sample
/// rate.
///
/// # Safety
/// libobs handed `packet` to a filter's `filter_audio`, which still runs.
pub(crate) unsafe fn planes_mut(packet: &mut sys::obs_audio_data) -> (Vec<&mut [f32]>, u32) {
    // SAFETY: libobs' audio output exists while filters run.
    let (channels, rate) = unsafe {
        let output = sys::obs_get_audio();
        (
            sys::audio_output_get_channels(output),
            sys::audio_output_get_sample_rate(output),
        )
    };
    let mut planes: Vec<&mut [f32]> = Vec::with_capacity(channels);
    for &plane in packet.data.iter().take(channels) {
        if plane.is_null() {
            break;
        }
        // SAFETY: libobs' audio is planar float; each plane of the packet
        // holds `frames` samples and is only ours during the call.
        planes.push(unsafe {
            std::slice::from_raw_parts_mut(plane.cast::<f32>(), packet.frames as usize)
        });
    }
    (planes, rate)
}

unsafe extern "C" fn filter_audio(
    data: *mut c_void,
    audio: *mut sys::obs_audio_data,
) -> *mut sys::obs_audio_data {
    // SAFETY: data is our Instance, used shared; audio is live and only
    // ours for the call.
    let (instance, (mut planes, rate)) =
        unsafe { (&*data.cast::<Instance>(), planes_mut(&mut *audio)) };
    if let Ok(mut dsp) = instance.dsp.lock() {
        dsp.process(&mut planes, rate, &instance.shared);
    }
    audio
}

/// The gate on a source, from [`Context::add_voice_gate`]. Dropping it
/// takes the filter off.
pub struct VoiceGate {
    filter: Source,
    parent: Source,
    shared: Arc<GateLevels>,
}

impl VoiceGate {
    /// Its levels, for meters.
    pub fn levels(&self) -> Arc<GateLevels> {
        self.shared.clone()
    }

    /// Sets the mode and the threshold for [`GateMode::Manual`].
    pub fn set(&self, mode: GateMode, manual_db: f32) {
        self.shared.set(mode, manual_db);
    }

    /// Another microphone records now: what the last one did says nothing.
    pub fn new_device(&self) {
        if let Ok(mut presence) = self.shared.presence.lock() {
            *presence = Presence::new(Instant::now());
        }
    }
}

impl Drop for VoiceGate {
    fn drop(&mut self) {
        self.parent.remove_filter(&self.filter);
    }
}

impl Context {
    /// Registers the voice gate filter with its name in the UI's language.
    pub fn register_voice_gate(&self, name: &str) {
        // libobs is running while `self` lives.
        register(name);
    }

    /// Adds a voice gate as the last filter of `source` (a microphone).
    pub fn add_voice_gate(&self, source: &Source, name: &str) -> Result<VoiceGate, Error> {
        let id = cstring(VOICE_GATE_FILTER);
        let cname = cstring(name);
        // SAFETY: libobs is running; a private source is not listed or
        // saved; the result is a new reference or null.
        let raw = unsafe {
            sys::obs_source_create_private(id.as_ptr(), cname.as_ptr(), std::ptr::null_mut())
        };
        let filter = Source::from_owned(raw).ok_or(Error::CreateFailed {
            kind: "filter",
            id: VOICE_GATE_FILTER.into(),
        })?;
        // SAFETY: the filter is live and of our type, so its data is the
        // Instance made in `create`, alive as long as the filter.
        let shared = unsafe {
            let data = sys::obs_obj_get_data(filter.as_ptr().cast()).cast::<Instance>();
            if data.is_null() {
                return Err(Error::CreateFailed {
                    kind: "filter",
                    id: VOICE_GATE_FILTER.into(),
                });
            }
            (*data).shared.clone()
        };
        // SAFETY: both sources are live; libobs takes its own reference.
        unsafe { sys::obs_source_filter_add(source.as_ptr(), filter.as_ptr()) };
        let parent = source.new_ref().ok_or(Error::CreateFailed {
            kind: "filter",
            id: VOICE_GATE_FILTER.into(),
        })?;
        Ok(VoiceGate {
            filter,
            parent,
            shared,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// A packet of 1024 frames, two channels, at `db` (a square wave).
    fn packet(db: f32) -> Vec<Vec<f32>> {
        let a = 10f32.powf(db / 20.0);
        (0..2)
            .map(|_| (0..1024).map(|i| if i % 2 == 0 { a } else { -a }).collect())
            .collect()
    }

    fn run(dsp: &mut Dsp, shared: &GateLevels, db: f32) -> f32 {
        let mut p = packet(db);
        let mut planes: Vec<&mut [f32]> = p.iter_mut().map(Vec::as_mut_slice).collect();
        dsp.process(&mut planes, RATE, shared);
        p[0].iter().fold(0.0f32, |m, s| m.max(s.abs()))
    }

    #[test]
    fn manual_gate_opens_and_closes() {
        let shared = GateLevels::default();
        shared.set(GateMode::Manual, -40.0);
        let mut dsp = Dsp::default();
        // Quiet: shut after the release.
        for _ in 0..20 {
            run(&mut dsp, &shared, -55.0);
        }
        assert!(!shared.is_open());
        assert_eq!(run(&mut dsp, &shared, -55.0), 0.0);
        // A voice opens it at once.
        let out = run(&mut dsp, &shared, -20.0);
        assert!(shared.is_open());
        assert!(out > 0.09, "{out}");
        // Just under the threshold it stays open (hysteresis), …
        run(&mut dsp, &shared, -42.0);
        assert!(shared.is_open());
        // … and it holds a moment after the voice stops, then closes.
        run(&mut dsp, &shared, -70.0);
        assert!(shared.is_open());
        for _ in 0..20 {
            run(&mut dsp, &shared, -70.0);
        }
        assert!(!shared.is_open());
        assert!(shared.input_db() < -30.0);
        assert_eq!(shared.threshold_db(), -40.0);
    }

    #[test]
    fn off_lets_everything_through() {
        let shared = GateLevels::default();
        let mut dsp = Dsp::default();
        let out = run(&mut dsp, &shared, -58.0);
        assert!(out > 0.001);
        assert!(shared.input_db() > -60.0);
    }

    #[test]
    fn automatic_threshold_follows_the_noise_floor() {
        let shared = GateLevels::default();
        shared.set(GateMode::Auto, -40.0);
        let mut dsp = Dsp::default();
        // A quiet room at -75 dB: the threshold sits at the bottom of its range.
        for _ in 0..50 {
            run(&mut dsp, &shared, -75.0);
        }
        assert_eq!(shared.threshold_db(), AUTO_RANGE.0);
        // A fan at -50 dB: within the window the threshold follows it.
        for _ in 0..(47 * 9) {
            run(&mut dsp, &shared, -50.0);
        }
        let t = shared.threshold_db();
        assert_eq!(t, -50.0 + AUTO_MARGIN_DB);
        // The fan doesn't open it; a voice does.
        for _ in 0..20 {
            run(&mut dsp, &shared, -50.0);
        }
        assert!(!shared.is_open());
        run(&mut dsp, &shared, -22.0);
        assert!(shared.is_open());
        // Talking a few seconds doesn't move the threshold.
        for _ in 0..(47 * 3) {
            run(&mut dsp, &shared, -22.0);
        }
        assert_eq!(shared.threshold_db(), t);
    }
}
