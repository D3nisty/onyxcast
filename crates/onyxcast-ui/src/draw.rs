//! Drawing for the sources Onyxcast paints itself (chat, Now Playing,
//! PNGTuber, captions): straight-alpha RGBA canvases, shapes and text from the
//! fonts of Windows or macOS.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::OnceLock;

use onyxcast_core::Frame;

// --- Fonts ---------------------------------------------------------------------

/// The regular font first, then fallbacks for other scripts and symbols.
/// `#1` is the second font of a collection.
#[cfg(target_os = "macos")]
const REGULAR_FONTS: [&str; 7] = [
    "HelveticaNeue.ttc",
    "Supplemental/Arial Unicode.ttf",
    "Apple Symbols.ttf",
    "Hiragino Sans GB.ttc",
    "AppleSDGothicNeo.ttc",
    "Kohinoor.ttc",
    "GeezaPro.ttc",
];
#[cfg(target_os = "macos")]
const BOLD_FONT: &str = "HelveticaNeue.ttc#1";

#[cfg(windows)]
const BOLD_FONT: &str = "segoeuib.ttf";
#[cfg(windows)]
const REGULAR_FONTS: [&str; 7] = [
    "segoeui.ttf",
    "seguisym.ttf",
    "seguiemj.ttf",
    "msyh.ttc",
    "YuGothR.ttc",
    "malgun.ttf",
    "Nirmala.ttc",
];

/// The fonts, each loaded on first use. fontdue turns every glyph of a
/// font into outlines when it loads it, so the CJK fallbacks alone took
/// hundreds of MB; loading them all at the first chat source made that the
/// app's biggest share of private memory at idle (QA F40). A fallback now
/// loads only for a character it has and the fonts before it lack; its
/// character table alone tells, in a few milliseconds.
pub(crate) struct Fonts {
    dir: PathBuf,
    regular: [OnceLock<Option<fontdue::Font>>; REGULAR_FONTS.len()],
    bold: OnceLock<Option<fontdue::Font>>,
    /// The characters of the regular fonts that were asked for one.
    characters: [OnceLock<Vec<RangeInclusive<u32>>>; REGULAR_FONTS.len()],
}

/// A file and which of its fonts, of `name.ttc#1`.
fn file_and_index(name: &str) -> (&str, u32) {
    (name.split_once('#')).map_or((name, 0), |(file, i)| (file, i.parse().unwrap_or(0)))
}

/// The characters `font` has, as sorted ranges.
fn characters(font: &[u8]) -> Vec<RangeInclusive<u32>> {
    let mut found: Vec<u32> = Vec::new();
    let tables = ttf_parser::Face::parse(font, 0).ok();
    for table in tables
        .and_then(|f| f.tables().cmap)
        .into_iter()
        .flat_map(|c| c.subtables)
    {
        if table.is_unicode() {
            table.codepoints(|c| {
                if table.glyph_index(c).is_some_and(|glyph| glyph.0 != 0) {
                    found.push(c);
                }
            });
        }
    }
    found.sort_unstable();
    let mut ranges: Vec<RangeInclusive<u32>> = Vec::new();
    for c in found {
        match ranges.last_mut() {
            Some(last) if c <= last.end() + 1 => *last = *last.start()..=c,
            _ => ranges.push(c..=c),
        }
    }
    ranges.shrink_to_fit();
    ranges
}

impl Fonts {
    /// Whether the `i`th regular font has `ch`.
    fn covers(&self, i: usize, ch: char) -> bool {
        let ranges = self.characters[i].get_or_init(|| {
            let file = std::fs::read(self.dir.join(REGULAR_FONTS[i]));
            file.map_or_else(|_| Vec::new(), |bytes| characters(&bytes))
        });
        let ch = u32::from(ch);
        let next = ranges.partition_point(|r| *r.end() < ch);
        ranges.get(next).is_some_and(|r| r.contains(&ch))
    }

    /// Whether the system has the font `file`.
    pub(crate) fn has(&self, file: &str) -> bool {
        self.dir.join(file_and_index(file).0).is_file()
    }

