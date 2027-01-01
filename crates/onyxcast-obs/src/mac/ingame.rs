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

/// The game in front.
#[derive(Debug, Clone, PartialEq)]
pub struct Game {
    pub screen: GameScreen,
    /// `None` if it can't be told.
    pub program: Option<GameProgram>,
}

/// Which game it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameProgram {
    /// The same whenever it runs: its program's name in small letters, never
    /// the whole path, as that may have the user's name in it.
    pub key: String,
    /// What to call it: its window's title.
    pub name: String,
}

#[derive(Debug, Default)]
pub struct GameWatch(());

impl GameWatch {
    pub fn look(&mut self) -> Option<Game> {
        None
    }
}

pub fn game_has_screen() -> bool {
    false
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

    pub fn raise(&mut self) {}

    pub fn hide(&mut self) {}

    pub fn is_shown(&self) -> bool {
        false
    }

    pub fn pump(&self) {}
}

/// What the user does in an [`ArrangeWindow`]; points are physical pixels
/// from its top left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrangeInput {
    Down(i32, i32),
    Moved(i32, i32),
    Up,
    /// The key, and whether Shift is held.
    Key(ArrangeKey, bool),
    /// Another window came to the front, or it was closed.
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrangeKey {
    Left,
    Right,
    Up,
    Down,
    /// To the next one.
    Next,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrangeCursor {
    Arrow,
    Hand,
    Move,
    /// The edges left and right.
    Across,
    /// Above and below.
    Down,
    /// The corners top left and bottom right.
    Falling,
    /// The other two.
    Rising,
}

pub struct ArrangeWindow(());

impl ArrangeWindow {
    pub fn open(
        _rgba: &[u8],
        _size: (u32, u32),
        _at: (i32, i32),
        _to_front: bool,
    ) -> Result<Self, String> {
        Err("not on macOS".into())
    }

    pub fn show(&self, _rgba: &[u8], _size: (u32, u32), _at: (i32, i32)) -> bool {
        false
    }

    pub fn inputs(&self) -> Vec<ArrangeInput> {
        Vec::new()
    }

    pub fn set_cursor(&self, _cursor: ArrangeCursor) {}
}
