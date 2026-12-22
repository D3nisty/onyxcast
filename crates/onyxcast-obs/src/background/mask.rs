//! From a camera picture to a mask the shader can use at full size: the
//! picture for the model, steadying the mask over time, and fitting it to
//! the edges in the picture.

use super::net::Net;

/// Which model looks at a picture. Both squash it to their shape, as they
/// were trained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    /// 256×144, for wide pictures; costs about half.
    Wide,
    /// 256×256, for 4:3, square and upright ones.
    Square,
}

impl View {
    pub(crate) fn of(width: u32, height: u32) -> Self {
        if u64::from(width) * 2 >= u64::from(height) * 3 {
            Self::Wide
        } else {
            Self::Square
        }
    }

    pub(crate) fn size(self) -> (u32, u32) {
        match self {
            Self::Wide => (256, 144),
            Self::Square => (256, 256),
        }
    }

    fn model(self) -> &'static [u8] {
        match self {
            Self::Wide => include_bytes!("../../models/selfie_segmenter_landscape.tflite"),
            Self::Square => include_bytes!("../../models/selfie_segmenter.tflite"),
        }
    }
}

/// How far around a pixel the mask is fitted to the picture.
const RADIUS: usize = 3;
/// Colour differences much smaller than the root of this (of 1) are noise,
/// not edges.
const EPSILON: f32 = 4e-4;
/// How long the mask lags at full smoothing (seconds).
const MAX_LAG: f32 = 0.2;

/// Finds the person in the pictures of one source.
pub(crate) struct Segmenter {
    view: View,
    net: Net,
    /// The smoothed mask and when its picture was taken (ns).
    last: Option<(Vec<f32>, u64)>,
    fitting: Fitting,
}

impl Segmenter {
    pub(crate) fn new(view: View) -> Result<Self, &'static str> {
        Ok(Self {
            view,
            net: Net::load(view.model())?,
            last: None,
            fitting: Fitting::default(),
        })
    }

    pub(crate) fn view(&self) -> View {
        self.view
    }

    /// Starts over: the next picture has nothing to do with the last one.
    pub(crate) fn forget(&mut self) {
        self.last = None;
    }

    /// The mask for a picture of [`View::size`] (RGBA, opaque), taken at
    /// `time` (ns), as [`Fitting::fit`] returns it. `smoothing` is 0 to 1.
    pub(crate) fn segment(&mut self, rgba: &[u8], time: u64, smoothing: f32) -> &[[u16; 4]] {
        for (to, from) in
            (self.net.input().as_chunks_mut::<3>().0.iter_mut()).zip(rgba.as_chunks::<4>().0)
        {
            for (to, from) in to.iter_mut().zip(from) {
                *to = f32::from(*from) / 255.0;
            }
        }
        let new = self.net.run();
        let mask = match &mut self.last {
            Some((mask, then)) => {
                let seconds = time.saturating_sub(*then) as f32 / 1e9;
                smooth(mask, new, seconds, smoothing);
                *then = time;
                mask
            }
            None => &mut self.last.insert((new.to_vec(), time)).0,
        };
        let width = self.net.width;
        self.fitting.fit(self.net.input(), mask, width)
    }
}

/// Moves `mask` toward `new` after `seconds`. Small changes are mostly the
/// model's flicker and are followed slowly; large ones are movement and are
/// followed (nearly) at once, so the mask doesn't trail behind.
pub(crate) fn smooth(mask: &mut [f32], new: &[f32], seconds: f32, smoothing: f32) {
    let lag = smoothing.clamp(0.0, 1.0) * MAX_LAG;
    if lag <= 0.0 {
        mask.copy_from_slice(new);
        return;
    }
    let slow = 1.0 - (-seconds / lag).exp();
    let quick = 1.0 - (-seconds / (lag * 0.15)).exp();
    for (m, n) in mask.iter_mut().zip(new) {
        let change = n - *m;
        let moved = ((change.abs() - 0.1) / 0.4).clamp(0.0, 1.0);
        *m += change * (slow + (quick - slow) * moved);
    }
}

