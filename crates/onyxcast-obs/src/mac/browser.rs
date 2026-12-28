//! Chromium of the obs-browser plugin, which macOS only lets run on the main
//! thread. The plugin starts it with its first source, on whatever thread
//! that is created; so it is started before.

use std::ffi::{CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::OnceLock;

use onyxcast_obs_sys as sys;

use crate::context::path_cstring;
use crate::mac::{library, run_on_main};

/// To be called before a source of type `id` is made.
pub(crate) fn prepare(id: &str) {
    if id != "browser_source" {
        return;
    }
    let plugin =
        (library::loaded().into_iter()).find(|p| p.file_name() == Some("obs-browser".as_ref()));
    let start = plugin
        .and_then(|file| library::open(&file))
        .and_then(|plugin| library::symbol(plugin, c"obs_browser_initialize"));
    let Some(start) = start else {
        return;
    };
    // SAFETY: `extern "C" EXPORT void obs_browser_initialize(void)`, in a
    // plugin that stays loaded.
    let start =
        unsafe { std::mem::transmute::<std::ptr::NonNull<c_void>, unsafe extern "C" fn()>(start) };
    // SAFETY: on the main thread, as Chromium wants it; only the first call
    // does something.
    run_on_main(move || unsafe { start() });
}

/// Tells Chromium where its files and helper programs are. It would look for
/// ones named like this program, and only in an app bundle. The plugin hands
/// it what libobs says is our command line, so it gets another answer to
/// that; libobs itself takes a command line only once, but frees it each
/// time it ends.
///
/// # Safety
/// `module` must be the loaded plugin, none of whose code runs yet.
pub(crate) unsafe fn point_to_files(module: *mut c_void) {
    let asked: unsafe extern "C" fn() -> sys::obs_cmdline_args = sys::obs_get_cmdline_args;
    // SAFETY: per the contract; the types are the same.
    let done = unsafe {
        crate::picture_loads::redirect(module, asked as *const (), command_line as *const ())
    };
    if !done {
        log::warn!("web pages may stay empty: Chromium doesn't find its files");
    }
}

unsafe extern "C" fn command_line() -> sys::obs_cmdline_args {
    /// The texts, and pointers to them with a null at the end.
    struct Line(#[allow(dead_code)] Vec<CString>, Vec<*mut c_char>);
    // SAFETY: nothing changes it any more once it is made.
    unsafe impl Send for Line {}
    // SAFETY: as above.
    unsafe impl Sync for Line {}
    static LINE: OnceLock<Line> = OnceLock::new();
    let line = LINE.get_or_init(|| {
        let texts = options();
        let mut pointers: Vec<_> = texts.iter().map(|a| a.as_ptr().cast_mut()).collect();
        pointers.push(std::ptr::null_mut());
        Line(texts, pointers)
    });
    sys::obs_cmdline_args {
        argc: line.0.len() as c_int,
        argv: line.1.as_ptr().cast_mut(),
    }
}

fn options() -> Vec<CString> {
    // Of libobs.framework/Versions/A/libobs.
    let libobs = (library::loaded().into_iter()).find(|p| p.file_name() == Some("libobs".as_ref()));
    let frameworks = libobs.as_deref().and_then(|p| p.ancestors().nth(4));
    let option = |name: &str, path: Option<PathBuf>| {
        let mut text = format!("--{name}=").into_bytes();
        text.extend(path_cstring(&path?).ok()?.into_bytes());
        CString::new(text).ok()
    };
    [
        Some(c"onyxcast".into()),
        // Its helpers find us by the bundle's name.
        option(
            "main-bundle-path",
            frameworks.and_then(|f| Some(f.ancestors().nth(2)?.to_path_buf())),
        ),
        option(
            "framework-dir-path",
            frameworks.map(|f| f.join("Chromium Embedded Framework.framework")),
        ),
        option(
            "browser-subprocess-path",
            frameworks.map(|f| f.join("OBS Helper.app/Contents/MacOS/OBS Helper")),
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}
