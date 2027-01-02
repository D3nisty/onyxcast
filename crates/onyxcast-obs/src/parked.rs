//! Keeps a captured window going while the user has it minimised
//! (`docs/concept.md` §5.67).
//!
//! Windows draws nothing for a minimised window, nor for one that is past
//! the edge of the screen. So a window that is minimised while a source
//! shows it is made quite see-through, nothing for the mouse, and opened
//! again where it was, without the focus and behind all others. Captures
//! don't care how see-through a window is. It stays in the taskbar; once
//! the user chooses it there, it looks as before. When no source wants it
//! any more it is minimised as the user left it.
//!
//! Only what any window manager does is used: how a window looks and its
//! state. Programs that don't let that be changed (e.g. those running as
//! administrator), and games that fill a monitor, are left alone; `held.rs`
//! shows their last picture.
//!
//! A thread looks after the windows, only while there are any: nothing here
//! makes the graphics thread wait for another program. How a window looked
//! is also noted on the window itself, so that a crash leaves none that
//! can't be seen: the next start puts it right ([`recover`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetLayeredWindowAttributes, GetPropW,
    GetWindowLongPtrW, GetWindowPlacement, HWND_BOTTOM, HWND_TOPMOST, IsHungAppWindow, IsIconic,
    IsWindow, IsWindowVisible, LWA_ALPHA, LWA_COLORKEY, RemovePropW, SW_SHOWMINNOACTIVE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetLayeredWindowAttributes,
    SetPropW, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
    WS_CAPTION, WS_EX_LAYERED, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows_sys::core::{PCWSTR, w};

use crate::front::{all_windows, path_of};

/// How often the windows are looked at: as long as one that was chosen in
/// the taskbar takes to show up.
const LOOK: Duration = Duration::from_millis(30);
/// How long a window is minimised before it is parked, so that Windows'
/// animation is over.
const SETTLE: Duration = Duration::from_millis(250);
/// How often a window may be minimised again in a row before it is given up,
/// and how long it has to stay open for the next time to count from one.
const TRIES: u8 = 4;
const CALM: Duration = Duration::from_secs(10);
/// How long the app waits for the windows to be put back when it ends.
const AT_THE_END: Duration = Duration::from_millis(1500);
/// What is noted on a parked window: how it looked, and who parked it.
const LOOKED: PCWSTR = w!("OnyxcastParkedLook");
const OWNER: PCWSTR = w!("OnyxcastParkedBy");

/// How a window looked before it was parked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Looks {
    /// The mouse goes through it.
    through: bool,
    topmost: bool,
    /// Its colour key, how opaque it is and which of them count, if it is
    /// a layered window.
    layer: Option<(u32, u8, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// Minimised since (at least) then, to be parked.
    Wanted(Instant),
    Parked {
        looks: Looks,
        /// When it was last opened, and how often in a row.
        put: Instant,
        tries: u8,
    },
    /// It can't be parked; not tried again before it is opened.
    Refused,
}

#[derive(Debug)]
struct Entry {
    phase: Phase,
    /// The filters that show it.
    by: BTreeSet<usize>,
}

/// What a look at a window tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    minimised: bool,
    /// Its program hid it, e.g. into the tray.
    hidden: bool,
    /// The user works with it.
    front: bool,
}

/// What to do with a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Nothing,
    Forget,
    Park,
    /// Let it be seen again: for the user, or its program.
    Show,
    /// Put it back, minimised, and forget it.
    Minimise,
    /// The same, but don't try again.
    GiveUp,
}

