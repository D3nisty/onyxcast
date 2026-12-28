//! One browser at a time for each browser source.
//!
//! The obs-browser plugin makes a source's page in a task of its own, on
//! the main thread, and makes it anew for most changes. It can only close
//! the old one once that exists: change a source twice while its page is
//! still being made, and the first page stays, unknown to anybody. It draws
//! into the source even after that is gone, which ends the program. Busy or
//! slow Macs take long enough for that to happen by just typing an address.
//!
//! So what libobs tells such a source is held back while its page is being
//! made, and passed on right after. What the plugin asks libobs shows when
//! that is: it says how the sound goes when a change needs a new page, and
//! asks whether the source is showing once the page is there. All else here
//! happens on libobs' graphics thread, which updates, shows, hides and ticks
//! a source in turn.

use std::cell::Cell;
use std::ffi::{CStr, c_void};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use onyxcast_obs_sys as sys;

use crate::picture_loads::redirect;

/// What the plugin registered.
struct Plugin {
    create: unsafe extern "C" fn(*mut sys::obs_data_t, *mut sys::obs_source_t) -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    update: unsafe extern "C" fn(*mut c_void, *mut sys::obs_data_t),
    show: unsafe extern "C" fn(*mut c_void),
    hide: unsafe extern "C" fn(*mut c_void),
    tick: unsafe extern "C" fn(*mut c_void, f32),
}

static PLUGIN: OnceLock<Plugin> = OnceLock::new();

/// A source, and what it is still to be told.
#[derive(Debug, Default, PartialEq, Eq)]
struct Browser {
    /// The plugin's object and libobs' source, only to tell them apart.
    data: usize,
    source: usize,
    /// Its page is being made.
    making: bool,
    /// Whether the plugin knows it as showing, and whether it is.
    told_showing: bool,
    showing: bool,
    /// Its settings have changed.
    changed: bool,
}

/// What to do next with a source whose page is there.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Show(bool),
    Update,
}

impl Browser {
    /// Its page is there, and was told by the plugin whether it shows. Told
    /// once more, a source without a page while hidden would load it again.
    fn made(&mut self, showing: bool) {
        self.making = false;
        self.told_showing = showing;
        self.showing = showing;
    }

    fn next(&mut self) -> Option<Next> {
        if self.making {
            None
        } else if self.told_showing != self.showing {
            self.told_showing = self.showing;
            Some(Next::Show(self.showing))
        } else {
            std::mem::take(&mut self.changed).then_some(Next::Update)
        }
    }
}

static BROWSERS: Mutex<Vec<Browser>> = Mutex::new(Vec::new());

fn browsers() -> MutexGuard<'static, Vec<Browser>> {
    BROWSERS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn with<R>(data: *mut c_void, f: impl FnOnce(&mut Browser) -> R) -> Option<R> {
    let mut browsers = browsers();
    browsers.iter_mut().find(|b| b.data == data as usize).map(f)
}