/// Fits a small mask to the picture's edges, so it can be used at the
/// picture's full size: a guided filter (He et al., "Fast Guided Filter").
/// Around each pixel the mask is described as a linear function of the
/// colour, `r·red + g·green + b·blue + rest`; the shader works that function
/// out with the full-size picture's colours, so the mask gets its edges.
#[derive(Default)]
pub(crate) struct Fitting {
    planes: Vec<Vec<f32>>,
    scratch: Vec<f32>,
    out: Vec<[u16; 4]>,
}

impl Fitting {
    /// `rgb`: the picture's values from 0 to 1. Returns red, green, blue and
    /// rest for each pixel as half-precision numbers.
    pub(crate) fn fit(&mut self, rgb: &[f32], mask: &[f32], width: usize) -> &[[u16; 4]] {
        // Averages around each pixel of: the colour, the mask, colour ×
        // mask, colour × colour.
        const PLANES: usize = 13;
        self.planes.resize_with(PLANES, Vec::new);
        for plane in &mut self.planes {
            plane.resize(mask.len(), 0.0);
        }
        let Some(planes) = self.planes.first_chunk_mut::<PLANES>() else {
            return &self.out;
        };
        // As slices of one length the compiler checks their bounds only once.
        let n = mask.len();
        {
            let [r, g, b, m, rm, gm, bm, rr, rg, rb, gg, gb, bb] =
                planes.each_mut().map(|p| &mut p[..n]);
            for (i, (&[red, green, blue], &mask)) in
                rgb.as_chunks::<3>().0.iter().zip(mask).enumerate()
            {
                (r[i], g[i], b[i], m[i]) = (red, green, blue, mask);
                (rm[i], gm[i], bm[i]) = (red * mask, green * mask, blue * mask);
                (rr[i], rg[i], rb[i]) = (red * red, red * green, red * blue);
                (gg[i], gb[i], bb[i]) = (green * green, green * blue, blue * blue);
            }
        }
        for plane in planes.iter_mut() {
            average(plane, width, &mut self.scratch);
        }
        {
            let [r, g, b, m, rm, gm, bm, rr, rg, rb, gg, gb, bb] =
                planes.each_mut().map(|p| &mut p[..n]);
            for i in 0..n {
                let mean = [r[i], g[i], b[i]];
                let with = [
                    rm[i] - mean[0] * m[i],
                    gm[i] - mean[1] * m[i],
                    bm[i] - mean[2] * m[i],
                ];
                // How the colours vary together, a symmetric 3×3 matrix.
                let (a, b_, c) = (
                    rr[i] - mean[0] * mean[0] + EPSILON,
                    rg[i] - mean[0] * mean[1],
                    rb[i] - mean[0] * mean[2],
                );
                let (d, e, f) = (
                    gg[i] - mean[1] * mean[1] + EPSILON,
                    gb[i] - mean[1] * mean[2],
                    bb[i] - mean[2] * mean[2] + EPSILON,
                );
                let (ia, ib, ic) = (d * f - e * e, c * e - b_ * f, b_ * e - c * d);
                let (id, ie, if_) = (a * f - c * c, b_ * c - a * e, a * d - b_ * b_);
                // Never 0: EPSILON keeps the matrix positive definite.
                let scale = 1.0 / (a * ia + b_ * ib + c * ic);
                let x = (ia * with[0] + ib * with[1] + ic * with[2]) * scale;
                let y = (ib * with[0] + id * with[1] + ie * with[2]) * scale;
                let z = (ic * with[0] + ie * with[1] + if_ * with[2]) * scale;
                let rest = m[i] - x * mean[0] - y * mean[1] - z * mean[2];
                (r[i], g[i], b[i], m[i]) = (x, y, z, rest);
            }
        }
        for plane in &mut planes[..4] {
            average(plane, width, &mut self.scratch);
        }
        self.out.resize(n, [0; 4]);
        for (c, plane) in planes[..4].iter().enumerate() {
            for (out, v) in self.out.iter_mut().zip(plane) {
                out[c] = half(*v);
            }
        }
        &self.out
    }
}

