//! The Move transition, frame by frame: it starts as the old scene, ends as
//! the new one, and what is in both is on its way in between. Held at a
//! given moment and read back from the program. Needs a Direct3D 11 GPU, so
//! it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test move_transition -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(windows)]

use std::sync::Arc;
use std::time::Duration;

use onyxcast_obs::{
    AsSource, AudioSettings, Context, Data, Frame, FrameSink, FrameSource, FrameSourceType,
    ItemTurn, MOVE_TRANSITION, MoveTransitionTexts, RuntimePaths, Scene, Screenshot, SettingsView,
    Source, StartupOptions, VideoSettings, outstanding_allocations,
};

const W: u32 = 320;
const H: u32 = 180;

/// Close to the ends, so the easing is there already. Exactly 0 would end
/// a held transition.
const START: f32 = 0.0001;
const END: f32 = 0.9999;

/// A 64×48 picture with a colour in each quarter and a see-through bottom
/// row, so crops, flips and turns show.
struct Pattern;

impl FrameSource for Pattern {
    fn update(&mut self, _settings: &SettingsView<'_>) {}
}

fn pattern(sink: FrameSink) -> Box<dyn FrameSource> {
    let mut rgba = Vec::new();
    for y in 0..48u8 {
        for x in 0..64u8 {
            let color = match (x < 32, y < 24) {
                (true, true) => [255, 0, 0, 255],
                (false, true) => [0, 255, 0, 255],
                (true, false) => [0, 0, 255, 255],
                (false, false) => [255, 255, 255, 128],
            };
            rgba.extend(color);
        }
    }
    sink.show(Frame {
        width: 64,
        height: 48,
        rgba,
    });
    Box::new(Pattern)
}

fn video(width: u32, height: u32) -> VideoSettings {
    VideoSettings {
        base_width: width,
        base_height: height,
        output_width: width,
        output_height: height,
        fps_num: 60,
        ..VideoSettings::default()
    }
}

/// A colour source as a collection saves it; `color` is 0xAABBGGRR.
fn color(name: &str, color: u32, width: u32, height: u32) -> String {
    format!(
        r#"{{"id": "color_source_v3", "versioned_id": "color_source_v3", "name": "{name}",
            "settings": {{"color": {color}, "width": {width}, "height": {height}}}}}"#
    )
}

fn item(name: &str, x: f32, y: f32, more: &str) -> String {
    let more = if more.is_empty() {
        String::new()
    } else {
        format!(", {more}")
    };
    let scale = if more.contains("\"scale\"") {
        ""
    } else {
        r#", "scale": {"x": 1.0, "y": 1.0}"#
    };
    format!(
        r#"{{"name": "{name}", "visible": {}, "pos": {{"x": {x}, "y": {y}}}{scale}{more}}}"#,
        !more.contains("hidden")
    )
}

fn scene(name: &str, items: &[String]) -> String {
    scene_of("scene", name, "", items)
}

fn scene_of(kind: &str, name: &str, more: &str, items: &[String]) -> String {
    format!(
        r#"{{"id": "{kind}", "versioned_id": "{kind}", "name": "{name}",
            "settings": {{{more}"items": [{}]}}}}"#,
        items.join(", ")
    )
}

/// The program, with the transition on it.
struct Stage<'a> {
    ctx: &'a Context,
    transition: Source,
}

impl Stage<'_> {
    /// Loads sources and scenes; returns them all.
    fn load(&self, sources: &[String]) -> Vec<Source> {
        let json = format!(r#"{{"sources": [{}]}}"#, sources.join(", "));
        self.ctx.load_sources(&json).unwrap()
    }

    fn frame(&self) -> Screenshot {
        // A few frames for the change to arrive.
        std::thread::sleep(Duration::from_millis(120));
        self.ctx.screenshot().unwrap()
    }

    /// The program with nothing but `scene`.
    fn still(&self, scene: &Scene) -> Screenshot {
        self.transition.transition_set(Some(scene));
        self.frame()
    }

    /// The program at `t` on the way between two scenes.
    fn held(&self, from: &Scene, to: &Scene, t: f32) -> Screenshot {
        self.transition.transition_set(Some(from));
        assert!(self.transition.transition_start_held(to));
        self.transition.transition_hold(t);
        self.frame()
    }

    fn style(&self, easing: &str, leave: &str, enter: &str) {
        self.transition.update(
            &Data::new()
                .set_string("easing", easing)
                .set_string("leave", leave)
                .set_string("enter", enter),
        );
    }
}

