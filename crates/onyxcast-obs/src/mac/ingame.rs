//! The in-game overlay's window (`../ingame.rs`) isn't there on macOS yet:
//! no game is ever in front, and no window can be made.

use crate::display::NativeWindow;

/// The screen a game fills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameScreen {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// 1.0 at 100 %.
    pub scale: f32,
}

pub fn game_in_front() -> Option<GameScreen> {
    None
}

pub fn screen_of_window(_window: NativeWindow) -> Option<GameScreen> {
    None
}

pub struct GameOverlay(());

impl GameOverlay {
    pub fn new() -> Result<Self, String> {
        Err("not on macOS".into())
    }

    pub fn show(&mut self, _rgba: &[u8], _size: (u32, u32), _at: (i32, i32)) -> bool {
        false
    }

    pub fn hide(&mut self) {}

    pub fn is_shown(&self) -> bool {
        false
    }

    pub fn pump(&self) {}
}
