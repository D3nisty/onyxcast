//! Takes sound apart for the visualizer (`docs/concept.md` §5.58): how loud
//! each pitch is, or the wave itself, as heights from 0 to 1 that rise at
//! once and fall slowly.

use std::f32::consts::{PI, TAU};

use crate::hearing::KEPT;

/// From the deepest pitch shown to the highest, in Hz.
const LOWEST: f32 = 40.0;
const HIGHEST: f32 = 16_000.0;
/// So much quieter than the loudest pitch is the bottom, in dB.
const RANGE: f32 = 42.0;
/// Music has less in the treble: so much is added with every octave.
const TILT: f32 = 3.0;
/// The scale follows how loud it is, so quiet music fills the picture too:
/// down this fast (dB a second), and not below this level, where only
/// noise is.
const SCALE_FALL: f32 = 5.0;
const SCALE_LEAST: f32 = -45.0;
/// How long a height takes to rise, in seconds.
const RISE: f32 = 0.018;

/// The strength of each frequency in [`KEPT`] samples (a fast Fourier
/// transform).
struct Fourier {
    window: Vec<f32>,
    /// `cos` and `sin` of each step round the circle.
    turns: Vec<(f32, f32)>,
    real: Vec<f32>,
    imag: Vec<f32>,
}

impl Fourier {
    fn new() -> Self {
        let step = TAU / KEPT as f32;
        Self {
            window: (0..KEPT)
                .map(|i| 0.5 - 0.5 * (step * i as f32).cos())
                .collect(),
            turns: (0..KEPT / 2)
                .map(|i| {
                    let (sin, cos) = (-step * i as f32).sin_cos();
                    (cos, sin)
                })
                .collect(),
            real: vec![0.0; KEPT],
            imag: vec![0.0; KEPT],
        }
    }

    fn run(&mut self, samples: &[f32]) {
        let bits = KEPT.trailing_zeros();
        for (i, (sample, window)) in samples.iter().zip(&self.window).enumerate() {
            let to = i.reverse_bits() >> (usize::BITS - bits);
            self.real[to] = sample * window;
        }
        self.imag.fill(0.0);
        let mut half = 1;
        while half < KEPT {
            let stride = KEPT / (2 * half);
            for start in (0..KEPT).step_by(2 * half) {
                for k in 0..half {
                    let (cos, sin) = self.turns[k * stride];
                    let (a, b) = (start + k, start + k + half);
                    let real = self.real[b] * cos - self.imag[b] * sin;
                    let imag = self.real[b] * sin + self.imag[b] * cos;
                    self.real[b] = self.real[a] - real;
                    self.imag[b] = self.imag[a] - imag;
                    self.real[a] += real;
                    self.imag[a] += imag;
                }
            }
            half *= 2;
        }
    }

    /// The height of the wave with this frequency; 1 is as loud as it gets.
    fn strength(&self, bin: usize) -> f32 {
        // The window lets half through, and half is in the mirror image.
        self.real[bin].hypot(self.imag[bin]) * 4.0 / KEPT as f32
    }
}

/// Follows a sound from picture to picture.
pub(crate) struct Spectrum {
    fourier: Fourier,
    /// What counts as loud now, in dB.
    scale: f32,
    /// The same for the wave, as its height.
    wave_scale: f32,
    heights: Vec<f32>,
}

impl Spectrum {
    pub(crate) fn new() -> Self {
        Self {
            fourier: Fourier::new(),
            scale: SCALE_LEAST,
            wave_scale: 0.0,
            heights: Vec::new(),
        }
    }