thread_local! {
    /// While the plugin is told something: whether that needs a new page.
    static NEW_PAGE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Has the plugin loaded as `module` make one page after the other.
///
/// # Safety
/// `module` must be the loaded plugin, none of whose code runs yet.
pub(crate) unsafe fn in_turn(module: *mut c_void) {
    type Showing = unsafe extern "C" fn(*const sys::obs_source_t) -> bool;
    type Audio = unsafe extern "C" fn(*mut sys::obs_source_t, bool);
    type Register = unsafe extern "C" fn(*const sys::obs_source_info, usize);
    let showing: (Showing, Showing) = (sys::obs_source_showing, is_showing);
    let audio: (Audio, Audio) = (sys::obs_source_set_audio_active, set_audio);
    let add: (Register, Register) = (sys::obs_register_source_s, register);
    // SAFETY: per the contract; each pair has the same type.
    let done = unsafe {
        redirect(module, showing.0 as *const (), showing.1 as *const ())
            && redirect(module, audio.0 as *const (), audio.1 as *const ())
            // Last: the others change nothing without it.
            && redirect(module, add.0 as *const (), add.1 as *const ())
    };
    if !done {
        log::warn!("browser sources may crash when they are changed quickly");
    }
}

unsafe extern "C" fn register(info: *const sys::obs_source_info, size: usize) {
    // SAFETY: the plugin's arguments: `size` bytes of a description that
    // lives through the call, with an id.
    unsafe {
        if size == size_of::<sys::obs_source_info>()
            && CStr::from_ptr((*info).id) == c"browser_source"
            && let sys::obs_source_info {
                create: Some(create_),
                destroy: Some(destroy_),
                update: Some(update_),
                show: Some(show_),
                hide: Some(hide_),
                video_tick: Some(tick_),
                ..
            } = *info
        {
            PLUGIN.get_or_init(|| Plugin {
                create: create_,
                destroy: destroy_,
                update: update_,
                show: show_,
                hide: hide_,
                tick: tick_,
            });
            let ours = sys::obs_source_info {
                create: Some(create),
                destroy: Some(destroy),
                update: Some(update),
                show: Some(show),
                hide: Some(hide),
                video_tick: Some(tick),
                ..*info
            };
            return sys::obs_register_source_s(&ours, size);
        }
        sys::obs_register_source_s(info, size);
    }
}

unsafe extern "C" fn create(
    settings: *mut sys::obs_data_t,
    source: *mut sys::obs_source_t,
) -> *mut c_void {
    let Some(plugin) = PLUGIN.get() else {
        return std::ptr::null_mut();
    };
    // SAFETY: libobs' arguments, passed on.
    let data = unsafe { (plugin.create)(settings, source) };
    if !data.is_null() {
        browsers().push(Browser {
            data: data as usize,
            source: source as usize,
            ..Browser::default()
        });
    }
    data
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    browsers().retain(|b| b.data != data as usize);
    if let Some(plugin) = PLUGIN.get() {
        // SAFETY: libobs' argument, passed on. The plugin closes the page
        // after making it, should it still be at that.
        unsafe { (plugin.destroy)(data) };
    }
}

unsafe extern "C" fn update(data: *mut c_void, _settings: *mut sys::obs_data_t) {
    with(data, |b| b.changed = true);
    // SAFETY: called by libobs with its source.
    unsafe { pass_on(data) };
}

unsafe extern "C" fn show(data: *mut c_void) {
    with(data, |b| b.showing = true);
    // SAFETY: called by libobs with its source.
    unsafe { pass_on(data) };
}

unsafe extern "C" fn hide(data: *mut c_void) {
    with(data, |b| b.showing = false);
    // SAFETY: called by libobs with its source.
    unsafe { pass_on(data) };
}

unsafe extern "C" fn tick(data: *mut c_void, seconds: f32) {
    // SAFETY: called by libobs with its source.
    unsafe {
        pass_on(data);
        if let Some(plugin) = PLUGIN.get() {
            (plugin.tick)(data, seconds);
        }
    }
}

/// Tells the plugin what it doesn't know yet, until it makes a new page.
///
/// # Safety
/// `data` must be a live source of the plugin, and libobs must be calling it.
unsafe fn pass_on(data: *mut c_void) {
    let Some(plugin) = PLUGIN.get() else { return };
    while let Some((next, source)) = with(data, |b| b.next().map(|next| (next, b.source))).flatten()
    {
        NEW_PAGE.set(Some(false));
        // SAFETY: per the contract; the source lives as long as `data`.
        unsafe {
            match next {
                Next::Show(true) => (plugin.show)(data),
                Next::Show(false) => (plugin.hide)(data),
                Next::Update => {
                    let settings = sys::obs_source_get_settings(source as *const _);
                    (plugin.update)(data, settings);
                    sys::obs_data_release(settings);
                }
            }
        }
        // The plugin asks for it at the next tick, so not before this.
        if NEW_PAGE.take() == Some(true) {
            with(data, |b| b.making = true);
        }
    }
}

/// `obs_source_set_audio_active` for the plugin.
unsafe extern "C" fn set_audio(source: *mut sys::obs_source_t, active: bool) {
    if NEW_PAGE.get().is_some() {
        NEW_PAGE.set(Some(true));
    }
    // SAFETY: the plugin's arguments, passed on.
    unsafe { sys::obs_source_set_audio_active(source, active) };
}

/// `obs_source_showing` for the plugin. It asks while it is told something,
/// for a source that has no page while hidden, and when a page is there.
unsafe extern "C" fn is_showing(source: *const sys::obs_source_t) -> bool {
    // SAFETY: the plugin's argument, passed on.
    let showing = unsafe { sys::obs_source_showing(source) };
    if NEW_PAGE.get().is_some() {
        NEW_PAGE.set(Some(showing));
    } else if let Some(browser) = (browsers().iter_mut()).find(|b| b.source == source as usize) {
        browser.made(showing);
    }
    showing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_told_while_a_page_is_made() {
        let mut browser = Browser {
            making: true,
            changed: true,
            showing: true,
            ..Browser::default()
        };
        assert_eq!(browser.next(), None);
        // The new page knows that it shows, but not the new settings.
        browser.made(true);
        assert_eq!(browser.next(), Some(Next::Update));
        assert_eq!(browser.next(), None);
        browser.showing = false;
        assert_eq!(browser.next(), Some(Next::Show(false)));
        assert_eq!(browser.next(), None);
    }
}
