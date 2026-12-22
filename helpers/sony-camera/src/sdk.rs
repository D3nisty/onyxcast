//! [`Backend`] over Sony's Camera Remote SDK, through `shim/shim.cpp`.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};

use crate::backend::{Action, Backend, Event, Fault, Found, Outlet, Raw, Target};

#[repr(C)]
struct CrcCamera {
    _private: [u8; 0],
}

#[repr(C)]
struct CrcFound {
    key: *const c_char,
    name: *const c_char,
    model: *const c_char,
    address: *const c_char,
    usb: i32,
    ssh: i32,
    pairing: i32,
}

type EventFn = extern "C" fn(*mut c_void, u64, i32, u32);
type FoundFn = extern "C" fn(*mut c_void, *const CrcFound);
type ReadFn = extern "C" fn(*mut c_void, *const c_char, i64, i32, i32, *const i64, u32);

unsafe extern "C" {
    fn crc_load() -> i32;
    fn crc_version() -> u32;
    fn crc_open(event: EventFn, context: *mut c_void) -> i32;
    fn crc_close();
    fn crc_token(
        index: u32,
        property: *mut *const c_char,
        token: *mut *const c_char,
        value: *mut i64,
    ) -> i32;
    fn crc_model(index: u32) -> *const c_char;
    fn crc_known(key: *const c_char) -> i32;
    fn crc_search(seconds: u8, found: FoundFn, context: *mut c_void) -> u32;
    fn crc_fingerprint(
        key: *const c_char,
        address: *const c_char,
        model: *const c_char,
        text: *mut c_char,
        size: *mut u32,
    ) -> u32;
    fn crc_connect(
        id: u64,
        key: *const c_char,
        address: *const c_char,
        model: *const c_char,
        ssh: i32,
        user: *const c_char,
        password: *const c_char,
        fingerprint: *const c_char,
        out: *mut *mut CrcCamera,
    ) -> u32;
    fn crc_connected(camera: *mut CrcCamera);
    fn crc_disconnect(camera: *mut CrcCamera);
    fn crc_read(camera: *mut CrcCamera, sink: ReadFn, context: *mut c_void) -> u32;
    fn crc_set(camera: *mut CrcCamera, name: *const c_char, value: i64) -> u32;
    fn crc_af(camera: *mut CrcCamera, on: i32) -> u32;
    fn crc_focus(camera: *mut CrcCamera, steps: i32) -> u32;
    fn crc_zoom(camera: *mut CrcCamera, speed: i32) -> u32;
    fn crc_record(camera: *mut CrcCamera, on: i32) -> u32;
    fn crc_reason(error: u32) -> *const c_char;
}

/// Seconds a search listens for cameras.
const SEARCH_TIME: u8 = 3;

struct Handle {
    camera: *mut CrcCamera,
    /// The first read of a new connection sets the camera up.
    fresh: bool,
}

pub struct Sdk {
    cameras: HashMap<u64, Handle>,
}

/// The SDK's version, if its library is there.
pub fn version() -> Option<String> {
    // SAFETY: `crc_version` needs the library, which `crc_load` has loaded.
    let version = unsafe { (crc_load() != 0).then(|| crc_version()) }?;
    let [major, minor, patch, _] = version.to_be_bytes();
    Some(format!("{major}.{minor:02}.{patch:02}"))
}

impl Sdk {
    /// `None` if the SDK's library is missing or doesn't start.
    pub fn open(outlet: Outlet) -> Option<Self> {
        version()?;
        // The SDK may call back until the process ends.
        let context: *mut Outlet = Box::leak(Box::new(outlet));
        // SAFETY: the library is loaded, and `context` lives forever; a
        // `Sender` may be used from the SDK's threads.
        let open = unsafe { crc_open(on_event, context.cast()) };
        (open != 0).then(|| Self {
            cameras: HashMap::new(),
        })
    }

    fn camera(&mut self, session: u64) -> Result<*mut CrcCamera, Fault> {
        let handle = self.cameras.get(&session);
        handle
            .map(|h| h.camera)
            .ok_or_else(|| Fault::new("not_connected"))
    }
}

impl Drop for Sdk {
    fn drop(&mut self) {
        for (_, handle) in self.cameras.drain() {
            // SAFETY: the pointer came from `crc_connect` and is used last here.
            unsafe { crc_disconnect(handle.camera) };
        }
        // SAFETY: no camera is left.
        unsafe { crc_close() };
    }
}

fn check(error: u32) -> Result<(), Fault> {
    if error == 0 {
        Ok(())
    } else {
        Err(fault(error))
    }
}

fn fault(error: u32) -> Fault {
    Fault {
        // SAFETY: returns a constant string.
        reason: unsafe { owned(crc_reason(error)) },
        code: error,
    }
}

/// # Safety
/// `text` is null or a string that ends with a zero.
unsafe fn owned(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: what this function asks for.
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into()
}

/// Up to the first zero, which no real value has.
fn c_text(text: &str) -> CString {
    let end = text.find('\0').unwrap_or(text.len());
    CString::new(&text[..end]).unwrap_or_default()
}

extern "C" fn on_event(context: *mut c_void, session: u64, event: i32, error: u32) {
    // SAFETY: the context `Sdk::open` gave, which lives forever.
    let outlet = unsafe { &*context.cast::<Outlet>() };
    let event = match event {
        1 => Event::Connected,
        2 if error == 0 => Event::Disconnected(Fault::new("lost")),
        2 => Event::Disconnected(fault(error)),
        3 => Event::Failed(fault(error)),
        4 => Event::Changed,
        5 => Event::Reconnecting,
        6 => Event::Reconnected,
        _ => return,
    };
    outlet.tell(session, event);
}

