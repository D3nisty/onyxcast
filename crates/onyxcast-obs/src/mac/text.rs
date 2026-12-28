//! Draws the pictures of the Text source for macOS, laid out like those of
//! OBS' text source for Windows (`plugins/obs-text`), which draws with
//! GDI+. So a scene, an alert or an overlay looks the same on both.

use std::ptr::{NonNull, null, null_mut};

use objc2_core_foundation::{
    CFAttributedString, CFDictionary, CFIndex, CFRange, CFRetained, CFString, CFType,
    CGAffineTransform, CGFloat, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGAffineTransformConcat, CGBitmapContextCreate, CGColor, CGColorSpace, CGContext, CGGlyph,
    CGGradient, CGGradientDrawingOptions, CGImageAlphaInfo, CGLineJoin, CGMutablePath,
    kCGColorSpaceSRGB,
};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontSymbolicTraits, CTFontUIFontType, CTLine, CTRun, CTTypesetter,
    kCTFontAttributeName, kCTFontFamilyNameAttribute,
};

use crate::custom::Frame;

/// The same limits as OBS'.
const MAX_SIDE: f64 = 16384.0;
const MAX_AREA: f64 = 4096.0 * 4096.0;

/// Where text goes in its box, along one of the two directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Start,
    Center,
    End,
}

impl TextAlign {
    /// How much of the free space goes before the text.
    fn before(self) -> f64 {
        match self {
            Self::Start => 0.0,
            Self::Center => 0.5,
            Self::End => 1.0,
        }
    }

    fn turned(self) -> Self {
        match self {
            Self::Start => Self::End,
            Self::Center => Self::Center,
            Self::End => Self::Start,
        }
    }
}

/// A fixed box for the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextBox {
    pub width: u32,
    pub height: u32,
    /// Lines too long for it are broken.
    pub wrap: bool,
}

/// A text and how it looks. Colours are straight RGBA.
#[derive(Debug, Clone, PartialEq)]
pub struct TextLook {
    pub text: String,
    pub family: String,
    /// The height of a line in pixels, as Windows counts a font's size.
    pub size: u32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub color: [u8; 4],
    /// The second colour of a gradient and its direction in degrees,
    /// clockwise from left to right.
    pub gradient: Option<([u8; 4], f64)>,
    pub background: [u8; 4],
    /// Colour and thickness.
    pub outline: Option<([u8; 4], u32)>,
    pub align: TextAlign,
    pub valign: TextAlign,
    /// Lines run from top to bottom, the first one at the right.
    pub vertical: bool,
    pub fixed: Option<TextBox>,
    pub antialiasing: bool,
}

/// One line, ready to draw.
struct Line {
    line: CFRetained<CTLine>,
    width: f64,
}

/// A font with what the layout needs of it.
struct Face {
    font: CFRetained<CTFont>,
    ascent: f64,
    /// From one baseline to the next.
    height: f64,
}

/// The font `look` asks for. One that isn't installed is replaced: Segoe
/// UI, Windows' own, by the one of macOS, any other by Arial, as OBS does.
fn face(look: &TextLook) -> Face {
    let font = match family_font(&look.family) {
        Some(font) => font,
        None if look.family.starts_with("Segoe UI") => {
            // SAFETY: no language is allowed.
            unsafe { CTFont::new_ui_font_for_language(CTFontUIFontType::System, 100.0, None) }
                .unwrap_or_else(|| named_font("Helvetica Neue"))
        }
        None => named_font("Arial"),
    };
    let mut traits = CTFontSymbolicTraits::empty();
    traits.set(CTFontSymbolicTraits::TraitBold, look.bold);
    traits.set(CTFontSymbolicTraits::TraitItalic, look.italic);
    // SAFETY: a null matrix is the usual one.
    let styled = unsafe { font.copy_with_symbolic_traits(0.0, null(), traits, traits) };
    let font = styled.unwrap_or(font);
    // SAFETY: plain questions to a font.
    let (ascent, descent, leading, now) =
        unsafe { (font.ascent(), font.descent(), font.leading(), font.size()) };
    // The size is the height of a line without the gap to the next one.
    let em = f64::from(look.size.max(1)) * now / (ascent + descent).max(1.0);
    let by = em / now;
    // SAFETY: as above; no other attributes.
    let font = unsafe { font.copy_with_attributes(em, null(), None) };
    Face {
        font,
        ascent: ascent * by,
        height: (ascent + descent + leading) * by,
    }
}

