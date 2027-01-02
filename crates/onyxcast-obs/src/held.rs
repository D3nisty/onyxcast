//! Goes on showing a captured window while the window is minimised
//! (`docs/concept.md` §5.67).
//!
//! Windows draws nothing for a minimised window, and libobs' window capture
//! then says it is 0×0 and draws nothing either: the source vanishes from
//! the picture until the window is back. A filter of the app's own, the
//! first one to run so that the user's filters work as always, has such a
//! window opened again out of sight (`parked.rs`), and the capture goes on
//! live.
//!
//! Until that is done, and for windows that can't be opened so, it also
//! takes a copy of the picture a few times a second. While there is no
//! picture of the minimised window it has the copy's size and draws it. In
//! between it passes the source's own picture on untouched. A window that
//! is closed or hidden by its program goes as before.

use std::ffi::{CStr, c_char, c_void};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use onyxcast_obs_sys as sys;

use crate::Context;
use crate::data::cstring;
use crate::move_transition::{Target, draw_textured};
use crate::objects::{Order, Source, owned_str};

/// The filter's type id.
pub const HELD_FILTER: &str = "onyxcast_held_picture";

/// How old the picture may be that stays.
const EVERY: Duration = Duration::from_millis(250);
/// How often windows are looked for that weren't found.
const LOOK_AGAIN: Duration = Duration::from_secs(3);

/// One filter (`data` in the callbacks), only used shared.
struct Held {
    own: *mut sys::obs_source_t,
    state: Mutex<State>,
    /// Only used by who holds the graphics context.
    picture: Mutex<Target>,
}

/// What is known about the window. Nothing of libobs is called while it is
/// locked.
#[derive(Default)]
struct State {
    /// The copy's size; 0×0 without one.
    size: (u32, u32),
    taken: Option<Instant>,
    /// What the source was set to capture then (its setting `window`).
    of: String,
    /// The windows it can be: the source only tells their class and title.
    windows: Vec<isize>,
    looked: Option<Instant>,
}

/// What there is to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Now {
    /// The source's own picture.
    Live((u32, u32)),
    /// The copy.
    Kept((u32, u32)),
    Nothing,
}

impl Now {
    fn size(self) -> (u32, u32) {
        match self {
            Now::Live(size) | Now::Kept(size) => size,
            Now::Nothing => (0, 0),
        }
    }
}

impl State {
    /// What to draw, with the source being `live` large and set to capture
    /// `of`. `minimised` tells whether a window is; `None` if it is gone.
    fn now(
        &self,
        live: (u32, u32),
        of: impl FnOnce() -> String,
        minimised: impl Fn(isize) -> Option<bool>,
    ) -> Now {
        if live.0 > 0 && live.1 > 0 {
            return Now::Live(live);
        }
        let kept = self.size.0 > 0
            && self.size.1 > 0
            && self.windows.iter().any(|&w| minimised(w) == Some(true))
            && self.of == of();
        if kept {
            Now::Kept(self.size)
        } else {
            Now::Nothing
        }
    }

    /// Whether to take a copy of a picture of this size.
    fn is_due(&self, size: (u32, u32), now: Instant) -> bool {
        self.size != size || self.taken.is_none_or(|at| now.duration_since(at) >= EVERY)
    }

