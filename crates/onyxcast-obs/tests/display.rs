//! A preview display with the safe-area guides on renders for a while and
//! is dropped cleanly, with no libobs allocations left. Needs a Direct3D 11
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test display -- --ignored
//!
//! The display renders into a hidden window that is never shown, so it
//! takes no focus and puts nothing on the screen.

#![cfg(any(windows, target_os = "macos"))]

mod main_thread;

use std::time::Duration;

use onyxcast_obs::{
    AudioSettings, Context, NativeWindow, PreviewView, RuntimePaths, StartupOptions, VideoSettings,
    outstanding_allocations,
};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

/// A hidden projector: any window does.
#[cfg(target_os = "macos")]
struct HiddenWindow(onyxcast_obs::ProjectorWindow);

#[cfg(target_os = "macos")]
impl HiddenWindow {
    fn new() -> Self {
        Self(onyxcast_obs::ProjectorWindow::new("Hidden", |_| {}).unwrap())
    }

    fn handle(&self) -> NativeWindow {
        self.0.view()
    }
}

/// A hidden top-level window of the system's `STATIC` class, destroyed on drop.
#[cfg(windows)]
struct HiddenWindow(windows_sys::Win32::Foundation::HWND);

#[cfg(windows)]
impl HiddenWindow {
    fn new() -> Self {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: plain Win32 call with a NUL-terminated system class name;
        // no WS_VISIBLE, so the window is never shown.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                320,
                180,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed");
        Self(hwnd)
    }

    fn handle(&self) -> NativeWindow {
        NativeWindow(self.0 as isize)
    }
}

#[cfg(windows)]
impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY: the window is ours and lives on this thread.
        unsafe { DestroyWindow(self.0) };
    }
}

fn main() {
    main_thread::run(
        "display_with_safe_areas_drops_cleanly",
        HiddenWindow::new,
        HiddenWindow::handle,
        display_with_safe_areas_drops_cleanly,
    );
}

fn display_with_safe_areas_drops_cleanly(window: NativeWindow) {
    let ctx = Context::startup(StartupOptions::new(RuntimePaths::dev())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: 640,
        base_height: 360,
        output_width: 640,
        output_height: 360,
        fps_num: 30,
        ..VideoSettings::default()
    })
    .unwrap();

    let display = ctx
        .create_display(window, 320, 180, [0x1C, 0x1C, 0x1F])
        .unwrap();
    display.set_safe_areas(true);
    display.set_safe_area_color([0xFF, 0xD4, 0x00, 0xFF]);
    std::thread::sleep(Duration::from_millis(300));
    // Changes while it renders are picked up by the next frame.
    display.set_safe_area_color([0xFF, 0xFF, 0xFF, 0x99]);
    display.resize(200, 300);
    std::thread::sleep(Duration::from_millis(200));
    // From the largest picture Direct3D takes to a tiny one.
    for scale in [16.0, 1e9, 1.0, 0.0] {
        let view = PreviewView {
            scale: Some(scale),
            middle: (1.0, 0.0),
        };
        display.set_view(view);
        std::thread::sleep(Duration::from_millis(100));
    }
    display.set_view(PreviewView::default());
    display.set_safe_areas(false);
    std::thread::sleep(Duration::from_millis(100));
    drop(display);

    drop(ctx);
    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");
}