fn named_font(name: &str) -> CFRetained<CTFont> {
    // SAFETY: a null matrix is the usual one.
    unsafe { CTFont::with_name(&CFString::from_str(name), 100.0, null()) }
}

/// `None` if the family isn't installed.
fn family_font(family: &str) -> Option<CFRetained<CTFont>> {
    if family.is_empty() {
        return None;
    }
    let name = CFString::from_str(family);
    // SAFETY: the attribute takes a string.
    let font = unsafe {
        let wanted = CFDictionary::<CFString, CFType>::from_slices(
            &[kCTFontFamilyNameAttribute],
            &[name.as_ref()],
        );
        let descriptor = CTFontDescriptor::with_attributes(wanted.as_opaque());
        CTFont::with_font_descriptor(&descriptor, 100.0, null())
    };
    // macOS gives another font rather than none.
    // SAFETY: a plain question to a font.
    let given = unsafe { font.family_name() }.to_string();
    given.eq_ignore_ascii_case(family).then_some(font)
}

/// The lines of `text`, those longer than `wrap` broken.
fn lines(text: &str, font: &CTFont, wrap: Option<f64>) -> Vec<Line> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        // SAFETY: the attribute takes a font.
        let attributes = unsafe {
            CFDictionary::<CFString, CFType>::from_slices(&[kCTFontAttributeName], &[font.as_ref()])
        };
        let string = CFString::from_str(paragraph);
        // SAFETY: a string and a dictionary of attributes.
        let Some(string) =
            (unsafe { CFAttributedString::new(None, Some(&string), Some(attributes.as_opaque())) })
        else {
            continue;
        };
        // SAFETY: the ranges asked for are within the string.
        unsafe {
            let setter = CTTypesetter::with_attributed_string(&string);
            let length = string.length();
            let mut at: CFIndex = 0;
            loop {
                let count = match wrap {
                    Some(width) if length > at => setter.suggest_line_break(at, width).max(1),
                    _ => length - at,
                };
                let line = setter.line(CFRange {
                    location: at,
                    length: count,
                });
                let width = line.typographic_bounds(null_mut(), null_mut(), null_mut());
                // Spaces where a line was broken take no room.
                let spaces = if wrap.is_some() {
                    line.trailing_whitespace_width()
                } else {
                    0.0
                };
                lines.push(Line {
                    line,
                    width: width - spaces,
                });
                at += count;
                if at >= length {
                    break;
                }
            }
        }
    }
    lines
}

/// The picture's size for a block of lines this long and high (with the
/// outline), as they run. OBS makes both sides even.
fn picture_size(look: &TextLook, (long, high): (f64, f64)) -> (usize, usize) {
    let high = high.max(f64::from(look.size));
    let (width, height) = match look.fixed {
        Some(fixed) => (f64::from(fixed.width), f64::from(fixed.height)),
        None if look.vertical => (high, long),
        None => (long, high),
    };
    let even = |side: f64| {
        let side = (side + 1e-4).floor();
        (side + side % 2.0).clamp(2.0, MAX_SIDE)
    };
    let (mut width, mut height) = (even(width), even(height));
    if width * height > MAX_AREA {
        if width > height {
            width = (MAX_AREA / height).floor();
        } else {
            height = (MAX_AREA / width).floor();
        }
    }
    (width as usize, height as usize)
}

