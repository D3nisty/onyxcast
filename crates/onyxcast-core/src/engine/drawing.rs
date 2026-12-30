//! What is drawn on the stream's picture (`crate::drawing`) on libobs: a
//! source on an output channel of its own, above everything, as long as
//! there is a stroke. The recording's own picture shows it too, as it does
//! the goal bar; the vertical one doesn't, as its places are others.

use std::time::Duration;

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, Canvas, Drawing, clock_ns};

use super::Engine;
use crate::drawing::{Board, Change, DrawingSettings, Paper};
use crate::{Event, MouseAction};

/// Above the alerts (10); 11 and 12 only have sound.
pub(super) const DRAWING_CHANNEL: u32 = 13;

#[derive(Default)]
pub(super) struct Drawn {
    board: Board,
    /// There while there are strokes.
    shown: Option<Drawing>,
    /// How many strokes the UI knows of.
    told: usize,
}

impl Drawn {
    pub(super) fn look_in(&self) -> Option<Duration> {
        self.board.look_in(clock_ns())
    }

    /// Shows it in a second picture as well.
    pub(super) fn join(&self, canvas: &Canvas) {
        if let Some(shown) = &self.shown {
            canvas.set_channel(DRAWING_CHANNEL, Some(shown.source()));
        }
    }
}

impl Engine<'_> {
    /// [`crate::Command::Draw`].
    pub(super) fn draw(&mut self, action: MouseAction, at: (f32, f32), with: DrawingSettings) {
        let paper = Paper::new(self.canvas_size());
        let changes = (self.drawn.board).mouse(action, at, with, paper, clock_ns());
        self.show_strokes(&changes);
    }

    pub(super) fn undo_stroke(&mut self) {
        let changes = self.drawn.board.undo();
        self.show_strokes(&changes);
    }

    /// Also before libobs goes.
    pub(super) fn clear_drawing(&mut self) {
        let changes = self.drawn.board.clear();
        self.show_strokes(&changes);
    }

    pub(super) fn poll_drawing(&mut self) {
        if !self.drawn.board.is_empty() {
            let changes = self.drawn.board.expire(clock_ns());
            self.show_strokes(&changes);
        }
    }

    /// The canvas got another size.
    pub(super) fn resize_drawing(&mut self) {
        if let Some(shown) = &self.drawn.shown {
            shown.set_size(self.canvas_size());
            let all: Vec<Change> = self.drawn.board.ids().map(Change::Shows).collect();
            self.show_strokes(&all);
        }
    }

    fn show_strokes(&mut self, changes: &[Change]) {
        if changes.is_empty() {
            return;
        }
        let size = self.canvas_size();
        if self.drawn.board.is_empty() {
            self.put_drawing(None);
        } else if self.drawn.shown.is_none() {
            match self.ctx.create_drawing("Onyxcast drawing", size) {
                Ok(drawing) => self.put_drawing(Some(drawing)),
                Err(err) => {
                    self.drawn.board.clear();
                    self.notice(tr!("The drawing can't be shown: {0}", err));
                }
            }
        }
        if let Some(shown) = &self.drawn.shown {
            let paper = Paper::new(size);
            for change in changes {
                match *change {
                    Change::Goes(id) => shown.remove(id),
                    Change::Shows(id) => {
                        if let Some(line) = self.drawn.board.line(id, paper) {
                            shown.set(id, line);
                        }
                    }
                }
            }
        }
        let count = self.drawn.board.len();
        if count != self.drawn.told {
            self.drawn.told = count;
            self.emit(Event::Strokes(count));
        }
    }

    /// Puts it above everything in the pictures that have it, or takes it
    /// away.
    fn put_drawing(&mut self, drawing: Option<Drawing>) {
        self.drawn.shown = drawing;
        let source = (self.drawn.shown.as_ref()).map(|d| d.source() as &dyn AsSource);
        self.ctx.set_output_source(DRAWING_CHANNEL, source);
        if let Some(picture) = &self.selective.picture {
            picture.canvas().set_channel(DRAWING_CHANNEL, source);
        }
    }
}
