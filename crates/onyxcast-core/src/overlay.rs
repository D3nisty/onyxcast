//! On-stream alerts and the goal bar (`docs/concept.md` §5.7).
//!
//! A private scene on its own output channel holds a few libobs sources:
//! those of the alert that shows (`alert_card.rs`), two colour rectangles
//! and a label for the goal bar. libobs draws every output channel on top of the
//! current scene, so the overlay shows in every scene, in the preview, the
//! stream and recordings, without touching the user's scenes. No browser
//! engine is involved.
//!
//! The UI decides what to show and when (queue, timing); the overlay only
//! shows what it is told. The vertical picture and the recording's own have
//! another one each, without the sound.

use std::path::{Path, PathBuf};

use onyxcast_obs::{ActiveSource, Canvas, Context, Data, Scene, SceneItem, Source, align};

use crate::alert_card::{Card, Screen};
use crate::{ALERT_FONT, AlertLook, AlertRun, OverlayPosition};

/// The output channel the overlay scene sits on. 0 is the program scene,
/// 1–6 are the global audio sources.
pub(crate) const OVERLAY_CHANNEL: u32 = 10;

/// An alert to show.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AlertView {
    /// The big line, e.g. "Ada followed!", in pieces.
    pub title: Vec<AlertRun>,
    /// A smaller line under it (a tip or resub message), may be empty.
    pub message: String,
    /// What to play with it. The look's `sound` doesn't count here.
    pub sound: Option<PathBuf>,
    /// Play the sound on the streamer's speakers too (audio monitoring),
    /// not only into the stream and recordings.
    pub monitor: bool,
    /// The picture and the font it names have to be there. How long the
    /// alert stays is up to who shows it.
    pub look: AlertLook,
}

/// The goal bar.
#[derive(Debug, Clone, PartialEq)]
pub struct GoalView {
    /// e.g. "Follower goal: 12 / 50".
    pub label: String,
    /// How full the bar is, 0 to 1.
    pub fraction: f32,
    /// `Top` or `Bottom`; `Center` counts as bottom.
    pub position: OverlayPosition,
}

/// One source of the overlay and its item in the overlay scene.
struct Part {
    source: Source,
    item: SceneItem,
}

impl Part {
    fn show(&self, visible: bool) {
        self.item.set_visible(visible);
    }
}

/// The goal's text: white with a black outline reads on any background.
const TEXT_COLOR: i64 = 0xFFFF_FFFF;
const OUTLINE_COLOR: i64 = 0xFF00_0000;
/// 0xAABBGGRR: dark and see-through behind the bar.
const GOAL_BACK: i64 = 0xB000_0000;
/// The accent colour #7C5CFF.
const GOAL_FILL: i64 = 0xFFFF_5C7C;

pub(crate) struct Overlay {
    /// Keeps the one on a second canvas active.
    active: Option<ActiveSource>,
    // Back to front.
    goal_back: Option<Part>,
    goal_fill: Option<Part>,
    goal_label: Option<Part>,
    card: Option<Card>,
    canvas: (u32, u32),
    /// What the card shows, until it goes; `None` also if it is only heard.
    alert: Option<AlertView>,
    goal: Option<GoalView>,
    /// Last, so it is let go last: the parts take themselves out of it, and
    /// libobs destroys a scene nobody holds on a thread of its own.
    scene: Scene,
}

impl Overlay {
    /// Builds the overlay scene and puts it on its output channel. Parts
    /// whose source type is missing are left out (and logged).
    pub(crate) fn new(ctx: &Context, canvas: (u32, u32)) -> Result<Self, String> {
        let scene = ctx
            .create_private_scene("Onyxcast overlay")
            .map_err(|e| e.to_string())?;
        let overlay = Self::build(ctx, scene, canvas);
        ctx.set_output_source(OVERLAY_CHANNEL, Some(&overlay.scene));
        Ok(overlay)
    }

    /// The same for a second canvas of `size`, showing what `main` shows.
    pub(crate) fn on_canvas(
        ctx: &Context,
        canvas: &Canvas,
        size: (u32, u32),
        main: Option<&Overlay>,
    ) -> Result<Self, String> {
        let scene = canvas
            .create_scene("Onyxcast overlay")
            .map_err(|e| e.to_string())?;
        let mut overlay = Self::build(ctx, scene, size);
        // GIFs and videos only move while they are active.
        overlay.active = overlay
            .scene
            .as_source()
            .as_ref()
            .and_then(ActiveSource::new);
        if let Some(main) = main {
            overlay.join_alert(ctx, main.alert.clone().map(AlertView::silent));
            overlay.set_goal(main.goal.clone());
        }
        canvas.set_channel(OVERLAY_CHANNEL, Some(&overlay.scene));
        Ok(overlay)
    }

