//! Audio level meters and process CPU usage.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use onyxcast_obs_sys as sys;

use crate::Source;
use crate::context::{current_generation, release_if_alive};

/// Channels a meter reports (the mix is stereo).
pub const METER_CHANNELS: usize = 2;

/// The latest levels of one audio source, in dBFS (`-inf` for silence),
/// after its volume but not its mute: a muted source still shows its level.
/// Written by libobs' audio thread, readable from any thread without locking.
#[derive(Debug)]
pub struct MeterLevels {
    magnitude: [AtomicU32; METER_CHANNELS],
    peak: [AtomicU32; METER_CHANNELS],
    updates: AtomicU64,
}

/// One reading of a [`MeterLevels`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    /// RMS level of the last audio block, in dBFS.
    pub magnitude: f32,
    /// Highest sample of the last audio block, in dBFS.
    pub peak: f32,
}

impl MeterLevels {
    fn new() -> Self {
        let silent = || AtomicU32::new(f32::NEG_INFINITY.to_bits());
        Self {
            magnitude: [silent(), silent()],
            peak: [silent(), silent()],
            updates: AtomicU64::new(0),
        }
    }

    pub fn get(&self) -> [Level; METER_CHANNELS] {
        std::array::from_fn(|i| Level {
            magnitude: f32::from_bits(self.magnitude[i].load(Ordering::Relaxed)),
            peak: f32::from_bits(self.peak[i].load(Ordering::Relaxed)),
        })
    }

    /// How many audio blocks have been measured. Stops growing when the
    /// source delivers no audio (e.g. an unplugged device).
    pub fn updates(&self) -> u64 {
        self.updates.load(Ordering::Relaxed)
    }

    fn store(&self, magnitude: &[f32], peak: &[f32]) {
        for i in 0..METER_CHANNELS {
            self.magnitude[i].store(magnitude[i].to_bits(), Ordering::Relaxed);
            self.peak[i].store(peak[i].to_bits(), Ordering::Relaxed);
        }
        self.updates.fetch_add(1, Ordering::Relaxed);
    }
}

/// Measures the levels of one source. Drop it before the source.
pub struct VolMeter {
    raw: NonNull<sys::obs_volmeter_t>,
    generation: u64,
    levels: Arc<MeterLevels>,
    /// The reference handed to the callback; reclaimed in Drop.
    param: *const MeterLevels,
}

impl VolMeter {
    /// Starts measuring `source`. libobs must be running.
    pub fn new(source: &Source) -> Option<Self> {
        let levels = Arc::new(MeterLevels::new());
        let param = Arc::into_raw(levels.clone());
        // SAFETY: libobs is running (a live Source exists). The meter is
        // attached to a live source; `param` stays valid until Drop removes
        // the callback.
        let raw = unsafe {
            let raw = sys::obs_volmeter_create(sys::OBS_FADER_LOG);
            if !raw.is_null() {
                sys::obs_volmeter_set_peak_meter_type(raw, sys::SAMPLE_PEAK_METER);
                sys::obs_volmeter_attach_source(raw, source.as_ptr());
                sys::obs_volmeter_add_callback(raw, Some(on_levels), param.cast_mut().cast());
            }
            raw
        };
        let Some(raw) = NonNull::new(raw) else {
            // SAFETY: from Arc::into_raw above and never handed out.
            drop(unsafe { Arc::from_raw(param) });
            return None;
        };
        Some(Self {
            raw,
            generation: current_generation(),
            levels,
            param,
        })
    }

    /// The levels, shared: keep the `Arc` and read it from any thread.
    pub fn levels(&self) -> Arc<MeterLevels> {
        self.levels.clone()
    }
}

impl Drop for VolMeter {
    fn drop(&mut self) {
        let raw = self.raw.as_ptr();
        let param = self.param;
        let mut removed = false;
        release_if_alive(self.generation, "VolMeter", || {
            // SAFETY: the meter is live. Removing the callback takes the
            // meter's callback lock, so the callback is not running and
            // never runs again once this returns.
            unsafe {
                sys::obs_volmeter_remove_callback(raw, Some(on_levels), param.cast_mut().cast());
                sys::obs_volmeter_destroy(raw);
            }
            removed = true;
        });
        if removed {
            // SAFETY: the callback's reference, from Arc::into_raw in new.
            drop(unsafe { Arc::from_raw(param) });
        }
    }
}

unsafe extern "C" fn on_levels(
    param: *mut c_void,
    magnitude: *const f32,
    peak: *const f32,
    _input_peak: *const f32,
) {
    // SAFETY: param is the MeterLevels we registered, alive until the
    // callback is removed. libobs passes arrays of MAX_AUDIO_CHANNELS floats.
    unsafe {
        let levels = &*param.cast::<MeterLevels>();
        let n = sys::MAX_AUDIO_CHANNELS as usize;
        levels.store(
            std::slice::from_raw_parts(magnitude, n),
            std::slice::from_raw_parts(peak, n),
        );
    }
}

/// CPU usage of this process, as libobs measures it for OBS's stats.
pub struct CpuUsage {
    raw: NonNull<sys::os_cpu_usage_info_t>,
}

impl CpuUsage {
    pub fn start() -> Option<Self> {
        // SAFETY: no preconditions; works without a running core.
        NonNull::new(unsafe { sys::os_cpu_usage_info_start() }).map(|raw| Self { raw })
    }

    /// Percent of the whole machine (all cores) used since the last query.
    pub fn query(&mut self) -> f64 {
        // SAFETY: the info is live; &mut self keeps calls from overlapping.
        unsafe { sys::os_cpu_usage_info_query(self.raw.as_ptr()) }
    }
}

impl Drop for CpuUsage {
    fn drop(&mut self) {
        // SAFETY: we own the info. It is freed with bfree, which needs no core.
        unsafe { sys::os_cpu_usage_info_destroy(self.raw.as_ptr()) };
    }
}
