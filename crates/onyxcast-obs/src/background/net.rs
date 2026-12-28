//! Runs the person segmentation models (`models/`, see `models.toml` there)
//! on the CPU: a reader for their TensorFlow Lite files and just the operators
//! they use.
//!
//! Written for these two small networks rather than taken from a crate: a
//! general one (tract) brings about 90 crates and doesn't know the models'
//! last operator. One thread; a wide picture takes about two
//! milliseconds with AVX2.

/// Activations are kept as height × width × channels, one after another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    h: usize,
    w: usize,
    c: usize,
}

impl Shape {
    fn len(self) -> usize {
        self.h * self.w * self.c
    }
}

/// How many outputs a convolution works out together: two AVX registers.
const LANES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activation {
    None,
    Relu,
    HardSwish,
    Sigmoid,
}

/// Where a filter reads: its size, step and the zeros before the edges.
#[derive(Debug, Clone, Copy)]
struct Window {
    h: usize,
    w: usize,
    stride: usize,
    top: usize,
    left: usize,
}

#[derive(Debug)]
enum Op {
    /// `weights`: per [`LANES`] outputs, for each input their weights.
    Conv {
        window: Window,
        weights: Vec<[f32; LANES]>,
        bias: Vec<f32>,
    },
    /// `weights`: per place in the window, one for each channel.
    Depthwise {
        window: Window,
        weights: Vec<f32>,
        bias: Vec<f32>,
    },
    /// The average of each channel.
    Mean,
    /// `b` has the shape of `a` or one value per channel.
    Mul,
    Add,
    /// To the output's size, bilinear with half-pixel centres.
    Resize,
    /// Doubles the size with a 2×2 filter to one channel:
    /// `weights[y][x]` per input channel.
    Double {
        weights: [[Vec<f32>; 2]; 2],
        bias: f32,
    },
    /// Only an activation.
    Copy,
}

#[derive(Debug)]
struct Step {
    op: Op,
    then: Activation,
    /// Buffers; `b` only for [`Op::Mul`] and [`Op::Add`].
    a: usize,
    b: usize,
    out: usize,
    a_shape: Shape,
    b_shape: Shape,
    out_shape: Shape,
}

/// A loaded model with its working memory.
#[derive(Debug)]
pub(crate) struct Net {
    steps: Vec<Step>,
    buffers: Vec<Vec<f32>>,
    /// Room for a picture with its zero edges.
    scratch: Vec<f32>,
    input: usize,
    output: usize,
    /// The input's (and the mask's) size.
    pub(crate) width: usize,
    pub(crate) height: usize,
    /// AVX2 and FMA (or, on ARM, NEON) are there.
    pub(super) fast: bool,
}

impl Net {
    /// Reads a `.tflite` file.
    pub(crate) fn load(file: &[u8]) -> Result<Self, &'static str> {
        let model = Model::read(file).ok_or("not a readable model file")?;
        model.compile()
    }

    /// The picture to look at: `height * width * 3` values from 0 to 1.
    pub(crate) fn input(&mut self) -> &mut [f32] {
        let len = self.width * self.height * 3;
        &mut self.buffers[self.input][..len]
    }

    /// Works out the mask for the input: `height * width` values from 0
    /// (background) to 1 (person).
    pub(crate) fn run(&mut self) -> &[f32] {
        if self.fast {
            // SAFETY: `fast` says this CPU has the features.
            unsafe { self.run_fast() };
        } else {
            self.run_with::<false>();
        }
        &self.buffers[self.output][..self.width * self.height]
    }

    #[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,fma"))]
    #[cfg_attr(target_arch = "aarch64", target_feature(enable = "neon"))]
    fn run_fast(&mut self) {
        self.run_with::<true>();
    }

    /// `FMA`: compiled for a CPU that has fused multiply-add.
    #[inline(always)]
    fn run_with<const FMA: bool>(&mut self) {
        for step in &self.steps {
            // Taken out while it is written, so the inputs can be read; a
            // step never writes into one of its inputs.
            let mut out = std::mem::take(&mut self.buffers[step.out]);
            {
                let a = &self.buffers[step.a][..step.a_shape.len()];
                let out = &mut out[..step.out_shape.len()];
                step.run::<FMA>(a, &self.buffers[step.b], out, &mut self.scratch);
                activate(step.then, out);
            }
            self.buffers[step.out] = out;
        }
    }
}

