//! Screenshots of the program: the main view's last frame, copied from the
//! GPU and saved as PNG (`docs/concept.md` §5.5).

use std::io;
use std::path::Path;

use onyxcast_obs_sys as sys;

use crate::{AsSource, Context, Error};

/// A picture as 8-bit RGBA, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screenshot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Screenshot {
    /// The pixel at `x`,`y` as RGBA; `None` outside the picture.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let at = (y as usize * self.width as usize + x as usize) * 4;
        self.rgba.get(at..at + 4)?.try_into().ok()
    }

    /// Writes the picture to `path` as PNG (opaque RGB, as OBS saves them).
    pub fn save_png(&self, path: &Path) -> io::Result<()> {
        let file = io::BufWriter::new(std::fs::File::create(path)?);
        let mut encoder = png::Encoder::new(file, self.width, self.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        let rgb: Vec<u8> = (self.rgba.as_chunks::<4>().0.iter())
            .flat_map(|&[r, g, b, _]| [r, g, b])
            .collect();
        writer.write_image_data(&rgb).map_err(io::Error::other)?;
        writer.finish().map_err(io::Error::other)
    }
}

impl Context {
    /// The program as last rendered (every output channel over each other,
    /// at the canvas size). Copies the main view's texture through a
    /// staging surface, which waits for the GPU, so it takes a few ms.
    pub fn screenshot(&self) -> Result<Screenshot, Error> {
        // SAFETY: libobs is running (&self). The graphics context is held
        // between enter and leave, so the render thread can't use it; every
        // pointer is checked for null before use, the stage surface is
        // destroyed before leaving, and the mapped rows are read only while
        // mapped and within `linesize * height` bytes.
        unsafe {
            sys::obs_enter_graphics();
            let result = copy_main_texture();
            sys::obs_leave_graphics();
            result
        }
    }
}

impl Context {
    /// `source` by itself on black, at the size `size` makes of its
    /// own, also if the stream doesn't show it. Waits for the GPU like
    /// [`Self::screenshot`].
    pub fn screenshot_of(
        &self,
        source: &dyn AsSource,
        size: impl FnOnce(u32, u32) -> (u32, u32),
    ) -> Result<Screenshot, Error> {
        let raw = source.source_ptr();
        // SAFETY: the source is live; libobs is running (&self) and the
        // graphics context is held between enter and leave.
        unsafe {
            let own = (
                sys::obs_source_get_width(raw),
                sys::obs_source_get_height(raw),
            );
            if own.0 == 0 || own.1 == 0 {
                return Err(Error::Screenshot("the source shows nothing now"));
            }
            let size = size(own.0, own.1);
            sys::obs_enter_graphics();
            let result = render_source(raw, own, size);
            sys::obs_leave_graphics();
            result
        }
    }
}

/// Renders `source` of the size `own` into a texture and copies it. Call
/// with the graphics context entered.
unsafe fn render_source(
    source: *mut sys::obs_source_t,
    own: (u32, u32),
    size: (u32, u32),
) -> Result<Screenshot, Error> {
    // SAFETY: the caller holds the graphics context and a live source.
    unsafe {
        render_to_screenshot(size, || {
            sys::gs_ortho(0.0, own.0 as f32, 0.0, own.1 as f32, -100.0, 100.0);
            crate::selective::render_revealed(source);
        })
    }
}

/// What `draw` draws on black, copied from the GPU. Call with the graphics
/// context entered.
pub(crate) unsafe fn render_to_screenshot(
    (width, height): (u32, u32),
    draw: impl FnOnce(),
) -> Result<Screenshot, Error> {
    let black = sys::vec4 {
        __bindgen_anon_1: sys::vec4__bindgen_ty_1 {
            ptr: [0.0, 0.0, 0.0, 1.0],
        },
    };
    // SAFETY: the caller holds the graphics context; the target is checked
    // for null and destroyed before returning.
    unsafe {
        let target = sys::gs_texrender_create(sys::GS_RGBA, sys::GS_ZS_NONE);
        if target.is_null() {
            return Err(Error::Screenshot("no texture to render to"));
        }
        let result = if sys::gs_texrender_begin(target, width, height) {
            sys::gs_clear(sys::GS_CLEAR_COLOR, &black, 0.0, 0);
            draw();
            sys::gs_texrender_end(target);
            copy_texture(sys::gs_texrender_get_texture(target))
        } else {
            Err(Error::Screenshot("the texture could not be rendered to"))
        };
        sys::gs_texrender_destroy(target);
        result
    }
}

