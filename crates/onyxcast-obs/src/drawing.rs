//! What the streamer draws on the stream's picture (`docs/concept.md`
//! §5.62): a private source as large as the canvas, for an output channel
//! above everything else.
//!
//! Every line is a mesh the graphics card paints, so nothing the size of
//! the picture is ever uploaded. A line that changed gets a new mesh when
//! the next video frame is drawn, however often the mouse moved before it.
//! Where a line's pieces meet they share an edge or a round end covers the
//! gap; the ends overlap the line, which shows once it is see-through, so
//! a line that fades is painted into a picture of its own first.

use std::ffi::{CStr, c_char, c_void};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use onyxcast_obs_sys as sys;

use crate::data::cstring;
use crate::shared_effect::{SharedEffect, argb, param};
use crate::{Context, Data, Error, Source};

const DRAWING_SOURCE: &str = "onyxcast_drawing";

/// How long a line takes to go once it fades.
pub const DRAWING_FADE_NS: u64 = 500_000_000;

/// A line through its points; one point alone is a dot.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawnLine {
    /// In pixels of the canvas.
    pub points: Vec<(f32, f32)>,
    /// Half as thick as the line, in pixels.
    pub radius: f32,
    /// 0xAABBGGRR, as OBS keeps colours.
    pub color: u32,
    /// When it begins to go, by [`crate::clock_ns`].
    pub fades: Option<u64>,
}

/// The lines, and the source that shows them.
pub struct Drawing {
    source: Source,
    shared: Arc<Shared>,
}

impl Context {
    /// Registers what [`Context::create_drawing`] uses.
    pub fn register_drawing(&self) {
        // libobs keeps a pointer to the id: it lives as long as the program.
        let id = Box::leak(cstring(DRAWING_SOURCE).into_boxed_c_str()).as_ptr();
        let info = sys::obs_source_info {
            id,
            type_: sys::OBS_SOURCE_TYPE_INPUT,
            output_flags: sys::OBS_SOURCE_VIDEO
                | sys::OBS_SOURCE_CUSTOM_DRAW
                | sys::OBS_SOURCE_CAP_DISABLED,
            get_name: Some(source_name),
            create: Some(create),
            destroy: Some(destroy),
            get_width: Some(width),
            get_height: Some(height),
            video_render: Some(render),
            ..Default::default()
        };
        // SAFETY: libobs is running (`self` lives); info is valid for the
        // call and libobs copies it; the id is leaked.
        unsafe { sys::obs_register_source_s(&info, std::mem::size_of::<sys::obs_source_info>()) };
    }

    /// A drawing without a line, `size` pixels large.
    pub fn create_drawing(&self, name: &str, size: (u32, u32)) -> Result<Drawing, Error> {
        let source = self.create_private_source(DRAWING_SOURCE, name, &Data::new())?;
        // SAFETY: the source is live and of our type, so its data is null or
        // what `create` made of an Arc, which lives until `destroy`; it gets
        // one more reference for us.
        let shared = unsafe {
            let data = sys::obs_obj_get_data(source.as_ptr().cast()).cast::<Shared>();
            if data.is_null() {
                return Err(Error::CreateFailed {
                    kind: "source",
                    id: DRAWING_SOURCE.into(),
                });
            }
            Arc::increment_strong_count(data);
            Arc::from_raw(data)
        };
        let drawing = Drawing { source, shared };
        drawing.set_size(size);
        Ok(drawing)
    }
}

impl Drawing {
    pub fn source(&self) -> &Source {
        &self.source
    }

    pub fn set_size(&self, size: (u32, u32)) {
        self.shared.lock().size = size;
    }

    /// Draws `line`, above the others if `id` is new and otherwise instead
    /// of what it was.
    pub fn set(&self, id: u64, line: DrawnLine) {
        let mut board = self.shared.lock();
        match board.lines.iter_mut().find(|l| l.id == id) {
            Some(kept) => {
                // Another colour or time needs no other mesh.
                kept.changed |= kept.line.points != line.points || kept.line.radius != line.radius;
                kept.line = line;
            }
            None => board.lines.push(Kept {
                id,
                line,
                mesh: Mesh::NONE,
                changed: true,
            }),
        }
    }