fn find(sources: &[Source], name: &str) -> Scene {
    let source = sources.iter().find(|s| s.name() == name).unwrap();
    source.as_scene().unwrap()
}

#[track_caller]
fn assert_pixel(shot: &Screenshot, x: u32, y: u32, want: [u8; 3]) {
    let got = shot.pixel(x, y).unwrap();
    let near = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 4);
    assert!(near, "pixel {x},{y} is {got:?}, not {want:?}");
}

/// Both pictures are the same but for rounding; edges of turned and scaled
/// items may differ a little more.
#[track_caller]
fn assert_same(got: &Screenshot, want: &Screenshot, what: &str) {
    let mut off = 0;
    let mut worst = (0, 0, 0);
    let mut some = Vec::new();
    for y in 0..want.height {
        for x in 0..want.width {
            let (a, b) = (got.pixel(x, y).unwrap(), want.pixel(x, y).unwrap());
            let by = a.iter().zip(b).map(|(a, b)| a.abs_diff(b)).max().unwrap();
            if by > 3 {
                off += 1;
                if some.len() < 6 {
                    some.push((x, y, a, b));
                }
            }
            if by > worst.0 {
                worst = (by, x, y);
            }
        }
    }
    if off > 20 {
        let dir = std::env::temp_dir();
        let _ = got.save_png(&dir.join("onyxcast-move-got.png"));
        let _ = want.save_png(&dir.join("onyxcast-move-want.png"));
        panic!("{what}: {off} pixels differ, most at {worst:?}; {some:?}");
    }
}

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const BLACK: [u8; 3] = [0, 0, 0];
/// Half of a full channel in linear light.
const HALF: u8 = 188;

#[test]
#[ignore = "needs a Direct3D 11 GPU"]
fn moves_between_scenes() {
    let runtime = RuntimePaths::dev();
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&video(W, H)).unwrap();
    ctx.load_modules(&runtime, &[]);
    ctx.register_frame_source(&FrameSourceType {
        id: "test_pattern",
        name: "Pattern",
        settings: Vec::new(),
        create: Arc::new(pattern),
    });
    ctx.register_move_transition(&MoveTransitionTexts {
        name: "Move",
        easing: "Easing",
        ease_in_out: "Gently",
        ease_out: "Out",
        ease_in: "In",
        linear: "Even",
        overshoot: "Overshoot",
        leave: "Leaving",
        enter: "Entering",
        fade: "Fade",
        slide: "Slide",
    });
    let types = ctx.transition_types();
    assert!(
        types
            .iter()
            .any(|t| t.id == MOVE_TRANSITION && t.name == "Move"),
        "{types:?}"
    );
    {
        let stage = Stage {
            ctx: &ctx,
            transition: ctx
                .create_transition(MOVE_TRANSITION, "Move", (W, H))
                .unwrap(),
        };
        let names: Vec<String> = (stage.transition.properties().iter())
            .map(|p| p.name.clone())
            .collect();
        assert_eq!(names, ["easing", "leave", "enter"]);
        assert!(!stage.transition.transition_fixed());
        ctx.set_output_source(0, Some(&stage.transition));

        moves_and_fades(&stage);
        starts_and_ends_exactly(&stage);
        slides_out(&stage);
        goes_on_when_interrupted(&stage);
        survives_changes(&stage);
        runs_by_itself(&stage);
        shows_and_hides(&stage);

        ctx.set_output_source(0, None);
        stage.transition.transition_clear();
    }
    drop(ctx);
    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");
}