    fn load(&self, file: &str) -> Option<fontdue::Font> {
        let (name, collection_index) = file_and_index(file);
        let bytes = std::fs::read(self.dir.join(name)).ok()?;
        let settings = fontdue::FontSettings {
            collection_index,
            ..Default::default()
        };
        let font = fontdue::Font::from_bytes(bytes, settings).ok();
        log::info!("drawn sources: loaded {file}");
        font
    }

    /// The `i`th regular font, if it exists.
    pub(crate) fn regular(&self, i: usize) -> Option<&fontdue::Font> {
        let file = REGULAR_FONTS.get(i)?;
        self.regular[i].get_or_init(|| self.load(file)).as_ref()
    }

    fn bold(&self) -> Option<&fontdue::Font> {
        self.bold.get_or_init(|| self.load(BOLD_FONT)).as_ref()
    }

    /// The first regular font that exists: draws "missing" boxes and gives
    /// the line metrics.
    pub(crate) fn first(&self) -> Option<(usize, &fontdue::Font)> {
        (0..REGULAR_FONTS.len()).find_map(|i| self.regular(i).map(|f| (i, f)))
    }
}

pub(crate) fn fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        #[cfg(target_os = "macos")]
        let dir = PathBuf::from("/System/Library/Fonts");
        #[cfg(windows)]
        let dir = std::env::var_os("WINDIR")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
            .join("Fonts");
        let fonts = Fonts {
            dir,
            regular: Default::default(),
            bold: OnceLock::new(),
            characters: Default::default(),
        };
        if fonts.first().is_none() {
            log::warn!("drawn sources: no fonts found in {}", fonts.dir.display());
        }
        fonts
    })
}

/// Which font draws `ch`: 0 is bold (if wanted and it has the glyph),
/// 1.. the regular list. Only a font that has it is loaded.
fn font_for(fonts: &Fonts, ch: char, bold: bool) -> Option<(usize, &fontdue::Font)> {
    if bold
        && let Some(font) = fonts.bold()
        && font.lookup_glyph_index(ch) != 0
    {
        return Some((0, font));
    }
    let found = (0..REGULAR_FONTS.len()).find_map(|i| {
        if i > 0 && !fonts.covers(i, ch) {
            return None;
        }
        let font = fonts.regular(i)?;
        (font.lookup_glyph_index(ch) != 0).then_some((i, font))
    });
    // No font has it: the first one draws its "missing" box.
    found.or_else(|| fonts.first()).map(|(i, f)| (i + 1, f))
}

/// How a run of text is drawn.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ink {
    pub bold: bool,
    pub px: f32,
    pub color: [u8; 3],
    pub alpha: f32,
    pub shadow: bool,
}

/// Rasterised glyphs, by (font, char, size in tenths of a pixel).
#[derive(Default)]
pub(crate) struct Glyphs {
    /// Asked before the usual fonts, bold or not.
    own: Option<fontdue::Font>,
    cache: HashMap<(usize, char, u32), (fontdue::Metrics, Vec<u8>)>,
    /// The colours of the emoji among them (straight RGBA).
    pictures: HashMap<(usize, char, u32), Vec<u8>>,
}

/// A size as the cache has it.
fn tenths(px: f32) -> u32 {
    (px * 10.0) as u32
}

/// The cache's number for emoji that aren't drawn with outlines.
const EMOJI: usize = usize::MAX - 1;

/// An emoji as a picture; `None`: the usual fonts draw it.
#[cfg(windows)]
fn emoji(_: char, _: f32) -> Option<(fontdue::Metrics, Vec<u8>, Vec<u8>)> {
    None
}

