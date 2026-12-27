//! One alert in one picture (`docs/concept.md` §5.7): its libobs sources,
//! where they go and how they come and go.
//!
//! The sources are made for each alert and freed after it. They start
//! outside the picture; a [`Stage`] places them once libobs knows how big
//! the texts are, and moves them on its graphics thread, in step with the
//! frames.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use onyxcast_obs::align;
use onyxcast_obs::{Actor, BoundsKind, Context, Data, Scene, SceneItem, Source, Stage, Transform};

use crate::overlay::{TextStyle, is_tall, scaled, text_basis};
use crate::{ALERT_FONT, AlertAnimation, AlertColor, AlertRun, AlertView, OverlayPosition};

/// How long an alert takes to come and to go, in seconds. Going has to end
/// before the UI shows the next one.
const COMES: f32 = 0.4;
const GOES: f32 = 0.3;
/// How long one may take to go before it is taken away anyway: libobs draws
/// no frames while its video is being set up again.
const GOES_AT_MOST: Duration = Duration::from_millis(600);
/// Frames until libobs knows the size of new texts (see [`Stage::new`]).
const SETTLES: u32 = 2;

/// A source and its item in the overlay's scene, gone when dropped.
struct Part {
    source: Source,
    item: SceneItem,
}

impl Drop for Part {
    fn drop(&mut self) {
        self.item.remove();
    }
}

/// What the engine tells the graphics thread, and hears from it.
#[derive(Default)]
struct Signals {
    leave: AtomicBool,
    gone: AtomicBool,
}

pub(crate) struct Card {
    /// Moves the parts; `None` when nothing is to be seen.
    stage: Option<Stage>,
    signals: Arc<Signals>,
    view: AlertView,
    /// Goes before its parts do.
    picture: Option<Part>,
    texts: Vec<Part>,
    message: Option<Part>,
    /// Only there to be heard.
    _sound: Option<Part>,
    _speech: Option<Part>,
    /// Since when it is going.
    leaving: Option<Instant>,
}

/// Where the parts of an alert go.
#[derive(Clone, Copy)]
pub(crate) struct Screen<'a> {
    pub ctx: &'a Context,
    pub scene: &'a Scene,
    pub canvas: (u32, u32),
}

impl Screen<'_> {
    /// Makes a source of an alert, still out of sight.
    fn part(
        self,
        id: &str,
        name: &str,
        settings: &Data,
        prepare: &dyn Fn(&Source),
    ) -> Option<Part> {
        let source = (self.ctx.create_private_source(id, name, settings))
            .map_err(|e| log::warn!("alert: no {name}: {e}"))
            .ok()?;
        prepare(&source);
        let item = (self.scene.add_out_of_sight(&source))
            .map_err(|e| log::warn!("alert: cannot add {name}: {e}"))
            .ok()?;
        Some(Part { source, item })
    }
}

impl Card {
    /// Shows an alert. Not `seen`, it is only heard; `settled`, it is just
    /// there, as in a picture made while it already shows elsewhere.
    pub(crate) fn new(screen: Screen, view: &AlertView, seen: bool, settled: bool) -> Self {
        let part = |id: &str, name: &str, settings: Data, prepare: &dyn Fn(&Source)| {
            screen.part(id, name, &settings, prepare)
        };
        let look = &view.look;
        let sounds = |source: &Source| {
            source.set_volume(look.volume.clamp(0.0, 1.0));
            source.set_monitoring(view.monitor);
        };

        let path = look.image.as_deref();
        let picture = match path {
            Some(path) if crate::is_video(path) => {
                let heard = look.video_sound;
                (seen || heard).then(|| {
                    part(
                        "ffmpeg_source",
                        "alert video",
                        video(path, look.video_repeat),
                        &|s| {
                            if heard {
                                sounds(s);
                            } else {
                                s.set_muted(true);
                            }
                        },
                    )
                })
            }
            Some(path) if seen => Some(part(
                "image_source",
                "alert image",
                Data::new().set_string("file", &path.to_string_lossy()),
                &|_| (),
            )),
            _ => None,
        };
        let mut texts = Vec::new();
        let mut message = None;
        if seen {
            let styles = Styles::new(view, screen.canvas);
            for run in runs(view) {
                texts.extend(part(
                    "text_gdiplus_v3",
                    "alert title",
                    styles.title(view, &run),
                    &|_| (),
                ));
            }
            if !view.message.is_empty() {
                message = part(
                    "text_gdiplus_v3",
                    "alert message",
                    styles.message(view),
                    &|_| (),
                );
            }
        }
        let sound = view
            .sound
            .as_deref()
            .and_then(|path| part("ffmpeg_source", "alert sound", media(path), &sounds));
        let mut card = Self {
            stage: None,
            signals: Arc::default(),
            view: view.clone(),
            picture: picture.flatten(),
            texts,
            message,
            _sound: sound,
            _speech: None,
            leaving: None,
        };
        if seen {
            card.enter(screen, settled);
        }
        card
    }

