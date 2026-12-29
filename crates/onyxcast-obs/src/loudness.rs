//! How loud the mix is to an ear, in LUFS (`docs/concept.md` §5.57), as
//! ITU-R BS.1770-4 and EBU R 128 measure it: the level after a filter that
//! hears like a head does, over 0.4 s, 3 s and everything since the start,
//! and the highest peak between the samples.
//!
//! A level meter shows one source's voltage; two sounds of the same level
//! can be very different in loudness. Platforms go by this number.

use std::collections::VecDeque;
use std::f64::consts::PI;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use onyxcast_obs_sys as sys;

use crate::Context;
use crate::context::{current_generation, release_if_alive};

/// The mix is stereo ([`Context::reset_audio`]).
const CHANNELS: usize = 2;
/// Energy is added up in steps of 0.1 s.
const STEPS_A_SECOND: u32 = 10;
/// The steps of the short-term loudness (3 s), and of the blocks the
/// average is made of (0.4 s, a new one every step).
const SHORT: usize = 30;
const BLOCK: usize = 4;
/// Blocks below this are silence and don't count towards the average, nor
/// do those so much below the average of the rest: pauses.
const SILENCE: f64 = -70.0;
const PAUSE: f64 = -10.0;
/// The average is told once there were 10 s of sound.
const ENOUGH: u64 = 100;
/// The blocks are kept by their loudness, 0.1 LU a bin, from [`SILENCE`] on
/// upwards: the same room however long a stream is.
const BINS: usize = 1000;

/// A second-order filter, for one channel.
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    state: [f64; 2],
}

impl Biquad {
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.state[0];
        self.state[0] = self.b[1] * x - self.a[0] * y + self.state[1];
        self.state[1] = self.b[2] * x - self.a[1] * y;
        y
    }

    /// In silence the state gets ever smaller; numbers that small are slow
    /// to calculate with.
    fn settle(&mut self) {
        for state in &mut self.state {
            if state.abs() < 1e-30 {
                *state = 0.0;
            }
        }
    }

    /// The head in the sound field: treble is louder. (The standard has
    /// numbers for 48 kHz; these are the filter they come from.)
    fn head(rate: f64) -> Self {
        let k = (PI * 1_681.974_450_955_533 / rate).tan();
        let q = 0.707_175_236_955_419_6;
        let high = 10f64.powf(3.999_843_853_973_347 / 20.0);
        let band = high.powf(0.499_666_774_154_541_6);
        let a0 = 1.0 + k / q + k * k;
        Self {
            b: [
                (high + band * k / q + k * k) / a0,
                2.0 * (k * k - high) / a0,
                (high - band * k / q + k * k) / a0,
            ],
            a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
            state: [0.0; 2],
        }
    }

    /// Deep sounds are quieter.
    fn deep(rate: f64) -> Self {
        let k = (PI * 38.135_470_876_024_44 / rate).tan();
        let q = 0.500_327_037_323_877_3;
        let a0 = 1.0 + k / q + k * k;
        Self {
            b: [1.0, -2.0, 1.0],
            a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
            state: [0.0; 2],
        }
    }
}

/// How far the wave goes between two samples: three more points between
/// each, by a windowed sinc.
#[derive(Debug, Clone)]
struct PeakFinder {
    /// For each of the points between, the weight of the latest samples.
    phases: [[f32; Self::TAPS]; 3],
    last: [f32; Self::TAPS],
}

impl PeakFinder {
    const TAPS: usize = 12;

    fn new() -> Self {
        let phases = std::array::from_fn(|phase| {
            std::array::from_fn(|tap| {
                // How far the point is from this sample, in samples.
                let middle = (Self::TAPS / 2) as f64 - 1.0;
                let far = tap as f64 - middle - (phase + 1) as f64 / 4.0;
                let window = 0.5 + 0.5 * (PI * far / (Self::TAPS / 2) as f64).cos();
                ((PI * far).sin() / (PI * far) * window) as f32
            })
        });
        Self {
            phases,
            last: [0.0; Self::TAPS],
        }
    }

    fn peak(&mut self, x: f32) -> f32 {
        self.last.copy_within(1.., 0);
        self.last[Self::TAPS - 1] = x;
        (self.phases.iter())
            .map(|phase| {
                let point: f32 = phase.iter().zip(&self.last).map(|(w, x)| w * x).sum();
                point.abs()
            })
            .fold(x.abs(), f32::max)
    }
}

fn lufs(energy: f64) -> f64 {
    -0.691 + 10.0 * energy.log10()
}

