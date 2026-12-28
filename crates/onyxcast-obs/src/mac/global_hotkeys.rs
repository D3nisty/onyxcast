//! System-wide hotkeys (`../global_hotkeys.rs`), for macOS: Carbon's, which
//! need no permission and take the key from the program in front.

use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::rc::Rc;

use objc2::MainThreadMarker;

use crate::Accelerator;
use crate::mac::keys::code_of;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventType {
    class: u32,
    kind: u32,
}

type Handler = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        count: usize,
        types: *const EventType,
        data: *mut c_void,
        installed: *mut *mut c_void,
    ) -> i32;
    fn RemoveEventHandler(handler: *mut c_void) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: HotKeyId,
        target: *mut c_void,
        options: u32,
        hotkey: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(hotkey: *mut c_void) -> i32;
    fn GetEventParameter(
        event: *mut c_void,
        name: u32,
        kind: u32,
        actual_kind: *mut u32,
        size: usize,
        actual_size: *mut usize,
        data: *mut c_void,
    ) -> i32;
}

const fn code(text: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*text)
}

const PRESSED: EventType = EventType {
    class: code(b"keyb"),
    kind: 5,
};
const SIGNATURE: u32 = code(b"Onyx");
const COMMAND: u32 = 0x100;
const SHIFT: u32 = 0x200;
const OPTION: u32 = 0x800;
const CONTROL: u32 = 0x1000;

type HotkeyCallback = Rc<dyn Fn(u32)>;

thread_local! {
    static CALLBACK: RefCell<Option<HotkeyCallback>> = const { RefCell::new(None) };
}

/// Registered system-wide hotkeys. Lives on the main thread; the callback
/// runs there, with the id given to [`GlobalHotkeys::register`]. One only.
pub struct GlobalHotkeys {
    handler: *mut c_void,
    registered: Vec<*mut c_void>,
}

unsafe extern "C" fn pressed(_: *mut c_void, event: *mut c_void, _: *mut c_void) -> i32 {
    let mut id = HotKeyId::default();
    // SAFETY: the event is one of the kind asked for, which has this
    // parameter; it is written to `id`, whose size is passed.
    let failed = unsafe {
        GetEventParameter(
            event,
            code(b"----"),
            code(b"hkid"),
            std::ptr::null_mut(),
            size_of::<HotKeyId>(),
            std::ptr::null_mut(),
            (&raw mut id).cast(),
        )
    };
    if failed != 0 || id.signature != SIGNATURE {
        /// `eventNotHandledErr`.
        const NOT_OURS: i32 = -9874;
        return NOT_OURS;
    }
    // Clone first: the callback may drop or recreate the hotkeys.
    if let Some(callback) = CALLBACK.with_borrow(Clone::clone) {
        callback(id.id);
    }
    0
}

impl GlobalHotkeys {
    pub fn new(on_hotkey: impl Fn(u32) + 'static) -> io::Result<Self> {
        if MainThreadMarker::new().is_none() {
            return Err(io::Error::other("hotkeys belong to the main thread"));
        }
        if CALLBACK.with_borrow(Option::is_some) {
            return Err(io::Error::other("global hotkeys already exist"));
        }
        let mut handler = std::ptr::null_mut();
        // SAFETY: on the main thread, with one event type and a handler of
        // the right signature, which is removed on drop.
        let failed = unsafe {
            InstallEventHandler(
                GetApplicationEventTarget(),
                pressed,
                1,
                &PRESSED,
                std::ptr::null_mut(),
                &mut handler,
            )
        };
        if failed != 0 {
            return Err(io::Error::other(format!("no hotkeys (error {failed})")));
        }
        CALLBACK.set(Some(Rc::new(on_hotkey)));
        Ok(Self {
            handler,
            registered: Vec::new(),
        })
    }

    /// Registers `accelerator` as hotkey `id`. Fails for a key Macs don't
    /// have, or if it is taken.
    pub fn register(&mut self, id: u32, accelerator: Accelerator) -> io::Result<()> {
        let place = code_of(accelerator.key).ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "not a key of this keyboard")
        })?;
        let modifiers = [
            (accelerator.ctrl, CONTROL),
            (accelerator.alt, OPTION),
            (accelerator.shift, SHIFT),
            (accelerator.win, COMMAND),
        ];
        let modifiers = (modifiers.iter().filter(|m| m.0)).fold(0, |all, m| all | m.1);
        let id = HotKeyId {
            signature: SIGNATURE,
            id,
        };
        let mut hotkey = std::ptr::null_mut();
        // SAFETY: on the main thread (`self` is there); the result is
        // unregistered with `self`.
        let failed = unsafe {
            RegisterEventHotKey(
                place.into(),
                modifiers,
                id,
                GetApplicationEventTarget(),
                0,
                &mut hotkey,
            )
        };
        if failed != 0 {
            return Err(io::Error::other(format!("not registered (error {failed})")));
        }
        self.registered.push(hotkey);
        Ok(())
    }

    pub fn unregister_all(&mut self) {
        for hotkey in self.registered.drain(..) {
            // SAFETY: registered by us, and only once taken back.
            unsafe { UnregisterEventHotKey(hotkey) };
        }
    }
}

impl Drop for GlobalHotkeys {
    fn drop(&mut self) {
        self.unregister_all();
        // SAFETY: installed by us, and only once removed.
        unsafe { RemoveEventHandler(self.handler) };
        CALLBACK.set(None);
    }
}
