//! Small pictures of the scenes for the Scenes panel's cards
//! (`docs/concept.md` §5.2): single shots, never live pictures, so nothing
//! is rendered while nothing changes.

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use super::Engine;
use crate::{Event, SceneId};

/// The pictures' width; the height follows the canvas.
const WIDTH: u32 = 320;
/// A changed scene has to settle first: transitions run, pages load.
const SETTLE: Duration = Duration::from_millis(1200);
/// Between two pictures, as each waits for the GPU.
const PAUSE: Duration = Duration::from_millis(80);

#[derive(Default)]
pub(super) struct ScenePictures {
    /// The cards can be seen.
    wanted: bool,
    /// Something changed in the current scene; its picture is taken then.
    /// Also noted while the cards are hidden, for when they show again.
    changed: Cell<Option<Instant>>,
    queue: VecDeque<SceneId>,
    next: Option<Instant>,
    /// Scenes that had their turn since the cards show.
    seen: HashSet<SceneId>,
}

impl ScenePictures {
    /// The current scene looks different, or is another one now.
    pub(super) fn changed(&self) {
        self.changed.set(Some(Instant::now() + SETTLE));
    }

    pub(super) fn look_in(&self) -> Option<Duration> {
        if !self.wanted {
            return None;
        }
        let queue = (!self.queue.is_empty()).then_some(self.next).flatten();
        (queue.into_iter().chain(self.changed.get()))
            .min()
            .map(|at| at.saturating_duration_since(Instant::now()))
    }
}

impl Engine<'_> {
    /// [`crate::Command::WatchScenePictures`].
    pub(super) fn watch_scene_pictures(&mut self, wanted: bool) {
        let pictures = &mut self.scene_pictures;
        pictures.wanted = wanted;
        pictures.queue.clear();
        pictures.seen.clear();
        if wanted {
            pictures.queue.extend(self.scenes.iter().map(|s| s.id));
            pictures.next = Some(Instant::now());
        }
    }

    pub(super) fn poll_scene_pictures(&mut self) {
        if !self.scene_pictures.wanted {
            return;
        }
        let now = Instant::now();
        if self
            .scene_pictures
            .changed
            .get()
            .is_some_and(|at| at <= now)
        {
            self.scene_pictures.changed.set(None);
            let program = self.program.filter(|_| self.studio);
            let pictures = &mut self.scene_pictures;
            // Another collection's scenes, or several new ones at once.
            let new = (self.scenes.iter().map(|s| s.id)).filter(|id| !pictures.seen.contains(id));
            let due: Vec<_> = (self.current.into_iter().chain(program).chain(new)).collect();
            for id in due {
                if !pictures.queue.contains(&id) {
                    pictures.queue.push_back(id);
                }
            }
            self.scene_pictures.next.get_or_insert(now);
        }
        if self.scene_pictures.next.is_some_and(|at| at > now) {
            return;
        }
        let Some(id) = self.scene_pictures.queue.pop_front() else {
            return;
        };
        self.scene_pictures.next = Some(now + PAUSE);
        self.scene_pictures.seen.insert(id);
        self.take_scene_picture(id);
    }

    fn take_scene_picture(&self, id: SceneId) {
        let Some(entry) = self.scenes.iter().find(|s| s.id == id) else {
            return;
        };
        let size = |w: u32, h: u32| (WIDTH, (h * WIDTH).div_ceil(w).clamp(1, 4 * WIDTH));
        match self.ctx.screenshot_of(&entry.scene, size) {
            // A capture that has never run shows nothing yet: the card keeps
            // the picture it has.
            Ok(shot) if is_dark(&shot.rgba) => {}
            Ok(shot) => self.emit(Event::ScenePicture {
                scene: id,
                width: shot.width,
                height: shot.height,
                rgba: shot.rgba,
            }),
            Err(err) => log::debug!("no picture of scene “{}”: {err}", entry.name),
        }
    }
}

/// Whether nothing can be made out in the picture.
fn is_dark(rgba: &[u8]) -> bool {
    let (pixels, _) = rgba.as_chunks::<4>();
    pixels.iter().all(|&[r, g, b, _]| r.max(g).max(b) < 12)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_pictures() {
        assert!(is_dark(&[0, 0, 0, 255, 8, 8, 8, 255]));
        assert!(!is_dark(&[0, 0, 0, 255, 8, 60, 8, 255]));
    }

    #[test]
    fn waits_only_while_the_cards_show() {
        let mut pictures = ScenePictures::default();
        pictures.changed();
        assert_eq!(pictures.look_in(), None);
        pictures.wanted = true;
        assert!(pictures.look_in().is_some_and(|d| d <= SETTLE));
        pictures.changed.set(None);
        assert_eq!(pictures.look_in(), None);
        // An old wait doesn't wake the engine for an empty queue.
        pictures.next = Some(Instant::now());
        assert_eq!(pictures.look_in(), None);
    }
}