/// The measurement itself, without libobs.
#[derive(Debug)]
struct Measure {
    rate: u32,
    filters: [(Biquad, Biquad); CHANNELS],
    peaks: [PeakFinder; CHANNELS],
    /// The energy of the step so far, and its samples.
    sum: f64,
    frames: u32,
    /// The latest steps' energy.
    steps: VecDeque<f64>,
    /// How many blocks were so loud, and their energy together.
    bins: Vec<(u64, f64)>,
    peak: f32,
}

impl Measure {
    fn new(rate: u32) -> Self {
        let per_second = f64::from(rate.max(1));
        let filters = (Biquad::head(per_second), Biquad::deep(per_second));
        Self {
            rate,
            filters: [filters; CHANNELS],
            peaks: std::array::from_fn(|_| PeakFinder::new()),
            sum: 0.0,
            frames: 0,
            steps: VecDeque::with_capacity(SHORT),
            bins: vec![(0, 0.0); BINS],
            peak: 0.0,
        }
    }

    /// Forgets the average and the peak, not the sound of this moment.
    fn restart(&mut self) {
        self.bins.fill((0, 0.0));
        self.peak = 0.0;
        // Nor what the last samples before would add.
        for peaks in &mut self.peaks {
            peaks.last.fill(0.0);
        }
        // No block that was begun before.
        self.steps.clear();
        (self.sum, self.frames) = (0.0, 0);
    }

    /// Hears a packet; says whether there are new numbers.
    fn hear(&mut self, planes: [&[f32]; CHANNELS]) -> bool {
        let step = (self.rate / STEPS_A_SECOND).max(1);
        let mut new = false;
        for (&left, &right) in planes[0].iter().zip(planes[1]) {
            for (channel, x) in [left, right].into_iter().enumerate() {
                // One broken sample would stay in the filters for good.
                let x = if x.is_finite() { x } else { 0.0 };
                self.peak = self.peak.max(self.peaks[channel].peak(x));
                let (head, deep) = &mut self.filters[channel];
                let y = deep.run(head.run(f64::from(x)));
                self.sum += y * y;
            }
            self.frames += 1;
            if self.frames == step {
                self.end_step();
                new = true;
            }
        }
        new
    }

    fn end_step(&mut self) {
        if self.steps.len() == SHORT {
            self.steps.pop_front();
        }
        self.steps.push_back(self.sum / f64::from(self.frames));
        (self.sum, self.frames) = (0.0, 0);
        for (head, deep) in &mut self.filters {
            head.settle();
            deep.settle();
        }
        if self.steps.len() >= BLOCK {
            let energy = self.energy(BLOCK);
            let loud = lufs(energy);
            if loud >= SILENCE {
                let (count, sum) = &mut self.bins[Self::bin(loud)];
                *count += 1;
                *sum += energy;
            }
        }
    }

    fn bin(loud: f64) -> usize {
        (((loud - SILENCE) * 10.0) as usize).min(BINS - 1)
    }

    /// The mean of the latest steps.
    fn energy(&self, steps: usize) -> f64 {
        let count = steps.min(self.steps.len()).max(1);
        self.steps.iter().rev().take(count).sum::<f64>() / count as f64
    }

    fn short_term(&self) -> f64 {
        lufs(self.energy(SHORT))
    }

    /// The loudness of everything since the start but silence and pauses;
    /// `None` before there was enough.
    fn average(&self) -> Option<f64> {
        let mean = |bins: &[(u64, f64)]| {
            let (count, sum) = (bins.iter()).fold((0, 0.0), |(c, s), bin| (c + bin.0, s + bin.1));
            (count, sum / count.max(1) as f64)
        };
        let (count, energy) = mean(&self.bins);
        if count < ENOUGH {
            return None;
        }
        let from = (lufs(energy) + PAUSE).max(SILENCE);
        Some(lufs(mean(&self.bins[Self::bin(from)..]).1))
    }
}

/// The latest numbers, written by libobs' audio thread and readable from
/// any thread without locking.
#[derive(Debug)]
pub struct LoudnessLevels {
    /// `f32` bits; not a number: nothing yet.
    short_term: AtomicU32,
    average: AtomicU32,
    peak: AtomicU32,
    restart: AtomicBool,
}

/// One reading of [`LoudnessLevels`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    /// Over the last 3 seconds, in LUFS; `-inf` in silence.
    pub short_term: f32,
    /// Since the start, without silence and pauses, in LUFS; `None` before
    /// there were 10 seconds of sound.
    pub average: Option<f32>,
    /// The highest since the start, also between samples, in dB of full
    /// scale (dBTP).
    pub peak: f32,
}

