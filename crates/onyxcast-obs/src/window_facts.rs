//! What is known about windows and monitors, the same on every system; how
//! to ask is in [`crate::window`].

/// A monitor as Windows reports it, for placing fullscreen projectors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// The GDI device name, e.g. `\\.\DISPLAY2`. Stays the same while the
    /// monitor is plugged into the same output.
    pub device: String,
    /// The adapter's description of the output, e.g. "NVIDIA GeForce RTX
    /// 4070"; may be empty.
    pub name: String,
    /// Left, top, right, bottom on the virtual screen, in physical pixels.
    pub rect: (i32, i32, i32, i32),
    pub primary: bool,
}

/// Where a top-level window is when neither minimised nor maximised, and
/// whether it is maximised: what is saved to open it there again.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowPlacement {
    /// The outer top-left corner on the virtual screen, in physical pixels
    /// (where a window's position is set).
    pub x: i32,
    pub y: i32,
    /// The client area's size in physical pixels (how a window's size is
    /// set).
    pub width: i32,
    pub height: i32,
    /// The window's scale factor (its DPI / 96), for the size in logical
    /// pixels.
    pub scale: f32,
    /// Maximised, or minimised from maximised.
    pub maximized: bool,
}

/// The window in front of all others (the foreground window), as far as the
/// start-up focus rule needs it (`docs/concept.md` §5.2): whose it is, and
/// whether it fills its monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundWindow {
    /// It belongs to this process.
    pub ours: bool,
    /// The desktop or the shell (Progman, WorkerW): it covers the monitor
    /// but is no app in front.
    pub desktop: bool,
    /// Maximised: a normal window, even where it covers the whole monitor
    /// (a taskbar that hides itself).
    pub maximized: bool,
    /// Its outer rect and its monitor's: left, top, right, bottom in
    /// physical pixels.
    pub rect: (i32, i32, i32, i32),
    pub monitor: (i32, i32, i32, i32),
}

impl ForegroundWindow {
    /// Another app's window that covers its whole monitor without being
    /// maximised: a game or video in fullscreen, exclusive or borderless.
    pub fn is_fullscreen_app(&self) -> bool {
        let (left, top, right, bottom) = self.rect;
        let (m_left, m_top, m_right, m_bottom) = self.monitor;
        let covers = m_right > m_left
            && m_bottom > m_top
            && left <= m_left
            && top <= m_top
            && right >= m_right
            && bottom >= m_bottom;
        covers && !self.ours && !self.desktop && !self.maximized
    }
}

/// What happens to a projector window. Reported on the UI thread, from
/// inside its window procedure: handlers should only queue work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectorEvent {
    /// The view's new size in physical pixels, or minimised.
    Resized {
        width: u32,
        height: u32,
        minimized: bool,
    },
    /// A move or resize by the user ended.
    Moved,
    /// The close button, Alt+F4 or the taskbar's Close. The window stays
    /// until it is dropped.
    Close,
    /// Esc was pressed.
    Escape,
    /// The left button went down in the view (its physical pixels);
    /// `double`: for the second time of a double click.
    Click { at: (i32, i32), double: bool },
    /// A right-click or the menu key: the window's menu, at the click
    /// (physical screen pixels), or `None` for the menu key.
    Menu { at: Option<(i32, i32)> },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_apps_in_front() {
        let game = ForegroundWindow {
            ours: false,
            desktop: false,
            maximized: false,
            rect: (0, 0, 1920, 1080),
            monitor: (0, 0, 1920, 1080),
        };
        assert!(game.is_fullscreen_app());
        // On a monitor left of the primary one, and a bit larger than it.
        let left = ForegroundWindow {
            rect: (-1928, -8, 8, 1088),
            monitor: (-1920, 0, 0, 1080),
            ..game
        };
        assert!(left.is_fullscreen_app());
        // A window that doesn't cover its monitor, a maximised one (also
        // with a taskbar that hides itself), the desktop, our own window.
        let browser = ForegroundWindow {
            rect: (-1928, 166, 8, 1214),
            monitor: (-1920, 174, 0, 1254),
            ..game
        };
        assert!(!browser.is_fullscreen_app());
        assert!(
            !ForegroundWindow {
                maximized: true,
                rect: (-8, -8, 1928, 1088),
                ..game
            }
            .is_fullscreen_app()
        );
        assert!(
            !ForegroundWindow {
                desktop: true,
                ..game
            }
            .is_fullscreen_app()
        );
        assert!(!ForegroundWindow { ours: true, ..game }.is_fullscreen_app());
        // No monitor size to compare with.
        assert!(
            !ForegroundWindow {
                monitor: (0, 0, 0, 0),
                ..game
            }
            .is_fullscreen_app()
        );
    }
}