impl Phase {
    fn next(&self, seen: Option<Seen>, wanted: bool, now: Instant) -> Act {
        let Some(seen) = seen else {
            return Act::Forget;
        };
        match *self {
            Phase::Wanted(_) | Phase::Refused if !wanted || !seen.minimised => Act::Forget,
            // A window that is minimised by itself can stay the one in
            // front: opened, it would be taken for chosen.
            Phase::Wanted(since) if !seen.front && now.duration_since(since) >= SETTLE => Act::Park,
            Phase::Wanted(_) | Phase::Refused => Act::Nothing,
            Phase::Parked { .. } if seen.hidden || (seen.front && !seen.minimised) => Act::Show,
            Phase::Parked { .. } if !wanted => Act::Minimise,
            Phase::Parked { put, tries, .. } => {
                if !seen.minimised || now.duration_since(put) < SETTLE {
                    Act::Nothing
                } else if tries < TRIES || now.duration_since(put) >= CALM {
                    Act::Park
                } else {
                    Act::GiveUp
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct Watched {
    windows: BTreeMap<isize, Entry>,
    /// The thread runs.
    running: bool,
}

static WATCHED: Mutex<Watched> = Mutex::new(Watched {
    windows: BTreeMap::new(),
    running: false,
});
/// The thread ended.
static ENDED: Condvar = Condvar::new();

fn watched() -> MutexGuard<'static, Watched> {
    WATCHED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The filter `by` shows `window`, which is minimised. Cheap.
pub(crate) fn ask(by: usize, window: isize) {
    let mut watched = watched();
    let entry = watched.windows.entry(window).or_insert_with(|| Entry {
        phase: Phase::Wanted(Instant::now()),
        by: BTreeSet::new(),
    });
    entry.by.insert(by);
    if !watched.running {
        let started = std::thread::Builder::new()
            .name("parked windows".into())
            .spawn(look_after);
        match started {
            Ok(_) => watched.running = true,
            Err(e) => log::error!("a minimised window can't be kept going: {e}"),
        }
    }
}

/// The filter `by` shows none of the windows any more but these.
pub(crate) fn release(by: usize, but: &[isize]) {
    for (window, entry) in &mut watched().windows {
        if !but.contains(window) {
            entry.by.remove(&by);
        }
    }
}

/// Puts all windows back; the app ends.
pub(crate) fn finish() {
    let mut watched = watched();
    watched.windows.values_mut().for_each(|e| e.by.clear());
    let waited = ENDED.wait_timeout_while(watched, AT_THE_END, |w| w.running);
    if waited.is_ok_and(|(_, late)| late.timed_out()) {
        log::warn!("a minimised window wasn't put back in time");
    }
}

/// Puts back what an Onyxcast that crashed left parked.
pub(crate) fn recover() {
    for window in all_windows() {
        let Some((looks, owner)) = noted(window) else {
            continue;
        };
        // SAFETY: a plain query.
        if path_of(owner).is_empty() && unsafe { IsHungAppWindow(window) } == 0 {
            log::info!("a window was still parked, it is put back");
            minimise(window, looks);
        }
    }
}

/// The thread.
fn look_after() {
    loop {
        std::thread::sleep(LOOK);
        let now = Instant::now();
        let todo: Vec<(isize, Act, Phase)> = {
            let mut watched = watched();
            if watched.windows.is_empty() {
                watched.running = false;
                ENDED.notify_all();
                return;
            }
            let windows = watched.windows.iter();
            windows
                .map(|(&window, entry)| {
                    let seen = look(window as HWND);
                    let act = entry.phase.next(seen, !entry.by.is_empty(), now);
                    (window, act, entry.phase)
                })
                .filter(|(_, act, _)| *act != Act::Nothing)
                .collect()
        };
        // Without the lock: another program may take its time.
        for (window, act, phase) in todo {
            let left = carry_out(window as HWND, act, phase);
            let mut watched = watched();
            match left {
                Some(phase) => {
                    if let Some(entry) = watched.windows.get_mut(&window) {
                        entry.phase = phase;
                    }
                }
                None => {
                    watched.windows.remove(&window);
                }
            }
        }
    }
}

/// Does it; what is known about the window then, `None` to forget it.
fn carry_out(window: HWND, act: Act, phase: Phase) -> Option<Phase> {
    // A program that doesn't answer would hold up all others.
    // SAFETY: a plain query.
    if act != Act::Forget && unsafe { IsHungAppWindow(window) } != 0 {
        return Some(phase);
    }
    let (looks, tries) = match phase {
        Phase::Parked { looks, put, tries } if put.elapsed() < CALM => (Some(looks), tries),
        Phase::Parked { looks, .. } => (Some(looks), 0),
        _ => (None, 0),
    };
    match act {
        Act::Nothing => Some(phase),
        Act::Forget => None,
        Act::Park => {
            let parked = (looks.or_else(|| looks_of(window))).filter(|&looks| park(window, looks));
            let Some(looks) = parked else {
                log::info!("a minimised window can't be kept going, its last picture stays");
                return Some(Phase::Refused);
            };
            Some(Phase::Parked {
                looks,
                put: Instant::now(),
                tries: tries + 1,
            })
        }
        Act::Show => {
            show(window, looks?);
            None
        }
        Act::Minimise => {
            minimise(window, looks?);
            None
        }
        Act::GiveUp => {
            log::info!("a minimised window doesn't stay open, its last picture stays");
            minimise(window, looks?);
            Some(Phase::Refused)
        }
    }
}

// --- The windows -------------------------------------------------------------------

fn look(window: HWND) -> Option<Seen> {
    // SAFETY: plain queries; a window that is gone is none.
    unsafe {
        (IsWindow(window) != 0).then(|| Seen {
            minimised: IsIconic(window) != 0,
            hidden: IsWindowVisible(window) == 0,
            front: GetForegroundWindow() == window,
        })
    }
}

fn extended_style(window: HWND) -> u32 {
    // SAFETY: a plain query.
    unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 }
}

fn set_extended_style(window: HWND, style: u32) {
    // SAFETY: only sets the style bits that every program may set.
    unsafe { SetWindowLongPtrW(window, GWL_EXSTYLE, style as i32 as isize) };
}

/// How a minimised window looks; `None` if it is to be left alone: a game
/// that fills its monitor, or one that draws how see-through it is itself.
fn looks_of(window: HWND) -> Option<Looks> {
    if fills_a_monitor(window)? {
        return None;
    }
    let style = extended_style(window);
    let (mut key, mut alpha, mut which) = (0, 0, 0);
    let layer = if style & WS_EX_LAYERED != 0 {
        // SAFETY: a query with writable out parameters.
        let told = unsafe { GetLayeredWindowAttributes(window, &mut key, &mut alpha, &mut which) };
        if told == 0 {
            return None;
        }
        Some((key, alpha, which))
    } else {
        None
    };
    Some(Looks {
        through: style & WS_EX_TRANSPARENT != 0,
        topmost: style & WS_EX_TOPMOST != 0,
        layer,
    })
}

/// Whether a minimised window without a title bar covers a whole monitor
/// once it is opened.
fn fills_a_monitor(window: HWND) -> Option<bool> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain queries with writable structures whose sizes are set.
    let (style, found) = unsafe {
        let found = GetWindowPlacement(window, &mut placement) != 0 && {
            let monitor = MonitorFromRect(&placement.rcNormalPosition, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(monitor, &mut info) != 0
        };
        (GetWindowLongPtrW(window, GWL_STYLE) as u32, found)
    };
    let (place, all) = (placement.rcNormalPosition, info.rcMonitor);
    let (wide, high) = (place.right - place.left, place.bottom - place.top);
    let large = wide >= all.right - all.left && high >= all.bottom - all.top;
    let fills = large || placement.flags & WPF_RESTORETOMAXIMIZED != 0;
    found.then_some(fills && style & WS_CAPTION != WS_CAPTION)
}

/// Opens a minimised window so that nobody sees it; whether that worked.
fn park(window: HWND, looks: Looks) -> bool {
    if !note(window, looks) {
        return false;
    }
    let style = extended_style(window) | WS_EX_LAYERED | WS_EX_TRANSPARENT;
    set_extended_style(window, style);
    let (key, _, which) = looks.layer.unwrap_or_default();
    // SAFETY: plain calls; they fail for a window that is gone or doesn't
    // allow them. It isn't opened before it is see-through.
    let done = unsafe {
        let how = which & LWA_COLORKEY | LWA_ALPHA;
        if SetLayeredWindowAttributes(window, key, 0, how) == 0 {
            false
        } else {
            ShowWindow(window, SW_SHOWNOACTIVATE);
            order(window, HWND_BOTTOM);
            IsIconic(window) == 0
        }
    };
    if !done {
        minimise(window, looks);
    }
    done
}

/// Only changes which windows are above it.
fn order(window: HWND, after: HWND) {
    let how = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    // SAFETY: a plain call; fails if the window is gone.
    unsafe { SetWindowPos(window, after, 0, 0, 0, 0, how) };
}

/// Lets a parked window be seen as before.
fn show(window: HWND, looks: Looks) {
    let (key, alpha, which) = looks.layer.unwrap_or((0, 255, LWA_ALPHA));
    // SAFETY: a plain call; fails if the window is gone.
    unsafe { SetLayeredWindowAttributes(window, key, alpha, which) };
    let mut style = extended_style(window);
    if looks.layer.is_none() {
        style &= !WS_EX_LAYERED;
    }
    if !looks.through {
        style &= !WS_EX_TRANSPARENT;
    }
    set_extended_style(window, style);
    if looks.topmost {
        order(window, HWND_TOPMOST);
    }
    // SAFETY: as in `note`.
    unsafe {
        RemovePropW(window, LOOKED);
        RemovePropW(window, OWNER);
    }
}

/// Minimises a parked window, and it looks as before when it is opened.
fn minimise(window: HWND, looks: Looks) {
    // SAFETY: plain calls. A window its program hid isn't to be shown.
    unsafe {
        if IsWindowVisible(window) != 0 {
            ShowWindow(window, SW_SHOWMINNOACTIVE);
        }
    }
    show(window, looks);
}

// --- What is noted on a window ------------------------------------------------------

/// Tells a note from none.
const MARK: u64 = 1 << 40;
const THROUGH: u64 = 1 << 41;
const TOPMOST: u64 = 1 << 42;
const LAYER: u64 = 1 << 43;

fn packed(looks: Looks) -> u64 {
    let bit = |on: bool, bit: u64| if on { bit } else { 0 };
    let (key, alpha, which) = looks.layer.unwrap_or_default();
    MARK | bit(looks.through, THROUGH)
        | bit(looks.topmost, TOPMOST)
        | bit(looks.layer.is_some(), LAYER)
        | u64::from(which & 0xFF) << 32
        | u64::from(alpha) << 24
        | u64::from(key & 0xFF_FFFF)
}

fn unpacked(note: u64) -> Option<Looks> {
    (note & MARK != 0).then(|| Looks {
        through: note & THROUGH != 0,
        topmost: note & TOPMOST != 0,
        layer: (note & LAYER != 0).then_some((
            note as u32 & 0xFF_FFFF,
            (note >> 24) as u8,
            (note >> 32) as u32 & 0xFF,
        )),
    })
}

/// Whether the window lets itself be noted on, and so be changed.
fn note(window: HWND, looks: Looks) -> bool {
    // SAFETY: plain calls with names that live forever; the "handles" are
    // only numbers, nobody follows them.
    unsafe {
        SetPropW(window, LOOKED, packed(looks) as usize as _) != 0
            && SetPropW(window, OWNER, GetCurrentProcessId() as usize as _) != 0
    }
}

/// What is noted on a window, and by which process.
fn noted(window: HWND) -> Option<(Looks, u32)> {
    // SAFETY: as in `note`.
    let (looks, owner) = unsafe {
        (
            GetPropW(window, LOOKED) as usize as u64,
            GetPropW(window, OWNER) as usize as u32,
        )
    };
    Some((unpacked(looks)?, owner))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Looks = Looks {
        through: false,
        topmost: false,
        layer: None,
    };

    fn seen(minimised: bool, front: bool) -> Option<Seen> {
        Some(Seen {
            minimised,
            hidden: false,
            front,
        })
    }

    fn parked(put: Instant, tries: u8) -> Phase {
        Phase::Parked {
            looks: PLAIN,
            put,
            tries,
        }
    }

    #[test]
    fn parks_what_is_minimised() {
        let start = Instant::now();
        let wanted = Phase::Wanted(start);
        let next = |seen, wanted_by, after| wanted.next(seen, wanted_by, start + after);
        assert_eq!(next(seen(true, false), true, LOOK), Act::Nothing);
        assert_eq!(next(seen(true, false), true, SETTLE), Act::Park);
        // Still the one in front, although minimised.
        assert_eq!(next(seen(true, true), true, SETTLE), Act::Nothing);
        // Opened meanwhile, closed, or not shown any more.
        assert_eq!(next(seen(false, true), true, SETTLE), Act::Forget);
        assert_eq!(next(None, true, SETTLE), Act::Forget);
        assert_eq!(next(seen(true, false), false, SETTLE), Act::Forget);
    }

    #[test]
    fn puts_a_parked_window_back() {
        let start = Instant::now();
        let it = parked(start, 1);
        let next = |seen, wanted| it.next(seen, wanted, start + SETTLE);
        assert_eq!(next(seen(false, false), true), Act::Nothing);
        // Chosen in the taskbar, also just when nobody wants it any more.
        assert_eq!(next(seen(false, true), true), Act::Show);
        assert_eq!(next(seen(false, true), false), Act::Show);
        assert_eq!(next(seen(false, false), false), Act::Minimise);
        assert_eq!(next(None, true), Act::Forget);
        // Its program hid it, and is to find it as it was.
        let hidden = Seen {
            minimised: false,
            hidden: true,
            front: false,
        };
        assert_eq!(next(Some(hidden), true), Act::Show);
    }

    #[test]
    fn gives_up_a_window_that_does_not_stay_open() {
        let start = Instant::now();
        let next = |tries, after| parked(start, tries).next(seen(true, false), true, start + after);
        assert_eq!(next(1, LOOK), Act::Nothing);
        assert_eq!(next(1, SETTLE), Act::Park);
        assert_eq!(next(TRIES, SETTLE), Act::GiveUp);
        assert_eq!(next(TRIES, CALM), Act::Park);
        // Left alone until it is opened.
        let next = |seen| Phase::Refused.next(seen, true, start + CALM);
        assert_eq!(next(seen(true, false)), Act::Nothing);
        assert_eq!(next(seen(false, true)), Act::Forget);
    }

    #[test]
    fn notes_how_a_window_looked() {
        let layered = Looks {
            through: true,
            topmost: true,
            layer: Some((0x12_3456, 200, LWA_ALPHA | LWA_COLORKEY)),
        };
        for looks in [PLAIN, layered] {
            assert_eq!(unpacked(packed(looks)), Some(looks));
        }
        assert_eq!(unpacked(0), None);
    }

    /// Small windows, for a moment, without the focus.
    #[test]
    #[ignore = "shows windows"]
    fn puts_real_windows_back() {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetWindowRect, IsZoomed, WS_EX_NOACTIVATE, WS_MAXIMIZE,
            WS_OVERLAPPEDWINDOW, WS_POPUP,
        };
        let at = (crate::window::monitors().into_iter().map(|m| m.rect).min()).unwrap();
        let open = |extended, style, size: (i32, i32)| {
            // SAFETY: a window of a class Windows brings along, used and
            // destroyed on this thread.
            unsafe {
                let window = CreateWindowExW(
                    WS_EX_NOACTIVATE | extended,
                    w!("STATIC"),
                    w!("Onyxcast: a test"),
                    style,
                    at.0 + 60,
                    at.1 + 60,
                    size.0,
                    size.1,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                if extended & WS_EX_LAYERED != 0 {
                    SetLayeredWindowAttributes(window, 0, 200, LWA_ALPHA);
                }
                ShowWindow(window, SW_SHOWNOACTIVATE);
                window
            }
        };
        let place = |window| {
            let mut place = RECT::default();
            // SAFETY: queries with a writable RECT.
            let zoomed = unsafe {
                GetWindowRect(window, &mut place);
                IsZoomed(window) != 0
            };
            (place.left, place.top, place.right, place.bottom, zoomed)
        };
        // SAFETY: a plain call on a window of this thread.
        let to = |window, how| unsafe { ShowWindow(window, how) };
        let normal = WS_OVERLAPPEDWINDOW;
        let size = (400, 300);
        for window in [
            open(0, normal, size),
            open(WS_EX_TOPMOST | WS_EX_LAYERED, normal, size),
            open(0, normal | WS_MAXIMIZE, size),
        ] {
            let (before, style) = (place(window), extended_style(window));
            to(window, SW_SHOWMINNOACTIVE);
            let looks = looks_of(window).unwrap();
            assert!(park(window, looks));
            // As large as it was, which the picture goes by.
            assert_eq!(place(window), before);
            // SAFETY: a plain query.
            let me = unsafe { GetCurrentProcessId() };
            assert_eq!(noted(window), Some((looks, me)));
            show(window, looks);
            assert_eq!((place(window), extended_style(window)), (before, style));
            assert_eq!(noted(window), None);

            to(window, SW_SHOWMINNOACTIVE);
            assert!(park(window, looks));
            minimise(window, looks);
            assert!(look(window).unwrap().minimised);
            assert_eq!(looks_of(window), Some(looks));
            to(window, SW_SHOWNOACTIVATE);
            assert_eq!((place(window), extended_style(window)), (before, style));
            // SAFETY: the window of this thread.
            unsafe { DestroyWindow(window) };
            assert_eq!(look(window), None);
        }
        // A game is left alone.
        let game = open(0, WS_POPUP, (at.2 - at.0, at.3 - at.1));
        to(game, SW_SHOWMINNOACTIVE);
        assert_eq!(looks_of(game), None);
        // SAFETY: as above.
        unsafe { DestroyWindow(game) };
    }
}
