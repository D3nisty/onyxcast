//! Interacting with a source (a browser page): mouse, wheel, focus and keys,
//! in the source's own pixels, as OBS' Interact window sends them.

use std::ffi::CString;

use onyxcast_obs_sys as sys;

use crate::Source;
use crate::objects::AsSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

/// Keys and buttons held during an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    /// Buttons held (while dragging).
    pub left: bool,
    pub middle: bool,
    pub right: bool,
}

impl Modifiers {
    fn flags(self) -> u32 {
        [
            (self.shift, sys::INTERACT_SHIFT_KEY),
            (self.control, sys::INTERACT_CONTROL_KEY),
            (self.alt, sys::INTERACT_ALT_KEY),
            (self.left, sys::INTERACT_MOUSE_LEFT),
            (self.middle, sys::INTERACT_MOUSE_MIDDLE),
            (self.right, sys::INTERACT_MOUSE_RIGHT),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .fold(0, |flags, (_, flag)| flags | flag as u32)
    }
}

/// A key pressed or released: the text it types (if any) and its Windows
/// virtual-key code (0 if unknown).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyEvent {
    pub text: String,
    pub vkey: u32,
    pub modifiers: Modifiers,
}

impl Source {
    /// Whether the source takes mouse and keyboard input (browser sources).
    pub fn is_interactive(&self) -> bool {
        // SAFETY: the source is live.
        unsafe {
            sys::obs_source_get_output_flags(self.source_ptr()) & sys::OBS_SOURCE_INTERACTION != 0
        }
    }

    fn mouse(x: i32, y: i32, modifiers: Modifiers) -> sys::obs_mouse_event {
        sys::obs_mouse_event {
            modifiers: modifiers.flags(),
            x,
            y,
        }
    }

    /// The pointer moved to `x`,`y`, or left the source (`leave`).
    pub fn send_mouse_move(&self, x: i32, y: i32, modifiers: Modifiers, leave: bool) {
        let event = Self::mouse(x, y, modifiers);
        // SAFETY: the source is live; the event is read during the call.
        unsafe { sys::obs_source_send_mouse_move(self.source_ptr(), &event, leave) };
    }

    /// A button went down or up at `x`,`y`; `clicks` is 2 for a double click.
    pub fn send_mouse_click(
        &self,
        x: i32,
        y: i32,
        modifiers: Modifiers,
        button: MouseButton,
        up: bool,
        clicks: u32,
    ) {
        let event = Self::mouse(x, y, modifiers);
        let button = match button {
            MouseButton::Left => sys::MOUSE_LEFT,
            MouseButton::Middle => sys::MOUSE_MIDDLE,
            MouseButton::Right => sys::MOUSE_RIGHT,
        };
        // SAFETY: as above.
        unsafe {
            sys::obs_source_send_mouse_click(self.source_ptr(), &event, button, up, clicks.max(1));
        };
    }

    /// The wheel turned at `x`,`y` by `dx`,`dy` (120 per notch, up positive).
    pub fn send_mouse_wheel(&self, x: i32, y: i32, modifiers: Modifiers, dx: i32, dy: i32) {
        let event = Self::mouse(x, y, modifiers);
        // SAFETY: as above.
        unsafe { sys::obs_source_send_mouse_wheel(self.source_ptr(), &event, dx, dy) };
    }

    pub fn send_focus(&self, focus: bool) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_send_focus(self.source_ptr(), focus) };
    }

    pub fn send_key(&self, key: &KeyEvent, up: bool) {
        let text = CString::new(key.text.replace('\0', "")).unwrap_or_default();
        let event = sys::obs_key_event {
            modifiers: key.modifiers.flags(),
            // libobs only reads it.
            text: text.as_ptr().cast_mut(),
            native_modifiers: 0,
            native_scancode: 0,
            native_vkey: key.vkey,
        };
        // SAFETY: the source is live; the event and its text live during
        // the call.
        unsafe { sys::obs_source_send_key_click(self.source_ptr(), &event, up) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_flags() {
        assert_eq!(Modifiers::default().flags(), 0);
        let m = Modifiers {
            shift: true,
            left: true,
            ..Modifiers::default()
        };
        assert_eq!(
            m.flags(),
            sys::INTERACT_SHIFT_KEY as u32 | sys::INTERACT_MOUSE_LEFT as u32
        );
    }
}