    /// Whether to look which window it is.
    fn is_lost(&self, of: &str, now: Instant, minimised: impl Fn(isize) -> Option<bool>) -> bool {
        self.of != of
            || (self.windows.iter().all(|&w| minimised(w).is_none())
                && (self.looked).is_none_or(|at| now.duration_since(at) >= LOOK_AGAIN))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Context {
    /// Registers what [`Source::set_holding`] uses. Do it before a
    /// collection is loaded.
    pub fn register_held(&self) {
        // libobs keeps a pointer to the id: it lives as long as the program.
        let id = Box::leak(cstring(HELD_FILTER).into_boxed_c_str()).as_ptr();
        let info = sys::obs_source_info {
            id,
            type_: sys::OBS_SOURCE_TYPE_FILTER,
            output_flags: sys::OBS_SOURCE_VIDEO
                | sys::OBS_SOURCE_SRGB
                | sys::OBS_SOURCE_CAP_DISABLED,
            get_name: Some(filter_name),
            create: Some(create),
            destroy: Some(destroy),
            get_width: Some(width),
            get_height: Some(height),
            video_render: Some(render),
            video_get_color_space: Some(color_space),
            ..Default::default()
        };
        // SAFETY: libobs is running (`self` lives); info is valid for the
        // call and libobs copies it; the id is leaked.
        unsafe { sys::obs_register_source_s(&info, std::mem::size_of::<sys::obs_source_info>()) };
        #[cfg(windows)]
        parked::recover();
    }
}

impl Source {
    /// Goes on showing the captured window while it is minimised; only for
    /// window captures. Cheap if nothing changes.
    pub fn set_holding(&self, holding: bool) {
        match (self.held_filter(), holding) {
            (Some(filter), false) => self.remove_filter(&filter),
            (None, true) => {
                let id = cstring(HELD_FILTER);
                // SAFETY: libobs is running while sources live; the name is
                // valid for the call; the result is a new reference or null.
                let filter = Source::from_owned(unsafe {
                    sys::obs_source_create_private(id.as_ptr(), id.as_ptr(), std::ptr::null_mut())
                });
                let Some(filter) = filter else {
                    return log::error!("a captured window's last picture can't be kept");
                };
                // SAFETY: both are live; libobs takes its own reference.
                unsafe { sys::obs_source_filter_add(self.as_ptr(), filter.as_ptr()) };
                self.move_filter(&filter, Order::Top);
            }
            _ => {}
        }
    }

    pub fn is_holding(&self) -> bool {
        self.held_filter().is_some()
    }

    fn held_filter(&self) -> Option<Source> {
        unsafe extern "C" fn look(
            _: *mut sys::obs_source_t,
            child: *mut sys::obs_source_t,
            param: *mut c_void,
        ) {
            // SAFETY: `param` is the Option below, alive for the call;
            // `child` is a live filter lent for the callback.
            unsafe {
                if owned_str(sys::obs_source_get_id(child)) == HELD_FILTER {
                    *param.cast::<Option<Source>>() = Source::from_borrowed(child);
                }
            }
        }
        let mut found: Option<Source> = None;
        // SAFETY: the source is live; the callback only runs during the call.
        unsafe {
            sys::obs_source_enum_filters(self.as_ptr(), Some(look), (&raw mut found).cast());
        }
        found
    }
}

// --- The window ------------------------------------------------------------------

#[cfg(windows)]
use crate::front::{is_minimised, minimised_one, windows_called};
#[cfg(windows)]
use crate::parked;

/// Only Windows has the window capture this is for.
#[cfg(not(windows))]
fn is_minimised(_window: isize) -> Option<bool> {
    None
}

#[cfg(not(windows))]
fn windows_called(_class: &str, _title: &str, _program: &str) -> Vec<isize> {
    Vec::new()
}

#[cfg(not(windows))]
fn minimised_one(_windows: &[isize]) -> Option<isize> {
    None
}

#[cfg(not(windows))]
mod parked {
    pub fn ask(_by: usize, _window: isize) {}
    pub fn release(_by: usize, _but: &[isize]) {}
}

/// What names a window.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Name {
    title: String,
    class: String,
    program: String,
}

impl Name {
    /// From a window capture's setting; `None` if none is chosen.
    fn from_setting(window: &str) -> Option<Name> {
        let mut parts = (window.split(':')).map(|p| p.replace("#3A", ":").replace("#22", "#"));
        let name = Name {
            title: parts.next()?,
            class: parts.next()?,
            program: parts.next()?,
        };
        (!name.class.is_empty()).then_some(name)
    }

    fn windows(&self) -> Vec<isize> {
        windows_called(&self.class, &self.title, &self.program)
    }
}

/// What `capture` is set to capture.
///
/// # Safety
/// `capture` is live.
unsafe fn setting(capture: *mut sys::obs_source_t) -> String {
    // SAFETY: per the contract; the settings come with a new reference,
    // released after the text is copied.
    unsafe {
        let settings = sys::obs_source_get_settings(capture);
        let window = owned_str(sys::obs_data_get_string(settings, c"window".as_ptr()));
        sys::obs_data_release(settings);
        window
    }
}

/// The window `capture` shows.
///
/// # Safety
/// `capture` is live.
unsafe fn captured(capture: *mut sys::obs_source_t) -> Option<Name> {
    let mut cd = sys::calldata_t {
        stack: std::ptr::null_mut(),
        size: 0,
        capacity: 0,
        fixed: false,
    };
    // SAFETY: per the contract, and the handler lives with the source; an
    // all-zero calldata is an empty one (calldata_init), it is ours, its
    // strings are copied before it is freed as calldata_free does.
    unsafe {
        let handler = sys::obs_source_get_proc_handler(capture);
        let called = sys::proc_handler_call(handler, c"get_hooked".as_ptr(), &raw mut cd);
        let text = |name: &CStr| {
            let mut text: *const c_char = std::ptr::null();
            sys::calldata_get_string(&raw const cd, name.as_ptr(), &raw mut text);
            owned_str(text)
        };
        let found = called.then(|| Name {
            title: text(c"title"),
            class: text(c"class"),
            program: text(c"executable"),
        });
        if !cd.fixed && !cd.stack.is_null() {
            sys::bfree(cd.stack.cast());
        }
        found.filter(|name| !name.class.is_empty())
    }
}

// --- The filter ---------------------------------------------------------------

impl Held {
    /// What there is to draw now, and the source or filter it comes from.
    ///
    /// # Safety
    /// libobs calls with a live filter.
    unsafe fn now(&self) -> Now {
        // SAFETY: per the contract; the target and the parent are live as
        // long as the filter is on the source, or null.
        unsafe {
            let target = sys::obs_filter_get_target(self.own);
            let parent = sys::obs_filter_get_parent(self.own);
            if target.is_null() || parent.is_null() {
                return Now::Nothing;
            }
            let live = (
                sys::obs_source_get_base_width(target),
                sys::obs_source_get_base_height(target),
            );
            if live.0 > 0 && live.1 > 0 {
                return Now::Live(live);
            }
            let of = setting(parent);
            self.keep_going(&of);
            lock(&self.state).now(live, || of, is_minimised)
        }
    }