    pub fn remove(&self, id: u64) {
        let mut board = self.shared.lock();
        if let Some(at) = board.lines.iter().position(|l| l.id == id) {
            let gone = board.lines.remove(at);
            // It is freed where the graphics card is at hand.
            board.gone.push(gone.mesh);
        }
    }
}

/// The source's `data`: an [`Arc`] of it.
#[derive(Debug)]
struct Shared(Mutex<Board>);

impl Shared {
    /// Held for a moment only: the graphics thread waits for it.
    fn lock(&self) -> MutexGuard<'_, Board> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug, Default)]
struct Board {
    size: (u32, u32),
    /// The first is the lowest.
    lines: Vec<Kept>,
    gone: Vec<Mesh>,
    /// Where a line that goes is painted; null while none does.
    alone: Option<Alone>,
}

#[derive(Debug)]
struct Kept {
    id: u64,
    line: DrawnLine,
    mesh: Mesh,
    /// The mesh is an older one.
    changed: bool,
}

/// A mesh on the graphics card, or null.
#[derive(Debug, Clone, Copy)]
struct Mesh {
    buffer: *mut sys::gs_vertbuffer_t,
    corners: u32,
}

#[derive(Debug)]
struct Alone(*mut sys::gs_texrender_t);

// SAFETY: the pointers are only used in the graphics context, which libobs
// lets one thread hold at a time.
unsafe impl Send for Mesh {}
// SAFETY: as above.
unsafe impl Send for Alone {}

/// How much is left of a line that begins to go at `fades`.
fn left(fades: Option<u64>, now: u64) -> f32 {
    let gone = fades.map_or(0, |at| now.saturating_sub(at));
    1.0 - (gone as f32 / DRAWING_FADE_NS as f32).min(1.0)
}

// --- The mesh ------------------------------------------------------------------

/// A corner of a triangle: where it is, and how far from the line's middle
/// (across and along), which the shader makes a smooth edge of.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Corner {
    at: (f32, f32),
    off: (f32, f32),
}

/// A line's triangles, three corners each.
fn triangles(points: &[(f32, f32)], radius: f32) -> Vec<Corner> {
    // Points on the same spot have no direction.
    let mut path: Vec<(f32, f32)> = Vec::with_capacity(points.len());
    for &p in points {
        if path.last().is_none_or(|&q| length(sub(p, q)) > 0.01) {
            path.push(p);
        }
    }
    // A pixel more than the line, for its smooth edge.
    let reach = radius + 1.0;
    let mut out = Vec::with_capacity(path.len() * 6 + 12);
    let Some(&first) = path.first() else {
        return out;
    };
    if path.len() == 1 {
        half_disc(&mut out, first, (1.0, 0.0), reach);
        half_disc(&mut out, first, (-1.0, 0.0), reach);
        return out;
    }
    let ways: Vec<((f32, f32), f32)> = path
        .windows(2)
        .map(|w| {
            let way = sub(w[1], w[0]);
            let long = length(way);
            ((way.0 / long, way.1 / long), long)
        })
        .collect();
    half_disc(&mut out, first, (-ways[0].0.0, -ways[0].0.1), reach);
    // To the left of the way, as far as the line reaches.
    let mut from = side(ways[0].0, reach);
    for (i, &(way, long)) in ways.iter().enumerate() {
        let (a, b) = (path[i], path[i + 1]);
        let next = ways.get(i + 1);
        let shared = next.and_then(|&(to, to_long)| mitre(way, to, long.min(to_long), reach));
        let to = shared.unwrap_or_else(|| side(way, reach));
        let corner = |p: (f32, f32), s: (f32, f32), across: f32| Corner {
            at: (p.0 + s.0 * across, p.1 + s.1 * across),
            off: (0.0, reach * across),
        };
        let (a1, a2) = (corner(a, from, 1.0), corner(a, from, -1.0));
        let (b1, b2) = (corner(b, to, 1.0), corner(b, to, -1.0));
        out.extend([a1, a2, b1, b1, a2, b2]);
        from = match (shared, next) {
            (Some(shared), _) => shared,
            // A sharp turn, or the end of the line: a round end.
            (None, next) => {
                half_disc(&mut out, b, way, reach);
                next.map_or((0.0, 0.0), |&(way, _)| side(way, reach))
            }
        };
    }
    out
}

