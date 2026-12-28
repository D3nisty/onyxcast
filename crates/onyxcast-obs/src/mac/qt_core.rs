//! What obs-browser needs of Qt (`../qt_core.rs`), on macOS, where Chromium
//! runs on the main thread and the plugin wakes it with Qt's events:
//!
//! - an event dispatcher for the main thread that works inside the app's own
//!   event loop, and
//! - an application object. That one is on a thread of its own, as on
//!   Windows: the plugin shows tooltips on the object's thread, and without
//!   Qt's widgets they would end the program.

use std::ffi::{c_char, c_int, c_void};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::{Once, mpsc};

use crate::mac::{has_main_thread, library, run_on_main};

/// `QCoreApplication::QCoreApplication(int &argc, char **argv, int flags)`
type Construct = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut *mut c_char, c_int);
/// `QEventLoop::QEventLoop(QObject *parent)`
type ConstructLoop = unsafe extern "C" fn(*mut c_void, *mut c_void);
/// `QAbstractEventDispatcher::instance(QThread *thread)`
type Dispatcher = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
/// `QEventDispatcherCoreFoundation::startingUp()`
type StartingUp = unsafe extern "C" fn(*mut c_void);

/// As in `../qt_core.rs`.
const QT_6: c_int = 0x06_00_00;

/// What an object is made from. Qt keeps pointers to it, so it is never
/// freed.
#[repr(C, align(16))]
struct Room {
    /// The object: a vtable pointer and a data pointer, with room to spare.
    object: [u64; 8],
    argc: c_int,
    argv: [*mut c_char; 2],
}

impl Room {
    fn new() -> &'static mut Self {
        Box::leak(Box::new(Self {
            object: [0; 8],
            argc: 1,
            argv: [c"onyxcast".as_ptr().cast_mut(), std::ptr::null_mut()],
        }))
    }
}

struct Functions {
    /// `QCoreApplication::self`: the one application object, or null.
    instance: NonNull<*mut c_void>,
    construct: Construct,
    construct_loop: ConstructLoop,
    dispatcher: Dispatcher,
    starting_up: StartingUp,
}

// SAFETY: addresses in a library that stays loaded.
unsafe impl Send for Functions {}

/// What is needed, once a plugin has brought Qt along.
fn functions() -> Option<Functions> {
    let file =
        (library::loaded().into_iter()).find(|p| p.file_name() == Some("QtCore".as_ref()))?;
    let qt = library::open(Path::new(&file))?;
    let instance = library::symbol(qt, c"_ZN16QCoreApplication4selfE")?;
    let construct = library::symbol(qt, c"_ZN16QCoreApplicationC1ERiPPci")?;
    let construct_loop = library::symbol(qt, c"_ZN10QEventLoopC1EP7QObject")?;
    let dispatcher = library::symbol(qt, c"_ZN24QAbstractEventDispatcher8instanceEP7QThread")?;
    let starting_up = library::symbol(qt, c"_ZN30QEventDispatcherCoreFoundation10startingUpEv")?;
    // SAFETY: the decorated names fix what they are.
    unsafe {
        Some(Functions {
            instance: instance.cast(),
            construct: std::mem::transmute::<NonNull<c_void>, Construct>(construct),
            construct_loop: std::mem::transmute::<NonNull<c_void>, ConstructLoop>(construct_loop),
            dispatcher: std::mem::transmute::<NonNull<c_void>, Dispatcher>(dispatcher),
            starting_up: std::mem::transmute::<NonNull<c_void>, StartingUp>(starting_up),
        })
    }
}

/// Makes both if Qt is loaded and has none. Call it after a plugin is loaded
/// and before any of it runs.
pub(crate) fn ensure() {
    static MADE: Once = Once::new();
    if MADE.is_completed() || !has_main_thread() {
        return;
    }
    let Some(qt) = functions() else {
        return;
    };
    MADE.call_once(|| {
        let (construct_loop, dispatcher) = (qt.construct_loop, qt.dispatcher);
        let starting_up = qt.starting_up;
        make_application(qt);
        run_on_main(move || {
            // SAFETY: libobs and the app read the environment through the
            // same lock-free C functions, but nobody asks for this name
            // before the line below.
            unsafe { std::env::set_var("QT_EVENT_DISPATCHER_CORE_FOUNDATION", "1") };
            // SAFETY: large and aligned enough for the two pointers an event
            // loop is; it lives until the program ends. Making one gives
            // the thread its dispatcher, of the kind chosen above, which an
            // application object would tell to start.
            unsafe {
                construct_loop(Room::new().object.as_mut_ptr().cast(), std::ptr::null_mut());
                let dispatcher = dispatcher(std::ptr::null_mut());
                if !dispatcher.is_null() {
                    starting_up(dispatcher);
                }
            }
        });
    });
}

fn make_application(qt: Functions) {
    let (ready, wait) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("qt-application".into())
        .spawn(move || {
            let qt = qt;
            // SAFETY: a static pointer of the loaded library.
            if unsafe { qt.instance.read() }.is_null() {
                let room = Room::new();
                // SAFETY: as for the event loop; Qt only reads the name.
                unsafe {
                    (qt.construct)(
                        room.object.as_mut_ptr().cast(),
                        &mut room.argc,
                        room.argv.as_mut_ptr(),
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
        Err(e) => log::error!("no thread for Qt, web pages may crash: {e}"),
    }
}