extern "C" fn on_found(context: *mut c_void, found: *const CrcFound) {
    // SAFETY: the shim passes the context of `crc_search` and a camera whose
    // strings are valid during the call.
    unsafe {
        let all = &mut *context.cast::<Vec<Found>>();
        let found = &*found;
        all.push(Found {
            key: owned(found.key),
            name: owned(found.name),
            model: owned(found.model),
            address: owned(found.address),
            usb: found.usb != 0,
            login: found.ssh != 0,
            pairing: found.pairing != 0,
        });
    }
}

extern "C" fn on_property(
    context: *mut c_void,
    name: *const c_char,
    value: i64,
    writable: i32,
    range: i32,
    values: *const i64,
    count: u32,
) {
    // SAFETY: the shim passes the context of `crc_read`, a string and
    // `count` numbers that are valid during the call.
    unsafe {
        let all = &mut *context.cast::<Vec<Raw>>();
        let values = if count == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(values, count as usize).to_vec()
        };
        all.push(Raw {
            name: owned(name),
            value,
            writable: writable != 0,
            range: range != 0,
            values,
        });
    }
}

impl Backend for Sdk {
    fn library(&self) -> Option<String> {
        version()
    }

    fn models(&self) -> Vec<String> {
        // SAFETY: null after the last one, else a constant string.
        let all = (0..).map(|i| unsafe { owned(crc_model(i)) });
        all.take_while(|name| !name.is_empty()).collect()
    }

    fn tokens(&self) -> Vec<(String, String, i64)> {
        let mut all = Vec::new();
        for index in 0.. {
            let (mut property, mut token) = (std::ptr::null(), std::ptr::null());
            let mut value = 0;
            // SAFETY: writes constant strings and a number.
            unsafe {
                if crc_token(index, &mut property, &mut token, &mut value) == 0 {
                    break;
                }
                all.push((owned(property), owned(token), value));
            }
        }
        all
    }

    fn search(&mut self) -> Result<Vec<Found>, Fault> {
        let mut all: Vec<Found> = Vec::new();
        // SAFETY: `all` outlives the call, and only `on_found` touches it.
        check(unsafe { crc_search(SEARCH_TIME, on_found, (&raw mut all).cast()) })?;
        Ok(all)
    }

    fn fingerprint(&mut self, target: &Target) -> Result<String, Fault> {
        let mut text = [0u8; 256];
        let mut size = text.len() as u32;
        // SAFETY: the strings live during the call, and `size` is the room
        // in `text`.
        check(unsafe {
            crc_fingerprint(
                c_text(&target.key).as_ptr(),
                c_text(&target.address).as_ptr(),
                c_text(&target.model).as_ptr(),
                text.as_mut_ptr().cast(),
                &mut size,
            )
        })?;
        let text = &text[..(size as usize).min(text.len())];
        let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
        Ok(String::from_utf8_lossy(&text[..end]).into())
    }

    fn connect(&mut self, session: u64, target: &Target) -> Result<(), Fault> {
        // A camera saved earlier has to be seen again before it can be
        // connected, unless its address says enough.
        // SAFETY: the string lives during the call.
        let known = unsafe { crc_known(c_text(&target.key).as_ptr()) } != 0;
        if !known && (target.address.is_empty() || target.model.is_empty()) {
            let found = self.search()?;
            if !found.iter().any(|f| f.key == target.key) {
                return Err(Fault::new("not_found"));
            }
        }
        let mut camera = std::ptr::null_mut();
        // SAFETY: the strings live during the call, and `camera` is written
        // on success only.
        check(unsafe {
            crc_connect(
                session,
                c_text(&target.key).as_ptr(),
                c_text(&target.address).as_ptr(),
                c_text(&target.model).as_ptr(),
                target.login.into(),
                c_text(&target.user).as_ptr(),
                c_text(&target.password).as_ptr(),
                c_text(&target.fingerprint).as_ptr(),
                &mut camera,
            )
        })?;
        let handle = Handle {
            camera,
            fresh: true,
        };
        self.cameras.insert(session, handle);
        Ok(())
    }

    fn disconnect(&mut self, session: u64) {
        if let Some(handle) = self.cameras.remove(&session) {
            // SAFETY: the pointer came from `crc_connect`; it is gone now.
            unsafe { crc_disconnect(handle.camera) };
        }
    }

    fn read(&mut self, session: u64) -> Result<Vec<Raw>, Fault> {
        let camera = self.camera(session)?;
        if let Some(handle) = self.cameras.get_mut(&session)
            && std::mem::take(&mut handle.fresh)
        {
            // SAFETY: `camera` is connected.
            unsafe { crc_connected(camera) };
        }
        let mut all: Vec<Raw> = Vec::new();
        // SAFETY: `all` outlives the call, and only `on_property` touches it.
        check(unsafe { crc_read(camera, on_property, (&raw mut all).cast()) })?;
        Ok(all)
    }

    fn write(&mut self, session: u64, property: &str, value: i64) -> Result<(), Fault> {
        let camera = self.camera(session)?;
        // SAFETY: `camera` is connected; the string lives during the call.
        check(unsafe { crc_set(camera, c_text(property).as_ptr(), value) })
    }

    fn act(&mut self, session: u64, action: Action) -> Result<(), Fault> {
        let camera = self.camera(session)?;
        // SAFETY: `camera` is connected.
        check(unsafe {
            match action {
                Action::Autofocus(on) => crc_af(camera, on.into()),
                Action::Focus(steps) => crc_focus(camera, steps),
                Action::Zoom(speed) => crc_zoom(camera, speed),
                Action::Record(on) => crc_record(camera, on.into()),
            }
        })
    }
}