/// Where the edges of two pieces of a line meet, from the point between
/// them, if the turn is slight and both pieces are long enough for it.
fn mitre(a: (f32, f32), b: (f32, f32), shorter: f32, reach: f32) -> Option<(f32, f32)> {
    // Half the turn's cosine is how much longer the shared edge is.
    let middle = (a.0 + b.0, a.1 + b.1);
    let cos = length(middle) / 2.0;
    if cos < 0.8 {
        return None;
    }
    // The inner corner lies this far back on both pieces.
    let back = reach * (1.0 - cos * cos).max(0.0).sqrt() / cos;
    let way = (middle.0 / (2.0 * cos), middle.1 / (2.0 * cos));
    (back < shorter).then(|| side(way, reach / cos))
}

fn half_disc(out: &mut Vec<Corner>, at: (f32, f32), way: (f32, f32), reach: f32) {
    let across = side(way, 1.0);
    let corner = |x: f32, y: f32| Corner {
        at: (
            at.0 + (across.0 * y + way.0 * x) * reach,
            at.1 + (across.1 * y + way.1 * x) * reach,
        ),
        off: (x * reach, y * reach),
    };
    let (a1, a2) = (corner(0.0, 1.0), corner(0.0, -1.0));
    let (b1, b2) = (corner(1.0, 1.0), corner(1.0, -1.0));
    out.extend([a1, a2, b1, b1, a2, b2]);
}

fn sub(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    (a.0 - b.0, a.1 - b.1)
}

fn length((x, y): (f32, f32)) -> f32 {
    x.hypot(y)
}

fn side(way: (f32, f32), long: f32) -> (f32, f32) {
    (-way.1 * long, way.0 * long)
}

/// The part of the picture a line covers: x, y, width and height.
fn part(line: &DrawnLine, size: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
    let reach = line.radius + 2.0;
    let span = |of: fn(&(f32, f32)) -> f32, most: u32| {
        let (low, high) = line
            .points
            .iter()
            .map(of)
            .fold((f32::MAX, f32::MIN), |(low, high), v| {
                (low.min(v), high.max(v))
            });
        let low = (low - reach).floor().clamp(0.0, most as f32) as u32;
        let high = (high + reach).ceil().clamp(0.0, most as f32) as u32;
        (low, high.saturating_sub(low))
    };
    let (x, width) = span(|p| p.0, size.0);
    let (y, height) = span(|p| p.1, size.1);
    (width > 0 && height > 0).then_some((x, y, width, height))
}

// --- Drawing -------------------------------------------------------------------

struct Params {
    colour: *mut sys::gs_eparam_t,
    radius: *mut sys::gs_eparam_t,
    image: *mut sys::gs_eparam_t,
    left: *mut sys::gs_eparam_t,
}

static EFFECT: SharedEffect<Params> = SharedEffect::new(
    c"onyxcast drawing.effect",
    include_str!("drawing.effect"),
    Params::new,
);

impl Params {
    /// # Safety
    /// In the graphics context; the effect is live.
    unsafe fn new(raw: *mut sys::gs_effect_t) -> Self {
        // SAFETY: the caller's.
        let param = |name| unsafe { param(raw, name) };
        Self {
            colour: param(c"colour"),
            radius: param(c"radius"),
            image: param(c"image"),
            left: param(c"left"),
        }
    }

    /// # Safety
    /// In the graphics context; the effect is live and the mesh is there.
    unsafe fn line(&self, raw: *mut sys::gs_effect_t, line: &DrawnLine, mesh: Mesh) {
        // SAFETY: the caller's. The loop ends after the technique's passes.
        unsafe {
            sys::gs_effect_set_color(self.colour, argb(line.color));
            sys::gs_effect_set_float(self.radius, line.radius);
            while sys::gs_effect_loop(raw, c"Line".as_ptr()) {
                sys::gs_load_vertexbuffer(mesh.buffer);
                sys::gs_load_indexbuffer(std::ptr::null_mut());
                sys::gs_draw(sys::GS_TRIS, 0, mesh.corners);
            }
            sys::gs_load_vertexbuffer(std::ptr::null_mut());
        }
    }