    /// The heights of `count` pitches from deep to high, after `dt`
    /// seconds; `fall`: how long a height takes to come down. `samples`:
    /// [`KEPT`] of them.
    pub(crate) fn pitches(
        &mut self,
        samples: &[f32],
        rate: u32,
        count: usize,
        fall: f32,
        dt: f32,
    ) -> &[f32] {
        self.fourier.run(samples);
        let width = rate as f32 / KEPT as f32;
        let loud: Vec<f32> = (0..count)
            .map(|i| {
                let edge = |i: f32| LOWEST * (HIGHEST / LOWEST).powf(i / count as f32) / width;
                let (from, to) = (edge(i as f32), edge(i as f32 + 1.0));
                let middle = (from * to).sqrt();
                let strength = self.loudest(from, middle, to);
                20.0 * strength.max(1e-9).log10() + TILT * (middle * width / 1000.0).log2()
            })
            .collect();
        let top = loud.iter().copied().fold(SCALE_LEAST, f32::max);
        self.scale = top.max(self.scale - SCALE_FALL * dt);
        self.heights.resize(count, 0.0);
        for (height, loud) in self.heights.iter_mut().zip(loud) {
            let wanted = (1.0 + (loud - self.scale) / RANGE).clamp(0.0, 1.0);
            *height = follow(*height, wanted, fall, dt);
        }
        &self.heights
    }

    /// The strongest frequency between two places, in bins; between two
    /// bins for the deep pitches, which are closer together than those.
    fn loudest(&self, from: f32, middle: f32, to: f32) -> f32 {
        let last = KEPT / 2 - 1;
        let (first, end) = (from.ceil() as usize, (to.ceil() as usize).min(last));
        let inside = (first..end).map(|bin| self.fourier.strength(bin));
        let below = (middle as usize).min(last - 1);
        let part = middle - below as f32;
        let between =
            self.fourier.strength(below) * (1.0 - part) + self.fourier.strength(below + 1) * part;
        inside.fold(between, f32::max)
    }

    /// The wave as `count` heights from −1 to 1. It starts where the sound
    /// crosses the middle upwards, so a steady tone stands still.
    pub(crate) fn wave(&mut self, samples: &[f32], count: usize, dt: f32) -> &[f32] {
        const EACH: usize = 8;
        let shown = count * EACH;
        let start = samples.len() - shown;
        let from = (1..start)
            .rev()
            .find(|&i| samples[i - 1] < 0.0 && samples[i] >= 0.0)
            .unwrap_or(start);
        let shown = &samples[from..from + shown];
        let top = shown.iter().fold(0.0f32, |top, s| top.max(s.abs()));
        self.wave_scale = top.max(self.wave_scale * (-dt / 1.5).exp());
        // Noise nobody hears stays small.
        let scale = 1.0 / self.wave_scale.max(0.02);
        self.heights.clear();
        self.heights.extend(
            (shown.chunks(EACH)).map(|part| part.iter().sum::<f32>() / EACH as f32 * scale),
        );
        // The ends lie on the middle line.
        let last = (count.max(2) - 1) as f32;
        for (i, height) in self.heights.iter_mut().enumerate() {
            *height *= (PI * i as f32 / last).sin().max(0.0).sqrt();
        }
        &self.heights
    }
}

fn follow(now: f32, wanted: f32, fall: f32, dt: f32) -> f32 {
    let time = if wanted > now { RISE } else { fall.max(0.001) };
    now + (wanted - now) * (1.0 - (-dt / time).exp())
}

