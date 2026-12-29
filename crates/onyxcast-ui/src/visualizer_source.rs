//! The "Audio Visualizer" source (`docs/concept.md` §5.58): bars and waves
//! that move with the sound. The graphics card paints it from what
//! `onyxcast_core::Visualizer` says; this only turns the settings into that.

use std::sync::Arc;

use onyxcast_core::{
    FrameSink, FrameSource, FrameSourceType, LiveChoices, Setting, SettingsView, Shape, Sound,
    VISUALIZER_SOURCE, Visualizer,
};
use onyxcast_i18n::tr;

/// The largest canvas there is.
const MAX: (i32, i32) = (7680, 4320);

/// As it is kept in the settings.
fn id(shape: Shape) -> &'static str {
    match shape {
        Shape::Bars => "bars",
        Shape::Middle => "middle",
        Shape::Blocks => "blocks",
        Shape::Curve => "curve",
        Shape::Wave => "wave",
        Shape::Ring => "ring",
    }
}

fn label(shape: Shape) -> &'static str {
    match shape {
        Shape::Bars => tr!("Bars"),
        Shape::Middle => tr!("Bars from the middle"),
        Shape::Blocks => tr!("Blocks, as on an old stereo"),
        Shape::Curve => tr!("Mountains"),
        Shape::Wave => tr!("Sound wave"),
        Shape::Ring => tr!("Ring, around a logo or camera"),
    }
}

fn from_id(text: &str) -> Shape {
    (Shape::ALL.into_iter().find(|s| id(*s) == text)).unwrap_or_default()
}

/// What it can listen to right now.
fn sounds() -> Vec<(String, String)> {
    std::iter::once((String::new(), tr!("Everything viewers hear").to_owned()))
        .chain(onyxcast_core::sounds())
        .collect()
}

pub(crate) fn source_type() -> FrameSourceType {
    let number = |name, label, (min, max), suffix, default| Setting::Int {
        name,
        label,
        min,
        max,
        step: 1,
        suffix,
        default,
    };
    let color = |name, label, default| Setting::Color {
        name,
        label,
        default,
    };
    let switch = |name, label, default| Setting::Bool {
        name,
        label,
        default,
    };
    FrameSourceType {
        id: VISUALIZER_SOURCE,
        name: tr!("Audio Visualizer"),
        settings: vec![
            Setting::Choice {
                name: "shape",
                label: tr!("Shows"),
                choices: Shape::ALL.map(|s| (id(s), label(s))).to_vec(),
                default: id(Shape::Bars),
            },
            Setting::Live {
                name: "sound",
                label: tr!("Moves with"),
                choices: LiveChoices(sounds),
            },
            number("width", tr!("Width"), (16, MAX.0), " px", 960),
            number("height", tr!("Height"), (16, MAX.1), " px", 240),
            // The accent colour #7C5CFF and a pink.
            color("first", tr!("First colour"), 0xFFFF_5C7C),
            color("second", tr!("Second colour"), 0xFF9A_4DFF),
            number("bars", tr!("Number of bars"), (4, 128), "", 48),
            number("gap", tr!("Gap between the bars"), (0, 90), " %", 35),
            number("hole", tr!("Size of the hole"), (10, 90), " %", 60),
            number("line", tr!("Width of the line"), (1, 40), " px", 5),
            switch("round", tr!("Round ends"), true),
            switch("mirrored", tr!("Bass in the middle"), false),
            number("glow", tr!("Light around it"), (0, 100), " px", 0),
            number(
                "strength",
                tr!("How strongly it moves"),
                (20, 200),
                " %",
                100,
            ),
            number("fall", tr!("How slowly it comes down"), (0, 100), " %", 30),
        ],
        hides: Some(|settings, name| hides(from_id(&settings.string("shape")), name)),
        gpu: true,
        linear: false,
        create: Arc::new(|sink| -> Box<dyn FrameSource> { Box::new(VisualizerSource(sink)) }),
    }
}

/// Which settings have no effect.
fn hides(shape: Shape, name: &str) -> bool {
    let line = matches!(shape, Shape::Curve | Shape::Wave);
    match name {
        "bars" | "gap" | "round" => line,
        "line" => !line,
        "hole" => shape != Shape::Ring,
        "mirrored" => matches!(shape, Shape::Wave | Shape::Ring),
        "fall" => shape == Shape::Wave,
        _ => false,
    }
}

struct VisualizerSource(FrameSink);

impl FrameSource for VisualizerSource {
    fn update(&mut self, s: &SettingsView<'_>) {
        let int = |name: &str, min: i64, max: i32| s.int(name).clamp(min, i64::from(max));
        let share = |name: &str, max: i32| int(name, 0, max) as f32 / 100.0;
        self.0.visualize(Visualizer {
            shape: from_id(&s.string("shape")),
            sound: Sound::from_setting(&s.string("sound")),
            width: int("width", 16, MAX.0) as u32,
            height: int("height", 16, MAX.1) as u32,
            bars: int("bars", 4, 128) as u32,
            gap: share("gap", 90),
            rounded: s.bool("round"),
            mirrored: s.bool("mirrored"),
            first: s.int("first") as u32,
            second: s.int("second") as u32,
            line: int("line", 1, 40) as f32,
            glow: int("glow", 0, 100) as f32,
            hole: share("hole", 90),
            strength: share("strength", 200),
            fall: fall(share("fall", 100)),
        });
    }
}

/// In seconds; the slider's middle is still lively.
fn fall(slider: f32) -> f32 {
    0.03 + 0.9 * slider * slider
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shape_can_be_kept() {
        for shape in Shape::ALL {
            assert_eq!(from_id(id(shape)), shape);
        }
        assert_eq!(from_id("something newer"), Shape::Bars);
    }

    #[test]
    fn only_what_has_an_effect_is_shown() {
        assert!(hides(Shape::Wave, "bars") && !hides(Shape::Ring, "bars"));
        assert!(hides(Shape::Bars, "hole") && !hides(Shape::Ring, "hole"));
        assert!(hides(Shape::Blocks, "line") && !hides(Shape::Curve, "line"));
        // Every name there is one of the settings'.
        let names: Vec<_> = source_type().settings.iter().map(Setting::name).collect();
        for name in ["bars", "gap", "round", "line", "hole", "mirrored", "fall"] {
            assert!(names.contains(&name), "{name}");
        }
    }

    #[test]
    fn comes_down_faster_or_slower() {
        assert!(fall(0.0) < 0.05 && fall(0.3) < 0.15 && fall(1.0) > 0.8);
    }
}
