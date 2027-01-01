//! The plate with the buttons while the in-game overlay is arranged
//! (`docs/concept.md` §5.61): what a streamer wants to do in the middle of a
//! game without going to Onyxcast's window, and how the arranging ends.

use std::ops::Range;
use std::time::{Duration, Instant};

use onyxcast_core::{Frame, GameScreen, SceneId};
use onyxcast_i18n::tr;

use super::arrange::{Area, Desk};
use crate::chat_overlay::{DESK_GAP, DESK_TEXT, DeskLine, Look, Painter, desk_at};

/// How long it says what a button brought.
const SAID: Duration = Duration::from_secs(6);
/// The most room for scenes side by side, in text sizes.
const WIDEST: f32 = 46.0;

/// What the buttons show and do.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Quick {
    /// Whether the mic is muted; `None` without one.
    pub mic: Option<bool>,
    /// Whether a marker can be set and a clip be made now; `None` without a
    /// Twitch login.
    pub twitch: Option<(bool, bool)>,
    pub scenes: Vec<(SceneId, String)>,
    /// The one viewers see.
    pub scene: Option<SceneId>,
}

/// A button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Press {
    Mic,
    Marker,
    Clip,
    Scene(SceneId),
    /// Other scenes.
    Page(usize),
    Done,
    Reset,
    Snap,
    /// An arrangement only for the game in front, or the one for all.
    Own,
}

/// The theme's: the plate, its accent and what is written on that.
pub(super) type Colors = ([u8; 3], [u8; 3], [u8; 3]);

pub(super) struct Plate {
    /// Which of `Plate::PLACES`.
    place: usize,
    /// Where it is on the screen, and each button.
    whole: Area,
    buttons: Vec<(Area, Press)>,
    quick: Quick,
    snap: bool,
    /// The game, and whether it is arranged on its own.
    own: Option<(String, bool)>,
    /// The scenes that show; `None`: those with the one that is live.
    page: Option<usize>,
    /// What a button brought, and until when it is there.
    said: Option<(String, Instant)>,
    /// It looks different now.
    stale: bool,
}

impl Plate {
    /// From the left of the screen (0) to the right (1), and from the top to
    /// the bottom: best in the middle, where one looks first.
    const PLACES: [(f32, f32); 9] = [
        (0.5, 0.0),
        (0.5, 1.0),
        (0.5, 0.5),
        (1.0, 0.0),
        (1.0, 1.0),
        (1.0, 0.5),
        (0.0, 0.0),
        (0.0, 1.0),
        (0.0, 0.5),
    ];

    pub(super) fn new(quick: Quick, snap: bool) -> Self {
        Self {
            place: 0,
            whole: Area::default(),
            buttons: Vec::new(),
            quick,
            snap,
            own: None,
            page: None,
            said: None,
            stale: true,
        }
    }

    pub(super) fn set_quick(&mut self, quick: Quick) {
        if self.quick != quick {
            self.quick = quick;
            self.stale = true;
        }
    }

    pub(super) fn set_snap(&mut self, snap: bool) {
        self.snap = snap;
        self.stale = true;
    }

    pub(super) fn set_own(&mut self, own: Option<(String, bool)>) {
        self.own = own;
        self.stale = true;
    }

    pub(super) fn set_page(&mut self, page: usize) {
        self.page = Some(page);
        self.stale = true;
    }

    /// Shows a notice of the main window; an empty one takes it away.
    pub(super) fn say(&mut self, text: String, now: Instant) {
        self.said = (!text.is_empty()).then_some((text, now + SAID));
        self.stale = true;
    }

