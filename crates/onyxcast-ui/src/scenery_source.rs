//! The "Background & Frame" source (`docs/concept.md` §5.53): moving
//! backgrounds, frames for a camera or a game and panels to put text on.
//! The graphics card paints them (`onyxcast_core::Scenery`), so this only
//! turns the settings into what is painted; there is no thread.

use std::sync::Arc;

use onyxcast_core::{
    Design, FrameSink, FrameSource, FrameSourceType, SCENERY_SOURCE, Scenery, Setting, SettingsView,
};
use onyxcast_i18n::tr;

/// The largest canvas there is.
const MAX: (i32, i32) = (7680, 4320);

/// As it is kept in the settings.
pub(crate) fn id(design: Design) -> &'static str {
    match design {
        Design::Aurora => "aurora",
        Design::Grid => "grid",
        Design::Bubbles => "bubbles",
        Design::Stripes => "stripes",
        Design::Stars => "stars",
        Design::Plain => "plain",
        Design::Frame => "frame",
        Design::Panel => "panel",
    }
}

fn label(design: Design) -> &'static str {
    match design {
        Design::Aurora => tr!("Soft lights"),
        Design::Grid => tr!("Grid and sun"),
        Design::Bubbles => tr!("Bubbles"),
        Design::Stripes => tr!("Stripes"),
        Design::Stars => tr!("Stars"),
        Design::Plain => tr!("Two colours"),
        Design::Frame => tr!("Frame around a camera or game"),
        Design::Panel => tr!("Panel behind text"),
    }
}

fn from_id(text: &str) -> Design {
    (Design::ALL.into_iter().find(|d| id(*d) == text)).unwrap_or(Design::Aurora)
}

/// Has a line around it.
fn edged(design: Design) -> bool {
    matches!(design, Design::Frame | Design::Panel)
}

pub(crate) fn source_type() -> FrameSourceType {
    let size = |name, label, max, default| Setting::Int {
        name,
        label,
        min: 16,
        max,
        step: 2,
        suffix: " px",
        default,
    };
    let edge = |name, label, max, default| Setting::Int {
        name,
        label,
        min: 0,
        max,
        step: 1,
        suffix: " px",
        default,
    };
    let color = |name, label, default| Setting::Color {
        name,
        label,
        default,
    };
    FrameSourceType {
        id: SCENERY_SOURCE,
        name: tr!("Background & Frame"),
        settings: vec![
            Setting::Choice {
                name: "design",
                label: tr!("Shows"),
                choices: Design::ALL.map(|d| (id(d), label(d))).to_vec(),
                default: id(Design::Aurora),
            },
            size("width", tr!("Width"), MAX.0, 1920),
            size("height", tr!("Height"), MAX.1, 1080),
            // The accent colour #7C5CFF, a pink and nearly black.
            color("first", tr!("First colour"), 0xFFFF_5C7C),
            color("second", tr!("Second colour"), 0xFF9A_4DFF),
            color("base", tr!("Base colour"), 0xE620_1018),
            edge("line", tr!("Width of the line"), 60, 6),
            edge("corner", tr!("Size of the corners"), 400, 16),
            Setting::Bool {
                name: "cut",
                label: tr!("Cut corners instead of round ones"),
                default: false,
            },
            edge("glow", tr!("Light around the line"), 100, 24),
            Setting::Bool {
                name: "moves",
                label: tr!("Moves"),
                default: true,
            },
        ],
        hides: Some(|settings, name| hides(from_id(&settings.string("design")), name)),
        gpu: true,
        linear: false,
        create: Arc::new(|sink| -> Box<dyn FrameSource> { Box::new(ScenerySource(sink)) }),
    }
}

/// Which settings have no effect.
fn hides(design: Design, name: &str) -> bool {
    match name {
        "line" | "corner" | "cut" | "glow" => !edged(design),
        "base" => design == Design::Frame,
        _ => false,
    }
}

struct ScenerySource(FrameSink);

impl FrameSource for ScenerySource {
    fn update(&mut self, s: &SettingsView<'_>) {
        let int = |name: &str, min: i64, max: i32| s.int(name).clamp(min, i64::from(max));
        self.0.paint(Scenery {
            design: from_id(&s.string("design")),
            width: int("width", 16, MAX.0) as u32,
            height: int("height", 16, MAX.1) as u32,
            base: s.int("base") as u32,
            first: s.int("first") as u32,
            second: s.int("second") as u32,
            line: int("line", 0, 60) as f32,
            corner: int("corner", 0, 400) as f32,
            glow: int("glow", 0, 100) as f32,
            cut: s.bool("cut"),
            moves: s.bool("moves"),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_design_can_be_kept() {
        for design in Design::ALL {
            assert_eq!(from_id(id(design)), design);
        }
        assert_eq!(from_id("something newer"), Design::Aurora);
    }

    #[test]
    fn only_what_has_an_effect_is_shown() {
        assert!(hides(Design::Stars, "glow") && !hides(Design::Stars, "base"));
        assert!(!hides(Design::Frame, "glow") && hides(Design::Frame, "base"));
        assert!(!hides(Design::Panel, "corner") && !hides(Design::Panel, "base"));
    }
}