    /// Plays a file besides everything else, until the alert goes.
    pub(crate) fn speak(&mut self, screen: Screen, file: &Path, volume: f32) {
        let monitor = self.view.monitor;
        self._speech = screen.part("ffmpeg_source", "alert speech", &media(file), &|source| {
            source.set_volume(volume.clamp(0.0, 1.0));
            source.set_monitoring(monitor);
        });
    }

    fn enter(&mut self, screen: Screen, settled: bool) {
        let animation = self.view.look.animation;
        let fades = matches!(animation, AlertAnimation::Fade | AlertAnimation::Pop);
        let actor = |part: &Part| Actor::new(screen.ctx, &part.item, fades);
        let mut parts = Vec::new();
        let mut actors = Vec::new();
        // In the order `Plan::new` places them.
        let all = (self.picture.iter().map(|p| (p, Kind::Picture)))
            .chain(self.texts.iter().map(|p| (p, Kind::Title)))
            .chain(self.message.iter().map(|p| (p, Kind::Message)));
        for (part, kind) in all {
            if let Some(actor) = actor(part) {
                actors.push(actor);
                parts.push(kind);
            }
        }
        if actors.is_empty() {
            return;
        }
        self.signals = Arc::default();
        let signals = self.signals.clone();
        let mut show = Show {
            plan: PlanFor {
                canvas: screen.canvas,
                position: self.view.look.position,
                styles: Styles::new(&self.view, screen.canvas),
                kinds: parts,
            },
            animation,
            waited: 0,
            presence: if settled { 1.0 } else { 0.0 },
            placed: None,
        };
        self.stage = Some(Stage::new(screen.ctx, actors, move |actors, seconds| {
            show.tick(&signals, actors, seconds);
        }));
    }

    /// The canvas has another size: everything goes to its new place, but
    /// nothing starts again.
    pub(crate) fn set_canvas(&mut self, screen: Screen) {
        if self.stage.take().is_none() {
            return;
        }
        let styles = Styles::new(&self.view, screen.canvas);
        for (part, run) in self.texts.iter().zip(runs(&self.view)) {
            part.source.update(&styles.title(&self.view, &run));
        }
        if let Some(part) = &self.message {
            part.source.update(&styles.message(&self.view));
        }
        self.enter(screen, true);
    }