impl Step {
    #[inline(always)]
    fn run<const FMA: bool>(&self, a: &[f32], b: &[f32], out: &mut [f32], scratch: &mut Vec<f32>) {
        match &self.op {
            Op::Conv {
                window,
                weights,
                bias,
            } => {
                if window.h == 1 && window.w == 1 && window.stride == 1 {
                    pointwise::<FMA>(a, self.a_shape.c, weights, bias, out);
                } else {
                    // Each window as one long pixel, then as above.
                    let (c, shape) = (self.a_shape.c, self.out_shape);
                    let pixel = window.h * window.w * c;
                    let (padded, width) = pad(a, self.a_shape, *window, shape, scratch);
                    let mut row = Vec::with_capacity(pixel * shape.w);
                    for (y, out) in out.chunks_exact_mut(shape.w * shape.c).enumerate() {
                        row.clear();
                        for x in 0..shape.w {
                            for ky in 0..window.h {
                                let line = (y * window.stride + ky) * width;
                                let at = (line + x * window.stride) * c;
                                row.extend_from_slice(&padded[at..at + window.w * c]);
                            }
                        }
                        pointwise::<FMA>(&row, pixel, weights, bias, out);
                    }
                }
            }
            Op::Depthwise {
                window,
                weights,
                bias,
            } => {
                let (padded, width) = pad(a, self.a_shape, *window, self.out_shape, scratch);
                depthwise::<FMA>(padded, width, *window, weights, bias, self.out_shape, out);
            }
            Op::Mean => {
                out.fill(0.0);
                for pixel in a.chunks_exact(out.len()) {
                    for (o, v) in out.iter_mut().zip(pixel) {
                        *o += v;
                    }
                }
                let n = (self.a_shape.h * self.a_shape.w) as f32;
                for o in out {
                    *o /= n;
                }
            }
            Op::Mul => {
                let b = &b[..self.b_shape.len()];
                for (out, a) in out.chunks_exact_mut(b.len()).zip(a.chunks_exact(b.len())) {
                    for ((o, a), b) in out.iter_mut().zip(a).zip(b) {
                        *o = a * b;
                    }
                }
            }
            Op::Add => {
                for ((o, a), b) in out.iter_mut().zip(a).zip(b) {
                    *o = a + b;
                }
            }
            Op::Resize => resize(a, self.a_shape, self.out_shape, out),
            Op::Double { weights, bias } => {
                let c = self.a_shape.c;
                let rows = a.chunks_exact(self.a_shape.w * c);
                for (row, out) in rows.zip(out.chunks_exact_mut(self.out_shape.w * 2)) {
                    let (upper, lower) = out.split_at_mut(self.out_shape.w);
                    for (out, weights) in [upper, lower].into_iter().zip(weights) {
                        let pairs = out.as_chunks_mut::<2>().0.iter_mut();
                        for (pixel, out) in row.chunks_exact(c).zip(pairs) {
                            for (o, w) in out.iter_mut().zip(weights) {
                                *o = dot(pixel, w) + bias;
                            }
                        }
                    }
                }
            }
            Op::Copy => out.copy_from_slice(a),
        }
    }
}

/// The inner loops by hand for CPUs with AVX2 and FMA: the compiler doesn't
/// reliably turn fused multiply-adds in loops into vectors.
#[cfg(target_arch = "x86_64")]
mod simd {
    use std::arch::x86_64::{
        _mm256_fmadd_ps, _mm256_loadu_ps, _mm256_set1_ps, _mm256_setzero_ps, _mm256_storeu_ps,
    };

    use super::LANES;

    /// For each of the `rows`: the sums of its values times their weights.
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    pub(super) fn sums<const N: usize>(
        rows: &[&[f32]; N],
        weights: &[[f32; LANES]],
    ) -> [[f32; LANES]; N] {
        let mut low = [_mm256_setzero_ps(); N];
        let mut high = [_mm256_setzero_ps(); N];
        for (i, weights) in weights.iter().enumerate() {
            // SAFETY: `weights` holds 16 values, 8 for each load.
            let (w0, w1) = unsafe {
                let w = weights.as_ptr();
                (_mm256_loadu_ps(w), _mm256_loadu_ps(w.add(8)))
            };
            for p in 0..N {
                let v = _mm256_set1_ps(rows[p][i]);
                low[p] = _mm256_fmadd_ps(v, w0, low[p]);
                high[p] = _mm256_fmadd_ps(v, w1, high[p]);
            }
        }
        let mut sums = [[0.0; LANES]; N];
        for p in 0..N {
            // SAFETY: `sums[p]` has room for 16 values, 8 for each store.
            unsafe {
                let to = sums[p].as_mut_ptr();
                _mm256_storeu_ps(to, low[p]);
                _mm256_storeu_ps(to.add(8), high[p]);
            }
        }
        sums
    }

