//! On-stream alerts and the goal bar (`docs/concept.md` §5.7).
//!
//! A private scene on its own output channel holds a few libobs sources:
//! text, an image and a sound for alerts, two colour rectangles and a label
//! for the goal bar. libobs draws every output channel on top of the
//! current scene, so the overlay shows in every scene, in the preview, the
//! stream and recordings, without touching the user's scenes. No browser
//! engine is involved.
//!
//! The UI decides what to show and when (queue, timing); the overlay only
//! shows what it is told. The vertical picture and the recording's own have
//! another one each, without the sound.

use std::path::PathBuf;

use onyxcast_obs::{ActiveSource, Canvas, Context, Data, Scene, SceneItem, Source, align};

use crate::OverlayPosition;

/// The output channel the overlay scene sits on. 0 is the program scene,
/// 1–6 are the global audio sources.
pub(crate) const OVERLAY_CHANNEL: u32 = 10;

/// An alert to show.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertView {
    /// The big line, e.g. "Ada followed!".
    pub title: String,
    /// A smaller line under it (a tip or resub message), may be empty.
    pub message: String,
    pub image: Option<PathBuf>,
    pub sound: Option<PathBuf>,
    /// The sound's volume, 0 to 1.
    pub volume: f32,
    /// Play the sound on the streamer's speakers too (audio monitoring),
    /// not only into the stream and recordings.
    pub monitor: bool,
    pub position: OverlayPosition,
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

/// Text colours: white with a black outline reads on any background.
const TEXT_COLOR: i64 = 0xFFFF_FFFF;
const OUTLINE_COLOR: i64 = 0xFF00_0000;
/// 0xAABBGGRR: dark and see-through behind the bar.
const GOAL_BACK: i64 = 0xB000_0000;
/// The accent colour #7C5CFF.
const GOAL_FILL: i64 = 0xFFFF_5C7C;

pub(crate) struct Overlay {
    /// Keeps the one on a second canvas active.
    active: Option<ActiveSource>,
    scene: Scene,
    // Back to front.
    goal_back: Option<Part>,
    goal_fill: Option<Part>,
    goal_label: Option<Part>,
    image: Option<Part>,
    title: Option<Part>,
    message: Option<Part>,
    sound: Option<Part>,
    canvas: (u32, u32),
    alert: Option<AlertView>,
    goal: Option<GoalView>,
}

impl Overlay {
    /// Builds the overlay scene and puts it on its output channel. Parts
    /// whose source type is missing are left out (and logged).
    pub(crate) fn new(ctx: &Context, canvas: (u32, u32)) -> Result<Self, String> {
        let scene = ctx
            .create_private_scene("Onyxcast overlay")
            .map_err(|e| e.to_string())?;
        let overlay = Self::build(ctx, scene, canvas, true);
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
        let mut overlay = Self::build(ctx, scene, size, false);
        // A GIF only moves while it is active.
        overlay.active = overlay
            .scene
            .as_source()
            .as_ref()
            .and_then(ActiveSource::new);
        if let Some(main) = main {
            overlay.show_alert(main.alert.clone().map(AlertView::silent));
            overlay.set_goal(main.goal.clone());
        }
        canvas.set_channel(OVERLAY_CHANNEL, Some(&overlay.scene));
        Ok(overlay)
    }