    /// Draws the line with `left` of it still there: on its own first, so
    /// it is even where its pieces lie on each other.
    ///
    /// # Safety
    /// As [`Params::line`].
    unsafe fn fading(
        &self,
        raw: *mut sys::gs_effect_t,
        (line, mesh): (&DrawnLine, Mesh),
        left: f32,
        size: (u32, u32),
        alone: *mut sys::gs_texrender_t,
    ) {
        let Some((x, y, width, height)) = part(line, size) else {
            return;
        };
        // SAFETY: the caller's; every begin and push has its end.
        unsafe {
            sys::gs_texrender_reset(alone);
            if !sys::gs_texrender_begin(alone, size.0, size.1) {
                return;
            }
            let clear = sys::vec4 {
                __bindgen_anon_1: sys::vec4__bindgen_ty_1 { ptr: [0.0; 4] },
            };
            sys::gs_clear(sys::GS_CLEAR_COLOR, &clear, 0.0, 0);
            sys::gs_ortho(0.0, size.0 as f32, 0.0, size.1 as f32, -100.0, 100.0);
            sys::gs_blend_state_push();
            sys::gs_blend_function_separate(
                sys::GS_BLEND_SRCALPHA,
                sys::GS_BLEND_INVSRCALPHA,
                sys::GS_BLEND_ONE,
                sys::GS_BLEND_INVSRCALPHA,
            );
            self.line(raw, line, mesh);
            sys::gs_blend_state_pop();
            sys::gs_texrender_end(alone);

            let picture = sys::gs_texrender_get_texture(alone);
            sys::gs_effect_set_texture(self.image, picture);
            sys::gs_effect_set_float(self.left, left);
            sys::gs_blend_state_push();
            // Its colours are multiplied by its alpha by now.
            sys::gs_blend_function(sys::GS_BLEND_ONE, sys::GS_BLEND_INVSRCALPHA);
            sys::gs_matrix_push();
            sys::gs_matrix_translate3f(x as f32, y as f32, 0.0);
            while sys::gs_effect_loop(raw, c"Fade".as_ptr()) {
                sys::gs_draw_sprite_subregion(picture, 0, x, y, width, height);
            }
            sys::gs_matrix_pop();
            sys::gs_blend_state_pop();
        }
    }
}

impl Mesh {
    const NONE: Self = Self {
        buffer: std::ptr::null_mut(),
        corners: 0,
    };

    /// # Safety
    /// In the graphics context.
    unsafe fn new(line: &DrawnLine) -> Self {
        let corners = triangles(&line.points, line.radius);
        if corners.is_empty() {
            return Self::NONE;
        }
        // SAFETY: the caller's. libobs collects the corners between start
        // and save and makes a buffer of them, or null.
        unsafe {
            sys::gs_render_start(true);
            for corner in &corners {
                sys::gs_texcoord(corner.off.0, corner.off.1, 0);
                sys::gs_vertex2f(corner.at.0, corner.at.1);
            }
            Self {
                buffer: sys::gs_render_save(),
                corners: corners.len() as u32,
            }
        }
    }

    /// # Safety
    /// In the graphics context; the mesh isn't used after it.
    unsafe fn free(self) {
        if !self.buffer.is_null() {
            // SAFETY: the caller's.
            unsafe { sys::gs_vertexbuffer_destroy(self.buffer) };
        }
    }
}