    /// Adds `a` · `b` to `sums`, eight at a time (a multiple of 8 long).
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    pub(super) fn add_products(a: &[f32], b: &[f32], sums: &mut [f32]) {
        let (a, b) = (a.as_chunks::<8>().0, b.as_chunks::<8>().0);
        for ((a, b), s) in a.iter().zip(b).zip(sums.as_chunks_mut::<8>().0) {
            // SAFETY: each chunk is 8 values, as long as a load or store.
            unsafe {
                let sum = _mm256_fmadd_ps(
                    _mm256_loadu_ps(a.as_ptr()),
                    _mm256_loadu_ps(b.as_ptr()),
                    _mm256_loadu_ps(s.as_ptr()),
                );
                _mm256_storeu_ps(s.as_mut_ptr(), sum);
            }
        }
    }
}

/// The same for ARM, whose registers are half as wide.
#[cfg(target_arch = "aarch64")]
mod simd {
    use std::arch::aarch64::{vdupq_n_f32, vfmaq_f32, vfmaq_n_f32, vld1q_f32, vst1q_f32};

    use super::LANES;

    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn sums<const N: usize>(
        rows: &[&[f32]; N],
        weights: &[[f32; LANES]],
    ) -> [[f32; LANES]; N] {
        let mut parts = [[vdupq_n_f32(0.0); LANES / 4]; N];
        for (i, weights) in weights.iter().enumerate() {
            let weights = weights.as_chunks::<4>().0;
            // SAFETY: each chunk is 4 values, as long as a load.
            let w: [_; LANES / 4] =
                std::array::from_fn(|k| unsafe { vld1q_f32(weights[k].as_ptr()) });
            for p in 0..N {
                let v = rows[p][i];
                for k in 0..LANES / 4 {
                    parts[p][k] = vfmaq_n_f32(parts[p][k], w[k], v);
                }
            }
        }
        let mut sums = [[0.0; LANES]; N];
        for (sums, parts) in sums.iter_mut().zip(&parts) {
            for (to, part) in sums.as_chunks_mut::<4>().0.iter_mut().zip(parts) {
                // SAFETY: each chunk is 4 values, as long as a store.
                unsafe { vst1q_f32(to.as_mut_ptr(), *part) };
            }
        }
        sums
    }

    /// Four at a time.
    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn add_products(a: &[f32], b: &[f32], sums: &mut [f32]) {
        let (a, b) = (a.as_chunks::<4>().0, b.as_chunks::<4>().0);
        for ((a, b), s) in a.iter().zip(b).zip(sums.as_chunks_mut::<4>().0) {
            // SAFETY: each chunk is 4 values, as long as a load or store.
            unsafe {
                let (a, b) = (vld1q_f32(a.as_ptr()), vld1q_f32(b.as_ptr()));
                let sum = vfmaq_f32(vld1q_f32(s.as_ptr()), a, b);
                vst1q_f32(s.as_mut_ptr(), sum);
            }
        }
    }
}

/// Whether this CPU can do what [`simd`] needs.
fn is_fast() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("fma");
    // Every one that macOS runs on.
    #[cfg(target_arch = "aarch64")]
    return std::arch::is_aarch64_feature_detected!("neon");
}

/// Of a multiple of 8 values.
#[inline(always)]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0.0f32; 8];
    for (a, b) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        for i in 0..8 {
            sums[i] += a[i] * b[i];
        }
    }
    sums.iter().sum()
}

/// A 1×1 convolution over every pixel of `a` (`c` channels).
#[inline(always)]
fn pointwise<const FMA: bool>(
    a: &[f32],
    c: usize,
    weights: &[[f32; LANES]],
    bias: &[f32],
    out: &mut [f32],
) {
    // Several pixels at once: the additions of one pixel depend on each
    // other, so the CPU would wait for them.
    const TOGETHER: usize = 4;
    let n = bias.len();
    let mut inputs = a.chunks_exact(c * TOGETHER);
    let mut outputs = out.chunks_exact_mut(n * TOGETHER);
    for (a, out) in (&mut inputs).zip(&mut outputs) {
        pixels::<TOGETHER, FMA>(a, c, weights, bias, out);
    }
    let outputs = outputs.into_remainder().chunks_exact_mut(n);
    for (a, out) in inputs.remainder().chunks_exact(c).zip(outputs) {
        pixels::<1, FMA>(a, c, weights, bias, out);
    }
}