/// Draws `look`.
pub fn draw_text(look: &TextLook) -> Frame {
    let face = face(look);
    let outline = look.outline.map_or(0.0, |(_, size)| f64::from(size));
    let wrap = (look.fixed.filter(|b| b.wrap)).map(|b| {
        let long = if look.vertical { b.height } else { b.width };
        (f64::from(long) - outline).max(1.0)
    });
    let lines = lines(&look.text, &face.font, wrap);
    let block = if lines.is_empty() {
        (0.0, 0.0)
    } else {
        let longest = lines.iter().map(|l| l.width).fold(0.0, f64::max);
        (
            longest + outline,
            face.height * lines.len() as f64 + outline,
        )
    };
    let (width, height) = picture_size(look, block);
    let mut pixels = vec![0; width * height * 4];
    paint(look, &face, &lines, block, (width, height), &mut pixels);
    straighten(&mut pixels);
    Frame {
        width: width as u32,
        height: height as u32,
        rgba: pixels,
    }
}

/// Paints into `pixels`, whose colours come out multiplied by their opacity.
fn paint(
    look: &TextLook,
    face: &Face,
    lines: &[Line],
    block: (f64, f64),
    size: (usize, usize),
    pixels: &mut [u8],
) {
    // SAFETY: a constant of the system.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
    // SAFETY: `pixels` has four bytes for each pixel, and the context is
    // gone before this function returns.
    let context = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            size.0,
            size.1,
            8,
            size.0 * 4,
            space.as_deref(),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    };
    let Some(context) = context else {
        log::warn!("no picture of {}×{} for a text", size.0, size.1);
        return;
    };
    let c = Some(&*context);
    let (width, height) = (size.0 as f64, size.1 as f64);
    // The origin is the upper left corner, as in the picture.
    CGContext::translate_ctm(c, 0.0, height);
    CGContext::scale_ctm(c, 1.0, -1.0);
    CGContext::set_should_antialias(c, look.antialiasing);
    if !look.text.is_empty() || look.fixed.is_some() {
        CGContext::set_fill_color_with_color(c, Some(&color(look.background)));
        CGContext::fill_rect(c, CGRect::new(CGPoint::ZERO, CGSize::new(width, height)));
    }

    // From along the lines and across them to the picture: lines from top
    // to bottom have the first one at the right.
    let turn = if look.vertical {
        matrix(0.0, 1.0, -1.0, 0.0, width, 0.0)
    } else {
        matrix(1.0, 0.0, 0.0, 1.0, 0.0, 0.0)
    };
    let origins = origins(look, face, lines, block, (width, height));
    let shapes = CGMutablePath::new();
    let mut pictures = Vec::new();
    for (line, origin) in lines.iter().zip(origins) {
        // Letters have y upwards.
        let place = |at: CGPoint| {
            let upright = matrix(1.0, 0.0, 0.0, -1.0, origin.x + at.x, origin.y - at.y);
            CGAffineTransformConcat(upright, turn)
        };
        for run in line_runs(&line.line) {
            if !add_letters(&shapes, &run, &place) {
                pictures.push((run, place(CGPoint::ZERO)));
            }
        }
        for (y, thick) in rules(look, face) {
            let rule = CGRect::new(
                CGPoint::new(origin.x, origin.y + y),
                CGSize::new(line.width, thick),
            );
            // SAFETY: the matrix lives through the call.
            unsafe { CGMutablePath::add_rect(Some(&shapes), &turn, rule) };
        }
    }

    if let Some((outline, thickness)) = look.outline {
        CGContext::set_stroke_color_with_color(c, Some(&color(outline)));
        CGContext::set_line_width(c, f64::from(thickness));
        CGContext::set_line_join(c, CGLineJoin::Round);
        CGContext::add_path(c, Some(&shapes));
        CGContext::stroke_path(c);
    }
    CGContext::save_g_state(c);
    CGContext::add_path(c, Some(&shapes));
    if let Some((second, degrees)) = look.gradient {
        CGContext::clip(c);
        gradient(
            &context,
            space.as_deref(),
            look.color,
            second,
            degrees,
            size,
        );
    } else {
        CGContext::set_fill_color_with_color(c, Some(&color(look.color)));
        CGContext::fill_path(c);
    }
    CGContext::restore_g_state(c);
    for (run, place) in pictures {
        CGContext::save_g_state(c);
        CGContext::set_alpha(c, f64::from(look.color[3]) / 255.0);
        CGContext::concat_ctm(c, place);
        CGContext::set_text_matrix(c, matrix(1.0, 0.0, 0.0, 1.0, 0.0, 0.0));
        CGContext::set_text_position(c, 0.0, 0.0);
        // SAFETY: an empty range means the whole run.
        unsafe { run.draw(&context, NO_RANGE) };
        CGContext::restore_g_state(c);
    }
}

