//! Chat images (emotes and badges): downloaded once, decoded to RGBA
//! frames. Animated GIF and WebP keep every frame. Decoded pictures are
//! kept up to [`MEMORY_BUDGET`] (least recently used go first), the
//! downloaded files on disk up to [`DISK_BUDGET`].
//!
//! A URL ending in [`STILL`] asks for the first frame only, one ending in
//! [`SMALL`] for a picture at most [`SMALL_SIDE`] pixels (the emote
//! picker); both share the downloaded file with the URL without them.
//!
//! The newest request is served first: what just came into view loads
//! before what scrolled away.

use std::io::{Cursor, Read};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, ImageFormat, RgbaImage};

use crate::cache::{DiskCache, Lru};

/// Largest image accepted, in bytes.
const MAX_BYTES: u64 = 4 << 20;
/// Most frames kept of an animation.
const MAX_FRAMES: usize = 300;
/// Largest side kept, in pixels (emotes are at most 128).
const MAX_SIDE: u32 = 256;
/// Parallel downloads.
const WORKERS: usize = 8;
/// Largest side of a [`SMALL`] picture, in pixels (twice the picker's
/// emote, for sharp pictures on high-DPI screens).
pub const SMALL_SIDE: u32 = 64;
/// Decoded pictures kept in memory, in bytes.
pub const MEMORY_BUDGET: u64 = 64 << 20;
/// Downloaded files kept on disk, in bytes.
pub const DISK_BUDGET: u64 = 50 << 20;
/// The URL fragment that asks for a still picture.
pub const STILL: &str = "#still";
/// The URL fragment that asks for a small picture (animated if it is).
pub const SMALL: &str = "#small";

/// A decoded picture: one frame, or an animation.
#[derive(Debug)]
pub struct Frames {
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA, `width * height * 4` bytes each.
    pub frames: Vec<Vec<u8>>,
    /// How long each frame shows, in milliseconds.
    pub delays_ms: Vec<u32>,
}

impl Frames {
    /// The decoded size in bytes.
    pub fn bytes(&self) -> u64 {
        self.frames.iter().map(|f| f.len() as u64).sum()
    }

    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    /// One whole loop, in milliseconds (at least 1).
    pub fn loop_ms(&self) -> u64 {
        self.delays_ms
            .iter()
            .map(|&d| u64::from(d))
            .sum::<u64>()
            .max(1)
    }

    /// The frame showing `ms` milliseconds into the animation.
    pub fn frame_at(&self, ms: u64) -> &[u8] {
        let mut t = ms % self.loop_ms();
        for (frame, &delay) in self.frames.iter().zip(&self.delays_ms) {
            if t < u64::from(delay) {
                return frame;
            }
            t -= u64::from(delay);
        }
        &self.frames[0]
    }
}

/// An image that may still be downloading.
#[derive(Debug)]
pub struct RemoteImage {
    url: String,
    /// `Some(None)` once it failed.
    state: OnceLock<Option<Arc<Frames>>>,
}

impl RemoteImage {
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The picture, once it is loaded.
    pub fn frames(&self) -> Option<Arc<Frames>> {
        self.state.get().cloned().flatten()
    }

    /// Whether it finished loading, or failed.
    pub fn is_done(&self) -> bool {
        self.state.get().is_some()
    }
}

type Listener = Box<dyn Fn(&Arc<RemoteImage>) + Send + Sync>;

/// Downloads and keeps chat images. Shared by the chat panel and the chat
/// on stream.
pub struct ImageStore {
    images: Arc<Mutex<Lru<Arc<RemoteImage>>>>,
    shared: Arc<Shared>,
    listeners: Arc<Mutex<Vec<Listener>>>,
}

/// The images waiting for a download thread, newest last.
#[derive(Default)]
struct Queue {
    waiting: Vec<Arc<RemoteImage>>,
    /// The store is gone: the threads end.
    closed: bool,
}

/// What the download threads share.
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    listeners: Arc<Mutex<Vec<Listener>>>,
    images: Arc<Mutex<Lru<Arc<RemoteImage>>>>,
    disk: Option<DiskCache>,
}

impl ImageStore {
    /// A store without a disk cache.
    pub fn new() -> Arc<Self> {
        Self::with_cache(None)
    }