#[inline(always)]
fn pixels<const N: usize, const FMA: bool>(
    a: &[f32],
    c: usize,
    weights: &[[f32; LANES]],
    bias: &[f32],
    out: &mut [f32],
) {
    let n = bias.len();
    let rows: [&[f32]; N] = std::array::from_fn(|p| &a[p * c..(p + 1) * c]);
    for (panel, weights) in weights.chunks_exact(c).enumerate() {
        let sums = if FMA {
            // SAFETY: only compiled in for CPUs with these features.
            unsafe { simd::sums(&rows, weights) }
        } else {
            let mut sums = [[0.0f32; LANES]; N];
            for (i, weights) in weights.iter().enumerate() {
                for p in 0..N {
                    let v = rows[p][i];
                    for k in 0..LANES {
                        sums[p][k] += v * weights[k];
                    }
                }
            }
            sums
        };
        let from = panel * LANES;
        let to = (from + LANES).min(n);
        for (p, sums) in sums.iter().enumerate() {
            let out = &mut out[p * n + from..p * n + to];
            for ((o, s), b) in out.iter_mut().zip(sums).zip(&bias[from..to]) {
                *o = s + b;
            }
        }
    }
}

/// `a` with zeros around it as far as `window` reaches past the edges, and
/// its new width.
#[inline(always)]
fn pad<'a>(
    a: &[f32],
    shape: Shape,
    window: Window,
    out: Shape,
    scratch: &'a mut Vec<f32>,
) -> (&'a [f32], usize) {
    let width = (out.w - 1) * window.stride + window.w;
    let height = (out.h - 1) * window.stride + window.h;
    let width = width.max(window.left + shape.w);
    let height = height.max(window.top + shape.h);
    let c = shape.c;
    scratch.clear();
    scratch.resize(width * height * c, 0.0);
    for (y, row) in a.chunks_exact(shape.w * c).enumerate() {
        let at = ((y + window.top) * width + window.left) * c;
        scratch[at..at + row.len()].copy_from_slice(row);
    }
    (scratch, width)
}

#[inline(always)]
fn depthwise<const FMA: bool>(
    a: &[f32],
    width: usize,
    window: Window,
    weights: &[f32],
    bias: &[f32],
    shape: Shape,
    out: &mut [f32],
) {
    let c = shape.c;
    for (i, out) in out.chunks_exact_mut(c).enumerate() {
        let (y, x) = (i / shape.w, i % shape.w);
        let at = (y * window.stride * width + x * window.stride) * c;
        let mut from = 0;
        while from + 16 <= c {
            channels::<16, FMA>(&a[at..], width, window, weights, bias, from, out);
            from += 16;
        }
        // Channels come in multiples of 8 (checked when loading).
        if from < c {
            channels::<8, FMA>(&a[at..], width, window, weights, bias, from, out);
        }
    }
}

/// `N` channels of one pixel, from channel `from`.
#[inline(always)]
fn channels<const N: usize, const FMA: bool>(
    a: &[f32],
    width: usize,
    window: Window,
    weights: &[f32],
    bias: &[f32],
    from: usize,
    out: &mut [f32],
) {
    let c = bias.len();
    let mut sums = [0.0f32; N];
    sums.copy_from_slice(&bias[from..from + N]);
    for ky in 0..window.h {
        let a = &a[ky * width * c..][..window.w * c];
        let w = &weights[ky * window.w * c..][..window.w * c];
        for kx in 0..window.w {
            let a = &a[kx * c + from..][..N];
            let w = &w[kx * c + from..][..N];
            if FMA {
                // SAFETY: only compiled in for CPUs with these features.
                unsafe { simd::add_products(a, w, &mut sums) };
            } else {
                for i in 0..N {
                    sums[i] += a[i] * w[i];
                }
            }
        }
    }
    out[from..from + N].copy_from_slice(&sums);
}

#[inline(always)]
fn activate(kind: Activation, values: &mut [f32]) {
    match kind {
        Activation::None => {}
        Activation::Relu => {
            for v in values {
                *v = v.max(0.0);
            }
        }
        Activation::HardSwish => {
            for v in values {
                *v *= (*v + 3.0).clamp(0.0, 6.0) * (1.0 / 6.0);
            }
        }
        Activation::Sigmoid => {
            for v in values {
                *v = sigmoid(*v);
            }
        }
    }
}

