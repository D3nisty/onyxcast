//! Which window is in front and which ones are open (`../front.rs`), for
//! macOS: from the window server's list, which tells every program whose
//! window is where. Titles are only in it once the user allowed Onyxcast to
//! record the screen.

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_core_foundation::{CFRetained, CGRect};
use objc2_core_graphics::{
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
    kCGWindowBounds, kCGWindowLayer, kCGWindowName, kCGWindowOwnerPID,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

use crate::mac::process::program_name;

/// Another program's window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppWindow {
    /// Its program's file name, e.g. `Safari`; empty if macOS doesn't tell.
    pub program: String,
    /// Empty without the right to record the screen.
    pub title: String,
}

/// A window as the window server lists it.
pub(crate) struct Listed {
    pub process: u32,
    pub bounds: CGRect,
    title: String,
}

/// The normal windows on the screen, front to back. Menus, the Dock and the
/// desktop are on other layers.
fn listed() -> Vec<Listed> {
    let which = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(which, 0) else {
        return Vec::new();
    };
    // SAFETY: Core Foundation's arrays and dictionaries are Foundation's
    // too, and this one is ours. Its keys are strings.
    let list: Retained<NSArray<NSDictionary<NSString, AnyObject>>> = unsafe {
        let Some(list) = Retained::from_raw(CFRetained::into_raw(list).as_ptr().cast()) else {
            return Vec::new();
        };
        list
    };
    list.to_vec().iter().filter_map(|w| read(w)).collect()
}

fn read(window: &NSDictionary<NSString, AnyObject>) -> Option<Listed> {
    // SAFETY: constants of the system; a CFString is an NSString.
    let [layer, owner, bounds, name] = unsafe {
        [
            kCGWindowLayer,
            kCGWindowOwnerPID,
            kCGWindowBounds,
            kCGWindowName,
        ]
        .map(|key| &*std::ptr::from_ref(key).cast::<NSString>())
    };
    let number = |key| {
        let value = window.objectForKey(key)?;
        Some(value.downcast_ref::<NSNumber>()?.as_i64())
    };
    if number(layer)? != 0 {
        return None;
    }
    let mut rect = CGRect::default();
    let place = window.objectForKey(bounds)?;
    // SAFETY: the value under this key is a dictionary made from a
    // rectangle, and the result is written to `rect`.
    let known = unsafe {
        CGRectMakeWithDictionaryRepresentation(Some(&*Retained::as_ptr(&place).cast()), &mut rect)
    };
    let title = window.objectForKey(name);
    known.then(|| Listed {
        process: number(owner)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
        bounds: rect,
        title: (title.as_ref())
            .and_then(|t| t.downcast_ref::<NSString>())
            .map(ToString::to_string)
            .unwrap_or_default(),
    })
}

/// The window in front, whoever it belongs to.
pub(crate) fn front_window() -> Option<Listed> {
    listed().into_iter().next()
}

/// Looks at the window in front again and again; remembers its program.
#[derive(Debug, Default)]
pub struct FrontWatch {
    process: u32,
    window: AppWindow,
}

impl FrontWatch {
    /// The window in front; `None` if it is one of this app's own, or if
    /// there is none.
    pub fn look(&mut self) -> Option<&AppWindow> {
        let front = autoreleasepool(|_| front_window())?;
        if front.process == std::process::id() || front.process == 0 {
            return None;
        }
        if self.process != front.process {
            self.process = front.process;
            self.window.program = program_name(front.process).unwrap_or_default();
        }
        self.window.title = front.title;
        Some(&self.window)
    }
}

/// The windows a user would call open, not this app's, the ones in front
/// first. A program whose titles aren't told is there once.
pub fn open_windows() -> Vec<AppWindow> {
    let mut found: Vec<AppWindow> = Vec::new();
    for window in autoreleasepool(|_| listed()) {
        if window.process == std::process::id() {
            continue;
        }
        let window = AppWindow {
            program: program_name(window.process).unwrap_or_default(),
            title: window.title,
        };
        if !(window.program.is_empty() && window.title.is_empty()) && !found.contains(&window) {
            found.push(window);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_without_this_program() {
        let exe = std::env::current_exe().unwrap();
        let own = exe.file_name().unwrap().to_string_lossy().into_owned();
        assert!(open_windows().iter().all(|w| w.program != own));
        let mut watch = FrontWatch::default();
        let first = watch.look().cloned();
        assert!(first.is_none() || watch.process != 0);
    }
}