    /// There is no picture of the window the source is set to capture: if
    /// that is because it is minimised, it is opened out of sight.
    fn keep_going(&self, of: &str) {
        let now = Instant::now();
        // It may have been minimised before there was ever a picture.
        if lock(&self.state).is_lost(of, now, is_minimised) {
            let name = Name::from_setting(of);
            self.found(of, name, now);
        }
        let window = minimised_one(&lock(&self.state).windows);
        if let Some(window) = window {
            parked::ask(self.id(), window);
        }
    }

    /// The source is set to capture `of`, and that is the window `name`.
    fn found(&self, of: &str, name: Option<Name>, now: Instant) {
        let windows = name.map(|name| name.windows()).unwrap_or_default();
        parked::release(self.id(), &windows);
        let mut state = lock(&self.state);
        if state.of != of {
            // The copy is of another window.
            state.size = (0, 0);
            state.of = of.to_owned();
        }
        state.windows = windows;
        state.looked = Some(now);
    }

    /// What `parked` knows it by.
    fn id(&self) -> usize {
        self.own as usize
    }

    /// Copies the source's picture if the last copy is old.
    ///
    /// # Safety
    /// libobs calls with a live filter on a source, with the graphics
    /// context entered.
    unsafe fn copy(&self, size: (u32, u32)) {
        let now = Instant::now();
        if !lock(&self.state).is_due(size, now) {
            return;
        }
        // SAFETY: per the contract. The filter is passed over as when it is
        // drawn; the matrix and blend stacks stay as they are.
        let taken = unsafe {
            (lock(&self.picture)).render_as((sys::GS_CS_SRGB, sys::GS_RGBA), size, || {
                sys::gs_blend_function(sys::GS_BLEND_ONE, sys::GS_BLEND_ZERO);
                sys::obs_source_skip_video_filter(self.own);
            })
        };
        // SAFETY: per the contract; the parent is the live source.
        let (parent, of) = unsafe {
            let parent = sys::obs_filter_get_parent(self.own);
            (parent, setting(parent))
        };
        if lock(&self.state).is_lost(&of, now, is_minimised) {
            // SAFETY: as above.
            self.found(&of, unsafe { captured(parent) }, now);
        }
        let mut state = lock(&self.state);
        state.size = if taken.is_some() { size } else { (0, 0) };
        state.taken = Some(now);
    }
}

/// # Safety
/// `data` is what [`create`] returned, and not destroyed yet.
unsafe fn held<'a>(data: *mut c_void) -> &'a Held {
    // SAFETY: per the contract.
    unsafe { &*data.cast::<Held>() }
}

unsafe extern "C" fn filter_name(_: *mut c_void) -> *const c_char {
    const NAME: &CStr = c"Minimised window";
    NAME.as_ptr()
}

unsafe extern "C" fn create(
    _: *mut sys::obs_data_t,
    source: *mut sys::obs_source_t,
) -> *mut c_void {
    Box::into_raw(Box::new(Held {
        own: source,
        state: Mutex::default(),
        picture: Mutex::default(),
    }))
    .cast()
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    // SAFETY: made by Box::into_raw above; libobs destroys it once. The
    // texture goes inside the graphics context.
    unsafe {
        let held = Box::from_raw(data.cast::<Held>());
        parked::release(held.id(), &[]);
        sys::obs_enter_graphics();
        lock(&held.picture).free();
        sys::obs_leave_graphics();
    }
}

unsafe extern "C" fn width(data: *mut c_void) -> u32 {
    // SAFETY: libobs calls this for a live filter.
    unsafe { held(data).now().size().0 }
}

unsafe extern "C" fn height(data: *mut c_void) -> u32 {
    // SAFETY: libobs calls this for a live filter.
    unsafe { held(data).now().size().1 }
}

unsafe extern "C" fn render(data: *mut c_void, _: *mut sys::gs_effect_t) {
    // SAFETY: libobs calls this for a live filter with the graphics context
    // entered.
    unsafe {
        let held = held(data);
        let size = match held.now() {
            Now::Live(size) => {
                held.copy(size);
                return sys::obs_source_skip_video_filter(held.own);
            }
            Now::Kept(size) => size,
            Now::Nothing => return,
        };
        let picture = lock(&held.picture).texture();
        let effect = sys::obs_get_base_effect(sys::OBS_EFFECT_DEFAULT);
        if picture.is_null() || effect.is_null() {
            return;
        }
        draw_textured(effect, c"Draw", picture, || {
            for (x, y) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                sys::gs_texcoord(x, y, 0);
                sys::gs_vertex2f(x * size.0 as f32, y * size.1 as f32);
            }
        });
    }
}