/// 1 / (1 + e^-x) to about 1e-5, without a branch or a library call, so a
/// whole mask can be worked out in vectors.
#[inline(always)]
fn sigmoid(x: f32) -> f32 {
    // e^-x = 2^n · 2^r with n whole and r within ±0.5; 2^r as a Taylor
    // series. The +64 and -64 round toward the nearest whole number.
    let t = -x.clamp(-30.0, 30.0) * std::f32::consts::LOG2_E;
    let n = (t + 64.5) as i32 - 64;
    let r = (t - n as f32) * std::f32::consts::LN_2;
    let p = 1.0 + r * (1.0 + r * (0.5 + r * (1.0 / 6.0 + r * (1.0 / 24.0 + r * (1.0 / 120.0)))));
    let e = p * f32::from_bits(((n + 127) << 23) as u32);
    1.0 / (1.0 + e)
}

#[inline(always)]
fn resize(a: &[f32], from: Shape, to: Shape, out: &mut [f32]) {
    /// The two places to mix for `i`, and how much of the second.
    #[inline(always)]
    fn place(i: usize, from: usize, to: usize) -> (usize, usize, f32) {
        let at = (i as f32 + 0.5) * from as f32 / to as f32 - 0.5;
        let low = at.floor();
        let part = at - low;
        let last = from as i32 - 1;
        let low = low as i32;
        (
            low.clamp(0, last) as usize,
            (low + 1).clamp(0, last) as usize,
            part,
        )
    }
    let c = from.c;
    let row = |y: usize| &a[y * from.w * c..(y + 1) * from.w * c];
    for (y, out) in out.chunks_exact_mut(to.w * c).enumerate() {
        let (y0, y1, ty) = place(y, from.h, to.h);
        let (upper, lower) = (row(y0), row(y1));
        for (x, out) in out.chunks_exact_mut(c).enumerate() {
            let (x0, x1, tx) = place(x, from.w, to.w);
            let (a, b) = (&upper[x0 * c..][..c], &upper[x1 * c..][..c]);
            let (d, e) = (&lower[x0 * c..][..c], &lower[x1 * c..][..c]);
            for i in 0..c {
                let top = a[i] + (b[i] - a[i]) * tx;
                let bottom = d[i] + (e[i] - d[i]) * tx;
                out[i] = top + (bottom - top) * ty;
            }
        }
    }
}

// --- The file ----------------------------------------------------------------------

/// Reads a FlatBuffers file: tables of optional fields, found through
/// offsets. Every read is checked; `None` means the file is broken.
#[derive(Clone, Copy)]
struct File<'a>(&'a [u8]);

impl<'a> File<'a> {
    fn u32(self, at: usize) -> Option<usize> {
        let bytes = self.0.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize)
    }

    fn i32(self, at: usize) -> Option<i32> {
        Some(self.u32(at)? as u32 as i32)
    }

    fn u16(self, at: usize) -> Option<usize> {
        let bytes = self.0.get(at..at.checked_add(2)?)?;
        Some(usize::from(u16::from_le_bytes(bytes.try_into().ok()?)))
    }

    /// Where the offset at `at` leads.
    fn follow(self, at: usize) -> Option<usize> {
        at.checked_add(self.u32(at)?)
    }

    /// Where field `index` of the table at `table` is; `Some(None)` if the
    /// table leaves it out (it has its default then).
    fn field(self, table: usize, index: usize) -> Option<Option<usize>> {
        let list = usize::try_from(table as i64 - i64::from(self.i32(table)?)).ok()?;
        let slot = 4 + 2 * index;
        if slot + 2 > self.u16(list)? {
            return Some(None);
        }
        let offset = self.u16(list + slot)?;
        Some((offset != 0).then_some(table + offset))
    }

    fn byte(self, table: usize, index: usize) -> Option<u8> {
        match self.field(table, index)? {
            Some(at) => self.0.get(at).copied(),
            None => Some(0),
        }
    }

    fn number(self, table: usize, index: usize) -> Option<i32> {
        match self.field(table, index)? {
            Some(at) => self.i32(at),
            None => Some(0),
        }
    }

    /// The bytes of the vector in a field, `size` bytes per entry; empty if
    /// it is left out.
    fn vector(self, table: usize, index: usize, size: usize) -> Option<&'a [u8]> {
        let Some(at) = self.field(table, index)? else {
            return Some(&[]);
        };
        let at = self.follow(at)?;
        let len = self.u32(at)?.checked_mul(size)?;
        self.0.get(at + 4..(at + 4).checked_add(len)?)
    }

    fn numbers(self, table: usize, index: usize) -> Option<Vec<i32>> {
        let bytes = self.vector(table, index, 4)?;
        let (numbers, _) = bytes.as_chunks::<4>();
        Some(numbers.iter().map(|b| i32::from_le_bytes(*b)).collect())
    }

    /// The tables listed in a field.
    fn tables(self, table: usize, index: usize) -> Option<Vec<usize>> {
        let Some(at) = self.field(table, index)? else {
            return Some(Vec::new());
        };
        let at = self.follow(at)?;
        (0..self.u32(at)?)
            .map(|i| self.follow(at + 4 + 4 * i))
            .collect()
    }
}