/// Where each line's baseline starts, along the lines and across them, in
/// a picture of `size`.
fn origins(
    look: &TextLook,
    face: &Face,
    lines: &[Line],
    block: (f64, f64),
    (width, height): (f64, f64),
) -> Vec<CGPoint> {
    let outline = look.outline.map_or(0.0, |(_, size)| f64::from(size));
    let (align, valign) = if look.vertical {
        (look.valign, look.align.turned())
    } else {
        (look.align, look.valign)
    };
    // Without a fixed box the text fills the picture, up to a pixel that
    // makes its sides even: that one stays at the end.
    let (long, high) = match (look.fixed, look.vertical) {
        (None, _) => block,
        (Some(_), false) => (width, height),
        (Some(_), true) => (height, width),
    };
    let top = (high - block.1) * valign.before() + outline / 2.0;
    (lines.iter().enumerate())
        .map(|(i, line)| {
            CGPoint::new(
                (long - outline - line.width) * align.before() + outline / 2.0,
                top + face.height * i as f64 + face.ascent,
            )
        })
        .collect()
}

/// An empty range: all of it.
const NO_RANGE: CFRange = CFRange {
    location: 0,
    length: 0,
};

/// The pieces of a line, each in one font: macOS takes another one for
/// letters the wanted font lacks.
fn line_runs(line: &CTLine) -> Vec<CFRetained<CTRun>> {
    // SAFETY: a line's runs are an array of runs.
    unsafe {
        let runs = line.glyph_runs();
        runs.cast_unchecked::<CTRun>().iter().collect()
    }
}

/// Adds the outlines of a run's letters; `false` if they are pictures
/// (emoji), which have none.
fn add_letters(
    shapes: &CGMutablePath,
    run: &CTRun,
    place: &impl Fn(CGPoint) -> CGAffineTransform,
) -> bool {
    // SAFETY: every run has its font among its attributes, under this key.
    let font = unsafe {
        let attributes = run.attributes();
        let attributes = attributes.cast_unchecked::<CFString, CFType>();
        attributes.get(kCTFontAttributeName)
    };
    let Some(font) = font.and_then(|f| f.downcast::<CTFont>().ok()) else {
        return true;
    };
    // SAFETY: a plain question to a font.
    if unsafe { font.symbolic_traits() }.contains(CTFontSymbolicTraits::TraitColorGlyphs) {
        return false;
    }
    // SAFETY: a plain question to a run.
    let count = unsafe { run.glyph_count() } as usize;
    let mut glyphs: Vec<CGGlyph> = vec![0; count];
    let mut places = vec![CGPoint::ZERO; count];
    if count > 0 {
        // SAFETY: both have room for all glyphs of the run.
        unsafe {
            run.glyphs(NO_RANGE, NonNull::from(&mut glyphs[..]).cast());
            run.positions(NO_RANGE, NonNull::from(&mut places[..]).cast());
        }
    }
    for (glyph, at) in glyphs.into_iter().zip(places) {
        let matrix = place(at);
        // SAFETY: the matrix lives through the call; spaces have no path.
        unsafe {
            if let Some(path) = font.path_for_glyph(glyph, &matrix) {
                CGMutablePath::add_path(Some(shapes), null(), Some(&path));
            }
        }
    }
    true
}

/// The lines under and through the text: from the baseline downwards, and
/// how thick.
fn rules(look: &TextLook, face: &Face) -> Vec<(f64, f64)> {
    // SAFETY: plain questions to a font.
    let (under, thick, x_height) = unsafe {
        (
            -face.font.underline_position(),
            face.font.underline_thickness().max(1.0),
            face.font.x_height(),
        )
    };
    let mut rules = Vec::new();
    if look.underline {
        rules.push((under - thick / 2.0, thick));
    }
    if look.strikeout {
        rules.push(((-x_height - thick) / 2.0, thick));
    }
    rules
}

