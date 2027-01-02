//! A captured window goes on while it is minimised (`docs/concept.md`
//! §5.67). Needs a GPU and shows a small window for some seconds, without
//! taking the focus, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test minimised -- --ignored
//!
//! The window is this program's own, in a second process: libobs doesn't
//! capture the windows of the process it runs in.

#![cfg(windows)]

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, Data, NativeWindow, RuntimePaths, StartupOptions, VideoSettings,
    monitors,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWL_EXSTYLE, GetForegroundWindow,
    GetMessageW, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, IsIconic, MSG,
    RegisterClassW, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SetTimer, ShowWindow, WINDOWPLACEMENT,
    WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW,
};
use windows_sys::core::w;

/// Set for the process with the window, to [`PAINTED`] or [`DRAWN`].
const CHILD: &str = "ONYXCAST_TEST_WINDOW";
/// A window that paints as old programs do.
const PAINTED: &str = "painted";
/// One that shows frames from the graphics card, as browsers, games and the
/// programs made like web pages do.
const DRAWN: &str = "drawn";
const COLORS: [[u8; 3]; 3] = [[255, 0, 0], [0, 255, 0], [0, 0, 255]];

/// Whether the window paints itself.
static PAINTS: AtomicBool = AtomicBool::new(false);

/// Another one all the time.
fn color_now() -> [u8; 3] {
    let now = std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap();
    COLORS[(now.as_millis() / 200 % 3) as usize]
}

fn start(size: (u32, u32)) -> (Context, RuntimePaths) {
    let runtime = RuntimePaths::dev();
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: size.0,
        base_height: size.1,
        output_width: size.0,
        output_height: size.1,
        ..VideoSettings::default()
    })
    .unwrap();
    (ctx, runtime)
}

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Windows calls with a live window of this thread; the paint
    // and the brush are ended and deleted here.
    unsafe {
        match message {
            WM_TIMER => InvalidateRect(window, std::ptr::null(), 0),
            WM_PAINT if PAINTS.load(Ordering::Relaxed) => {
                let [r, g, b] = color_now().map(u32::from);
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(window, &mut paint);
                let brush = CreateSolidBrush(r | g << 8 | b << 16);
                let all = RECT {
                    left: 0,
                    top: 0,
                    right: 4000,
                    bottom: 4000,
                };
                FillRect(dc, &all, brush);
                DeleteObject(brush);
                EndPaint(window, &paint)
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        };
    }
    0
}

/// The second process: a window that changes its colour all the time. Not a
/// test by itself.
#[test]
#[ignore = "only for the other test"]
fn the_window() {
    let Ok(kind) = std::env::var(CHILD) else {
        return;
    };
    PAINTS.store(kind == PAINTED, Ordering::Relaxed);
    // The one furthest to the left: seldom the one that is worked on.
    let (left, top, ..) = (monitors().into_iter().map(|m| m.rect).min()).unwrap();
    // SAFETY: plain calls; the class and its strings live as long as the
    // process, the window belongs to this thread.
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: GetModuleHandleW(std::ptr::null()),
            lpszClassName: w!("OnyxcastTestWindow"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WS_EX_NOACTIVATE,
            class.lpszClassName,
            w!("Onyxcast: a test"),
            WS_OVERLAPPEDWINDOW,
            left + 60,
            top + 60,
            400,
            300,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            class.hInstance,
            std::ptr::null(),
        );
        ShowWindow(window, SW_SHOWNOACTIVATE);
        SetTimer(window, 1, 50, None);
        // The picture is a narrow stripe: what changes is beside it.
        let drawn = (kind == DRAWN).then(|| {
            let (ctx, _) = start((32, 320));
            let window = NativeWindow(window as isize);
            let display = ctx.create_display(window, 384, 261, [0; 3]).unwrap();
            (display, ctx)
        });
        println!("\nwindow {}", window as isize);
        let end = Instant::now() + Duration::from_secs(60);
        let mut message = MSG::default();
        while Instant::now() < end && GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            if let Some((display, _)) = &drawn {
                display.set_background(color_now());
            }
            DispatchMessageW(&message);
        }
    }
}

struct Window(Child, HWND);

