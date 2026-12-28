//! What the macOS versions of the modules share: work on the main thread,
//! and the coordinates the rest of the app calculates with.
//!
//! The app places windows in physical pixels on one virtual screen whose
//! origin is the primary screen's upper left corner, as on Windows. macOS
//! has points instead, from the lower left corner upwards. Here a pixel is a
//! point times the primary screen's scale, on every screen: so positions
//! on several screens never overlap, whatever scale each of them has.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2_core_foundation::{CFRunLoop, CGRect, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGMainDisplayID,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

pub(crate) mod browser;
pub(crate) mod browser_updates;
pub(crate) mod child_process;
pub(crate) mod clock;
pub(crate) mod key_frames;
pub(crate) mod keys;
pub(crate) mod library;
pub(crate) mod microphone;
pub(crate) mod pc_report;
pub(crate) mod process;
pub(crate) mod system;
pub(crate) mod text;

/// Whether the main thread runs an event loop, so that others may hand it
/// work and wait. Tests have none.
static SERVED: AtomicBool = AtomicBool::new(false);

/// Says that the main thread is about to run its event loop: from now on
/// the engine hands it what macOS only allows there. To be called on it.
pub fn main_thread_serves() {
    SERVED.store(MainThreadMarker::new().is_some(), Ordering::Release);
}

/// Whether [`run_on_main`] gets work to the main thread.
pub(crate) fn has_main_thread() -> bool {
    MainThreadMarker::new().is_some() || SERVED.load(Ordering::Acquire)
}

/// Runs `f` on the main thread and waits for it, after everything others
/// have queued there. Without an event loop it runs right here.
pub(crate) fn run_on_main<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    if MainThreadMarker::new().is_some() || !SERVED.load(Ordering::Acquire) {
        return f();
    }
    let mut result = None;
    DispatchQueue::main().exec_sync(|| result = Some(f()));
    result.expect("the main thread ran it")
}

/// Waits for `thread` to end. On the main thread, work it hands over is
/// done meanwhile; otherwise both would wait for each other.
pub fn join_serving<T>(thread: JoinHandle<T>) -> std::thread::Result<T> {
    if MainThreadMarker::new().is_some() {
        while !thread.is_finished() {
            // SAFETY: a constant of the system.
            let mode = unsafe { kCFRunLoopDefaultMode };
            CFRunLoop::run_in_mode(mode, 0.01, true);
        }
    }
    thread.join()
}

/// Pixels per point on a screen.
pub(crate) fn display_scale(display: CGDirectDisplayID) -> f64 {
    let mode = CGDisplayCopyDisplayMode(display);
    let (points, pixels) = (
        CGDisplayMode::width(mode.as_deref()),
        CGDisplayMode::pixel_width(mode.as_deref()),
    );
    if points == 0 || pixels == 0 {
        1.0
    } else {
        pixels as f64 / points as f64
    }
}

/// Pixels per point on the virtual screen (see the module's description).
pub(crate) fn screen_scale() -> f64 {
    display_scale(CGMainDisplayID())
}

/// The primary screen's height in points, which turns y around.
fn primary_height() -> f64 {
    CGDisplayBounds(CGMainDisplayID()).size.height
}

fn px(points: f64, scale: f64) -> i32 {
    (points * scale).round() as i32
}

/// Core Graphics' rectangle (from the upper left corner) as left, top,
/// right, bottom in pixels.
pub(crate) fn edges(rect: CGRect) -> (i32, i32, i32, i32) {
    let scale = screen_scale();
    (
        px(rect.origin.x, scale),
        px(rect.origin.y, scale),
        px(rect.origin.x + rect.size.width, scale),
        px(rect.origin.y + rect.size.height, scale),
    )
}

/// AppKit's rectangle (from the lower left corner) as x, y, width, height in
/// pixels.
pub(crate) fn from_screen(rect: NSRect) -> (i32, i32, i32, i32) {
    let scale = screen_scale();
    (
        px(rect.origin.x, scale),
        px(primary_height() - rect.origin.y - rect.size.height, scale),
        px(rect.size.width, scale),
        px(rect.size.height, scale),
    )
}

/// The other way round.
pub(crate) fn to_screen((x, y, width, height): (i32, i32, i32, i32)) -> NSRect {
    let scale = screen_scale();
    let points = |n: i32| f64::from(n) / scale;
    NSRect::new(
        NSPoint::new(points(x), primary_height() - points(y) - points(height)),
        NSSize::new(points(width), points(height)),
    )
}

/// A pixel of the virtual screen as AppKit's point.
pub(crate) fn to_screen_point(x: i32, y: i32) -> NSPoint {
    to_screen((x, y, 0, 0)).origin
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_go_there_and_back() {
        for rect in [(0, 0, 1920, 1080), (-3000, 40, 640, 360)] {
            assert_eq!(from_screen(to_screen(rect)), rect);
        }
    }

    #[test]
    fn waits_for_a_thread() {
        let thread = std::thread::spawn(|| 7);
        assert_eq!(join_serving(thread).unwrap(), 7);
    }
}