impl Default for LoudnessLevels {
    fn default() -> Self {
        Self {
            short_term: AtomicU32::new(f32::NEG_INFINITY.to_bits()),
            average: AtomicU32::new(f32::NAN.to_bits()),
            peak: AtomicU32::new(f32::NEG_INFINITY.to_bits()),
            restart: AtomicBool::new(false),
        }
    }
}

impl LoudnessLevels {
    pub fn get(&self) -> Loudness {
        let read = |value: &AtomicU32| f32::from_bits(value.load(Ordering::Relaxed));
        Loudness {
            short_term: read(&self.short_term),
            average: Some(read(&self.average)).filter(|a| !a.is_nan()),
            peak: read(&self.peak),
        }
    }

    /// Begins the average and the peak anew.
    pub fn restart(&self) {
        self.restart.store(true, Ordering::Relaxed);
        // Not the old numbers until the next sound.
        self.average.store(f32::NAN.to_bits(), Ordering::Relaxed);
        let silent = f32::NEG_INFINITY.to_bits();
        self.peak.store(silent, Ordering::Relaxed);
    }

    fn store(&self, measure: &Measure) {
        let write =
            |to: &AtomicU32, value: f64| to.store((value as f32).to_bits(), Ordering::Relaxed);
        write(&self.short_term, measure.short_term());
        write(&self.average, measure.average().unwrap_or(f64::NAN));
        write(&self.peak, 20.0 * f64::from(measure.peak).log10());
    }
}

/// What the callback has.
struct Listener {
    measure: Mutex<Measure>,
    levels: Arc<LoudnessLevels>,
}

/// Measures one audio track of the mix while it lives.
pub struct LoudnessMeter {
    /// 0 to 5.
    track: usize,
    generation: u64,
    levels: Arc<LoudnessLevels>,
    /// The reference handed to the callback; reclaimed in Drop.
    param: *const Listener,
}

impl LoudnessMeter {
    /// `track`: the libobs mixer, 0 to 5. After [`Context::reset_audio`].
    pub fn new(_ctx: &Context, track: usize) -> Self {
        // SAFETY: libobs is running while the context lives, and its audio
        // output with it.
        let rate = unsafe { sys::audio_output_get_sample_rate(sys::obs_get_audio()) };
        let levels = Arc::new(LoudnessLevels::default());
        let param = Arc::into_raw(Arc::new(Listener {
            measure: Mutex::new(Measure::new(rate)),
            levels: levels.clone(),
        }));
        // SAFETY: as above; without a conversion the sound comes as the mix
        // has it, planar float. param stays valid until Drop has removed
        // the callback.
        unsafe {
            sys::obs_add_raw_audio_callback(
                track,
                std::ptr::null(),
                Some(on_mix),
                param.cast_mut().cast(),
            );
        }
        Self {
            track,
            generation: current_generation(),
            levels,
            param,
        }
    }

    pub fn track(&self) -> usize {
        self.track
    }

    /// The numbers, shared: keep the `Arc` and read it from any thread.
    pub fn levels(&self) -> Arc<LoudnessLevels> {
        self.levels.clone()
    }
}