/// Copies the main texture. Call with the graphics context entered.
unsafe fn copy_main_texture() -> Result<Screenshot, Error> {
    // SAFETY: the caller holds the graphics context; libobs keeps the main
    // texture alive while video runs.
    unsafe { copy_texture(sys::obs_get_main_texture()) }
}

/// Copies a texture (null if there is none) from the GPU. Call with the
/// graphics context entered.
unsafe fn copy_texture(texture: *mut sys::gs_texture_t) -> Result<Screenshot, Error> {
    let fail = |why: &'static str| Error::Screenshot(why);
    if texture.is_null() {
        return Err(fail("no video is running"));
    }
    // SAFETY: a live texture, see above.
    let (width, height, format) = unsafe {
        (
            sys::gs_texture_get_width(texture),
            sys::gs_texture_get_height(texture),
            sys::gs_texture_get_color_format(texture),
        )
    };
    let bgr = match format {
        sys::GS_RGBA => false,
        sys::GS_BGRA | sys::GS_BGRX => true,
        _ => return Err(fail("the canvas uses a colour format Onyxcast can't save")),
    };
    // SAFETY: the context is held; the surface is destroyed below.
    let stage = unsafe { sys::gs_stagesurface_create(width, height, format) };
    if stage.is_null() {
        return Err(fail("no staging surface"));
    }
    let mut data: *mut u8 = std::ptr::null_mut();
    let mut linesize = 0u32;
    // SAFETY: `stage` and `texture` share size and format. Mapping waits
    // for the copy; `data` then holds `height` rows of `linesize` bytes.
    let rgba = unsafe {
        sys::gs_stage_texture(stage, texture);
        let rgba = if sys::gs_stagesurface_map(stage, &mut data, &mut linesize) && !data.is_null() {
            let rows = std::slice::from_raw_parts(data, linesize as usize * height as usize);
            let rgba = pack_rows(rows, linesize as usize, width as usize, bgr);
            sys::gs_stagesurface_unmap(stage);
            Some(rgba)
        } else {
            None
        };
        sys::gs_stagesurface_destroy(stage);
        rgba
    };
    let rgba = rgba.ok_or(fail("could not read the frame back from the GPU"))?;
    Ok(Screenshot {
        width,
        height,
        rgba,
    })
}

/// Tight RGBA rows from GPU rows `linesize` bytes apart, swapping blue and
/// red for BGR formats and making every pixel opaque.
fn pack_rows(rows: &[u8], linesize: usize, width: usize, bgr: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(width * 4 * rows.len() / linesize.max(1));
    for row in rows.chunks(linesize.max(1)) {
        for p in row[..(width * 4).min(row.len())].as_chunks::<4>().0 {
            let (r, b) = if bgr { (p[2], p[0]) } else { (p[0], p[2]) };
            out.extend_from_slice(&[r, p[1], b, 255]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_packed() {
        // Two pixels a row, padded to 12 bytes.
        let rows = [
            1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9, //
            7, 8, 9, 0, 10, 11, 12, 0, 9, 9, 9, 9,
        ];
        let rgba = pack_rows(&rows, 12, 2, false);
        assert_eq!(rgba.len(), 16);
        assert_eq!(&rgba[..8], [1, 2, 3, 255, 4, 5, 6, 255]);
        let bgra = pack_rows(&rows, 12, 2, true);
        assert_eq!(&bgra[8..12], [9, 8, 7, 255]);
        let shot = Screenshot {
            width: 2,
            height: 2,
            rgba,
        };
        assert_eq!(shot.pixel(1, 1), Some([10, 11, 12, 255]));
        assert_eq!(shot.pixel(2, 0), None);
    }

    #[test]
    fn saves_a_png() {
        let path = std::env::temp_dir().join(format!("onyxcast-shot-{}.png", std::process::id()));
        let shot = Screenshot {
            width: 3,
            height: 2,
            rgba: [[255, 128, 48, 255]; 6].concat(),
        };
        shot.save_png(&path).unwrap();
        let decoder = png::Decoder::new(io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(&buf[..3], [255, 128, 48]);
        std::fs::remove_file(path).unwrap();
    }
}