/// Fills what is clipped with a gradient across the whole picture.
fn gradient(
    context: &CGContext,
    space: Option<&CGColorSpace>,
    first: [u8; 4],
    second: [u8; 4],
    degrees: f64,
    size: (usize, usize),
) {
    let parts: Vec<CGFloat> = (first.into_iter().chain(second))
        .map(|part| f64::from(part) / 255.0)
        .collect();
    // SAFETY: two colours of four parts; no places means start and end.
    let gradient = unsafe { CGGradient::with_color_components(space, parts.as_ptr(), null(), 2) };
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (x, y) = (size.0 as f64 / 2.0, size.1 as f64 / 2.0);
    // So far from the middle that the corners get the plain colours.
    let reach = (x * cos).abs() + (y * sin).abs();
    CGContext::draw_linear_gradient(
        Some(context),
        gradient.as_deref(),
        CGPoint::new(x - cos * reach, y - sin * reach),
        CGPoint::new(x + cos * reach, y + sin * reach),
        CGGradientDrawingOptions::DrawsBeforeStartLocation
            | CGGradientDrawingOptions::DrawsAfterEndLocation,
    );
}

fn color(rgba: [u8; 4]) -> CFRetained<CGColor> {
    let [r, g, b, a] = rgba.map(|part| f64::from(part) / 255.0);
    CGColor::new_srgb(r, g, b, a)
}

fn matrix(a: f64, b: f64, c: f64, d: f64, tx: f64, ty: f64) -> CGAffineTransform {
    CGAffineTransform { a, b, c, d, tx, ty }
}