    /// A store that keeps downloaded files in `dir` (made when needed).
    pub fn with_cache(dir: Option<PathBuf>) -> Arc<Self> {
        let listeners: Arc<Mutex<Vec<Listener>>> = Arc::default();
        let images = Arc::new(Mutex::new(Lru::new(MEMORY_BUDGET)));
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            wake: Condvar::new(),
            listeners: listeners.clone(),
            images: images.clone(),
            disk: dir.map(|dir| DiskCache::new(dir, DISK_BUDGET)),
        });
        for i in 0..WORKERS {
            let shared = shared.clone();
            let _ = std::thread::Builder::new()
                .name(format!("Chat images {i}"))
                .spawn(move || work(&shared));
        }
        Arc::new(Self {
            images,
            shared,
            listeners,
        })
    }

    /// The image at `url` (https only), downloading it the first time.
    pub fn get(&self, url: &str) -> Arc<RemoteImage> {
        let Ok(mut images) = self.images.lock() else {
            return failed(url);
        };
        if let Some(image) = images.get(url) {
            return image.clone();
        }
        let image = Arc::new(RemoteImage {
            url: url.to_owned(),
            state: OnceLock::new(),
        });
        images.insert(url, image.clone(), 0);
        if !url.starts_with("https://") {
            let _ = image.state.set(None);
        } else if let Ok(mut queue) = self.shared.queue.lock() {
            queue.waiting.push(image.clone());
            self.shared.wake.notify_one();
        }
        image
    }

    /// Calls `listener` on a download thread whenever an image finished
    /// loading (or failed).
    pub fn on_loaded(&self, listener: impl Fn(&Arc<RemoteImage>) + Send + Sync + 'static) {
        if let Ok(mut listeners) = self.listeners.lock() {
            listeners.push(Box::new(listener));
        }
    }
}

impl Drop for ImageStore {
    fn drop(&mut self) {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.closed = true;
        }
        self.shared.wake.notify_all();
    }
}

/// The next image to load, the newest first; `None` once the store is gone.
fn next(shared: &Shared) -> Option<Arc<RemoteImage>> {
    let mut queue = shared.queue.lock().ok()?;
    loop {
        if queue.closed {
            return None;
        }
        if let Some(image) = queue.waiting.pop() {
            return Some(image);
        }
        queue = shared.wake.wait(queue).ok()?;
    }
}

fn failed(url: &str) -> Arc<RemoteImage> {
    let image = RemoteImage {
        url: url.to_owned(),
        state: OnceLock::new(),
    };
    let _ = image.state.set(None);
    Arc::new(image)
}

fn work(shared: &Shared) {
    let agent = crate::net::agent();
    loop {
        let Some(image) = next(shared) else {
            return;
        };
        let (url, fit) = Fit::of(&image.url);
        let cached = shared.disk.as_ref().and_then(|disk| disk.read(url));
        let from_disk = cached.is_some();
        let frames = cached.or_else(|| download(&agent, url)).and_then(|bytes| {
            match decode_with(&bytes, fit) {
                Ok(frames) => {
                    if !from_disk && let Some(disk) = &shared.disk {
                        disk.write(url, &bytes);
                    }
                    Some(Arc::new(frames))
                }
                Err(e) => {
                    log::debug!("chat image could not be decoded: {e}");
                    None
                }
            }
        });
        let cost = frames.as_ref().map_or(0, |f| f.bytes());
        let _ = image.state.set(frames);
        if let Ok(mut images) = shared.images.lock() {
            images.set_cost(&image.url, cost);
        }
        if let Ok(listeners) = shared.listeners.lock() {
            for listener in listeners.iter() {
                listener(&image);
            }
        }
    }
}