    /// Lets the alert go; [`Card::is_gone`] says when it did.
    pub(crate) fn leave(&mut self) {
        if self.leaving.is_none() {
            self.leaving = Some(Instant::now());
            self.signals.leave.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn is_leaving(&self) -> bool {
        self.leaving.is_some()
    }

    pub(crate) fn is_gone(&self) -> bool {
        self.leaving.is_some_and(|since| {
            self.stage.is_none()
                || self.view.look.animation == AlertAnimation::None
                || self.signals.gone.load(Ordering::Relaxed)
                || since.elapsed() > GOES_AT_MOST
        })
    }

    /// Takes away what there is to see; what is heard goes on.
    pub(crate) fn hide(&mut self) {
        self.stage = None;
        self.texts.clear();
        self.message = None;
        let heard = self.view.look.video_sound
            && (self.view.look.image.as_deref()).is_some_and(crate::is_video);
        if heard && let Some(picture) = &self.picture {
            picture.item.move_out_of_sight();
        } else {
            self.picture = None;
        }
    }
}

/// The title's pieces that need a source each: one, unless the name has a
/// colour of its own.
fn runs(view: &AlertView) -> Vec<AlertRun> {
    if view.look.name_color.is_none() {
        let text: String = view.title.iter().map(|run| run.text.as_str()).collect();
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![text.as_str().into()]
        };
    }
    let mut runs = view.title.clone();
    // A line of Hebrew or Arabic starts on the right.
    let own = runs.iter().filter(|run| !run.is_name);
    if own.flat_map(|run| run.text.chars()).find_map(is_leftwards) == Some(true) {
        runs.reverse();
    }
    runs
}

/// Whether a letter is of a script written from right to left; `None` for
/// what goes along with the text around it.
fn is_leftwards(c: char) -> Option<bool> {
    let leftwards = matches!(
        c,
        '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}'
    );
    c.is_alphabetic().then_some(leftwards)
}

fn media(path: &Path) -> Data {
    Data::new()
        .set_bool("is_local_file", true)
        .set_string("local_file", &path.to_string_lossy())
        .set_bool("restart_on_activate", true)
        .set_bool("close_when_inactive", true)
        .set_bool("looping", false)
}

/// A video shorter than the alert ends with its last picture.
fn video(path: &Path, repeat: bool) -> Data {
    (media(path).set_bool("looping", repeat)).set_bool("clear_on_media_end", false)
}

/// How big the texts are on a canvas.
#[derive(Clone, Copy)]
struct Styles {
    title: TextStyle,
    message: TextStyle,
    /// How wide the message's lines get.
    message_width: f32,
    message_height: u32,
}

impl Styles {
    fn new(view: &AlertView, canvas: (u32, u32)) -> Self {
        let percent = view.look.text_size.clamp(25, 400) as f32 / 100.0;
        let basis = text_basis(canvas);
        let message = scaled(basis, 40.0 * percent);
        // Bigger letters need wider lines and more of them.
        let (share, lines) = if percent > 1.0 { (1.5, 6) } else { (1.0, 4) };
        let width = if is_tall(canvas) { 0.86 } else { 0.6 * share };
        Self {
            title: scaled(basis, 72.0 * percent),
            message,
            message_width: canvas.0 as f32 * width,
            message_height: message.size * lines,
        }
    }

    fn title(&self, view: &AlertView, run: &AlertRun) -> Data {
        let color = match view.look.name_color {
            Some(color) if run.is_name => color,
            _ => view.look.text_color,
        };
        text(&run.text, self.title, &view.look.font, color).set_bool("extents", false)
    }

    fn message(&self, view: &AlertView) -> Data {
        let look = &view.look;
        text(&view.message, self.message, &look.font, look.text_color)
            .set_bool("extents", true)
            .set_bool("extents_wrap", true)
            .set_int("extents_cx", self.message_width as i64)
            .set_int("extents_cy", i64::from(self.message_height))
    }
}

/// Settings for a GDI+ text source. The outline makes it readable on any
/// background.
fn text(content: &str, style: TextStyle, font: &str, color: AlertColor) -> Data {
    let outline = if color.is_dark() {
        AlertColor::WHITE
    } else {
        AlertColor(0, 0, 0)
    };
    crate::overlay::text(content, style, font_or_usual(font))
        .set_int("color", abgr(color))
        .set_int("outline_color", abgr(outline))
}

fn font_or_usual(font: &str) -> &str {
    if font.is_empty() { ALERT_FONT } else { font }
}

/// As libobs' text source wants colours: 0xAABBGGRR.
fn abgr(AlertColor(r, g, b): AlertColor) -> i64 {
    i64::from(u32::from_le_bytes([r, g, b, 255]))
}

/// What a source is in an alert.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Picture,
    Title,
    Message,
}

/// Everything a [`Plan`] is made from but the sources' sizes.
struct PlanFor {
    canvas: (u32, u32),
    position: OverlayPosition,
    styles: Styles,
    kinds: Vec<Kind>,
}

/// An alert at rest.
#[derive(Debug, PartialEq)]
struct Plan {
    /// Where each part goes; those with a bounding box fill it.
    places: Vec<Transform>,
    /// Around everything: left, top, right and bottom.
    area: [f32; 4],
    /// How far a message of many lines may reach below that.
    below: f32,
}