impl Drop for LoudnessMeter {
    fn drop(&mut self) {
        let mut removed = false;
        release_if_alive(self.generation, "LoudnessMeter", || {
            // SAFETY: libobs is running. Removing takes the lock its audio
            // thread holds while it calls back, so the callback isn't
            // running and never runs again.
            unsafe {
                sys::obs_remove_raw_audio_callback(
                    self.track,
                    Some(on_mix),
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

unsafe extern "C" fn on_mix(param: *mut c_void, _track: usize, audio: *mut sys::audio_data) {
    // SAFETY: param is the listener we registered, used shared; the packet
    // is live for the call.
    let (listener, packet) = unsafe { (&*param.cast::<Listener>(), &*audio) };
    let (left, right) = (packet.data[0], packet.data[1]);
    if left.is_null() || right.is_null() {
        return;
    }
    // SAFETY: libobs' mix is planar float, stereo; each plane holds
    // `frames` samples for the call.
    let planes = [left, right].map(|plane| unsafe {
        std::slice::from_raw_parts(plane.cast_const().cast::<f32>(), packet.frames as usize)
    });
    let Ok(mut measure) = listener.measure.lock() else {
        return;
    };
    if listener.levels.restart.swap(false, Ordering::Relaxed) {
        measure.restart();
    }
    if measure.hear(planes) {
        listener.levels.store(&measure);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// Hears a sine of this level (its peak, in dB of full scale) on both
    /// channels.
    fn tone(measure: &mut Measure, hz: f64, db: f64, seconds: f64) {
        let rate = f64::from(measure.rate);
        let high = 10f64.powf(db / 20.0);
        let wave: Vec<f32> = (0..(seconds * rate) as usize)
            .map(|i| (high * (2.0 * PI * hz * i as f64 / rate).sin()) as f32)
            .collect();
        // As libobs hands it over.
        for packet in wave.chunks(1024) {
            measure.hear([packet, packet]);
        }
    }

    fn close(value: f64, wanted: f64) {
        assert!((value - wanted).abs() <= 0.1, "{value} instead of {wanted}");
    }

    /// The test signals of EBU Tech 3341 (cases 1 to 5), which every meter
    /// has to show within 0.1 LU.
    #[test]
    fn what_the_standard_says() {
        for rate in [44_100, RATE] {
            for db in [-23.0, -33.0] {
                let mut measure = Measure::new(rate);
                tone(&mut measure, 1000.0, db, 20.0);
                close(measure.short_term(), db);
                close(measure.average().unwrap(), db);
            }
        }
        // Pauses don't count.
        let mut measure = Measure::new(RATE);
        for (db, seconds) in [(-36.0, 10.0), (-23.0, 60.0), (-36.0, 10.0)] {
            tone(&mut measure, 1000.0, db, seconds);
        }
        close(measure.average().unwrap(), -23.0);
        let mut measure = Measure::new(RATE);
        for (db, seconds) in [
            (-72.0, 10.0),
            (-36.0, 10.0),
            (-23.0, 60.0),
            (-36.0, 10.0),
            (-72.0, 10.0),
        ] {
            tone(&mut measure, 1000.0, db, seconds);
        }
        close(measure.average().unwrap(), -23.0);
        let mut measure = Measure::new(RATE);
        for (db, seconds) in [(-26.0, 20.0), (-20.0, 20.1), (-26.0, 20.0)] {
            tone(&mut measure, 1000.0, db, seconds);
        }
        close(measure.average().unwrap(), -23.0);
    }

    #[test]
    fn an_ear_hears_deep_sounds_less() {
        let short = |hz| {
            let mut measure = Measure::new(RATE);
            tone(&mut measure, hz, -20.0, 3.0);
            measure.short_term()
        };
        assert!(short(40.0) < -24.0 && short(4000.0) > -17.5);
    }

    /// Cases 15 to 17 there, within 0.2 dB up and 0.4 dB down.
    #[test]
    fn peaks_between_the_samples() {
        for (degrees, hz) in [(0.0, 12_000.0), (45.0, 12_000.0), (60.0, 8_000.0)] {
            let wave: Vec<f32> = (0..4800)
                .map(|i| {
                    let turn = 2.0 * PI * hz * f64::from(i) / f64::from(RATE);
                    // Not a click at the start.
                    let fade = (f64::from(i) / 1000.0).min(1.0);
                    (0.5 * fade * (turn + f64::to_radians(degrees)).sin()) as f32
                })
                .collect();
            let mut measure = Measure::new(RATE);
            measure.hear([&wave, &wave]);
            let peak = 20.0 * f64::from(measure.peak).log10();
            assert!((-6.42..=-5.82).contains(&peak), "{peak} at {degrees}°");
        }
    }

    #[test]
    fn silence_and_broken_samples() {
        let mut measure = Measure::new(RATE);
        assert_eq!(measure.short_term(), f64::NEG_INFINITY.max(lufs(0.0)));
        measure.hear([&[f32::NAN; 4800], &[f32::INFINITY; 4800]]);
        measure.hear([&[0.0; 96_000], &[0.0; 96_000]]);
        assert!(measure.average().is_none());
        assert!(measure.short_term() < SILENCE);
        // Afterwards all is as ever.
        tone(&mut measure, 1000.0, -23.0, 12.0);
        close(measure.average().unwrap(), -23.0);
    }

    #[test]
    fn begins_anew() {
        let mut measure = Measure::new(RATE);
        tone(&mut measure, 1000.0, -10.0, 12.0);
        measure.restart();
        assert!(measure.average().is_none() && measure.peak == 0.0);
        tone(&mut measure, 1000.0, -30.0, 12.0);
        close(measure.average().unwrap(), -30.0);

        let levels = LoudnessLevels::default();
        assert_eq!(levels.get().average, None);
        levels.store(&measure);
        let read = levels.get();
        close(f64::from(read.average.unwrap()), -30.0);
        assert!((read.peak + 30.0).abs() < 0.1);
        levels.restart();
        assert_eq!(levels.get().average, None);
    }
}
