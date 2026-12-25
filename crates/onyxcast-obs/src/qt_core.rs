//! The Qt application object obs-browser needs. For the tooltip of a web
//! page (any element with a `title` under the pointer) its `OnTooltip` asks
//! `QCoreApplication::instance()->thread()` where to show it. OBS has such an
//! object; Onyxcast draws its window without Qt, so `instance()` was null and
//! the first tooltip crashed the program.
//!
//! [`ensure`] makes a `QCoreApplication` on a thread of its own, which then
//! sleeps for good. The tooltips are queued for that thread and never shown:
//! showing one takes Qt's widgets, which aren't started.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Once, mpsc};

use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

/// `QCoreApplication::QCoreApplication(int &argc, char **argv, int flags)`
type Construct =
    unsafe extern "C" fn(*mut c_void, *mut c_int, *mut *mut c_char, c_int) -> *mut c_void;
/// `static QCoreApplication *QCoreApplication::instance()`
type Instance = unsafe extern "C" fn() -> *mut c_void;

const CONSTRUCT: &CStr = c"??0QCoreApplication@@QEAA@AEAHPEAPEADH@Z";
const INSTANCE: &CStr = c"?instance@QCoreApplication@@SAPEAV1@XZ";

/// The Qt version the caller was built with, as the header's default for
/// `flags` gives it; Qt 6 only keeps it.
const QT_6: c_int = 0x06_00_00;

/// What the object is made from. Qt keeps pointers to all of it, so it is
/// never freed.
#[repr(C, align(16))]
struct Application {
    /// The object itself: a vtable pointer and a data pointer (`QObject`),
    /// with room to spare.
    object: [u64; 8],
    argc: c_int,
    argv: [*mut c_char; 2],
}

/// The two functions, once a plugin has brought Qt along.
fn functions() -> Option<(Construct, Instance)> {
    let name: Vec<u16> = "Qt6Core.dll\0".encode_utf16().collect();
    // SAFETY: all names are NUL-terminated. The DLL stays loaded as long as
    // the program runs (libobs never unloads a plugin's libraries before it
    // ends), and the decorated names fix the signatures.
    unsafe {
        let qt = GetModuleHandleW(name.as_ptr());
        if qt.is_null() {
            return None;
        }
        let construct = GetProcAddress(qt, CONSTRUCT.as_ptr().cast())?;
        let instance = GetProcAddress(qt, INSTANCE.as_ptr().cast())?;
        type Found = unsafe extern "system" fn() -> isize;
        Some((
            std::mem::transmute::<Found, Construct>(construct),
            std::mem::transmute::<Found, Instance>(instance),
        ))
    }
}

/// Makes the application object if Qt is loaded and has none. Call it after
/// a plugin's DLL is loaded and before any of it runs.
pub(crate) fn ensure() {
    static MADE: Once = Once::new();
    if MADE.is_completed() {
        return;
    }
    let Some((construct, instance)) = functions() else {
        return;
    };
    MADE.call_once(|| {
        let (ready, wait) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("qt-application".into())
            .spawn(move || {
                // SAFETY: a plain static function of the loaded DLL.
                if unsafe { instance() }.is_null() {
                    let app = Box::leak(Box::new(Application {
                        object: [0; 8],
                        argc: 1,
                        argv: [c"onyxcast".as_ptr().cast_mut(), std::ptr::null_mut()],
                    }));
                    // SAFETY: `object` is large and aligned enough for the
                    // two pointers a QCoreApplication is; it and the
                    // arguments live until the program ends, and Qt only
                    // reads the name.
                    unsafe {
                        construct(
                            app.object.as_mut_ptr().cast(),
                            &mut app.argc,
                            app.argv.as_mut_ptr(),
                            QT_6,
                        );
                    }
                }
                let _ = ready.send(());
                // The object belongs to this thread, which must outlive it.
                loop {
                    std::thread::park();
                }
            });
        match thread {
            Ok(_) => drop(wait.recv()),
            Err(e) => log::error!("no thread for Qt, web tooltips may crash: {e}"),
        }
    });
}