impl PlanFor {
    /// Places parts of these sizes one below the other.
    fn plan(&self, sizes: &[(u32, u32)]) -> Plan {
        let (width, height) = (self.canvas.0 as f32, self.canvas.1 as f32);
        let top = height
            * match self.position {
                OverlayPosition::Top => 0.06,
                OverlayPosition::Center => 0.3,
                OverlayPosition::Bottom => 0.55,
            };
        let middle = width / 2.0;
        let (mut y, mut half) = (top, 0.0_f32);
        let mut places = Vec::new();

        let of = |kind| {
            (self.kinds.iter().zip(sizes))
                .filter(move |(k, _)| **k == kind)
                .map(|(_, &(w, h))| (w as f32, h as f32))
        };
        for _ in of(Kind::Picture) {
            let size = height * 0.22;
            places.push(Transform {
                x: middle,
                y,
                scale_x: 1.0,
                scale_y: 1.0,
                alignment: align::TOP,
                bounds: BoundsKind::ScaleInner,
                bounds_width: size * 1.6,
                bounds_height: size,
                ..Transform::default()
            });
            half = half.max(size * 0.8);
            y += size + height * 0.02;
        }

        let texts: Vec<(f32, f32)> = of(Kind::Title).collect();
        if !texts.is_empty() {
            // libobs adds the outline's thickness to a text's width.
            let outline = self.styles.title.outline() as f32;
            let seams = outline * (texts.len() - 1) as f32;
            let own = texts.iter().map(|(w, _)| w).sum::<f32>() - seams;
            // A long line (a long name) in a narrow picture gets smaller.
            let scale = (width * 0.92 / own.max(1.0)).min(1.0);
            let tallest = texts.iter().fold(0.0_f32, |t, (_, h)| t.max(*h));
            let single = texts.len() == 1;
            let mut x = middle - own * scale / 2.0;
            for (w, _) in texts {
                places.push(Transform {
                    // One text is centred by libobs.
                    x: if single { middle } else { x },
                    y,
                    scale_x: scale,
                    scale_y: scale,
                    alignment: if single {
                        align::TOP
                    } else {
                        align::TOP | align::LEFT
                    },
                    ..Transform::default()
                });
                x += (w - outline) * scale;
            }
            half = half.max(own * scale / 2.0);
            y += tallest * scale + height * 0.01;
        }

        let mut below = 0.0;
        for _ in of(Kind::Message) {
            places.push(Transform {
                x: middle,
                y,
                scale_x: 1.0,
                scale_y: 1.0,
                alignment: align::TOP,
                ..Transform::default()
            });
            half = half.max(self.styles.message_width / 2.0);
            // Its box is higher than most messages.
            let two_lines = self.styles.message.size as f32 * 2.7;
            y += two_lines;
            below = self.styles.message_height as f32 - two_lines;
        }

        // Big letters low in the picture: up until everything is in it.
        let up = (y - height).clamp(0.0, top);
        for place in &mut places {
            place.y -= up;
        }
        Plan {
            places,
            area: [middle - half, top - up, middle + half, y - up],
            below,
        }
    }
}

/// How an alert differs from the one at rest.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    dx: f32,
    dy: f32,
    /// Around the middle of the alert.
    scale: f32,
    opacity: f32,
}

impl Pose {
    const REST: Self = Self {
        dx: 0.0,
        dy: 0.0,
        scale: 1.0,
        opacity: 1.0,
    };

    /// The pose at `presence`, which goes evenly from 0 to 1 while the
    /// alert comes and back while it goes.
    fn at(
        animation: AlertAnimation,
        position: OverlayPosition,
        presence: f32,
        plan: &Plan,
        canvas: (u32, u32),
    ) -> Self {
        if presence >= 1.0 || animation == AlertAnimation::None {
            return Self::REST;
        }
        let rest = presence.max(0.0) - 1.0;
        match animation {
            AlertAnimation::None => Self::REST,
            AlertAnimation::Fade => Self {
                opacity: presence.max(0.0),
                ..Self::REST
            },
            AlertAnimation::Slide => {
                // Quick at the edge, slow at its place.
                let away = -rest * rest * rest;
                let [_, top, right, bottom] = plan.area;
                let (dx, dy) = match position {
                    OverlayPosition::Top => (0.0, -bottom - plan.below),
                    OverlayPosition::Center => (-right, 0.0),
                    OverlayPosition::Bottom => (0.0, canvas.1 as f32 - top),
                };
                Self {
                    dx: dx * away,
                    dy: dy * away,
                    ..Self::REST
                }
            }
            AlertAnimation::Pop => Self {
                // The usual "back" curve: a tenth too big on the way.
                scale: (1.0 + 2.70158 * rest.powi(3) + 1.70158 * rest.powi(2)).max(0.01),
                opacity: (presence * 2.5).clamp(0.0, 1.0),
                ..Self::REST
            },
        }
    }