impl Board {
    /// # Safety
    /// In the graphics context.
    unsafe fn draw(&mut self) {
        // SAFETY: the caller's; a mesh is freed once, when it left the lists.
        unsafe {
            for mesh in self.gone.drain(..) {
                mesh.free();
            }
            for kept in self.lines.iter_mut().filter(|l| l.changed) {
                kept.changed = false;
                kept.mesh.free();
                kept.mesh = Mesh::new(&kept.line);
            }
            let now = sys::obs_get_video_frame_time();
            let fades =
                (self.lines.iter()).any(|l| (0.001..1.0).contains(&left(l.line.fades, now)));
            match (&self.alone, fades) {
                (None, true) => {
                    let alone = sys::gs_texrender_create(sys::GS_RGBA, sys::GS_ZS_NONE);
                    self.alone = Some(Alone(alone));
                }
                // As large as the picture: not kept for nothing.
                (Some(alone), false) => {
                    sys::gs_texrender_destroy(alone.0);
                    self.alone = None;
                }
                _ => {}
            }
            // The colours are as stored, not in linear light.
            let before = sys::gs_framebuffer_srgb_enabled();
            sys::gs_enable_framebuffer_srgb(false);
            EFFECT.with(|raw, params| {
                for kept in self.lines.iter().filter(|l| !l.mesh.buffer.is_null()) {
                    let left = left(kept.line.fades, now);
                    if left >= 1.0 {
                        params.line(raw, &kept.line, kept.mesh);
                    } else if left >= 0.001
                        && let Some(alone) = &self.alone
                    {
                        params.fading(raw, (&kept.line, kept.mesh), left, self.size, alone.0);
                    }
                }
            });
            sys::gs_enable_framebuffer_srgb(before);
        }
    }
}

// --- The source type -------------------------------------------------------------

unsafe extern "C" fn source_name(_: *mut c_void) -> *const c_char {
    const NAME: &CStr = c"Drawing";
    NAME.as_ptr()
}

unsafe extern "C" fn create(_: *mut sys::obs_data_t, _: *mut sys::obs_source_t) -> *mut c_void {
    EFFECT.join();
    Arc::into_raw(Arc::new(Shared(Mutex::default())))
        .cast_mut()
        .cast()
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    // SAFETY: made by Arc::into_raw above; libobs destroys it once, after
    // the last frame with it. obs_enter_graphics takes the context.
    unsafe {
        let shared = Arc::from_raw(data.cast::<Shared>().cast_const());
        let board = std::mem::take(&mut *shared.lock());
        sys::obs_enter_graphics();
        for mesh in (board.gone.iter().copied()).chain(board.lines.iter().map(|l| l.mesh)) {
            mesh.free();
        }
        if let Some(alone) = board.alone {
            sys::gs_texrender_destroy(alone.0);
        }
        sys::obs_leave_graphics();
    }
    EFFECT.leave();
}

unsafe extern "C" fn width(data: *mut c_void) -> u32 {
    // SAFETY: libobs calls this for a live source, whose data `create` made.
    unsafe { (*data.cast::<Shared>()).lock().size.0 }
}

unsafe extern "C" fn height(data: *mut c_void) -> u32 {
    // SAFETY: as in width.
    unsafe { (*data.cast::<Shared>()).lock().size.1 }
}