    /// Whether it has to be drawn anew.
    pub(super) fn is_stale(&mut self, now: Instant) -> bool {
        if self.said.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.said = None;
            self.stale = true;
        }
        self.stale
    }

    pub(super) fn pressed(&self, point: (i32, i32)) -> Option<Press> {
        (self.buttons.iter())
            .find(|(area, _)| area.holds(point, 0))
            .map(|(_, press)| *press)
    }

    /// The parts are above the plate: it goes where none of them covers it,
    /// or as little as possible, and stays where it is if that is no better.
    /// Returns whether it has to go to another place.
    pub(super) fn step_aside(&mut self, desk: &Desk) -> bool {
        let screen = desk.screen();
        let size = (self.whole.w as f32, self.whole.h as f32);
        let covered = |place: usize| {
            let all = (screen.width, screen.height);
            let (x, y) = desk_at(Self::PLACES[place], all, screen.scale, size);
            desk.covers(Area {
                x: x as i32,
                y: y as i32,
                ..self.whole
            })
        };
        let place = (std::iter::once(self.place).chain(0..Self::PLACES.len()))
            .min_by_key(|&place| covered(place))
            .unwrap_or(self.place);
        let other = place != self.place;
        self.place = place;
        self.stale |= other;
        other
    }

    /// The whole darkened screen with the plate on it.
    pub(super) fn draw(
        &mut self,
        screen: &GameScreen,
        colors: Colors,
        painter: &mut Painter,
    ) -> Frame {
        let px = DESK_TEXT * screen.scale;
        let limit = (WIDEST * px).min(screen.width as f32 - 6.0 * px);
        let widths: Vec<f32> = (self.quick.scenes.iter())
            .map(|(_, name)| painter.button_width(name, px))
            .collect();
        let arrows = painter.button_width(BACK, px) + painter.button_width(ON, px);
        let pages = pages(&widths, DESK_GAP * px, arrows, limit);
        let rows = self.rows(&pages);
        let hint = match (&self.said, &self.own) {
            (Some((text, _)), _) => text.clone(),
            (None, Some((game, true))) => tr!("Drag the boxes where you want them in {0}", game),
            _ => {
                tr!("Drag the boxes where you want them, and their edges to change the size").into()
            }
        };
        let presses: Vec<Press> = rows.iter().flatten().map(|(press, ..)| *press).collect();
        let mut lines: Vec<DeskLine> = (rows.into_iter())
            .map(|row| {
                let row = row.into_iter().map(|(_, text, look)| (text, look));
                DeskLine::Buttons(row.collect())
            })
            .collect();
        // Right above how it ends.
        lines.insert(lines.len() - 1, DeskLine::Text(hint));
        let place = Self::PLACES[self.place];
        let size = (screen.width, screen.height);
        let (picture, whole, areas) = painter.draw_desk(size, screen.scale, &lines, place, colors);
        self.whole = Area::of(whole);
        self.buttons = areas.into_iter().map(Area::of).zip(presses).collect();
        self.stale = false;
        picture
    }

    /// The rows of buttons from top to bottom; the last one is always there.
    fn rows(&self, pages: &[Range<usize>]) -> Vec<Vec<(Press, String, Look)>> {
        let mut rows = Vec::new();
        let mut quick = Vec::new();
        if let Some(muted) = self.quick.mic {
            quick.push(if muted {
                (Press::Mic, tr!("Mic: muted").into(), Look::Bad)
            } else {
                (Press::Mic, tr!("Mic: on").into(), Look::Plain)
            });
        }
        if let Some((marker, clip)) = self.quick.twitch {
            // One that isn't possible says why when it is clicked.
            let look = |ready| if ready { Look::Plain } else { Look::Dim };
            quick.push((Press::Marker, tr!("Set marker").into(), look(marker)));
            quick.push((Press::Clip, tr!("Create clip").into(), look(clip)));
        }
        rows.push(quick);
        rows.push(self.scenes(pages));
        rows.push(match &self.own {
            Some((_, true)) => vec![(Press::Own, tr!("Own arrangement: on").into(), Look::Main)],
            Some((_, false)) => vec![(Press::Own, tr!("Own arrangement: off").into(), Look::Plain)],
            None => Vec::new(),
        });
        rows.retain(|row| !row.is_empty());
        let snapping = if self.snap {
            (Press::Snap, tr!("Snapping: on").into(), Look::Main)
        } else {
            (Press::Snap, tr!("Snapping: off").into(), Look::Plain)
        };
        rows.push(vec![
            (Press::Done, tr!("Done (Esc)").into(), Look::Main),
            (Press::Reset, tr!("Put Everything Back").into(), Look::Plain),
            snapping,
        ]);
        rows
    }

    fn scenes(&self, pages: &[Range<usize>]) -> Vec<(Press, String, Look)> {
        let all = &self.quick.scenes;
        // With only one there is nothing to choose.
        if all.len() < 2 || pages.is_empty() {
            return Vec::new();
        }
        let live = (all.iter()).position(|(id, _)| Some(*id) == self.quick.scene);
        let at = self.page.or_else(|| {
            let live = live?;
            pages.iter().position(|page| page.contains(&live))
        });
        let at = at.unwrap_or(0).min(pages.len() - 1);
        let shown = pages[at].clone().filter_map(|i| all.get(i).zip(Some(i)));
        let mut row: Vec<_> = shown
            .map(|((id, name), i)| {
                let look = if Some(i) == live {
                    Look::Main
                } else {
                    Look::Plain
                };
                (Press::Scene(*id), name.clone(), look)
            })
            .collect();
        if pages.len() > 1 {
            let (back, on) = ((at + pages.len() - 1) % pages.len(), (at + 1) % pages.len());
            row.insert(0, (Press::Page(back), BACK.into(), Look::Plain));
            row.push((Press::Page(on), ON.into(), Look::Plain));
        }
        row
    }
}