fn moves_and_fades(stage: &Stage<'_>) {
    let sources = stage.load(&[
        color("Red", 0xFF0000FF, W, H),
        color("Blue", 0xFFFF0000, W, H),
        color("Camera", 0xFF00FF00, 40, 40),
        color("Logo", 0xFFFFFFFF, 20, 20),
        scene(
            "A",
            &[
                item("Red", 0.0, 0.0, ""),
                item("Camera", 20.0, 20.0, ""),
                item("Logo", 280.0, 20.0, ""),
            ],
        ),
        scene(
            "B",
            &[
                item("Blue", 0.0, 0.0, ""),
                item("Camera", 200.0, 60.0, r#""scale": {"x": 2.0, "y": 2.0}"#),
            ],
        ),
    ]);
    let (a, b) = (find(&sources, "A"), find(&sources, "B"));
    stage.style("linear", "fade", "fade");

    let start = stage.held(&a, &b, START);
    assert_pixel(&start, 5, 5, RED);
    assert_pixel(&start, 40, 40, GREEN);
    assert_pixel(&start, 290, 30, [255, 255, 255]);

    let half = stage.held(&a, &b, 0.5);
    // Halfway: 60×60 at 110,40.
    assert_pixel(&half, 112, 42, GREEN);
    assert_pixel(&half, 168, 98, GREEN);
    assert_pixel(&half, 107, 70, [HALF, 0, HALF]);
    assert_pixel(&half, 173, 70, [HALF, 0, HALF]);
    // Neither at the start nor at the end any more or yet.
    assert_pixel(&half, 40, 30, [HALF, 0, HALF]);
    assert_pixel(&half, 270, 130, [HALF, 0, HALF]);
    // The backgrounds fade into each other without a dark dip, and the
    // logo is half there on top of them.
    assert_pixel(&half, 5, 175, [HALF, 0, HALF]);
    assert_pixel(&half, 290, 30, [224, HALF, 224]);

    let end = stage.held(&a, &b, END);
    assert_pixel(&end, 5, 5, BLUE);
    assert_pixel(&end, 240, 100, GREEN);
    assert_pixel(&end, 290, 30, BLUE);
}

/// Scenes full of things that are drawn in special ways: the first frame is
/// the old scene and the last one the new scene, to the pixel.
fn starts_and_ends_exactly(stage: &Stage<'_>) {
    let pattern =
        r#"{"id": "test_pattern", "versioned_id": "test_pattern", "name": "Pattern"}"#.to_owned();
    let odd = [
        ("plain", ""),
        ("crop", r#""crop_left": 10, "crop_top": 6, "crop_right": 4"#),
        ("turned", r#""rot": 30.0"#),
        ("flipped", r#""scale": {"x": -1.0, "y": 1.0}, "align": 0"#),
        (
            "turned, flipped and cropped",
            r#""rot": 250.0, "scale": {"x": 1.5, "y": -0.7}, "align": 10, "crop_bottom": 9"#,
        ),
        (
            "in a box",
            r#""bounds_type": 2, "bounds_align": 0, "bounds": {"x": 90.0, "y": 90.0}"#,
        ),
        (
            "cropped to its box",
            r#""bounds_type": 3, "bounds_align": 0, "bounds_crop": true,
               "bounds": {"x": 60.0, "y": 90.0}, "crop_left": 8"#,
        ),
        (
            "flipped, cropped to its box at the right",
            r#""bounds_type": 3, "bounds_align": 2, "bounds_crop": true, "rot": 15.0,
               "scale": {"x": -1.0, "y": 1.0}, "bounds": {"x": 50.0, "y": 90.0}"#,
        ),
        (
            "stretched",
            r#""bounds_type": 1, "bounds": {"x": 120.0, "y": 40.0}"#,
        ),
        (
            "point",
            r#""scale_filter": "point", "scale": {"x": 1.7, "y": 1.7}"#,
        ),
        (
            "bicubic",
            r#""scale_filter": "bicubic", "scale": {"x": 1.7, "y": 1.7}"#,
        ),
        (
            "lanczos",
            r#""scale_filter": "lanczos", "scale": {"x": 0.8, "y": 0.8}"#,
        ),
        (
            "area",
            r#""scale_filter": "area", "scale": {"x": 1.7, "y": 1.7}"#,
        ),
        (
            "small",
            r#""scale_filter": "bilinear", "scale": {"x": 0.4, "y": 0.4}"#,
        ),
        ("additive", r#""blend_type": "additive""#),
        ("subtract", r#""blend_type": "subtract""#),
        ("screen", r#""blend_type": "screen""#),
        ("multiply", r#""blend_type": "multiply""#),
        ("lighten", r#""blend_type": "lighten""#),
        ("darken", r#""blend_type": "darken""#),
        ("not linear", r#""blend_method": "srgb_off""#),
        ("locked", r#""locked": true"#),
        ("hidden", r#""note": "hidden""#),
    ];
    let mut json = vec![pattern, color("Grey", 0xFF808080, W, H)];
    for (name, how) in odd {
        json.push(scene(
            name,
            &[
                item("Grey", 0.0, 0.0, ""),
                item("Pattern", 100.0, 60.0, how),
            ],
        ));
    }
    let backdrop = [
        item("Grey", 0.0, 0.0, ""),
        // Twice, in the other order of size.
        item("Pattern", 220.0, 10.0, ""),
        item("Pattern", 10.0, 100.0, r#""rot": 90.0"#),
    ];
    json.push(scene("Twice", &backdrop));
    json.push(scene_of(
        "group",
        "Group",
        r#""custom_size": true, "cx": 100, "cy": 60, "#,
        &[
            item("Pattern", 0.0, 0.0, ""),
            item("Grey", 70.0, 30.0, r#""scale": {"x": 0.08, "y": 0.1}"#),
        ],
    ));
    json.push(scene(
        "Grouped",
        &[
            item("Grey", 0.0, 0.0, ""),
            item("Group", 60.0, 80.0, r#""rot": 20.0"#),
        ],
    ));
    json.push(scene(
        "Nested",
        &[
            item("Grouped", 0.0, 0.0, ""),
            item(
                "Twice",
                150.0,
                90.0,
                r#""scale": {"x": 0.5, "y": 0.5}, "crop_left": 20"#,
            ),
        ],
    ));
    json.push(scene("Empty", &[]));
    let sources = stage.load(&json);
    stage.style("ease_in_out", "fade", "fade");

    let twice = find(&sources, "Twice");
    let twice_still = stage.still(&twice);
    let others = odd
        .iter()
        .map(|(name, _)| *name)
        .chain(["Grouped", "Nested", "Empty"]);
    for name in others {
        let other = find(&sources, name);
        let still = stage.still(&other);
        if name != "Empty" && name != "hidden" {
            // The scene shows something but the grey.
            let rows = still.rgba.as_chunks::<4>().0;
            let shown = rows.iter().filter(|p| p[0] != p[1] || p[1] != p[2]).count();
            assert!(shown > 300, "{name}: {shown} pixels");
        }
        let what = format!("start of {name}");
        assert_same(&stage.held(&other, &twice, START), &still, &what);
        let what = format!("end of {name} to Twice");
        assert_same(&stage.held(&other, &twice, END), &twice_still, &what);
        let what = format!("start of Twice to {name}");
        assert_same(&stage.held(&twice, &other, START), &twice_still, &what);
        let what = format!("end of Twice to {name}");
        assert_same(&stage.held(&twice, &other, END), &still, &what);
    }

    // A blending mode has no effect yet when its item only starts to come.
    let empty = find(&sources, "hidden");
    let still = stage.still(&empty);
    for name in ["darken", "multiply", "screen", "subtract"] {
        let scene = find(&sources, name);
        let start = stage.held(&empty, &scene, START);
        assert_same(&start, &still, &format!("{name} comes"));
    }

    // The scene inside the group's grown out of it on the way to its own
    // place: the pattern moves by itself, from 60,80 to 100,60.
    let plain = find(&sources, "plain");
    let grouped = find(&sources, "Grouped");
    stage.style("linear", "fade", "fade");
    let half = stage.held(&grouped, &plain, 0.5);
    let red = |shot: &Screenshot| {
        let at = (0..H)
            .flat_map(|y| (0..W).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let p = shot.pixel(x, y).unwrap();
                p[0] > 250 && p[1] < 5
            });
        let (n, x, y) = at.fold((0, 0, 0), |(n, sx, sy), (x, y)| (n + 1, sx + x, sy + y));
        (n, x / n.max(1), y / n.max(1))
    };
    let (n, x, y) = red(&half);
    let (_, x0, y0) = red(&stage.still(&grouped));
    let (_, x1, y1) = red(&stage.still(&plain));
    assert!(n > 700, "the pattern keeps its size: {n}");
    let near = |v: u32, a: u32, b: u32| (a + b).abs_diff(2 * v) <= 6;
    assert!(
        near(x, x0, x1) && near(y, y0, y1),
        "{x},{y} between {x0},{y0} and {x1},{y1}"
    );
}

fn slides_out(stage: &Stage<'_>) {
    let sources = stage.load(&[
        color("Left", 0xFF0000FF, 40, 40),
        color("Bottom", 0xFF00FF00, 40, 40),
        color("Backdrop", 0xFFFF0000, W, H),
        scene("With left", &[item("Left", 20.0, 70.0, "")]),
        scene(
            "With bottom",
            &[
                item("Backdrop", 0.0, 0.0, ""),
                item("Bottom", 140.0, 130.0, ""),
            ],
        ),
    ]);
    let (a, b) = (find(&sources, "With left"), find(&sources, "With bottom"));
    stage.style("linear", "slide", "slide");
    let half = stage.held(&a, &b, 0.5);
    // Left moves by 60 to go, Bottom by 50 to come.
    assert_pixel(&half, 28, 90, RED);
    assert_pixel(&half, 32, 90, [0, 0, HALF]);
    assert_pixel(&half, 160, 170, GREEN);
    assert_pixel(&half, 160, 150, [0, 0, HALF]);
    // The background doesn't slide.
    assert_pixel(&half, 310, 10, [0, 0, HALF]);
}

fn goes_on_when_interrupted(stage: &Stage<'_>) {
    let sources = stage.load(&[
        color("One", 0xFF0000FF, W, H),
        color("Two", 0xFFFF0000, W, H),
        color("Box", 0xFF00FF00, 40, 40),
        scene(
            "First",
            &[item("One", 0.0, 0.0, ""), item("Box", 0.0, 0.0, "")],
        ),
        scene(
            "Second",
            &[item("Two", 0.0, 0.0, ""), item("Box", 200.0, 100.0, "")],
        ),
    ]);
    let (a, b) = (find(&sources, "First"), find(&sources, "Second"));
    stage.style("linear", "fade", "fade");
    let before = stage.held(&a, &b, 0.5);
    assert_pixel(&before, 120, 70, GREEN);
    // Back again at once: it starts where it was.
    assert!(stage.transition.transition_start_held(&a));
    stage.transition.transition_hold(START);
    let after = stage.frame();
    assert_same(&after, &before, "turning back");
    stage.transition.transition_hold(0.5);
    let on = stage.frame();
    assert_pixel(&on, 70, 45, GREEN);
}

/// Scenes and the canvas change while a transition runs.
fn survives_changes(stage: &Stage<'_>) {
    let mut sources = stage.load(&[
        color("Back", 0xFF0000FF, W, H),
        color("Thing", 0xFF00FF00, 40, 40),
        color("Gone", 0xFFFFFFFF, 40, 40),
        scene(
            "Before",
            &[
                item("Back", 0.0, 0.0, ""),
                item("Gone", 0.0, 100.0, ""),
                item("Thing", 0.0, 0.0, ""),
            ],
        ),
        scene("After", &[item("Thing", 200.0, 0.0, "")]),
    ]);
    let (a, b) = (find(&sources, "Before"), find(&sources, "After"));
    stage.style("linear", "fade", "fade");
    let half = stage.held(&a, &b, 0.5);
    assert_pixel(&half, 120, 20, GREEN);
    // A layer of its own: the white one hides the red one it lies on.
    assert_pixel(&half, 20, 120, [HALF, HALF, HALF]);

    // Moved, hidden and deleted things follow at once.
    let items = a.items();
    items[2].place(
        100.0,
        0.0,
        onyxcast_obs::align::LEFT | onyxcast_obs::align::TOP,
    );
    items[1].remove();
    sources.retain(|s| s.name() != "Gone");
    let edited = stage.frame();
    assert_pixel(&edited, 152, 20, GREEN);
    assert_pixel(&edited, 148, 20, [HALF, 0, 0]);
    assert_pixel(&edited, 20, 120, [HALF, 0, 0]);
    items[2].set_visible(false);
    let hidden = stage.frame();
    // Only in the new scene now: it fades in at its place there.
    assert_pixel(&hidden, 152, 20, [HALF, 0, 0]);
    assert!(hidden.pixel(220, 20).unwrap()[1] > 150);
    items[2].set_visible(true);
    drop(items);

    // A smaller canvas.
    stage.ctx.reset_video(&video(W / 2, H / 2)).unwrap();
    stage.transition.set_transition_size((W / 2, H / 2));
    let small = stage.frame();
    assert_eq!((small.width, small.height), (W / 2, H / 2));
    assert!(small.rgba.as_chunks::<4>().0.iter().any(|p| p[1] > 200));
    assert_same(
        &stage.held(&a, &b, START),
        &stage.still(&a),
        "on a smaller canvas",
    );
    stage.ctx.reset_video(&video(W, H)).unwrap();
    stage.transition.set_transition_size((W, H));

    // A scene with a filter of its own fades as a picture.
    let filter = stage
        .ctx
        .add_filter(
            sources.iter().find(|s| s.name() == "Before").unwrap(),
            "color_filter_v2",
            "Grey",
        )
        .unwrap();
    filter.update(&Data::new().set_double("saturation", -1.0));
    let still = stage.still(&a);
    assert_same(&stage.held(&a, &b, START), &still, "start with a filter");
    let half = stage.held(&a, &b, 0.5);
    assert_pixel(
        &half,
        170,
        20,
        [0, 0, 0].map(|_| half.pixel(170, 20).unwrap()[0]),
    );
    assert!(half.pixel(220, 20).unwrap()[1] > 150);
}

/// The way the app uses it: started once, over in its own time.
fn runs_by_itself(stage: &Stage<'_>) {
    let sources = stage.load(&[
        color("Dot", 0xFF00FF00, 40, 40),
        scene("Here", &[item("Dot", 0.0, 0.0, "")]),
        scene("There", &[item("Dot", 240.0, 0.0, "")]),
    ]);
    let (a, b) = (find(&sources, "Here"), find(&sources, "There"));
    stage.style("ease_in_out", "slide", "fade");
    stage.still(&a);
    assert!(stage.transition.transition_start(600, &b));
    std::thread::sleep(Duration::from_millis(300));
    let shot = stage.ctx.screenshot().unwrap();
    let green: Vec<u32> = (0..W)
        .filter(|&x| shot.pixel(x, 20).unwrap()[1] > 200)
        .collect();
    assert!((38..=42).contains(&green.len()), "{green:?}");
    std::thread::sleep(Duration::from_millis(700));
    let end = stage.frame();
    assert_pixel(&end, 260, 20, GREEN);
    assert_pixel(&end, 20, 20, BLACK);
    let shown = stage.transition.transition_target().unwrap();
    assert_eq!(shown.name(), b.name());

    // Switching about faster than it can follow.
    for i in 0..8 {
        let to = if i % 2 == 0 { &a } else { &b };
        assert!(stage.transition.transition_start(200, to));
        std::thread::sleep(Duration::from_millis(40));
    }
    std::thread::sleep(Duration::from_millis(400));
    assert_pixel(&stage.frame(), 260, 20, GREEN);
    assert_eq!(
        stage.transition.transition_target().unwrap().name(),
        b.source_name()
    );
}

/// A source's own transitions: its picture halfway, on its own and while
/// the scene changes, and replaced while they run.
fn shows_and_hides(stage: &Stage<'_>) {
    let sources = stage.load(&[
        color("Lamp", 0xFF00FF00, 40, 40),
        scene("Room", &[item("Lamp", 0.0, 0.0, "")]),
        scene("Hall", &[item("Lamp", 200.0, 0.0, "")]),
    ]);
    let (room, hall) = (find(&sources, "Room"), find(&sources, "Hall"));
    stage.style("linear", "fade", "fade");
    let items = room.items();
    let lamp = &items[0];
    assert!(lamp.turn_transition(ItemTurn::Hide).is_none());
    assert_eq!(lamp.turn_duration(ItemTurn::Hide), 300);
    let fade = (stage.ctx)
        .create_transition("fade_transition", "Lamp fade", (0, 0))
        .unwrap();
    lamp.set_turn_transition(ItemTurn::Hide, Some(&fade));
    lamp.set_turn_duration(ItemTurn::Hide, 1000);
    lamp.copy_turn_transition(ItemTurn::Show, &fade);
    lamp.set_turn_duration(ItemTurn::Show, 1000);
    drop(fade);
    assert_pixel(&stage.still(&room), 20, 20, GREEN);

    let green = |shot: &Screenshot, x| shot.pixel(x, 20).unwrap()[1];
    for visible in [false, true] {
        lamp.set_visible(visible);
        std::thread::sleep(Duration::from_millis(400));
        let half = stage.ctx.screenshot().unwrap();
        assert!((40..250).contains(&green(&half, 20)), "{visible}");
        std::thread::sleep(Duration::from_millis(900));
        let end = if visible { GREEN } else { BLACK };
        assert_pixel(&stage.frame(), 20, 20, end);
    }

    // On the way to another scene, half shown already.
    lamp.set_visible(false);
    std::thread::sleep(Duration::from_millis(400));
    let moving = stage.held(&room, &hall, 0.5);
    // Being hidden it stays, half gone twice over; the other scene's comes.
    let shade = green(&moving, 20);
    assert!((20..HALF - 10).contains(&shade), "{shade}");
    assert_pixel(&moving, 120, 20, BLACK);
    assert_pixel(&moving, 220, 20, [0, HALF, 0]);
    stage.still(&room);
    std::thread::sleep(Duration::from_secs(1));
    // Being shown it goes along.
    lamp.set_visible(true);
    std::thread::sleep(Duration::from_millis(300));
    let moving = stage.held(&room, &hall, 0.25);
    assert!((40..250).contains(&green(&moving, 70)));
    assert_pixel(&moving, 20, 20, BLACK);
    lamp.set_visible(false);

    // Another transition, or none, while one runs.
    lamp.set_visible(true);
    let cut = (stage.ctx)
        .create_transition("cut_transition", "Lamp cut", (0, 0))
        .unwrap();
    lamp.set_turn_transition(ItemTurn::Show, Some(&cut));
    assert_pixel(&stage.still(&room), 20, 20, GREEN);
    lamp.set_visible(false);
    lamp.set_turn_transition(ItemTurn::Hide, None);
    assert_pixel(&stage.frame(), 20, 20, BLACK);
    let shown = lamp.turn_transition(ItemTurn::Show).unwrap();
    assert_eq!(shown.type_id(), "cut_transition");
}

/// The scene's name through the trait, so both kinds of handle are used.
trait SourceName {
    fn source_name(&self) -> String;
}

impl<T: AsSource + Named> SourceName for T {
    fn source_name(&self) -> String {
        self.named()
    }
}

trait Named {
    fn named(&self) -> String;
}

impl Named for Scene {
    fn named(&self) -> String {
        self.name()
    }
}
