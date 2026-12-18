//! Chat images (emotes and badges): downloaded once, decoded to RGBA
//! frames, kept for the session. Animated GIF and WebP keep every frame.

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, ImageFormat, RgbaImage};

/// Largest image accepted, in bytes.
const MAX_BYTES: u64 = 4 << 20;
/// Most frames kept of an animation.
const MAX_FRAMES: usize = 300;
/// Largest side kept, in pixels (emotes are at most 128).
const MAX_SIDE: u32 = 256;
/// Parallel downloads.
const WORKERS: usize = 4;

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
    images: Mutex<HashMap<String, Arc<RemoteImage>>>,
    queue: Mutex<Sender<Arc<RemoteImage>>>,
    listeners: Arc<Mutex<Vec<Listener>>>,
}

impl ImageStore {
    pub fn new() -> Arc<Self> {
        let (queue, rx) = mpsc::channel::<Arc<RemoteImage>>();
        let rx = Arc::new(Mutex::new(rx));
        let listeners: Arc<Mutex<Vec<Listener>>> = Arc::default();
        for i in 0..WORKERS {
            let rx = rx.clone();
            let listeners = listeners.clone();
            let _ = std::thread::Builder::new()
                .name(format!("Chat images {i}"))
                .spawn(move || work(&rx, &listeners));
        }
        Arc::new(Self {
            images: Mutex::default(),
            queue: Mutex::new(queue),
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
        images.insert(url.to_owned(), image.clone());
        if !url.starts_with("https://") {
            let _ = image.state.set(None);
        } else if let Ok(queue) = self.queue.lock() {
            let _ = queue.send(image.clone());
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

fn failed(url: &str) -> Arc<RemoteImage> {
    let image = RemoteImage {
        url: url.to_owned(),
        state: OnceLock::new(),
    };
    let _ = image.state.set(None);
    Arc::new(image)
}

fn work(rx: &Mutex<Receiver<Arc<RemoteImage>>>, listeners: &Mutex<Vec<Listener>>) {
    let agent = crate::net::agent();
    loop {
        let next = rx.lock().ok().and_then(|rx| rx.recv().ok());
        let Some(image) = next else {
            return;
        };
        let frames = download(&agent, &image.url).and_then(|bytes| match decode(&bytes) {
            Ok(frames) => Some(Arc::new(frames)),
            Err(e) => {
                log::debug!("chat image could not be decoded: {e}");
                None
            }
        });
        let _ = image.state.set(frames);
        if let Ok(listeners) = listeners.lock() {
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

/// Decodes PNG, JPEG, GIF or WebP, every frame of an animation.
pub fn decode(bytes: &[u8]) -> Result<Frames, String> {
    let format = image::guess_format(bytes).map_err(|e| e.to_string())?;
    let animation = match format {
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
    if width == 0 || height == 0 || width > MAX_SIDE * 4 || height > MAX_SIDE * 4 {
        return Err(format!("unexpected size {width}x{height}"));
    }
    let images: Vec<(RgbaImage, u32)> = images
        .into_iter()
        .filter(|(i, _)| i.dimensions() == (width, height))
        .map(|(i, ms)| (shrink(i), ms))
        .collect();
    let (width, height) = images[0].0.dimensions();
    Ok(Frames {
        width,
        height,
        delays_ms: images.iter().map(|(_, ms)| *ms).collect(),
        frames: images.into_iter().map(|(i, _)| i.into_raw()).collect(),
    })
}

/// Scales pictures larger than [`MAX_SIDE`] down.
fn shrink(image: RgbaImage) -> RgbaImage {
    let (w, h) = image.dimensions();
    if w <= MAX_SIDE && h <= MAX_SIDE {
        return image;
    }
    let scale = f64::from(MAX_SIDE) / f64::from(w.max(h));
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