/// The buttons for other scenes.
const BACK: &str = "‹";
const ON: &str = "›";

/// Which scenes show together in a row of at most `limit`: all, or as many
/// as fit between two arrows.
fn pages(widths: &[f32], gap: f32, arrows: f32, limit: f32) -> Vec<Range<usize>> {
    let row =
        |widths: &[f32]| widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    if widths.is_empty() {
        return Vec::new();
    }
    if row(widths) <= limit {
        return std::iter::once(0..widths.len()).collect();
    }
    let limit = limit - arrows - 2.0 * gap;
    let (mut pages, mut first) = (Vec::new(), 0);
    for end in 1..=widths.len() {
        let full = end == widths.len() || row(&widths[first..=end]) > limit;
        if full {
            pages.push(first..end);
            first = end;
        }
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: GameScreen = GameScreen {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scale: 1.0,
    };
    const COLORS: Colors = ([20; 3], [120, 80, 220], [255; 3]);

    fn quick(scenes: usize) -> Quick {
        Quick {
            mic: Some(false),
            twitch: Some((true, false)),
            scenes: (0..scenes)
                .map(|i| (i as SceneId + 10, format!("Scene number {i}")))
                .collect(),
            scene: Some(10),
        }
    }

    fn presses(plate: &Plate) -> Vec<Press> {
        plate.buttons.iter().map(|(_, press)| *press).collect()
    }

    #[test]
    fn scenes_in_pages() {
        assert!(pages(&[], 5.0, 20.0, 100.0).is_empty());
        let all = pages(&[30.0, 30.0, 30.0], 5.0, 20.0, 100.0);
        assert_eq!((all.len(), all[0].clone()), (1, 0..3));
        // Four don't fit, and the arrows take room too.
        assert_eq!(pages(&[30.0; 5], 5.0, 20.0, 100.0), [0..2, 2..4, 4..5]);
        // One that is too wide has a page of its own.
        assert_eq!(
            pages(&[20.0, 300.0, 20.0], 5.0, 20.0, 100.0),
            [0..1, 1..2, 2..3]
        );
    }

    #[test]
    fn buttons_are_where_they_are_drawn() {
        let mut painter = Painter::default();
        let mut plate = Plate::new(quick(2), true);
        plate.draw(&SCREEN, COLORS, &mut painter);
        let expected = [
            Press::Mic,
            Press::Marker,
            Press::Clip,
            Press::Scene(10),
            Press::Scene(11),
            Press::Done,
            Press::Reset,
            Press::Snap,
        ];
        assert_eq!(presses(&plate), expected);
        for (i, (area, press)) in plate.buttons.iter().enumerate() {
            let middle = (area.x + area.w / 2, area.y + area.h / 2);
            assert_eq!(plate.pressed(middle), Some(*press));
            assert!(plate.whole.holds(middle, 0));
            assert!(
                plate.buttons[..i]
                    .iter()
                    .all(|(other, _)| !other.meets(*area))
            );
        }
        assert_eq!(plate.pressed((5, 5)), None);
        // With a game it says whether that is arranged on its own.
        plate.set_own(Some(("Ember Keep".into(), false)));
        plate.draw(&SCREEN, COLORS, &mut painter);
        assert_eq!(presses(&plate)[5], Press::Own);
        let off = plate.buttons[5].0;
        plate.set_own(Some(("Ember Keep".into(), true)));
        plate.draw(&SCREEN, COLORS, &mut painter);
        assert_ne!(plate.buttons[5].0, off);
        // Without a mic, a login and a second scene only the end is left.
        let mut plate = Plate::new(
            Quick {
                scenes: quick(1).scenes,
                ..Quick::default()
            },
            true,
        );
        plate.draw(&SCREEN, COLORS, &mut painter);
        assert_eq!(presses(&plate), [Press::Done, Press::Reset, Press::Snap]);
    }

    #[test]
    fn many_scenes() {
        let mut painter = Painter::default();
        let mut plate = Plate::new(
            Quick {
                scene: Some(28),
                ..quick(20)
            },
            true,
        );
        plate.draw(&SCREEN, COLORS, &mut painter);
        // At first the page with the one that is live.
        assert!(presses(&plate).contains(&Press::Scene(28)));
        assert!(!presses(&plate).contains(&Press::Scene(10)));
        assert!(plate.whole.w <= 1920 && plate.whole.x >= 0);
        // Every scene is there when one goes on.
        let mut seen = Vec::new();
        for _ in 0..20 {
            let all = presses(&plate);
            seen.extend(all.iter().filter_map(|p| match p {
                Press::Scene(id) => Some(*id),
                _ => None,
            }));
            let on = all.iter().rev().find_map(|p| match p {
                Press::Page(page) => Some(*page),
                _ => None,
            });
            plate.set_page(on.unwrap());
            plate.draw(&SCREEN, COLORS, &mut painter);
        }
        assert!((10..30).all(|id| seen.contains(&id)), "{seen:?}");
        // Scenes went meanwhile: the last page there is.
        plate.set_page(9);
        plate.set_quick(quick(3));
        plate.draw(&SCREEN, COLORS, &mut painter);
        assert!(presses(&plate).contains(&Press::Scene(12)));
    }

    #[test]
    fn stays_free() {
        let settings = onyxcast_core::GameOverlaySettings {
            trouble: false,
            ..Default::default()
        };
        let mut desk = Desk::new(&settings, SCREEN);
        let mut plate = Plate::new(quick(2), true);
        plate.draw(&SCREEN, COLORS, &mut Painter::default());
        assert!(!plate.step_aside(&desk));
        let put = |desk: &mut Desk, at: usize, x, y| {
            desk.areas[at] = Area {
                x,
                y,
                w: 300,
                h: 200,
            };
        };
        put(&mut desk, 0, 800, 12);
        assert!(plate.step_aside(&desk));
        assert_eq!(plate.place, 1, "down at the bottom");
        put(&mut desk, 1, 800, 868);
        assert!(plate.step_aside(&desk));
        assert_eq!(plate.place, 2);
        // In the middle there is none left: on the right.
        put(&mut desk, 2, 800, 440);
        assert!(plate.step_aside(&desk));
        assert_eq!(plate.place, 3);
        // Away from there it has no reason to go.
        desk.areas[0].x = 12;
        assert!(!plate.step_aside(&desk));
    }

    #[test]
    fn covered_as_little_as_possible() {
        let settings = onyxcast_core::GameOverlaySettings {
            events: false,
            viewers: false,
            mic: false,
            trouble: false,
            ..Default::default()
        };
        let mut desk = Desk::new(&settings, SCREEN);
        // The chat fills the screen but for a strip at the bottom.
        desk.areas[0] = Area {
            x: 0,
            y: 0,
            w: 1920,
            h: 980,
        };
        let mut plate = Plate::new(quick(2), true);
        plate.draw(&SCREEN, COLORS, &mut Painter::default());
        assert!(plate.step_aside(&desk));
        assert_eq!(plate.place, 1);
        // Everywhere the same: it doesn't jump about.
        desk.areas[0].h = 1080;
        assert!(!plate.step_aside(&desk));
    }

    #[test]
    fn says_what_a_button_brought() {
        let now = Instant::now();
        let mut plate = Plate::new(quick(2), true);
        plate.draw(&SCREEN, COLORS, &mut Painter::default());
        assert!(!plate.is_stale(now));
        plate.set_quick(quick(2));
        assert!(!plate.is_stale(now), "the same as before");
        plate.say("Stream marker set at 0:10".into(), now);
        assert!(plate.is_stale(now));
        plate.draw(&SCREEN, COLORS, &mut Painter::default());
        assert!(!plate.is_stale(now));
        assert!(plate.is_stale(now + SAID), "it goes");
        assert!(plate.said.is_none());
    }
}