    fn apply(&self, place: &Transform, area: &[f32; 4]) -> Transform {
        if *self == Self::REST {
            return *place;
        }
        let middle = ((area[0] + area[2]) / 2.0, (area[1] + area[3]) / 2.0);
        Transform {
            x: middle.0 + (place.x - middle.0) * self.scale + self.dx,
            y: middle.1 + (place.y - middle.1) * self.scale + self.dy,
            scale_x: place.scale_x * self.scale,
            scale_y: place.scale_y * self.scale,
            bounds_width: place.bounds_width * self.scale,
            bounds_height: place.bounds_height * self.scale,
            ..*place
        }
    }
}

/// What the graphics thread knows of an alert.
struct Show {
    plan: PlanFor,
    animation: AlertAnimation,
    /// Frames since the sources changed.
    waited: u32,
    presence: f32,
    /// How it was drawn last.
    placed: Option<(Plan, Pose)>,
}

impl Show {
    /// Before each frame. Does next to nothing once the alert rests.
    fn tick(&mut self, signals: &Signals, actors: &[Actor], seconds: f32) {
        let leaving = signals.leave.load(Ordering::Relaxed);
        let Some((plan, last)) = &mut self.placed else {
            self.waited += 1;
            if self.waited >= SETTLES {
                let sizes: Vec<_> = actors.iter().map(Actor::size).collect();
                let plan = self.plan.plan(&sizes);
                let pose = self.pose(&plan);
                draw(actors, &plan, &pose);
                self.placed = Some((plan, pose));
            } else if leaving {
                signals.gone.store(true, Ordering::Relaxed);
            }
            return;
        };
        self.presence = if leaving {
            (self.presence - seconds / GOES).max(0.0)
        } else {
            (self.presence + seconds / COMES).min(1.0)
        };
        let pose = Pose::at(
            self.animation,
            self.plan.position,
            self.presence,
            plan,
            self.plan.canvas,
        );
        if pose != *last {
            draw(actors, plan, &pose);
            *last = pose;
        }
        if leaving && self.presence <= 0.0 {
            signals.gone.store(true, Ordering::Relaxed);
        }
    }

    fn pose(&self, plan: &Plan) -> Pose {
        let (position, canvas) = (self.plan.position, self.plan.canvas);
        Pose::at(self.animation, position, self.presence, plan, canvas)
    }
}