impl Window {
    fn open(kind: &str) -> Window {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "the_window", "--nocapture"])
            .env(CHILD, kind)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let window = lines
            .find_map(|l| l.unwrap().strip_prefix("window ")?.parse::<isize>().ok())
            .unwrap();
        // The rest is read, so that the child never waits for it.
        std::thread::spawn(move || lines.count());
        Window(child, window as HWND)
    }

    fn minimise(&self) {
        // SAFETY: a plain call on the child's window.
        unsafe { ShowWindow(self.1, SW_SHOWMINNOACTIVE) };
    }

    fn is_minimised(&self) -> bool {
        // SAFETY: a plain query.
        unsafe { IsIconic(self.1) != 0 }
    }

    /// Whether it would be seen if it is open and not minimised.
    fn is_seen(&self) -> bool {
        // SAFETY: a plain query.
        unsafe { GetWindowLongPtrW(self.1, GWL_EXSTYLE) as u32 & WS_EX_LAYERED == 0 }
    }

    /// Where it is, and where it is when it isn't minimised.
    fn places(&self) -> [(i32, i32, i32, i32); 2] {
        let mut now = RECT::default();
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: queries with writable structures.
        unsafe {
            GetWindowRect(self.1, &mut now);
            GetWindowPlacement(self.1, &mut placement);
        }
        [now, placement.rcNormalPosition].map(|r| (r.left, r.top, r.right, r.bottom))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Which colours the picture has within a second and a half.
fn colors(ctx: &Context) -> BTreeSet<[u8; 3]> {
    let end = Instant::now() + Duration::from_millis(1500);
    let mut seen = BTreeSet::new();
    while Instant::now() < end {
        let pixel = ctx.screenshot().unwrap().pixel(150, 150).unwrap();
        seen.insert([pixel[0], pixel[1], pixel[2]].map(|c| if c > 128 { 255 } else { 0 }));
        std::thread::sleep(Duration::from_millis(50));
    }
    seen
}

#[test]
#[ignore = "needs a GPU and shows a window"]
fn a_minimised_window_goes_on() {
    let all: BTreeSet<[u8; 3]> = COLORS.into();
    let (ctx, runtime) = start((320, 240));
    ctx.load_modules(&runtime, &[]);
    ctx.register_held();
    let program = std::env::current_exe().unwrap();
    let program = program.file_name().unwrap().to_string_lossy();
    let named = format!("Onyxcast#3A a test:OnyxcastTestWindow:{program}");
    let capture = |name: &str, method: i64| {
        let set = Data::new()
            .set_string("window", &named)
            .set_int("method", method)
            .set_bool("cursor", false);
        let source = ctx.create_source("window_capture", name, &set).unwrap();
        source.set_holding(true);
        source
    };
    let scene = ctx.create_scene("Window").unwrap();
    ctx.set_output_source(0, Some(&scene));

    // 1 is BitBlt, which can't see the graphics card's frames, 2 Windows
    // Graphics Capture.
    for (kind, method) in [(DRAWN, 2), (PAINTED, 2), (PAINTED, 1)] {
        let window = Window::open(kind);
        let [_, home] = window.places();
        let source = capture(&format!("{kind} {method}"), method);
        let item = scene.add(&source).unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        assert!(colors(&ctx).is_superset(&all), "{kind} {method}: live");

        window.minimise();
        assert!(window.is_minimised());
        std::thread::sleep(Duration::from_millis(1500));
        assert!(
            !window.is_minimised(),
            "{kind} {method}: opened out of sight"
        );
        assert_eq!(window.places()[1], home);
        assert!(!window.is_seen(), "{kind} {method}: nobody sees it");
        assert!(
            colors(&ctx).is_superset(&all),
            "{kind} {method}: still live"
        );
        // SAFETY: a plain query.
        assert_ne!(unsafe { GetForegroundWindow() }, window.1);

        // Nobody wants it any more: minimised as it was.
        source.set_holding(false);
        std::thread::sleep(Duration::from_millis(1000));
        assert!(window.is_minimised(), "{kind} {method}: minimised again");
        assert_eq!(window.places()[1], home);
        assert!(
            window.is_seen(),
            "{kind} {method}: as before once it is opened"
        );

        // And from there, without ever having been seen.
        source.set_holding(true);
        std::thread::sleep(Duration::from_millis(3500));
        assert!(
            colors(&ctx).is_superset(&all),
            "{kind} {method}: live from there"
        );
        item.set_visible(false);
        source.set_holding(false);
    }

    // The app ends while the window is parked.
    let window = Window::open(PAINTED);
    let [_, home] = window.places();
    let source = capture("Last", 2);
    let _item = scene.add(&source).unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    window.minimise();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!window.is_minimised());
    ctx.set_output_source(0, None);
    drop((source, _item, scene));
    drop(ctx);
    assert!(window.is_minimised(), "minimised at the end");
    assert_eq!(window.places()[1], home);
}