unsafe extern "C" fn color_space(
    data: *mut c_void,
    count: usize,
    preferred: *const sys::gs_color_space,
) -> sys::gs_color_space {
    // SAFETY: libobs calls this for a live filter; its target is a source
    // or null, for which libobs answers sRGB.
    unsafe {
        let held = held(data);
        if matches!(held.now(), Now::Kept(_)) {
            return sys::GS_CS_SRGB;
        }
        let target = sys::obs_filter_get_target(held.own);
        sys::obs_source_get_color_space(target, count, preferred)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Window 1 is minimised, 2 isn't, others are gone.
    fn minimised(window: isize) -> Option<bool> {
        match window {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }

    fn state(windows: &[isize]) -> State {
        State {
            size: (80, 60),
            taken: Some(Instant::now()),
            of: "game".into(),
            windows: windows.to_vec(),
            looked: Some(Instant::now()),
        }
    }

    #[test]
    fn stays_only_while_minimised() {
        let now = |state: &State, live, of: &str| state.now(live, || of.into(), minimised);
        let kept = state(&[3, 1]);
        assert_eq!(now(&kept, (90, 70), "game"), Now::Live((90, 70)));
        assert_eq!(now(&kept, (0, 0), "game"), Now::Kept((80, 60)));
        // Another window was chosen meanwhile.
        assert_eq!(now(&kept, (0, 0), "chat"), Now::Nothing);
        // Closed, or there but without a picture.
        assert_eq!(now(&state(&[3]), (0, 0), "game"), Now::Nothing);
        assert_eq!(now(&state(&[2]), (0, 0), "game"), Now::Nothing);
        // Never seen.
        assert_eq!(now(&State::default(), (0, 0), ""), Now::Nothing);
        assert_eq!(Now::Nothing.size(), (0, 0));
    }

    #[test]
    fn copies_now_and_then() {
        let kept = state(&[2]);
        let at = kept.taken.unwrap();
        assert!(!kept.is_due((80, 60), at + EVERY / 2));
        assert!(kept.is_due((80, 60), at + EVERY));
        assert!(kept.is_due((81, 60), at));
        assert!(State::default().is_due((80, 60), at));
    }

    #[test]
    fn knows_the_window_from_the_setting() {
        let name = |title: &str, class: &str, program: &str| Name {
            title: title.into(),
            class: class.into(),
            program: program.into(),
        };
        assert_eq!(
            Name::from_setting("Part 2#3A #22C:Chrome_WidgetWin_1:app.exe"),
            Some(name("Part 2: #C", "Chrome_WidgetWin_1", "app.exe"))
        );
        assert_eq!(Name::from_setting(""), None);
        assert_eq!(Name::from_setting("::"), None);
    }

    #[test]
    fn looks_for_the_window_again() {
        let at = Instant::now();
        assert!(!state(&[2]).is_lost("game", at + LOOK_AGAIN * 2, minimised));
        assert!(state(&[2]).is_lost("chat", at, minimised));
        let gone = state(&[3]);
        assert!(!gone.is_lost("game", gone.looked.unwrap(), minimised));
        assert!(gone.is_lost("game", gone.looked.unwrap() + LOOK_AGAIN, minimised));
    }
}