/// An emoji as a picture (its place, what it covers and its colours);
/// `None`: `ch` is none. The emoji font of macOS has no outlines.
#[cfg(target_os = "macos")]
fn emoji(ch: char, px: f32) -> Option<(fontdue::Metrics, Vec<u8>, Vec<u8>)> {
    use onyxcast_core::{TextAlign, TextLook, draw_text};
    // Marks that join emoji or colour them have no picture themselves.
    if matches!(ch, '\u{200D}' | '\u{FE00}'..='\u{FE0F}') {
        return Some((fontdue::Metrics::default(), Vec::new(), Vec::new()));
    }
    if !('\u{1F000}'..='\u{1FAFF}').contains(&ch) {
        return None;
    }
    let frame = draw_text(&TextLook {
        text: ch.into(),
        family: "Apple Color Emoji".into(),
        size: px.round().max(1.0) as u32,
        bold: false,
        italic: false,
        underline: false,
        strikeout: false,
        color: [255; 4],
        gradient: None,
        background: [0; 4],
        outline: None,
        align: TextAlign::Start,
        valign: TextAlign::Start,
        vertical: false,
        fixed: None,
        antialiasing: true,
    });
    let covers = frame.rgba.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
    let (width, height) = (frame.width as usize, frame.height as usize);
    let metrics = fontdue::Metrics {
        // In the middle of a line, as the letters beside it are.
        ymin: (px * 0.36 - height as f32 / 2.0).round() as i32,
        width,
        height,
        advance_width: width as f32,
        ..Default::default()
    };
    Some((metrics, covers, frame.rgba))
}

/// The cache's number for a font chosen with [`Glyphs::use_font`].
const OWN: usize = usize::MAX;

impl Glyphs {
    /// Draws with this font file from now on; `None`: with Segoe UI.
    /// Characters it lacks still come from the usual fonts.
    pub(crate) fn use_font(&mut self, file: Option<&str>) {
        self.own = file.and_then(|file| fonts().load(file));
        self.cache.clear();
        self.pictures.clear();
    }

    pub(crate) fn glyph(
        &mut self,
        ch: char,
        bold: bool,
        px: f32,
    ) -> Option<&(fontdue::Metrics, Vec<u8>)> {
        let own = (self.own.as_ref())
            .filter(|f| f.lookup_glyph_index(ch) != 0)
            .map(|f| (OWN, f));
        if own.is_none() {
            let key = (EMOJI, ch, tenths(px));
            if !self.cache.contains_key(&key)
                && let Some((metrics, covers, colours)) = emoji(ch, px)
            {
                self.cache.insert(key, (metrics, covers));
                self.pictures.insert(key, colours);
            }
            if self.cache.contains_key(&key) {
                return self.cache.get(&key);
            }
        }
        let (index, font) = own.or_else(|| font_for(fonts(), ch, bold))?;
        let key = (index, ch, tenths(px));
        Some(
            self.cache
                .entry(key)
                .or_insert_with(|| font.rasterize(ch, px)),
        )
    }

    pub(crate) fn text_width(&mut self, text: &str, bold: bool, px: f32) -> f32 {
        text.chars()
            .map(|ch| {
                self.glyph(ch, bold, px)
                    .map_or(0.0, |(m, _)| m.advance_width)
            })
            .sum()
    }

    /// Draws `text` from `x`, centred in the line `top`..`top + line_h`,
    /// showing only what falls between `clip.0` and `clip.1`.
    pub(crate) fn draw(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        ink: Ink,
        (x, top, line_h): (f32, f32, f32),
        clip: (f32, f32),
    ) {
        let px = ink.px;
        let font = (self.own.as_ref()).or_else(|| fonts().first().map(|(_, f)| f));
        let Some(metrics) = font.and_then(|f| f.horizontal_line_metrics(px)) else {
            return;
        };
        let baseline = top + (line_h - (metrics.ascent - metrics.descent)) / 2.0 + metrics.ascent;
        let offset = (px / 12.0).max(1.0).round();
        let passes: &[(f32, [u8; 3], f32)] = if ink.shadow {
            &[(offset, [0, 0, 0], 0.8), (0.0, ink.color, 1.0)]
        } else {
            &[(0.0, ink.color, 1.0)]
        };
        let clip = (clip.0.floor() as i32, clip.1.ceil() as i32);
        for &(shift, color, strength) in passes {
            let mut pen = x;
            for ch in text.chars() {
                let Some((m, _)) = self.glyph(ch, ink.bold, px) else {
                    continue;
                };
                let m = *m;
                let gx = (pen + m.xmin as f32 + shift).round() as i32;
                let gy = (baseline - m.ymin as f32 - m.height as f32 + shift).round() as i32;
                let picture =
                    (self.pictures.get(&(EMOJI, ch, tenths(px)))).filter(|_| shift == 0.0);
                if gx + (m.width as i32) < clip.0 || gx > clip.1 {
                    // Outside.
                } else if let Some(picture) = picture {
                    let alpha = ink.alpha * strength;
                    canvas.coloured(picture, m.width, (gx, gy), alpha, clip);
                } else if let Some((_, coverage)) = self.glyph(ch, ink.bold, px) {
                    canvas.coverage(
                        coverage,
                        m.width,
                        m.height,
                        (gx, gy),
                        color,
                        ink.alpha * strength,
                        clip,
                    );
                }
                pen += m.advance_width;
                if pen > clip.1 as f32 + px {
                    break;
                }
            }
        }
    }