/// The operators the models use, by their number in the TensorFlow Lite
/// schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Add,
    Conv,
    Depthwise,
    Dequantize,
    Logistic,
    Mul,
    Relu,
    Resize,
    /// Over the whole picture; an "average pool" with a window as large
    /// does the same.
    Mean,
    HardSwish,
    /// MediaPipe's own "Convolution2DTransposeBias".
    TransposedConv,
}

struct Tensor {
    shape: Vec<usize>,
    /// The values of a constant.
    values: Vec<f32>,
}

struct Node {
    kind: Kind,
    inputs: Vec<usize>,
    output: usize,
    /// Its options as numbers: padding (0 = same), strides and so on.
    options: [i32; 4],
}

struct Model {
    tensors: Vec<Tensor>,
    nodes: Vec<Node>,
    input: usize,
    output: usize,
}

impl Model {
    fn read(bytes: &[u8]) -> Option<Self> {
        let file = File(bytes);
        if bytes.get(4..8)? != b"TFL3" {
            return None;
        }
        let root = file.follow(0)?;
        let codes = (file.tables(root, 1)?.into_iter())
            .map(|code| {
                let custom = file.vector(code, 1, 1)?;
                let number = i32::from(file.byte(code, 0)?).max(file.number(code, 3)?);
                Some(match number {
                    0 => Kind::Add,
                    1 => Kind::Mean,
                    3 => Kind::Conv,
                    4 => Kind::Depthwise,
                    6 => Kind::Dequantize,
                    14 => Kind::Logistic,
                    18 => Kind::Mul,
                    19 => Kind::Relu,
                    23 => Kind::Resize,
                    32 if custom == b"Convolution2DTransposeBias" => Kind::TransposedConv,
                    40 => Kind::Mean,
                    117 => Kind::HardSwish,
                    _ => return None,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let buffers = file.tables(root, 4)?;
        let graph = *file.tables(root, 2)?.first()?;
        let tensors = (file.tables(graph, 0)?.into_iter())
            .map(|tensor| {
                let shape = (file.numbers(tensor, 0)?.into_iter())
                    .map(|n| usize::try_from(n).ok())
                    .collect::<Option<Vec<_>>>()?;
                let buffer = usize::try_from(file.number(tensor, 2)?).ok()?;
                let data = file.vector(*buffers.get(buffer)?, 0, 1)?;
                let values = match file.byte(tensor, 1)? {
                    0 => (data.as_chunks::<4>().0.iter())
                        .map(|b| f32::from_le_bytes(*b))
                        .collect(),
                    1 => (data.as_chunks::<2>().0.iter())
                        .map(|b| half(u16::from_le_bytes(*b)))
                        .collect(),
                    // The axes and sizes are clear from the shapes.
                    _ => Vec::new(),
                };
                Some(Tensor { shape, values })
            })
            .collect::<Option<Vec<_>>>()?;
        let index = |n: &i32| usize::try_from(*n).ok().filter(|&n| n < tensors.len());
        let nodes = (file.tables(graph, 3)?.into_iter())
            .map(|op| {
                let code = usize::try_from(file.number(op, 0)?).ok()?;
                let kind = *codes.get(code)?;
                let inputs = file.numbers(op, 1)?;
                let mut options = [0; 4];
                if let Some(at) = file.field(op, 4)? {
                    let table = file.follow(at)?;
                    options[0] = i32::from(file.byte(table, 0)?);
                    if matches!(kind, Kind::Conv | Kind::Depthwise) {
                        options[1] = file.number(table, 1)?;
                        options[2] = file.number(table, 2)?;
                    }
                    if kind == Kind::Resize {
                        options[3] = i32::from(file.byte(table, 3)?);
                    }
                }
                Some(Node {
                    kind,
                    inputs: inputs.iter().map(index).collect::<Option<_>>()?,
                    output: index(file.numbers(op, 2)?.first()?)?,
                    options,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            input: index(file.numbers(graph, 1)?.first()?)?,
            output: index(file.numbers(graph, 2)?.first()?)?,
            tensors,
            nodes,
        })
    }

    fn shape(&self, tensor: usize) -> Result<Shape, &'static str> {
        match *self.tensors[tensor].shape {
            [1, h, w, c] if h * w * c > 0 => Ok(Shape { h, w, c }),
            _ => Err("a tensor of an unexpected shape"),
        }
    }

    fn compile(mut self) -> Result<Net, &'static str> {
        // Half-precision weights are widened by an operator of their own;
        // reading them did that already.
        for node in &self.nodes {
            if node.kind == Kind::Dequantize {
                let from = *node.inputs.first().ok_or("an operator without input")?;
                self.tensors[node.output].values = std::mem::take(&mut self.tensors[from].values);
            }
        }
        let nodes = std::mem::take(&mut self.nodes);
        let nodes: Vec<Node> = (nodes.into_iter())
            .filter(|n| n.kind != Kind::Dequantize)
            .collect();
        let uses = |tensor: usize| {
            nodes.iter().filter(|n| n.inputs.contains(&tensor)).count()
                + usize::from(tensor == self.output)
        };

        // One step per operator, an activation joined to the step before.
        let mut steps: Vec<(Step, usize, usize, usize)> = Vec::new();
        for node in &nodes {
            let then = match node.kind {
                Kind::Relu => Activation::Relu,
                Kind::HardSwish => Activation::HardSwish,
                Kind::Logistic => Activation::Sigmoid,
                _ => Activation::None,
            };
            let input = |i: usize| node.inputs.get(i).copied().ok_or("an operator lacks input");
            let a = input(0)?;
            if then != Activation::None
                && uses(a) == 1
                && let Some((step, _, _, out)) = steps.last_mut()
                && *out == a
                && step.then == Activation::None
            {
                step.then = then;
                *out = node.output;
                continue;
            }
            let (a_shape, out_shape) = (self.shape(a)?, self.shape(node.output)?);
            let mut b = a;
            let op = match node.kind {
                Kind::Conv | Kind::Depthwise => self.convolution(node, a_shape, out_shape)?,
                Kind::TransposedConv => self.doubling(node, a_shape, out_shape)?,
                Kind::Mean
                    if out_shape
                        == (Shape {
                            h: 1,
                            w: 1,
                            ..a_shape
                        }) =>
                {
                    Op::Mean
                }
                Kind::Resize if node.options[3] != 0 && a_shape.c == out_shape.c => Op::Resize,
                Kind::Add | Kind::Mul => {
                    b = input(1)?;
                    let b_shape = self.shape(b)?;
                    let per_channel = Shape {
                        h: 1,
                        w: 1,
                        ..a_shape
                    };
                    let add = node.kind == Kind::Add;
                    if a_shape != out_shape
                        || (b_shape != a_shape && (add || b_shape != per_channel))
                        || node.options[0] != 0
                    {
                        return Err("an addition or product of unexpected shapes");
                    }
                    if add { Op::Add } else { Op::Mul }
                }
                _ if then != Activation::None && a_shape == out_shape => Op::Copy,
                _ => return Err("an operator used in an unexpected way"),
            };
            let step = Step {
                op,
                then,
                a: 0,
                b: 0,
                out: 0,
                a_shape,
                b_shape: self.shape(b)?,
                out_shape,
            };
            steps.push((step, a, b, node.output));
        }

        // Buffers are used again once nothing reads them any more, so the
        // work stays in the CPU's cache.
        let mut buffers: Vec<Vec<f32>> = Vec::new();
        let mut free: Vec<usize> = Vec::new();
        let mut place = vec![None; self.tensors.len()];
        let input = self.shape(self.input)?;
        if input.c != 3 {
            return Err("the model doesn't take a colour picture");
        }
        buffers.push(vec![0.0; input.len()]);
        place[self.input] = Some(0);
        for i in 0..steps.len() {
            let (_, a, b, out) = steps[i];
            let len = steps[i].0.out_shape.len();
            // The smallest free one that is large enough, else the largest.
            free.sort_by_key(|&f: &usize| buffers[f].len());
            let found =
                (free.iter().position(|&f| buffers[f].len() >= len)).or(free.len().checked_sub(1));
            let own = match found {
                Some(at) => free.remove(at),
                None => {
                    buffers.push(Vec::new());
                    buffers.len() - 1
                }
            };
            if buffers[own].len() < len {
                buffers[own].resize(len, 0.0);
            }
            place[out] = Some(own);
            let step = &mut steps[i].0;
            step.a = place[a].ok_or("an operator reads what isn't there yet")?;
            step.b = place[b].ok_or("an operator reads what isn't there yet")?;
            step.out = own;
            for tensor in [a, b] {
                let later = steps[i + 1..]
                    .iter()
                    .any(|(_, a, b, _)| *a == tensor || *b == tensor);
                // The input's buffer keeps the picture.
                if !later
                    && tensor != self.input
                    && let Some(f) = place[tensor]
                    && !free.contains(&f)
                {
                    free.push(f);
                }
            }
        }
        let output = place[self.output].ok_or("the model has no output")?;
        if self.shape(self.output)? != (Shape { c: 1, ..input }) {
            return Err("the mask hasn't the picture's size");
        }
        Ok(Net {
            steps: steps.into_iter().map(|(step, ..)| step).collect(),
            buffers,
            scratch: Vec::new(),
            input: 0,
            output,
            width: input.w,
            height: input.h,
            fast: is_fast(),
        })
    }

    /// The weights and bias of a filter, checked against its shape.
    fn weights(&self, node: &Node, outputs: usize) -> Result<(&Tensor, Vec<f32>), &'static str> {
        let [_, weights, bias] = node.inputs[..] else {
            return Err("a filter without weights or bias");
        };
        let (weights, bias) = (&self.tensors[weights], &self.tensors[bias]);
        if weights.shape.len() != 4
            || weights.values.len() != weights.shape.iter().product::<usize>()
            || bias.values.len() != outputs
        {
            return Err("a filter whose weights don't fit");
        }
        Ok((weights, bias.values.clone()))
    }

    fn convolution(&self, node: &Node, a: Shape, out: Shape) -> Result<Op, &'static str> {
        let (tensor, bias) = self.weights(node, out.c)?;
        let (h, w) = (tensor.shape[1], tensor.shape[2]);
        let [padding, stride_x, stride_y, _] = node.options;
        let stride = usize::try_from(stride_x).unwrap_or(0);
        // "Valid" padding (1) is the same as "same" for a 1×1 filter.
        if stride == 0
            || stride_x != stride_y
            || (padding != 0 && (h, w) != (1, 1))
            || out.h != a.h.div_ceil(stride)
            || out.w != a.w.div_ceil(stride)
        {
            return Err("a filter with unexpected steps");
        }
        let before = |size: usize, from: usize, to: usize| {
            ((to - 1) * stride + size).saturating_sub(from) / 2
        };
        let window = Window {
            h,
            w,
            stride,
            top: before(h, a.h, out.h),
            left: before(w, a.w, out.w),
        };
        if node.kind == Kind::Depthwise {
            if tensor.shape != [1, h, w, a.c] || a.c != out.c || !a.c.is_multiple_of(8) {
                return Err("a filter whose weights don't fit");
            }
            return Ok(Op::Depthwise {
                window,
                weights: tensor.values.clone(),
                bias,
            });
        }
        if tensor.shape != [out.c, h, w, a.c] {
            return Err("a filter whose weights don't fit");
        }
        let inputs = h * w * a.c;
        let mut weights = vec![[0.0; LANES]; out.c.div_ceil(LANES) * inputs];
        for (o, row) in tensor.values.chunks_exact(inputs).enumerate() {
            for (i, v) in row.iter().enumerate() {
                weights[o / LANES * inputs + i][o % LANES] = *v;
            }
        }
        Ok(Op::Conv {
            window,
            weights,
            bias,
        })
    }

    fn doubling(&self, node: &Node, a: Shape, out: Shape) -> Result<Op, &'static str> {
        let (tensor, bias) = self.weights(node, 1)?;
        if tensor.shape != [1, 2, 2, a.c]
            || !a.c.is_multiple_of(8)
            || (out.h, out.w, out.c) != (a.h * 2, a.w * 2, 1)
        {
            return Err("a last filter of an unexpected shape");
        }
        let part = |y: usize, x: usize| tensor.values[(y * 2 + x) * a.c..][..a.c].to_vec();
        Ok(Op::Double {
            weights: [[part(0, 0), part(0, 1)], [part(1, 0), part(1, 1)]],
            bias: bias[0],
        })
    }
}

/// A half-precision number.
fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from(bits >> 10 & 0x1f);
    let fraction = f32::from(bits & 0x3ff) / 1024.0;
    match exponent {
        0 => sign * fraction * 2f32.powi(-14),
        31 if fraction == 0.0 => sign * f32::INFINITY,
        31 => f32::NAN,
        _ => sign * (1.0 + fraction) * 2f32.powi(exponent - 15),
    }
}