/// Replaces each value by the average of those up to [`RADIUS`] away in both
/// directions; edge values repeat past the edges.
fn average(plane: &mut [f32], width: usize, scratch: &mut Vec<f32>) {
    const SIZE: usize = 2 * RADIUS + 1;
    let share = 1.0 / SIZE as f32;
    let height = plane.len() / width;

    // Along the rows.
    scratch.clear();
    scratch.resize(width + 2 * RADIUS, 0.0);
    for row in plane.chunks_exact_mut(width) {
        scratch[..RADIUS].fill(row[0]);
        scratch[RADIUS..RADIUS + width].copy_from_slice(row);
        scratch[RADIUS + width..].fill(row[width - 1]);
        row.fill(0.0);
        for k in 0..SIZE {
            for (sum, v) in row.iter_mut().zip(&scratch[k..]) {
                *sum += v * share;
            }
        }
    }

    // Down the columns: a running sum of rows.
    scratch.clear();
    scratch.extend_from_slice(plane);
    let line = |y: isize| {
        let y = y.clamp(0, height as isize - 1) as usize;
        &scratch[y * width..(y + 1) * width]
    };
    let mut sums = vec![0.0f32; width];
    for y in -(RADIUS as isize)..=RADIUS as isize {
        for (sum, v) in sums.iter_mut().zip(line(y)) {
            *sum += v;
        }
    }
    for (y, row) in plane.chunks_exact_mut(width).enumerate() {
        let y = y as isize;
        let (next, gone) = (line(y + RADIUS as isize + 1), line(y - RADIUS as isize));
        for (((out, sum), next), gone) in row.iter_mut().zip(&mut sums).zip(next).zip(gone) {
            *out = *sum * share;
            *sum += next - gone;
        }
    }
}

/// To half precision, cut off rather than rounded; too large becomes the
/// largest.
pub(crate) fn half(value: f32) -> u16 {
    const LARGEST: f32 = 65504.0;
    let bits = value.clamp(-LARGEST, LARGEST).to_bits();
    let sign = bits >> 16 & 0x8000;
    // The exponent counts from -127 there and from -15 here; what is below
    // that range (under 0.00006) becomes 0.
    let rest = (bits & 0x7fff_ffff).saturating_sub(112 << 23) >> 13;
    (sign | if rest < 0x400 { 0 } else { rest }) as u16
}

/// Where the edge starts and ends in the mask (0 to 1) for the settings in
/// percent: around the threshold, wider the softer. A background of 0 and a
/// person of 1 always stay fully out and in.
pub(crate) fn edge(threshold: f32, softness: f32) -> (f32, f32) {
    let middle = (threshold / 100.0).clamp(0.05, 0.95);
    let reach = 0.01 + (softness / 100.0).clamp(0.0, 1.0) * 0.48;
    let low = (middle - reach).max(0.02);
    let high = (middle + reach).min(0.98);
    (low, high)
}

/// When to read a picture back from the GPU: a frame after it was copied,
/// or later if the GPU is so busy that reading made the render thread wait.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pace {
    frames: u64,
    quick: u32,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            frames: 1,
            quick: 0,
        }
    }
}

impl Pace {
    const MOST: u64 = 4;
    /// Reading back takes about 0.05 ms when the picture is ready.
    const SLOW_MS: f32 = 0.5;
    /// So many quick ones before trying a frame less.
    const TRUST: u32 = 300;

    pub(crate) fn frames(self) -> u64 {
        self.frames
    }

    pub(crate) fn took(&mut self, ms: f32) {
        if ms > Self::SLOW_MS {
            self.frames = (self.frames + 1).min(Self::MOST);
            self.quick = 0;
        } else {
            self.quick += 1;
            if self.quick >= Self::TRUST {
                self.frames = (self.frames - 1).max(1);
                self.quick = 0;
            }
        }
    }
}