    /// `text` cut to fit `width`, with "…" if it was cut.
    pub(crate) fn fit(&mut self, text: &str, bold: bool, px: f32, width: f32) -> String {
        if self.text_width(text, bold, px) <= width {
            return text.to_owned();
        }
        let dots = self.text_width("…", bold, px);
        let mut out = String::new();
        let mut used = dots;
        for ch in text.chars() {
            let w = self
                .glyph(ch, bold, px)
                .map_or(0.0, |(m, _)| m.advance_width);
            if used + w > width {
                break;
            }
            used += w;
            out.push(ch);
        }
        out.trim_end().to_owned() + "…"
    }
}

// --- Canvas ----------------------------------------------------------------------

/// 0xAABBGGRR, as OBS stores colours, to RGBA.
pub(crate) fn rgba(color: u32) -> [u8; 4] {
    let [r, g, b, a] = color.to_le_bytes();
    [r, g, b, a]
}

/// How much of a pixel at distance `d` (negative inside) a shape covers.
fn cover(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// Signed distance from `p` to a rectangle with rounded corners: `x, y, w, h`
/// and corner radius `r`; negative inside.
pub(crate) fn rounded_distance(
    (px, py): (f32, f32),
    (x, y, w, h): (f32, f32, f32, f32),
    r: f32,
) -> f32 {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let qx = (px - cx).abs() - (w / 2.0 - r);
    let qy = (py - cy).abs() - (h / 2.0 - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// A straight-alpha RGBA picture being drawn.
#[derive(Clone)]
pub(crate) struct Canvas {
    pub width: u32,
    pub height: u32,
    pixels: Vec<u8>,
}

impl Canvas {
    pub(crate) fn new(width: u32, height: u32, fill: [u8; 4]) -> Self {
        let mut pixels = vec![0; width as usize * height as usize * 4];
        for px in pixels.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&fill);
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    pub(crate) fn into_frame(self) -> Frame {
        Frame {
            width: self.width,
            height: self.height,
            rgba: self.pixels,
        }
    }

    #[cfg(test)]
    pub(crate) fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }

    /// Puts `color` at `alpha` (0–1) over pixel x, y.
    pub(crate) fn blend(&mut self, x: i32, y: i32, color: [f32; 3], alpha: f32) {
        if alpha <= 0.0 || x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let alpha = alpha.min(1.0);
        let i = (y as usize * self.width as usize + x as usize) * 4;
        let dst = &mut self.pixels[i..i + 4];
        if alpha >= 1.0 {
            for c in 0..3 {
                dst[c] = (color[c] + 0.5) as u8;
            }
            dst[3] = 255;
            return;
        }
        let da = f32::from(dst[3]) / 255.0;
        let out = alpha + da * (1.0 - alpha);
        if out <= 0.0 {
            return;
        }
        for c in 0..3 {
            let mixed = (color[c] * alpha + f32::from(dst[c]) * da * (1.0 - alpha)) / out;
            // Rounded; `round` itself is a call for every pixel.
            dst[c] = (mixed + 0.5) as u8;
        }
        dst[3] = (out * 255.0 + 0.5) as u8;
    }

    /// A glyph's coverage bitmap at `x`, `y` in `color`, only between the
    /// columns `clip.0` and `clip.1`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn coverage(
        &mut self,
        bitmap: &[u8],
        w: usize,
        h: usize,
        (x, y): (i32, i32),
        color: [u8; 3],
        alpha: f32,
        clip: (i32, i32),
    ) {
        let color = color.map(f32::from);
        for row in 0..h {
            for col in 0..w {
                let px = x + col as i32;
                if px < clip.0 || px >= clip.1 {
                    continue;
                }
                let a = f32::from(bitmap[row * w + col]) / 255.0 * alpha;
                self.blend(px, y + row as i32, color, a);
            }
        }
    }

    /// A picture `w` pixels wide at `x`, `y`, only between the columns
    /// `clip.0` and `clip.1`.
    fn coloured(
        &mut self,
        rgba: &[u8],
        w: usize,
        (x, y): (i32, i32),
        alpha: f32,
        clip: (i32, i32),
    ) {
        for (i, &[r, g, b, a]) in rgba.as_chunks::<4>().0.iter().enumerate() {
            let px = x + (i % w) as i32;
            if (clip.0..clip.1).contains(&px) {
                let a = f32::from(a) / 255.0 * alpha;
                self.blend(px, y + (i / w) as i32, [r, g, b].map(f32::from), a);
            }
        }
    }

    /// Darkens every pixel by `amount` (0–1), keeping transparency.
    pub(crate) fn darken(&mut self, amount: f32) {
        let keep = (1.0 - amount).clamp(0.0, 1.0);
        for px in self.pixels.as_chunks_mut::<4>().0 {
            for c in &mut px[..3] {
                *c = (f32::from(*c) * keep).round() as u8;
            }
        }
    }

    /// A filled rectangle `x, y, w, h` with corner radius `r`, smooth edges.
    pub(crate) fn rounded(
        &mut self,
        rect: (f32, f32, f32, f32),
        r: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        let (x, y, w, h) = rect;
        let color = color.map(f32::from);
        let (x0, y0) = (x.floor() as i32, y.floor() as i32);
        let (x1, y1) = ((x + w).ceil() as i32, (y + h).ceil() as i32);
        for py in y0.max(0)..y1.min(self.height as i32) {
            for px in x0.max(0)..x1.min(self.width as i32) {
                let d = rounded_distance((px as f32 + 0.5, py as f32 + 0.5), rect, r);
                self.blend(px, py, color, cover(d) * alpha);
            }
        }
    }

    /// The frame of the rounded rectangle `rect`, `thick` pixels to the
    /// inside.
    pub(crate) fn outline(
        &mut self,
        rect: (f32, f32, f32, f32),
        r: f32,
        thick: f32,
        color: [u8; 3],
    ) {
        let color = color.map(f32::from);
        for py in 0..self.height as i32 {
            for px in 0..self.width as i32 {
                let d = rounded_distance((px as f32 + 0.5, py as f32 + 0.5), rect, r);
                self.blend(px, py, color, cover(d) - cover(d + thick));
            }
        }
    }

    /// A soft glow around the rounded rectangle `rect`: `spread` pixels
    /// wide, strongest at the edge.
    pub(crate) fn glow(
        &mut self,
        rect: (f32, f32, f32, f32),
        r: f32,
        spread: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        if spread <= 0.0 {
            return;
        }
        let (x, y, w, h) = rect;
        let color = color.map(f32::from);
        let (x0, y0) = ((x - spread).floor() as i32, (y - spread).floor() as i32);
        let (x1, y1) = (
            (x + w + spread).ceil() as i32,
            (y + h + spread).ceil() as i32,
        );
        for py in y0.max(0)..y1.min(self.height as i32) {
            for px in x0.max(0)..x1.min(self.width as i32) {
                let d = rounded_distance((px as f32 + 0.5, py as f32 + 0.5), rect, r);
                if d <= 0.0 {
                    continue;
                }
                let t = d / spread;
                if t >= 1.0 {
                    continue;
                }
                // A gaussian-like fall-off that reaches 0 at `spread`.
                let a = (-(t * 2.2).powi(2)).exp() * (1.0 - t);
                self.blend(px, py, color, a * alpha);
            }
        }
    }

    /// The colour (0–255) and alpha (0–1) at a point, between the pixels;
    /// outside there is nothing.
    pub(crate) fn sample(&self, x: f32, y: f32) -> [f32; 4] {
        let (x, y) = (x - 0.5, y - 0.5);
        let (w, h) = (self.width as i32, self.height as i32);
        if x <= -1.0 || y <= -1.0 || x >= w as f32 || y >= h as f32 {
            return [0.0; 4];
        }
        // Rounded down: neither is below -1.
        let (left, top) = ((x + 1.0) as i32 - 1, (y + 1.0) as i32 - 1);
        let (tx, ty) = (x - left as f32, y - top as f32);
        let mut sum = [0.0; 4];
        // Between four points of one colour, as almost everywhere.
        if x >= 0.0 && y >= 0.0 && left < w - 1 && top < h - 1 {
            let at = (top * w + left) as usize * 4;
            let below = at + w as usize * 4;
            let first = &self.pixels[at..at + 4];
            if first == &self.pixels[at + 4..at + 8]
                && first == &self.pixels[below..below + 4]
                && first == &self.pixels[below + 4..below + 8]
            {
                return [
                    f32::from(first[0]),
                    f32::from(first[1]),
                    f32::from(first[2]),
                    f32::from(first[3]) / 255.0,
                ];
            }
        }
        for (ox, oy, weight) in [
            (0, 0, (1.0 - tx) * (1.0 - ty)),
            (1, 0, tx * (1.0 - ty)),
            (0, 1, (1.0 - tx) * ty),
            (1, 1, tx * ty),
        ] {
            let (px, py) = (left + ox, top + oy);
            if px < 0 || py < 0 || px >= w || py >= h {
                continue;
            }
            let i = (py * w + px) as usize * 4;
            let a = f32::from(self.pixels[i + 3]) / 255.0 * weight;
            for (sum, c) in sum.iter_mut().zip(&self.pixels[i..i + 3]) {
                *sum += f32::from(*c) * a;
            }
            sum[3] += a;
        }
        if sum[3] > 0.0 {
            for c in 0..3 {
                sum[c] /= sum[3];
            }
        }
        sum
    }

    /// The round picture `disc`, as wide as high, at the top left, turned
    /// clockwise by so many whole turns.
    pub(crate) fn turned(&mut self, disc: &Self, turns: f32) {
        let size = disc.width as f32;
        self.stamp(disc, (size / 2.0, size / 2.0), size, turns, 1.0);
    }

    /// The same around the point `x, y`, `size` wide.
    pub(crate) fn stamp(
        &mut self,
        disc: &Self,
        (x, y): (f32, f32),
        size: f32,
        turns: f32,
        alpha: f32,
    ) {
        if size <= 0.0 || alpha <= 0.0 {
            return;
        }
        let scale = disc.width as f32 / size;
        let (sin, cos) = (turns.rem_euclid(1.0) * std::f32::consts::TAU).sin_cos();
        let (sin, cos) = (sin * scale, cos * scale);
        let (middle, radius) = (disc.width as f32 / 2.0, size / 2.0);
        let rows = (y - radius).floor().max(0.0) as i32
            ..((y + radius).ceil().max(0.0) as i32).min(self.height as i32);
        for py in rows {
            let dy = py as f32 + 0.5 - y;
            // Only as far as the disc reaches in this row.
            let half = (radius * radius - dy * dy).max(0.0).sqrt();
            let columns = (x - half).floor().max(0.0) as i32
                ..((x + half).ceil().max(0.0) as i32).min(self.width as i32);
            for px in columns {
                let dx = px as f32 + 0.5 - x;
                if dx * dx + dy * dy > radius * radius {
                    continue;
                }
                let (fx, fy) = (dx * cos + dy * sin, dy * cos - dx * sin);
                let [r, g, b, a] = disc.sample(fx + middle, fy + middle);
                self.blend(px, py, [r, g, b], a * alpha);
            }
        }
    }

    /// A picture (straight RGBA, `size`) scaled into the box `x, y, w, h`.
    pub(crate) fn picture(
        &mut self,
        rgba: &[u8],
        size: (u32, u32),
        rect: (f32, f32, f32, f32),
        alpha: f32,
    ) {
        self.picture_rounded(rgba, size, rect, 0.0, alpha);
    }

    /// A picture scaled into `x, y, w, h`, its corners rounded by `r`.
    pub(crate) fn picture_rounded(
        &mut self,
        rgba: &[u8],
        (sw, sh): (u32, u32),
        (x, y, w, h): (f32, f32, f32, f32),
        r: f32,
        alpha: f32,
    ) {
        if sw == 0 || sh == 0 || w < 1.0 || h < 1.0 || rgba.len() < (sw * sh * 4) as usize {
            return;
        }
        let (x0, y0) = (x.round() as i32, y.round() as i32);
        let (bw, bh) = (w.round() as i32, h.round() as i32);
        let rect = (x0 as f32, y0 as f32, bw as f32, bh as f32);
        for dy in 0..bh {
            if y0 + dy < 0 || y0 + dy >= self.height as i32 {
                continue;
            }
            for dx in 0..bw {
                if x0 + dx < 0 || x0 + dx >= self.width as i32 {
                    continue;
                }
                let mask = if r > 0.0 {
                    let p = ((x0 + dx) as f32 + 0.5, (y0 + dy) as f32 + 0.5);
                    cover(rounded_distance(p, rect, r))
                } else {
                    1.0
                };
                if mask <= 0.0 {
                    continue;
                }
                // Bilinear sample at the box pixel's centre, premultiplied.
                let fx = ((dx as f32 + 0.5) * sw as f32 / w - 0.5).clamp(0.0, sw as f32 - 1.0);
                let fy = ((dy as f32 + 0.5) * sh as f32 / h - 0.5).clamp(0.0, sh as f32 - 1.0);
                let (ix, iy) = (fx.floor() as u32, fy.floor() as u32);
                let (tx, ty) = (fx - ix as f32, fy - iy as f32);
                let mut acc = [0.0f32; 4];
                for (ox, oy, weight) in [
                    (0, 0, (1.0 - tx) * (1.0 - ty)),
                    (1, 0, tx * (1.0 - ty)),
                    (0, 1, (1.0 - tx) * ty),
                    (1, 1, tx * ty),
                ] {
                    let sx = (ix + ox).min(sw - 1);
                    let sy = (iy + oy).min(sh - 1);
                    let i = (sy as usize * sw as usize + sx as usize) * 4;
                    let a = f32::from(rgba[i + 3]) / 255.0;
                    for c in 0..3 {
                        acc[c] += f32::from(rgba[i + c]) * a * weight;
                    }
                    acc[3] += a * weight;
                }
                if acc[3] <= 0.0 {
                    continue;
                }
                let color = [acc[0] / acc[3], acc[1] / acc[3], acc[2] / acc[3]];
                self.blend(x0 + dx, y0 + dy, color, acc[3] * alpha * mask);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rectangles_have_soft_corners() {
        let mut c = Canvas::new(20, 20, [0, 0, 0, 0]);
        c.rounded((0.0, 0.0, 20.0, 20.0), 8.0, [255, 0, 0], 1.0);
        assert_eq!(c.pixel(10, 10), [255, 0, 0, 255]);
        assert_eq!(c.pixel(0, 0)[3], 0, "the corner is cut off");
        assert_eq!(c.pixel(0, 10)[3], 255, "the side is not");
    }

    #[test]
    fn glow_fades_outwards() {
        let mut c = Canvas::new(40, 20, [0, 0, 0, 0]);
        c.glow((10.0, 5.0, 20.0, 10.0), 2.0, 8.0, [255, 0, 0], 1.0);
        let near = c.pixel(9, 10)[3];
        let far = c.pixel(3, 10)[3];
        assert!(near > far, "{near} > {far}");
        assert_eq!(c.pixel(20, 10)[3], 0, "nothing inside the shape");
    }

    #[test]
    fn fallback_fonts_load_only_when_needed() {
        let fonts = Fonts {
            dir: fonts().dir.clone(),
            regular: Default::default(),
            bold: OnceLock::new(),
            characters: Default::default(),
        };
        if fonts.regular(0).is_none() {
            return; // No fonts here.
        }
        // Latin text needs only the first: the CJK fallbacks stay unloaded.
        assert_eq!(font_for(&fonts, 'a', false).map(|(i, _)| i), Some(1));
        assert!(fonts.regular[1..].iter().all(|f| f.get().is_none()));
        assert!(fonts.bold.get().is_none());
        // A character it lacks loads only the fallback that has it,
        // and one that no font has loads none.
        let loaded = || {
            (fonts.regular[1..].iter())
                .filter(|f| f.get().is_some())
                .count()
        };
        assert_eq!(
            font_for(&fonts, '\u{F0000}', false).map(|(i, _)| i),
            Some(1)
        );
        assert_eq!(loaded(), 0);
        if let Some((i, font)) = font_for(&fonts, '漢', false)
            && i > 1
        {
            assert_ne!(font.lookup_glyph_index('漢'), 0);
            assert_eq!(loaded(), 1);
        }
    }

    /// The emoji font of macOS has pictures, no outlines.
    #[test]
    #[cfg(target_os = "macos")]
    fn emoji_have_their_colours() {
        let mut glyphs = Glyphs::default();
        let mut canvas = Canvas::new(80, 40, [0; 4]);
        let ink = Ink {
            bold: false,
            px: 30.0,
            color: [0, 0, 255],
            alpha: 1.0,
            shadow: true,
        };
        glyphs.draw(&mut canvas, "😀a", ink, (0.0, 0.0, 40.0), (0.0, 80.0));
        let yellow = |(x, y)| {
            let [r, g, b, a] = canvas.pixel(x, y);
            r > 200 && g > 150 && b < 150 && a == 255
        };
        let found = (0..80).flat_map(|x| (0..40).map(move |y| (x, y)));
        let rows: Vec<u32> = found.filter(|&at| yellow(at)).map(|(_, y)| y).collect();
        let (top, bottom) = (rows.iter().min().unwrap(), rows.iter().max().unwrap());
        assert!(
            *top >= 3 && *bottom <= 37 && bottom - top > 15,
            "{top} {bottom}"
        );
        // No box for the mark that says "in colour".
        assert_eq!(
            glyphs.text_width("😀\u{FE0F}", false, 30.0),
            glyphs.text_width("😀", false, 30.0)
        );
    }

    #[test]
    fn the_character_table_says_what_the_font_does() {
        let fonts = fonts();
        for (i, file) in REGULAR_FONTS.iter().enumerate() {
            let Some(font) = fonts.regular(i) else {
                continue;
            };
            for ch in "aé漢チ초ह😀☆\u{FFFD}\u{F0000}".chars() {
                let has = font.lookup_glyph_index(ch) != 0;
                assert_eq!(fonts.covers(i, ch), has, "{ch:?} in {file}");
            }
        }
    }

    #[test]
    fn text_fits_with_an_ellipsis() {
        let mut glyphs = Glyphs::default();
        if fonts().first().is_none() {
            return;
        }
        let long = "A very long song title that does not fit";
        let cut = glyphs.fit(long, false, 16.0, 80.0);
        assert!(cut.ends_with('…'));
        assert!(glyphs.text_width(&cut, false, 16.0) <= 80.0 + 0.5);
        assert_eq!(glyphs.fit("Hi", false, 16.0, 80.0), "Hi");
    }
}