/// Bass in the middle: `count` heights out of half as many pitches.
pub(crate) fn mirrored(pitches: &[f32], count: usize) -> impl Iterator<Item = f32> {
    let last = pitches.len().saturating_sub(1);
    (0..count).map(move |i| {
        let away = (2 * i + 1).abs_diff(count) / 2;
        pitches.get(away.min(last)).copied().unwrap_or(0.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const FRAME: f32 = 1.0 / 60.0;

    fn tone(hz: f32, high: f32) -> Vec<f32> {
        (0..KEPT)
            .map(|i| high * (TAU * hz * i as f32 / RATE as f32).sin())
            .collect()
    }

    /// Where the highest is.
    fn top(heights: &[f32]) -> usize {
        (0..heights.len())
            .max_by(|&a, &b| heights[a].total_cmp(&heights[b]))
            .unwrap()
    }

    fn settled(samples: &[f32], count: usize) -> Vec<f32> {
        let mut spectrum = Spectrum::new();
        for _ in 0..30 {
            spectrum.pitches(samples, RATE, count, 0.2, FRAME);
        }
        spectrum.heights
    }

    #[test]
    fn a_tone_has_one_strength() {
        let mut fourier = Fourier::new();
        // Exactly on a bin.
        let bin = 100;
        fourier.run(&tone(bin as f32 * RATE as f32 / KEPT as f32, 0.5));
        assert!((fourier.strength(bin) - 0.5).abs() < 0.01);
        assert!(fourier.strength(bin + 5) < 0.001 && fourier.strength(20) < 0.001);
    }

    #[test]
    fn every_pitch_has_its_place() {
        for count in [16, 48, 128] {
            for hz in [60.0f32, 200.0, 1000.0, 5000.0, 12_000.0] {
                let heights = settled(&tone(hz, 0.3), count);
                let place = (hz / LOWEST).ln() / (HIGHEST / LOWEST).ln() * count as f32;
                let away = (top(&heights) as f32 + 0.5 - place).abs();
                assert!(away <= 1.6, "{hz} Hz is {away} of {count} away");
                assert!(heights[top(&heights)] > 0.95);
            }
        }
    }

    #[test]
    fn quiet_music_is_as_high_and_silence_is_flat() {
        let (loud, quiet) = (
            settled(&tone(440.0, 0.8), 32),
            settled(&tone(440.0, 0.05), 32),
        );
        for (loud, quiet) in loud.iter().zip(&quiet) {
            assert!((loud - quiet).abs() < 0.05);
        }
        assert!(settled(&vec![0.0; KEPT], 32).iter().all(|h| *h == 0.0));
        // Noise far below anything one hears.
        assert!(
            settled(&tone(440.0, 0.000_02), 32)
                .iter()
                .all(|h| *h < 0.05)
        );
    }

    #[test]
    fn up_at_once_and_down_slowly() {
        let mut spectrum = Spectrum::new();
        let sound = tone(440.0, 0.5);
        for _ in 0..5 {
            spectrum.pitches(&sound, RATE, 32, 0.3, FRAME);
        }
        let at = top(&spectrum.heights);
        assert!(spectrum.heights[at] > 0.95);
        let silence = vec![0.0; KEPT];
        for _ in 0..6 {
            spectrum.pitches(&silence, RATE, 32, 0.3, FRAME);
        }
        assert!((0.5..0.9).contains(&spectrum.heights[at]));
        for _ in 0..120 {
            spectrum.pitches(&silence, RATE, 32, 0.3, FRAME);
        }
        assert!(spectrum.heights[at] < 0.01);
        // Another number of them.
        assert_eq!(spectrum.pitches(&sound, RATE, 64, 0.3, FRAME).len(), 64);
    }

    #[test]
    fn a_steady_wave_stands_still() {
        let mut spectrum = Spectrum::new();
        let sound: Vec<f32> = (0..KEPT + 77)
            .map(|i| 0.4 * (TAU * 300.0 * i as f32 / RATE as f32).sin())
            .collect();
        let first = spectrum.wave(&sound[..KEPT], 256, FRAME).to_vec();
        let later = spectrum.wave(&sound[77..], 256, FRAME).to_vec();
        assert_eq!((first.len(), first[0]), (256, 0.0));
        for (a, b) in first.iter().zip(&later) {
            assert!((a - b).abs() < 0.06, "{a} {b}");
        }
        assert!(first.iter().any(|h| *h > 0.9) && first.iter().any(|h| *h < -0.9));
        let silence = spectrum.wave(&vec![0.0; KEPT], 256, FRAME);
        assert!(silence.iter().all(|h| *h == 0.0));
    }

    #[test]
    fn bass_in_the_middle() {
        let four: Vec<f32> = mirrored(&[1.0, 0.5], 4).collect();
        assert_eq!(four, [0.5, 1.0, 1.0, 0.5]);
        let five: Vec<f32> = mirrored(&[1.0, 0.5, 0.2], 5).collect();
        assert_eq!(five, [0.2, 0.5, 1.0, 0.5, 0.2]);
        assert_eq!(mirrored(&[], 3).count(), 3);
    }
}