fn download(agent: &ureq::Agent, url: &str) -> Option<Vec<u8>> {
    let response = agent.get(url).call().ok()?;
    if response.status() != 200 {
        log::debug!("chat image: HTTP {}", response.status());
        return None;
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

/// How a picture is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    /// Every frame, at most [`MAX_SIDE`].
    Full,
    /// The first frame only.
    Still,
    /// Every frame, at most [`SMALL_SIDE`].
    Small,
    /// Every frame, at most this many pixels a side.
    Sized(u32),
}

impl Fit {
    /// The address to download and how to keep the picture.
    fn of(url: &str) -> (&str, Self) {
        if let Some(url) = url.strip_suffix(STILL) {
            (url, Self::Still)
        } else if let Some(url) = url.strip_suffix(SMALL) {
            (url, Self::Small)
        } else {
            (url, Self::Full)
        }
    }

    fn side(self) -> u32 {
        match self {
            Self::Small => SMALL_SIDE,
            Self::Sized(side) => side.max(1),
            Self::Full | Self::Still => MAX_SIDE,
        }
    }
}

/// Decodes PNG, JPEG, GIF or WebP, every frame of an animation.
pub fn decode(bytes: &[u8]) -> Result<Frames, String> {
    decode_with(bytes, Fit::Full)
}

/// Decodes PNG, JPEG, GIF or WebP like [`decode`], scaled down to at most
/// `side` pixels a side (local pictures shown big, e.g. a PNGTuber).
pub fn decode_sized(bytes: &[u8], side: u32) -> Result<Frames, String> {
    decode_with(bytes, Fit::Sized(side))
}

/// Decodes a picture as `fit` asks.
fn decode_with(bytes: &[u8], fit: Fit) -> Result<Frames, String> {
    let format = image::guess_format(bytes).map_err(|e| e.to_string())?;
    let animation = match format {
        _ if fit == Fit::Still => None,
        ImageFormat::Gif => {
            let decoder = GifDecoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
            Some(decoder.into_frames())
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
            decoder.has_animation().then(|| decoder.into_frames())
        }
        _ => None,
    };
    let mut images: Vec<(RgbaImage, u32)> = Vec::new();
    if let Some(frames) = animation {
        for frame in frames.take(MAX_FRAMES) {
            let frame = frame.map_err(|e| e.to_string())?;
            let (num, den) = frame.delay().numer_denom_ms();
            let ms = num.checked_div(den).unwrap_or(0);
            // Like browsers: very short delays mean "as fast as allowed".
            let ms = if ms <= 10 { 100 } else { ms };
            images.push((frame.into_buffer(), ms));
        }
    }
    if images.is_empty() {
        let image = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
        images.push((image.into_rgba8(), 0));
    }
    let (width, height) = images[0].0.dimensions();
    if width == 0
        || height == 0
        || width > fit.side().max(MAX_SIDE) * 4
        || height > fit.side().max(MAX_SIDE) * 4
    {
        return Err(format!("unexpected size {width}x{height}"));
    }
    let images: Vec<(RgbaImage, u32)> = images
        .into_iter()
        .filter(|(i, _)| i.dimensions() == (width, height))
        .map(|(i, ms)| (shrink(i, fit.side()), ms))
        .collect();
    let (width, height) = images[0].0.dimensions();
    Ok(Frames {
        width,
        height,
        delays_ms: images.iter().map(|(_, ms)| *ms).collect(),
        frames: images.into_iter().map(|(i, _)| i.into_raw()).collect(),
    })
}

/// Scales pictures larger than `side` down.
fn shrink(image: RgbaImage, side: u32) -> RgbaImage {
    let (w, h) = image.dimensions();
    if w <= side && h <= side {
        return image;
    }
    let scale = f64::from(side) / f64::from(w.max(h));
    let (nw, nh) = (
        ((f64::from(w) * scale) as u32).max(1),
        ((f64::from(h) * scale) as u32).max(1),
    );
    image::imageops::resize(&image, nw, nh, image::imageops::FilterType::Triangle)
}

/// For tests: an image that is already loaded.
pub fn loaded(url: &str, frames: Frames) -> Arc<RemoteImage> {
    let image = RemoteImage {
        url: url.to_owned(),
        state: OnceLock::new(),
    };
    let _ = image.state.set(Some(Arc::new(frames)));
    Arc::new(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let image = RgbaImage::from_pixel(w, h, image::Rgba([255, 0, 0, 128]));
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn decodes_and_shrinks() {
        let f = decode(&png(28, 28)).unwrap();
        assert_eq!((f.width, f.height, f.frames.len()), (28, 28, 1));
        assert_eq!(&f.frames[0][..4], &[255, 0, 0, 128]);
        assert!(!f.is_animated());
        let big = decode(&png(512, 256)).unwrap();
        assert_eq!((big.width, big.height), (256, 128));
        assert!(decode(b"not an image").is_err());
    }

    #[test]
    fn still_keeps_the_first_frame() {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame};
        let mut gif = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut gif);
            for value in [10u8, 200] {
                let frame = Frame::from_parts(
                    RgbaImage::from_pixel(4, 4, image::Rgba([value, 0, 0, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                );
                encoder.encode_frame(frame).unwrap();
            }
        }
        let all = decode(&gif).unwrap();
        assert_eq!(all.frames.len(), 2);
        assert_eq!(all.bytes(), 2 * 4 * 4 * 4);
        let still = decode_with(&gif, Fit::Still).unwrap();
        assert_eq!(still.frames.len(), 1);
        assert!(!still.is_animated());
        assert_eq!(still.frames[0][0], all.frames[0][0]);
        // Small keeps the animation.
        assert_eq!(decode_with(&gif, Fit::Small).unwrap().frames.len(), 2);
    }

    #[test]
    fn small_shrinks_and_fragments_are_read() {
        let small = decode_with(&png(128, 64), Fit::Small).unwrap();
        assert_eq!((small.width, small.height), (64, 32));
        assert_eq!(Fit::of("https://a/b#small"), ("https://a/b", Fit::Small));
        assert_eq!(Fit::of("https://a/b#still"), ("https://a/b", Fit::Still));
        assert_eq!(Fit::of("https://a/b"), ("https://a/b", Fit::Full));
        let big = decode_sized(&png(1000, 500), 600).unwrap();
        assert_eq!((big.width, big.height), (600, 300));
    }

    #[test]
    fn animation_timing() {
        let f = Frames {
            width: 1,
            height: 1,
            frames: vec![vec![1; 4], vec![2; 4]],
            delays_ms: vec![100, 50],
        };
        assert_eq!(f.loop_ms(), 150);
        assert_eq!(f.frame_at(0)[0], 1);
        assert_eq!(f.frame_at(120)[0], 2);
        assert_eq!(f.frame_at(160)[0], 1);
    }
}