    fn build(ctx: &Context, scene: Scene, canvas: (u32, u32)) -> Self {
        let part = |id: &str, name: &str, settings: Data| -> Option<Part> {
            let source = ctx
                .create_private_source(id, name, &settings)
                .map_err(|e| log::warn!("overlay: no {name}: {e}"))
                .ok()?;
            let item = scene
                .add(&source)
                .map_err(|e| log::warn!("overlay: cannot add {name}: {e}"))
                .ok()?;
            item.set_visible(false);
            Some(Part { source, item })
        };
        let height = text_basis(canvas);
        Self {
            goal_back: part("color_source_v3", "goal back", rect(GOAL_BACK, 1, 1)),
            goal_fill: part("color_source_v3", "goal fill", rect(GOAL_FILL, 1, 1)),
            goal_label: part(
                "text_gdiplus_v3",
                "goal label",
                text("", goal_text(height), ALERT_FONT),
            ),
            card: None,
            active: None,
            scene,
            canvas,
            alert: None,
            goal: None,
        }
    }

    /// The canvas changed size: everything is laid out again.
    pub(crate) fn set_canvas(&mut self, ctx: &Context, canvas: (u32, u32)) {
        if canvas == self.canvas {
            return;
        }
        self.canvas = canvas;
        self.card.take_if(|card| card.is_leaving());
        if let Some(card) = &mut self.card {
            card.set_canvas(screen(ctx, &self.scene, canvas));
        }
        let goal = self.goal.take();
        self.set_goal(goal);
    }

    /// Shows an alert, replacing the one shown; `None` lets it go. Not
    /// `seen`, it is only heard.
    pub(crate) fn show_alert(&mut self, ctx: &Context, alert: Option<AlertView>, seen: bool) {
        let Some(alert) = alert else {
            self.alert = None;
            if let Some(card) = &mut self.card {
                card.leave();
            }
            self.poll();
            return;
        };
        self.put(ctx, alert, seen, false);
    }

    /// Plays a file along with the alert that shows.
    pub(crate) fn speak(&mut self, ctx: &Context, file: &Path, volume: f32) {
        let screen = screen(ctx, &self.scene, self.canvas);
        if let Some(card) = &mut self.card
            && !card.is_leaving()
        {
            card.speak(screen, file, volume);
        }
    }

    /// Shows what already shows elsewhere, without coming in.
    pub(crate) fn join_alert(&mut self, ctx: &Context, alert: Option<AlertView>) {
        if let Some(alert) = alert {
            self.put(ctx, alert, true, true);
        }
    }

    fn put(&mut self, ctx: &Context, alert: AlertView, seen: bool, settled: bool) {
        // The old one goes first, so its sound can't play on with the new.
        self.card = None;
        let screen = screen(ctx, &self.scene, self.canvas);
        self.card = Some(Card::new(screen, &alert, seen, settled));
        self.alert = seen.then_some(alert);
    }

    /// Whether [`Overlay::poll`] has something to do soon.
    pub(crate) fn waits(&self) -> bool {
        self.card.as_ref().is_some_and(Card::is_leaving)
    }

    /// Frees an alert that has gone.
    pub(crate) fn poll(&mut self) {
        self.card.take_if(|card| card.is_gone());
    }

    /// Whether an alert is to be seen.
    pub(crate) fn shows_alert(&self) -> bool {
        self.alert.is_some()
    }

    /// Takes away what an alert that shows now looks like; its sound goes on.
    pub(crate) fn hide_picture(&mut self) {
        self.alert = None;
        if let Some(card) = &mut self.card {
            card.hide();
        }
    }