/// Undoes that the colours are multiplied by their opacity.
fn straighten(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 || alpha == 255 {
            continue;
        }
        for part in &mut pixel[..3] {
            *part = ((u32::from(*part) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(text: &str) -> TextLook {
        TextLook {
            text: text.into(),
            family: "Arial".into(),
            size: 64,
            bold: false,
            italic: false,
            underline: false,
            strikeout: false,
            color: [255, 0, 0, 255],
            gradient: None,
            background: [0; 4],
            outline: None,
            align: TextAlign::Start,
            valign: TextAlign::Start,
            vertical: false,
            fixed: None,
            antialiasing: true,
        }
    }

    /// The box around what is painted: left, top, right, bottom.
    fn ink(frame: &Frame) -> Option<(u32, u32, u32, u32)> {
        let mut around: Option<(u32, u32, u32, u32)> = None;
        for (i, pixel) in frame.rgba.as_chunks::<4>().0.iter().enumerate() {
            if pixel[3] < 128 {
                continue;
            }
            let (x, y) = (i as u32 % frame.width, i as u32 / frame.width);
            let (l, t, r, b) = around.unwrap_or((x, y, x, y));
            around = Some((l.min(x), t.min(y), r.max(x), b.max(y)));
        }
        around
    }

    #[test]
    fn a_line_is_as_high_as_the_font_is_big() {
        let frame = draw_text(&look("Hxg"));
        assert!((64..=70).contains(&frame.height), "{}", frame.height);
        assert_eq!((frame.width % 2, frame.height % 2), (0, 0));
        let (left, top, right, bottom) = ink(&frame).expect("letters");
        assert!(left < 10 && right > frame.width - 10);
        assert!(top > 0 && bottom < frame.height);
        // Upright: the g reaches below the others, so its column is lower.
        let column = |x: u32| {
            (0..frame.height)
                .rev()
                .find(|y| frame.rgba[((y * frame.width + x) * 4 + 3) as usize] > 128)
        };
        assert!(column(right - 2) > column(left + 1));
        // The colour stays pure where the edge is half see-through.
        let paints = frame.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 16);
        assert!(paints.clone().count() > 100);
        assert!(paints.clone().all(|p| p[0] > 240 && p[1] == 0));
    }

    #[test]
    fn lines_and_alignment() {
        let one = draw_text(&look("wide wide\ni"));
        let two = draw_text(&TextLook {
            align: TextAlign::End,
            ..look("wide wide\ni")
        });
        assert_eq!((one.width, one.height), (two.width, two.height));
        assert!(one.height >= 128);
        let lower = |f: &Frame| {
            let from = (f.width * (f.height / 2 + 8) * 4) as usize;
            ink(&Frame {
                width: f.width,
                height: f.height - f.height / 2 - 8,
                rgba: f.rgba[from..].to_vec(),
            })
            .expect("the second line")
        };
        assert!(lower(&one).2 < one.width / 4);
        assert!(lower(&two).0 > one.width * 3 / 4);
        // A last line break adds no line.
        assert_eq!(draw_text(&look("a\n")).height, draw_text(&look("a")).height);
    }

    #[test]
    fn a_fixed_box_wraps_and_places() {
        let fixed = Some(TextBox {
            width: 300,
            height: 400,
            wrap: true,
        });
        let text = "several words that need more than one line";
        let top = draw_text(&TextLook {
            fixed,
            ..look(text)
        });
        assert_eq!((top.width, top.height), (300, 400));
        assert!(ink(&top).expect("text").3 > 128);
        let low = draw_text(&TextLook {
            valign: TextAlign::End,
            align: TextAlign::Center,
            fixed,
            ..look("low")
        });
        let (left, top, right, _) = ink(&low).expect("text");
        assert!(top > 330);
        assert!((left + right).abs_diff(300) < 8, "{left} {right}");
    }

    #[test]
    fn outline_background_and_empty_text() {
        let plain = draw_text(&look("O"));
        let outlined = draw_text(&TextLook {
            outline: Some(([0, 0, 255, 255], 10)),
            ..look("O")
        });
        assert_eq!(outlined.height, plain.height + 10);
        assert!(outlined.rgba.as_chunks::<4>().0.contains(&[0, 0, 255, 255]));
        assert!(outlined.rgba.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        let backed = draw_text(&TextLook {
            background: [0, 255, 0, 255],
            ..look("O")
        });
        assert_eq!(backed.rgba[..4], [0, 255, 0, 255]);
        // Empty: nothing to see, but as high as a line, as OBS has it.
        let empty = draw_text(&TextLook {
            background: [0, 255, 0, 255],
            ..look("")
        });
        assert_eq!((empty.width, empty.height), (2, 64));
        assert!(empty.rgba.iter().all(|&b| b == 0));
    }

    #[test]
    fn gradients_and_text_from_top_to_bottom() {
        let frame = draw_text(&TextLook {
            gradient: Some(([0, 0, 255, 255], 0.0)),
            ..look("MMMMMM")
        });
        let paints: Vec<(u32, &[u8; 4])> = (frame.rgba.as_chunks::<4>().0.iter().enumerate())
            .filter(|(_, p)| p[3] == 255)
            .map(|(i, p)| (i as u32 % frame.width, p))
            .collect();
        assert!((paints.iter().filter(|(x, _)| *x < 20)).all(|(_, p)| p[0] > 200));
        assert!((paints.iter().filter(|(x, _)| *x > frame.width - 20)).all(|(_, p)| p[2] > 200));

        let down = draw_text(&TextLook {
            vertical: true,
            ..look("MMMM\ni")
        });
        assert!(down.height > down.width);
        // The first line is the right one, and the short one begins at the top.
        let left: Vec<u32> = (down.rgba.as_chunks::<4>().0.iter().enumerate())
            .filter(|(i, p)| p[3] > 128 && (*i as u32 % down.width) < down.width / 2 - 6)
            .map(|(i, _)| i as u32 / down.width)
            .collect();
        assert!(left.iter().all(|&y| y < down.height / 3), "{left:?}");
        assert!(!left.is_empty());
    }

    #[test]
    fn emoji_and_missing_fonts() {
        let emoji = draw_text(&look("🎉"));
        let colours: std::collections::HashSet<&[u8; 4]> =
            (emoji.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] == 255)).collect();
        assert!(colours.len() > 20, "a picture in colour");
        for family in ["Segoe UI", "No Such Font", ""] {
            let frame = draw_text(&TextLook {
                family: family.into(),
                ..look("Text")
            });
            assert!(ink(&frame).is_some(), "{family}");
        }
        let bold = draw_text(&TextLook {
            bold: true,
            ..look("Text")
        });
        assert!(bold.width > draw_text(&look("Text")).width);
    }
}