    fn build(ctx: &Context, scene: Scene, canvas: (u32, u32), sound: bool) -> Self {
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
                text("", goal_text(height), 0.0),
            ),
            image: part("image_source", "alert image", Data::new()),
            title: part(
                "text_gdiplus_v3",
                "alert title",
                text("", title_text(height), 0.0),
            ),
            message: part(
                "text_gdiplus_v3",
                "alert message",
                text("", message_text(height), message_width(canvas)),
            ),
            sound: (sound.then(|| {
                part(
                    "ffmpeg_source",
                    "alert sound",
                    Data::new()
                        .set_bool("is_local_file", true)
                        .set_bool("restart_on_activate", true)
                        .set_bool("close_when_inactive", true)
                        .set_bool("looping", false),
                )
            }))
            .flatten(),
            active: None,
            scene,
            canvas,
            alert: None,
            goal: None,
        }
    }

    /// The canvas changed size: everything is laid out again.
    pub(crate) fn set_canvas(&mut self, canvas: (u32, u32)) {
        if canvas == self.canvas {
            return;
        }
        self.canvas = canvas;
        let alert = self.alert.take();
        self.show_alert(alert);
        let goal = self.goal.take();
        self.set_goal(goal);
    }

    /// Shows an alert, replacing the one shown; `None` hides it.
    pub(crate) fn show_alert(&mut self, alert: Option<AlertView>) {
        for part in [&self.image, &self.title, &self.message, &self.sound]
            .into_iter()
            .flatten()
        {
            part.show(false);
        }
        self.alert = alert;
        let Some(alert) = &self.alert else {
            return;
        };
        let (width, height) = (self.canvas.0 as f32, self.canvas.1 as f32);
        let basis = text_basis(self.canvas);
        let mut y = height
            * match alert.position {
                OverlayPosition::Top => 0.06,
                OverlayPosition::Center => 0.3,
                OverlayPosition::Bottom => 0.55,
            };
        let x = width / 2.0;

        if let (Some(part), Some(path)) = (&self.image, &alert.image) {
            part.source
                .update(&Data::new().set_string("file", &path.to_string_lossy()));
            let size = height * 0.22;
            part.item.fit_inside(size * 1.6, size);
            part.item.place(x, y, align::TOP);
            part.show(true);
            y += size + height * 0.02;
        }
        if let Some(part) = &self.title {
            let style = title_text(basis);
            part.source.update(&text(&alert.title, style, 0.0));
            // A long line (a long name) in a narrow picture gets smaller.
            let mut title_height = text_height(&part.source, style.size);
            let (own, room) = (part.source.size().0 as f32, width * 0.92);
            part.item.reset_transform();
            if own > room {
                title_height *= room / own;
                part.item.fit_inside(room, title_height);
            }
            part.item.place(x, y, align::TOP);
            part.show(true);
            y += title_height + height * 0.01;
        }
        if let Some(part) = &self.message
            && !alert.message.is_empty()
        {
            part.source.update(&text(
                &alert.message,
                message_text(basis),
                message_width(self.canvas),
            ));
            part.item.place(x, y, align::TOP);
            part.show(true);
        }
        if let (Some(part), Some(path)) = (&self.sound, &alert.sound) {
            part.source
                .update(&Data::new().set_string("local_file", &path.to_string_lossy()));
            part.source.set_volume(alert.volume.clamp(0.0, 1.0));
            part.source.set_monitoring(alert.monitor);
            part.show(true);
            // Showing the item activates the source, which restarts it, but
            // only if it was really off: libobs hides an item with sound at
            // its next audio tick, so an alert replacing a playing one
            // (hidden and shown above in one go) would not start again.
            part.source.media_restart();
        }
    }

    /// Takes away what an alert that shows now looks like; its sound goes on.
    pub(crate) fn hide_picture(&self) {
        let parts = [&self.image, &self.title, &self.message];
        for part in parts.into_iter().flatten() {
            part.show(false);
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
            part.source.update(&text(&goal.label, style, 0.0));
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
    pub(crate) fn silent(self) -> Self {
        Self {
            sound: None,
            ..self
        }
    }

    /// For the main picture if the alerts aren't to be seen there.
    pub(crate) fn only_sound(self) -> Self {
        Self {
            title: String::new(),
            message: String::new(),
            image: None,
            ..self
        }
    }
}

fn is_tall(canvas: (u32, u32)) -> bool {
    canvas.1 > canvas.0
}

/// What texts are sized by: the canvas's height, or its width if that is
/// less, so they fit a vertical picture.
fn text_basis(canvas: (u32, u32)) -> u32 {
    canvas.0.min(canvas.1)
}

/// How wide the message's lines get.
fn message_width(canvas: (u32, u32)) -> f32 {
    canvas.0 as f32 * if is_tall(canvas) { 0.86 } else { 0.6 }
}

/// A text style: font size in canvas pixels.
#[derive(Clone, Copy)]
struct TextStyle {
    size: u32,
}

fn scaled(height: u32, at_1080: f32) -> TextStyle {
    TextStyle {
        size: ((height as f32 / 1080.0) * at_1080).round().max(8.0) as u32,
    }
}

fn title_text(height: u32) -> TextStyle {
    scaled(height, 72.0)
}

fn message_text(height: u32) -> TextStyle {
    scaled(height, 40.0)
}

fn goal_text(height: u32) -> TextStyle {
    scaled(height, 34.0)
}

/// Settings for a GDI+ text source. `wrap_width` > 0 wraps lines at that width.
fn text(content: &str, style: TextStyle, wrap_width: f32) -> Data {
    let font = Data::new()
        .set_string("face", "Segoe UI")
        .set_string("style", "Bold")
        .set_int("size", i64::from(style.size))
        .set_int("flags", 1);
    let data = Data::new()
        .set_string("text", content)
        .set_obj("font", &font)
        .set_int("color", TEXT_COLOR)
        .set_int("opacity", 100)
        .set_string("align", "center")
        .set_bool("outline", true)
        .set_int("outline_size", i64::from((style.size / 14).max(2)))
        .set_int("outline_color", OUTLINE_COLOR)
        .set_int("outline_opacity", 100);
    if wrap_width > 0.0 {
        data.set_bool("extents", true)
            .set_bool("extents_wrap", true)
            .set_int("extents_cx", wrap_width as i64)
            .set_int("extents_cy", i64::from(style.size) * 4)
    } else {
        data.set_bool("extents", false)
    }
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