    /// Shows or updates the goal bar; `None` hides it.
    pub(crate) fn set_goal(&mut self, goal: Option<GoalView>) {
        self.goal = goal;
        let parts = [&self.goal_back, &self.goal_fill, &self.goal_label];
        let Some(goal) = &self.goal else {
            for part in parts.into_iter().flatten() {
                part.show(false);
            }
            return;
        };
        let (width, height) = (self.canvas.0 as f32, self.canvas.1 as f32);
        let basis = text_basis(self.canvas);
        let share = if is_tall(self.canvas) { 0.94 } else { 0.36 };
        let bar_width = (width * share).round();
        let bar_height = (basis as f32 * 0.03).max(12.0).round();
        let x = (width * 0.03).round();
        let gap = basis as f32 * 0.008;
        let style = goal_text(basis);
        if let Some(part) = &self.goal_label {
            part.source.update(&text(&goal.label, style, ALERT_FONT));
        }
        let label_height =
            (self.goal_label.as_ref()).map_or(0.0, |p| text_height(&p.source, style.size));
        let (bar_y, label_y, label_align) = match goal.position {
            OverlayPosition::Top => {
                let label_y = height * 0.03;
                (
                    label_y + label_height + gap,
                    label_y,
                    align::TOP | align::LEFT,
                )
            }
            _ => {
                let bar_y = height * 0.96 - bar_height;
                (bar_y, bar_y - gap, align::BOTTOM | align::LEFT)
            }
        };
        if let Some(part) = &self.goal_label {
            part.item.place(x, label_y, label_align);
            part.show(true);
        }
        if let Some(part) = &self.goal_back {
            part.source
                .update(&rect(GOAL_BACK, bar_width as u32, bar_height as u32));
            part.item.place(x, bar_y, align::TOP | align::LEFT);
            part.show(true);
        }
        if let Some(part) = &self.goal_fill {
            let fill = (bar_width * goal.fraction.clamp(0.0, 1.0)).round();
            if fill >= 1.0 {
                part.source
                    .update(&rect(GOAL_FILL, fill as u32, bar_height as u32));
                part.item.place(x, bar_y, align::TOP | align::LEFT);
            }
            part.show(fill >= 1.0);
        }
    }
}

impl AlertView {
    /// For a second picture, whose sound is the main one's.
    pub(crate) fn silent(mut self) -> Self {
        self.sound = None;
        self.look.video_sound = false;
        self
    }
}

fn screen<'a>(ctx: &'a Context, scene: &'a Scene, canvas: (u32, u32)) -> Screen<'a> {
    Screen { ctx, scene, canvas }
}

pub(crate) fn is_tall(canvas: (u32, u32)) -> bool {
    canvas.1 > canvas.0
}

/// What texts are sized by: the canvas's height, or its width if that is
/// less, so they fit a vertical picture.
pub(crate) fn text_basis(canvas: (u32, u32)) -> u32 {
    canvas.0.min(canvas.1)
}

/// A text style: font size in canvas pixels.
#[derive(Clone, Copy)]
pub(crate) struct TextStyle {
    pub size: u32,
}

impl TextStyle {
    /// How thick the outline is.
    pub(crate) fn outline(self) -> u32 {
        (self.size / 14).max(2)
    }
}

pub(crate) fn scaled(height: u32, at_1080: f32) -> TextStyle {
    TextStyle {
        size: ((height as f32 / 1080.0) * at_1080).round().max(8.0) as u32,
    }
}

fn goal_text(height: u32) -> TextStyle {
    scaled(height, 34.0)
}

/// Settings for a GDI+ text source, on one line.
pub(crate) fn text(content: &str, style: TextStyle, font: &str) -> Data {
    let font = Data::new()
        .set_string("face", font)
        .set_string("style", "Bold")
        .set_int("size", i64::from(style.size))
        .set_int("flags", 1);
    Data::new()
        .set_string("text", content)
        .set_obj("font", &font)
        .set_int("color", TEXT_COLOR)
        .set_int("opacity", 100)
        .set_string("align", "center")
        .set_bool("outline", true)
        .set_int("outline_size", i64::from(style.outline()))
        .set_int("outline_color", OUTLINE_COLOR)
        .set_int("outline_opacity", 100)
        .set_bool("extents", false)
}

/// The text's height once rendered, or an estimate from the font size.
fn text_height(source: &Source, size: u32) -> f32 {
    match source.size() {
        (_, 0) => size as f32 * 1.4,
        (_, height) => height as f32,
    }
}

fn rect(color: i64, width: u32, height: u32) -> Data {
    Data::new()
        .set_int("color", color)
        .set_int("width", i64::from(width.max(1)))
        .set_int("height", i64::from(height.max(1)))
}