fn draw(actors: &[Actor], plan: &Plan, pose: &Pose) {
    for (actor, place) in actors.iter().zip(&plan.places) {
        actor.set_opacity(pose.opacity);
        actor.place(&pose.apply(place, &plan.area));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AlertLook;

    fn plan_for(kinds: &[Kind], position: OverlayPosition, text_size: u32) -> PlanFor {
        let view = AlertView {
            look: AlertLook {
                text_size,
                ..AlertLook::default()
            },
            ..AlertView::default()
        };
        PlanFor {
            canvas: (1920, 1080),
            position,
            styles: Styles::new(&view, (1920, 1080)),
            kinds: kinds.to_vec(),
        }
    }

    const ALL: [Kind; 3] = [Kind::Picture, Kind::Title, Kind::Message];

    /// Where everything was before there was more than one look.
    #[test]
    fn the_usual_places() {
        let plan = plan_for(&ALL, OverlayPosition::Bottom, 100).plan(&[
            (300, 200),
            (800, 100),
            (1152, 160),
        ]);
        let near = |a: f32, b: f32| assert!((a - b).abs() < 0.01, "{a} {b}");
        let [picture, title, message] = &plan.places[..] else {
            panic!("{plan:?}")
        };
        near(picture.y, 594.0);
        near(picture.bounds_width, 380.16);
        near(title.y, 594.0 + 237.6 + 21.6);
        near(message.y, title.y + 100.0 + 10.8);
        for place in &plan.places {
            assert_eq!((place.x, place.alignment), (960.0, align::TOP));
        }
        assert_eq!(title.scale_x, 1.0);
    }

    #[test]
    fn long_titles_get_smaller() {
        let kinds = [Kind::Title; 3];
        let look = plan_for(&kinds, OverlayPosition::Center, 100);
        let outline = look.styles.title.outline() as f32;
        // Side by side, the outlines one over the other.
        let plan = look.plan(&[(200, 96), (300, 96), (101, 90)]);
        let xs: Vec<f32> = plan.places.iter().map(|p| p.x).collect();
        assert_eq!(xs[1] - xs[0], 200.0 - outline);
        assert_eq!(xs[2] - xs[1], 300.0 - outline);
        assert_eq!(xs[0] + xs[2] + 101.0, 1920.0);
        // Together no wider than the picture has room for.
        let plan = look.plan(&[(2000, 96), (1500, 96), (500, 96)]);
        let [left, _, right, _] = plan.area;
        assert!((right - left - 1920.0 * 0.92).abs() < 0.1, "{plan:?}");
        assert!((left - plan.places[0].x).abs() < 0.1);
        // Nothing has a size yet.
        look.plan(&[(0, 0); 3]);
    }

    #[test]
    fn big_texts_stay_in_the_picture() {
        for position in [
            OverlayPosition::Top,
            OverlayPosition::Center,
            OverlayPosition::Bottom,
        ] {
            let plan = plan_for(&ALL, position, 200).plan(&[(1, 1), (900, 200), (1728, 480)]);
            assert!(plan.area[3] <= 1080.0 && plan.area[1] >= 0.0, "{plan:?}");
            assert_eq!(plan.places[0].y, plan.area[1]);
        }
    }

    #[test]
    fn alerts_come_and_go() {
        let canvas = (1920, 1080);
        for position in [
            OverlayPosition::Top,
            OverlayPosition::Center,
            OverlayPosition::Bottom,
        ] {
            let plan = plan_for(&ALL, position, 100).plan(&[(3, 2), (900, 100), (1152, 160)]);
            let pose = |animation, presence| Pose::at(animation, position, presence, &plan, canvas);
            for animation in AlertAnimation::ALL {
                assert_eq!(pose(animation, 1.0), Pose::REST);
            }
            assert_eq!(pose(AlertAnimation::None, 0.0), Pose::REST);
            assert_eq!(pose(AlertAnimation::Fade, 0.25).opacity, 0.25);
            assert_eq!(pose(AlertAnimation::Fade, 0.0).opacity, 0.0);
            // Off the picture at first, and at an edge that is near.
            let slide = pose(AlertAnimation::Slide, 0.0);
            let [left, top, right, bottom] = plan.area;
            let outside = right + slide.dx <= 0.5
                || bottom + slide.dy <= 0.5
                || top + slide.dy >= 1079.5
                || left + slide.dx >= 1919.5;
            assert!(outside, "{position:?} {slide:?}");
            assert!(pose(AlertAnimation::Slide, 0.5).dx.abs() <= slide.dx.abs() / 4.0);
            // Pop grows past its size and never turns over.
            let scales: Vec<f32> = (0..=20)
                .map(|i| pose(AlertAnimation::Pop, i as f32 / 20.0).scale)
                .collect();
            assert!(scales[0] < 0.02 && scales.iter().all(|s| *s > 0.0 && *s < 1.11));
            assert!(scales.iter().any(|s| *s > 1.05));
        }
    }

    #[test]
    fn poses_keep_the_middle() {
        let plan = plan_for(&ALL, OverlayPosition::Center, 100).plan(&[(3, 2), (900, 100), (9, 9)]);
        let half = Pose {
            scale: 0.5,
            ..Pose::REST
        };
        let place = half.apply(&plan.places[0], &plan.area);
        assert_eq!((place.x, place.bounds_height), (960.0, 1080.0 * 0.11));
        assert!(place.y > plan.places[0].y);
        assert_eq!(
            Pose::REST.apply(&plan.places[1], &plan.area),
            plan.places[1]
        );
    }

    #[test]
    fn names_get_a_source_of_their_own_only_in_color() {
        let name = AlertRun {
            text: "Ada".into(),
            is_name: true,
        };
        let mut view = AlertView {
            title: vec![name.clone(), " followed!".into()],
            ..AlertView::default()
        };
        assert_eq!(runs(&view), ["Ada followed!".into()]);
        view.look.name_color = Some(AlertColor(255, 0, 0));
        assert_eq!(runs(&view), view.title);
        // Written from the right.
        view.title[1] = " עוקבת!".into();
        assert_eq!(runs(&view)[1], name);
        view.title.clear();
        view.look.name_color = None;
        assert!(runs(&view).is_empty());
    }

    #[test]
    fn colors_as_libobs_has_them() {
        assert_eq!(abgr(AlertColor(0x7C, 0x5C, 0xFF)), 0xFFFF_5C7C);
        assert_eq!(abgr(AlertColor::WHITE), 0xFFFF_FFFF);
    }
}