unsafe extern "C" fn render(data: *mut c_void, _: *mut sys::gs_effect_t) {
    // SAFETY: as in width; libobs has the graphics context entered.
    unsafe { (*data.cast::<Shared>()).lock().draw() };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How strongly the line covers a pixel, as the graphics card does it.
    fn cover(mesh: &[Corner], radius: f32, p: (f32, f32)) -> f32 {
        let (triangles, _) = mesh.as_chunks::<3>();
        let mut seen = 0.0f32;
        for [a, b, c] in triangles {
            let cross = |a: (f32, f32), b: (f32, f32)| a.0 * b.1 - a.1 * b.0;
            let whole = cross(sub(b.at, a.at), sub(c.at, a.at));
            if whole == 0.0 {
                continue;
            }
            let v = cross(sub(p, a.at), sub(c.at, a.at)) / whole;
            let w = cross(sub(b.at, a.at), sub(p, a.at)) / whole;
            let u = 1.0 - v - w;
            if u < -1e-4 || v < -1e-4 || w < -1e-4 {
                continue;
            }
            let mix = |of: fn(&Corner) -> f32| u * of(a) + v * of(b) + w * of(c);
            let off = length((mix(|c| c.off.0), mix(|c| c.off.1)));
            let part = (radius + 0.5 - off).clamp(0.0, 1.0);
            seen += part * (1.0 - seen);
        }
        seen
    }

    #[test]
    fn a_dot_is_round() {
        let mesh = triangles(&[(10.0, 10.0)], 4.0);
        assert_eq!(mesh.len(), 12);
        assert_eq!(cover(&mesh, 4.0, (10.1, 10.0)), 1.0);
        assert_eq!(cover(&mesh, 4.0, (13.0, 10.0)), 1.0);
        assert_eq!(cover(&mesh, 4.0, (13.4, 13.4)), 0.0);
        // The same point over and over is still a dot.
        assert_eq!(triangles(&[(10.0, 10.0); 5], 4.0), mesh);
        assert_eq!(triangles(&[], 4.0), []);
    }

    #[test]
    fn a_line_has_smooth_edges_and_round_ends() {
        let mesh = triangles(&[(10.0, 20.0), (50.0, 20.0)], 5.0);
        // Two ends and a piece between them.
        assert_eq!(mesh.len(), 18);
        for x in [6.0, 10.0, 30.0, 50.0, 54.0] {
            assert_eq!(cover(&mesh, 5.0, (x, 20.0)), 1.0, "{x}");
        }
        assert!((cover(&mesh, 5.0, (30.0, 25.0)) - 0.5).abs() < 1e-3);
        assert_eq!(cover(&mesh, 5.0, (30.0, 26.0)), 0.0);
        assert_eq!(cover(&mesh, 5.0, (56.0, 20.0)), 0.0);
        // The corner of the end is cut.
        assert_eq!(cover(&mesh, 5.0, (54.5, 24.5)), 0.0);
    }

    #[test]
    fn a_slight_turn_shares_an_edge_and_a_sharp_one_is_round() {
        // No round end in the middle, and no gap on the outside.
        let slight = triangles(&[(0.0, 0.0), (40.0, 0.0), (80.0, 10.0)], 6.0);
        assert_eq!(slight.len(), 6 + 6 + 6 + 6);
        assert_eq!(cover(&slight, 6.0, (40.5, -5.0)), 1.0);
        let sharp = triangles(&[(0.0, 0.0), (40.0, 0.0), (40.0, 40.0)], 6.0);
        assert_eq!(sharp.len(), 6 + 6 + 6 + 6 + 6);
        assert_eq!(cover(&sharp, 6.0, (43.0, -3.0)), 1.0);
        assert_eq!(cover(&sharp, 6.0, (45.5, -5.5)), 0.0);
        // Back where it came from.
        let back = triangles(&[(0.0, 0.0), (40.0, 0.0), (0.0, 0.0)], 6.0);
        assert_eq!(cover(&back, 6.0, (44.0, 0.0)), 1.0);
        // Pieces shorter than the turn needs don't fold over.
        let tight = triangles(&[(0.0, 0.0), (1.0, 0.0), (1.9, 0.5)], 20.0);
        for corner in &tight {
            assert!(length(corner.at) < 40.0, "{corner:?}");
        }
    }

    #[test]
    fn a_line_fades_after_its_time() {
        let at = 7_000_000_000;
        assert_eq!(left(None, u64::MAX), 1.0);
        assert_eq!(left(Some(at), 0), 1.0);
        assert_eq!(left(Some(at), at), 1.0);
        assert_eq!(left(Some(at), at + DRAWING_FADE_NS / 2), 0.5);
        assert_eq!(left(Some(at), at + DRAWING_FADE_NS), 0.0);
        assert_eq!(left(Some(at), u64::MAX), 0.0);
    }

    #[test]
    fn only_the_part_with_the_line_is_painted_again() {
        let mut line = DrawnLine {
            points: vec![(100.0, 50.0), (200.0, 80.0)],
            radius: 3.0,
            color: 0xFFFF_FFFF,
            fades: None,
        };
        assert_eq!(part(&line, (1920, 1080)), Some((95, 45, 110, 40)));
        // Partly and wholly outside.
        line.points = vec![(-50.0, 5.0), (10.0, 5.0)];
        assert_eq!(part(&line, (1920, 1080)), Some((0, 0, 15, 10)));
        line.points = vec![(-50.0, 5.0)];
        assert_eq!(part(&line, (1920, 1080)), None);
        line.points.clear();
        assert_eq!(part(&line, (1920, 1080)), None);
    }

    #[test]
    fn the_shader_has_what_is_asked_of_it() {
        let code = include_str!("drawing.effect");
        for name in ["technique Line ", "technique Fade ", "float left;"] {
            assert!(code.contains(name), "{name}");
        }
    }
}
