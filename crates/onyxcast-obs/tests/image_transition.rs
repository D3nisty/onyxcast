//! The image transition with real pictures: it starts as the old scene, ends
//! as the new one, and the picture covers the change. Held at a given moment
//! and read back from the program; the sound is read from the program's
//! mix, nothing plays it. Needs a GPU, so it is ignored by
//! default:
//!
//!     cargo test -p onyxcast-obs --test image_transition -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, Data, IMAGE_TRANSITION, ImageTransitionTexts, PropertyValue,
    RuntimePaths, Scene, Screenshot, Source, StartupOptions, VideoSettings,
    image_transition_settings, outstanding_allocations,
};
use onyxcast_obs_sys as sys;

const W: u32 = 320;
const H: u32 = 180;

/// Close to the ends. Exactly 0 would end a held transition.
const START: f32 = 0.0001;
const END: f32 = 0.9999;

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const YELLOW: [u8; 3] = [255, 255, 0];
/// Half of a full channel in linear light.
const HALF: u8 = 188;

const MOVEMENTS: [&str; 7] = [
    "left", "right", "top", "bottom", "shrink", "through", "fade",
];

fn texts() -> ImageTransitionTexts<'static> {
    ImageTransitionTexts {
        name: "Own animation",
        file: "File",
        pictures_filter: "Pictures",
        sounds_filter: "Sounds",
        no_file: "No file",
        missing_file: "Missing",
        broken_file: "Broken",
        movement: "Movement",
        movements: MOVEMENTS,
        pictures: "Pictures",
        one: "One",
        many: "Many",
        spin: "Spin",
        size: "Size",
        once: "Once",
        length: "Length",
        change: "Change",
        scenes: "Scenes",
        crossfade: "Crossfade",
        cut: "Cut",
        sound: "Sound",
        missing_sound: "Sound missing",
        volume: "Volume",
    }
}

// --- Files --------------------------------------------------------------------

/// A PNG whose pixels `color` gives as RGBA.
fn png_file(path: &Path, (w, h): (u32, u32), color: impl Fn(u32, u32) -> [u8; 4]) {
    let pixels: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .flat_map(|(x, y)| color(x, y))
        .collect();
    let file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut encoder = png::Encoder::new(file, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&pixels)
        .unwrap();
}

/// An endless GIF of plain 16×9 pictures, each shown for `delay`
/// hundredths of a second.
fn gif_file(path: &Path, colors: &[[u8; 3]], delay: u16) {
    let mut out = b"GIF89a".to_vec();
    out.extend([16, 0, 9, 0, 0x80 | 6, 0, 0]);
    let mut table = [[0u8; 3]; 128];
    table[..colors.len()].copy_from_slice(colors);
    out.extend(table.as_flattened());
    out.extend([0x21, 0xFF, 11]);
    out.extend(b"NETSCAPE2.0");
    out.extend([3, 1, 0, 0, 0]);
    let [low, high] = delay.to_le_bytes();
    for color in 0..colors.len() {
        out.extend([0x21, 0xF9, 4, 0, low, high, 0, 0]);
        out.extend([0x2C, 0, 0, 0, 0, 16, 0, 9, 0, 0]);
        // Codes of eight bits: starting over every 100 pixels keeps the
        // code table, and with it the codes, from growing.
        let mut codes = Vec::new();
        for run in [100, 44] {
            codes.push(128);
            codes.extend(vec![color as u8; run]);
        }
        codes.push(129);
        out.push(7);
        out.push(codes.len() as u8);
        out.extend(codes);
        out.push(0);
    }
    out.push(0x3B);
    std::fs::write(path, out).unwrap();
}

/// A mono WAV that holds one level for `ms`.
fn wav_file(path: &Path, ms: u32) {
    let samples = 48 * ms;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + samples * 2).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    for v in [1u16, 1] {
        out.extend(v.to_le_bytes());
    }
    out.extend(48_000u32.to_le_bytes());
    out.extend(96_000u32.to_le_bytes());
    for v in [2u16, 16] {
        out.extend(v.to_le_bytes());
    }
    out.extend(b"data");
    out.extend((samples * 2).to_le_bytes());
    for _ in 0..samples {
        out.extend(16_384i16.to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

struct Files {
    dir: PathBuf,
}

impl Files {
    fn path(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().replace('\\', "/")
    }

    fn make() -> Self {
        let dir = std::env::temp_dir().join(format!("onyxcast-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        png_file(&dir.join("full.png"), (64, 36), |_, _| [255, 255, 0, 255]);
        // Yellow in the middle, see-through around it.
        png_file(&dir.join("small.png"), (64, 36), |x, y| {
            let inside = (24..40).contains(&x) && (10..26).contains(&y);
            [255, 255, 0, if inside { 255 } else { 0 }]
        });
        gif_file(&dir.join("three.gif"), &[RED, GREEN, BLUE], 20);
        gif_file(&dir.join("still.gif"), &[GREEN], 20);
        wav_file(&dir.join("level.wav"), 800);
        std::fs::write(dir.join("broken.png"), b"not a picture").unwrap();
        std::fs::write(dir.join("broken.gif"), b"GIF89a and no more").unwrap();
        Self { dir }
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// --- The program --------------------------------------------------------------

struct Stage<'a> {
    ctx: &'a Context,
    files: &'a Files,
    transition: Source,
    a: Scene,
    b: Scene,
    c: Scene,
}

impl Stage<'_> {
    /// Puts the settings back to their defaults, but for `file` and `more`.
    fn style(&self, file: &str, more: Data) {
        let file = if file.is_empty() {
            String::new()
        } else {
            self.files.path(file)
        };
        self.transition.update(
            &Data::new()
                .set_string("file", &file)
                .set_string("movement", "left")
                .set_string("pictures", "one")
                .set_bool("spin", false)
                .set_int("size", 100)
                .set_bool("once", true)
                .set_int("length", 1000)
                .set_int("change", 50)
                .set_string("scenes", "crossfade")
                .set_string("sound", ""),
        );
        self.transition.update(&more);
    }

    fn frame(&self) -> Screenshot {
        // A few frames for the change to arrive.
        std::thread::sleep(Duration::from_millis(120));
        self.ctx.screenshot().unwrap()
    }

    fn still(&self, scene: &Scene) -> Screenshot {
        self.transition.transition_set(Some(scene));
        self.frame()
    }

    /// The program at `t` on the way between two scenes.
    fn held(&self, from: &Scene, to: &Scene, t: f32) -> Screenshot {
        self.transition.transition_set(Some(from));
        // The end of the run before has to be noticed.
        std::thread::sleep(Duration::from_millis(80));
        assert!(self.transition.transition_start_held(to));
        self.transition.transition_hold(t);
        self.frame()
    }
}

#[track_caller]
fn assert_pixel(shot: &Screenshot, x: u32, y: u32, want: [u8; 3]) {
    let got = shot.pixel(x, y).unwrap();
    let near = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 4);
    assert!(near, "pixel {x},{y} is {got:?}, not {want:?}");
}

/// How far each pixel is from the one in the other picture.
fn differences(got: &Screenshot, want: &Screenshot) -> Vec<u8> {
    assert_eq!((got.width, got.height), (want.width, want.height));
    let pixels = got.rgba.chunks(4).zip(want.rgba.chunks(4));
    pixels
        .map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap())
        .collect()
}

/// The same picture but for rounding.
#[track_caller]
fn assert_same(got: &Screenshot, want: &Screenshot, what: &str) {
    let all = differences(got, want);
    let worst = *all.iter().max().unwrap();
    let place = all.iter().position(|d| *d > 2);
    let place = place.map(|i| (i as u32 % got.width, i as u32 / got.width));
    assert!(
        worst <= 2,
        "{what}: differs by up to {worst}, first at {place:?}"
    );
}

/// The same picture, but what flies has moved on by a fraction of a pixel:
/// its edges may differ a little.
#[track_caller]
fn assert_goes_on(got: &Screenshot, want: &Screenshot, what: &str) {
    let all = differences(got, want);
    let worst = *all.iter().max().unwrap();
    let edges = all.iter().filter(|d| **d > 2).count();
    assert!(
        worst <= 60 && edges * 100 <= all.len(),
        "{what}: {edges} pixels differ by up to {worst}"
    );
}

fn color(name: &str, color: u32, width: u32, height: u32) -> String {
    format!(
        r#"{{"id": "color_source_v3", "versioned_id": "color_source_v3", "name": "{name}",
            "settings": {{"color": {color}, "width": {width}, "height": {height}}}}}"#
    )
}

/// A scene of colours, each at its place.
fn scene(name: &str, items: &[(&str, u32, u32)]) -> String {
    let items: Vec<String> = (items.iter())
        .map(|(name, x, y)| {
            format!(
                r#"{{"name": "{name}", "visible": true, "pos": {{"x": {x}, "y": {y}}},
                    "scale": {{"x": 1.0, "y": 1.0}}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"id": "scene", "versioned_id": "scene", "name": "{name}",
            "settings": {{"items": [{}]}}}}"#,
        items.join(", ")
    )
}

#[test]
#[ignore = "needs a GPU"]
fn pictures_between_scenes() {
    let files = Files::make();
    let runtime = RuntimePaths::dev();
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: W,
        base_height: H,
        output_width: W,
        output_height: H,
        fps_num: 60,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);
    ctx.register_image_transition(&texts());
    let types = ctx.transition_types();
    assert!(types.iter().any(|t| t.id == IMAGE_TRANSITION), "{types:?}");
    {
        let json = [
            color("Red", 0xFF0000FF, W, H),
            color("Blue", 0xFFFF0000, W, H),
            color("Grey", 0xFF808080, W, H),
            color("Box", 0xFF00FF00, 40, 40),
            scene("A", &[("Red", 0, 0), ("Box", 10, 10)]),
            scene("B", &[("Blue", 0, 0), ("Box", 200, 100)]),
            scene("C", &[("Grey", 0, 0)]),
        ];
        let sources = ctx
            .load_sources(&format!(r#"{{"sources": [{}]}}"#, json.join(", ")))
            .unwrap();
        let find = |name: &str| {
            let source = sources.iter().find(|s| s.name() == name).unwrap();
            source.as_scene().unwrap()
        };
        let stage = Stage {
            ctx: &ctx,
            files: &files,
            transition: ctx
                .create_transition(IMAGE_TRANSITION, "Mine", (W, H))
                .unwrap(),
            a: find("A"),
            b: find("B"),
            c: find("C"),
        };
        ctx.set_output_source(0, Some(&stage.transition));

        starts_and_ends_exactly(&stage);
        covers_the_change(&stage);
        shows_what_is_beneath(&stage);
        fades_without_a_picture(&stage);
        settings_fit_the_file(&stage);
        a_gif_plays_once(&stage);
        goes_on_when_interrupted(&stage);
        damaged_gifs_do_not_hang(&stage);
        the_sound_is_mixed_in(&stage);
        survives_changes(&stage);

        ctx.set_output_source(0, None);
        stage.transition.transition_clear();
    }
    drop(ctx);
    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");
}

fn starts_and_ends_exactly(stage: &Stage<'_>) {
    let (first, last) = (stage.still(&stage.a), stage.still(&stage.b));
    assert_pixel(&first, 20, 20, GREEN);
    assert_pixel(&last, 20, 20, BLUE);
    for movement in MOVEMENTS {
        for (pictures, spin, scenes) in [("one", false, "crossfade"), ("many", true, "cut")] {
            stage.style(
                "full.png",
                Data::new()
                    .set_string("movement", movement)
                    .set_string("pictures", pictures)
                    .set_bool("spin", spin)
                    .set_string("scenes", scenes),
            );
            let what = format!("{movement}, {pictures}");
            let start = stage.held(&stage.a, &stage.b, START);
            assert_same(&start, &first, &format!("start of {what}"));
            let end = stage.held(&stage.a, &stage.b, END);
            assert_same(&end, &last, &format!("end of {what}"));
        }
    }
}

fn covers_the_change(stage: &Stage<'_>) {
    for movement in MOVEMENTS {
        for pictures in ["one", "many"] {
            stage.style(
                "full.png",
                Data::new()
                    .set_string("movement", movement)
                    .set_string("pictures", pictures)
                    .set_int("change", 40),
            );
            let shot = stage.held(&stage.a, &stage.b, 0.4);
            for y in 0..H {
                for x in 0..W {
                    assert_eq!(
                        shot.pixel(x, y).unwrap()[..3],
                        YELLOW,
                        "{movement}, {pictures}: {x},{y}"
                    );
                }
            }
        }
    }
}

fn shows_what_is_beneath(stage: &Stage<'_>) {
    // A small picture in the middle: 16×16 of 64×36, a quarter as wide.
    let more = || Data::new().set_string("movement", "fade");
    stage.style("small.png", more());
    let half = stage.held(&stage.a, &stage.b, 0.5);
    assert_pixel(&half, 160, 90, YELLOW);
    assert_pixel(&half, 124, 90, YELLOW);
    assert_pixel(&half, 111, 90, [HALF, 0, HALF]);
    assert_pixel(&half, 300, 170, [HALF, 0, HALF]);
    // On its way in: half there, the old scene behind it.
    let early = stage.held(&stage.a, &stage.b, 0.175);
    assert_pixel(&early, 300, 170, RED);
    let seen = early.pixel(160, 90).unwrap();
    assert!(seen[0] > 250 && (170..205).contains(&seen[1]), "{seen:?}");

    // A hard cut switches at once, where it says.
    stage.style(
        "small.png",
        more().set_string("scenes", "cut").set_int("change", 30),
    );
    assert_pixel(&stage.held(&stage.a, &stage.b, 0.29), 300, 170, RED);
    assert_pixel(&stage.held(&stage.a, &stage.b, 0.31), 300, 170, BLUE);

    // Half as large, and on its way from the left.
    stage.style("full.png", Data::new().set_int("size", 50));
    let half = stage.held(&stage.a, &stage.b, 0.5);
    assert_pixel(&half, 84, 90, YELLOW);
    assert_pixel(&half, 71, 90, [HALF, 0, HALF]);
    assert_pixel(&half, 160, 37, [HALF, 0, HALF]);
    let early = stage.held(&stage.a, &stage.b, 0.1);
    assert_pixel(&early, 160, 90, RED);
    assert_pixel(&early, 2, 90, YELLOW);
    let late = stage.held(&stage.a, &stage.b, 0.9);
    assert_pixel(&late, 160, 90, BLUE);
    assert_pixel(&late, 317, 90, YELLOW);
}

/// No file, one that is gone, and ones that aren't pictures.
fn fades_without_a_picture(stage: &Stage<'_>) {
    let (first, last) = (stage.still(&stage.a), stage.still(&stage.b));
    for file in ["", "gone.png", "broken.png", "broken.gif", "level.wav"] {
        stage.style(file, Data::new().set_string("scenes", "cut"));
        assert_eq!(stage.transition.image_transition_ready(), Some(false));
        let start = stage.held(&stage.a, &stage.b, START);
        assert_same(&start, &first, &format!("start with “{file}”"));
        let half = stage.held(&stage.a, &stage.b, 0.5);
        assert_pixel(&half, 300, 170, [HALF, 0, HALF]);
        let end = stage.held(&stage.a, &stage.b, END);
        assert_same(&end, &last, &format!("end with “{file}”"));
        // And it comes to an end by itself.
        stage.transition.update(&Data::new().set_int("length", 200));
        stage.still(&stage.a);
        assert!(stage.transition.transition_start(5000, &stage.b));
        std::thread::sleep(Duration::from_millis(400));
        assert_same(&stage.frame(), &last, "after it");
    }
    let fade = stage
        .ctx
        .create_transition("fade_transition", "Fade", (W, H))
        .unwrap();
    assert_eq!(fade.image_transition_ready(), None);
}

/// libobs tries a GIF it can't read again for ever. Cut off anywhere, or
/// with a byte changed, it either shows or is refused.
fn damaged_gifs_do_not_hang(stage: &Stage<'_>) {
    let whole = std::fs::read(stage.files.path("three.gif")).unwrap();
    let load = |bytes: &[u8], i: usize| {
        // Another name each time: the same one wouldn't be loaded again.
        let path = stage.files.path(&format!("damaged{i}.gif"));
        std::fs::write(&path, bytes).unwrap();
        (stage.transition).update(&Data::new().set_string("file", &path));
        stage.transition.image_transition_ready().unwrap()
    };
    assert!(load(&whole, 0));
    assert!(!load(&whole[..100], 1));
    // The colour table is dull: it is skipped.
    let ends: Vec<usize> = (0..14).chain(395..whole.len()).step_by(3).collect();
    let shown = ends.iter().filter(|&&end| load(&whole[..end], end)).count();
    assert!(
        (1..ends.len()).contains(&shown),
        "{shown} of {}",
        ends.len()
    );
    for at in (0..13).chain(397..460).chain(550..whole.len()) {
        for value in [0, 9, 0x21, 0x2C, 0x3B, 0xFF] {
            let mut bytes = whole.clone();
            bytes[at] = value;
            load(&bytes, 10_000 + at * 256 + usize::from(value));
        }
    }
}

fn settings_fit_the_file(stage: &Stage<'_>) {
    let names = || -> Vec<String> {
        (stage.transition.properties().into_iter())
            .map(|p| p.name)
            .collect()
    };
    let common = [
        "movement", "pictures", "size", "spin", "length", "change", "scenes", "sound",
    ];
    stage.style("full.png", Data::new());
    assert!(stage.transition.transition_fixed());
    assert_eq!(names()[0], "file");
    assert_eq!(names()[1..], common);
    let labels = |i: usize| stage.transition.properties()[i].label.clone();
    for (file, problem) in [
        ("", "No file"),
        ("gone.png", "Missing"),
        ("broken.png", "Broken"),
    ] {
        // Set as the window does, and there at once.
        let path = if file.is_empty() {
            String::new()
        } else {
            stage.files.path(file)
        };
        (stage.transition).set_property("file", &PropertyValue::Text(path));
        assert_eq!(names()[1], "file_problem");
        assert_eq!(labels(1), problem);
    }
    let set = |name: &str, value: PropertyValue| stage.transition.set_property(name, &value);
    set("file", PropertyValue::Text(stage.files.path("three.gif")));
    assert!(names().contains(&"once".into()) && !names().contains(&"length".into()));
    set("once", PropertyValue::Bool(false));
    assert!(names().contains(&"once".into()) && names().contains(&"length".into()));
    set("file", PropertyValue::Text(stage.files.path("still.gif")));
    assert!(!names().contains(&"once".into()) && names().contains(&"length".into()));
    set("sound", PropertyValue::Text(stage.files.path("gone.wav")));
    assert_eq!(names()[names().len() - 2..], ["sound_problem", "volume"]);

    // Saved and made again as in a collection.
    set("file", PropertyValue::Text(stage.files.path("full.png")));
    set("movement", PropertyValue::Text("top".into()));
    let saved = stage.transition.save_json();
    let again = stage.ctx.load_transition(&saved, (W, H)).unwrap();
    assert_eq!(again.name(), "Mine");
    assert_eq!(again.image_transition_ready(), Some(true));
    assert_eq!(again.setting_string("movement"), "top");
}

/// The strongest of red, green and blue at the middle of the program.
fn hue(stage: &Stage<'_>) -> usize {
    let shot = stage.ctx.screenshot().unwrap();
    let p = shot.pixel(W / 2, H / 2).unwrap();
    (0..3).max_by_key(|&i| p[i]).unwrap()
}

fn a_gif_plays_once(stage: &Stage<'_>) {
    // The scenes are the same grey, so only the GIF has a colour.
    let settings = image_transition_settings(&stage.files.path("three.gif"));
    stage.transition.update(&settings);
    stage.transition.update(
        &Data::new()
            .set_string("movement", "fade")
            .set_string("sound", ""),
    );
    let c = stage.c.duplicate("C again").unwrap();
    stage.still(&stage.c);
    for turn in 0..3 {
        let (from, to) = if turn % 2 == 0 {
            (&stage.c, &c)
        } else {
            (&c, &stage.c)
        };
        let shown = stage.transition.transition_target().unwrap().name();
        assert_eq!(shown, from.name());
        let start = Instant::now();
        // Its own 600 ms, whatever is asked for.
        assert!(stage.transition.transition_start(3000, to));
        for (at, color) in [(110, 0), (300, 1), (490, 2)] {
            let at = Duration::from_millis(at);
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            assert_eq!(hue(stage), color, "turn {turn} at {at:?}");
        }
        std::thread::sleep(Duration::from_millis(250));
        let end = stage.frame();
        assert_pixel(&end, 160, 90, [128; 3]);
        // Some time to be somewhere else in the GIF, if it ran on.
        std::thread::sleep(Duration::from_millis(turn * 130));
    }

    // A second switch while it leaves rewinds it, too.
    assert!(stage.transition.transition_start(0, &stage.c));
    std::thread::sleep(Duration::from_millis(450));
    assert!(stage.transition.transition_start(0, &c));
    std::thread::sleep(Duration::from_millis(110));
    assert_eq!(hue(stage), 0);
    std::thread::sleep(Duration::from_millis(800));
    assert_pixel(&stage.frame(), 160, 90, [128; 3]);
}

fn goes_on_when_interrupted(stage: &Stage<'_>) {
    stage.style("full.png", Data::new().set_int("size", 50));
    // Before the change: the picture stays where it is, and the scene
    // changes to the newest one under it.
    let before = stage.held(&stage.a, &stage.b, 0.42);
    assert_pixel(&before, 100, 90, YELLOW);
    assert!(stage.transition.transition_start_held(&stage.c));
    stage.transition.transition_hold(START);
    assert_goes_on(&stage.frame(), &before, "on to C before the change");
    stage.transition.transition_hold(0.3);
    let on = stage.frame();
    assert_pixel(&on, 300, 30, [128; 3]);
    assert_pixel(&on, 200, 90, YELLOW);
    stage.transition.transition_hold(END);
    assert_same(&stage.frame(), &stage.still(&stage.c), "C at last");

    // After it: it leaves as it would have, and another one comes.
    let before = stage.held(&stage.a, &stage.b, 0.8);
    assert_pixel(&before, 317, 90, YELLOW);
    assert!(stage.transition.transition_start_held(&stage.c));
    stage.transition.transition_hold(START);
    assert_goes_on(&stage.frame(), &before, "on to C after the change");
    stage.transition.transition_hold(0.5);
    let on = stage.frame();
    assert_pixel(&on, 160, 90, YELLOW);
    stage.transition.transition_hold(END);
    assert_same(&stage.frame(), &stage.still(&stage.c), "C again");

    // Faster than it can follow; the last one wins.
    stage.transition.update(&Data::new().set_int("length", 300));
    for i in 0..12 {
        let to = [&stage.a, &stage.b, &stage.c][i % 3];
        assert!(stage.transition.transition_start(0, to));
        std::thread::sleep(Duration::from_millis(45));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_same(&stage.frame(), &stage.still(&stage.c), "after many");
}

/// The loudest sample of the program's first track, and when the last loud
/// one was.
static HEARD: Mutex<(f32, Option<Instant>)> = Mutex::new((0.0, None));

unsafe extern "C" fn hear(_param: *mut c_void, _mix: usize, data: *mut sys::audio_data) {
    // SAFETY: libobs passes a live block of planar floats (its own format,
    // no conversion was asked for), `frames` of them.
    let samples = unsafe {
        let data = &*data;
        std::slice::from_raw_parts(data.data[0].cast::<f32>(), data.frames as usize)
    };
    let peak = samples.iter().fold(0.0f32, |a, b| a.max(b.abs()));
    let mut heard = HEARD.lock().unwrap();
    heard.0 = heard.0.max(peak);
    if peak > 0.1 {
        heard.1 = Some(Instant::now());
    }
}

fn the_sound_is_mixed_in(stage: &Stage<'_>) {
    stage.style(
        "full.png",
        Data::new()
            .set_int("length", 400)
            .set_string("sound", &stage.files.path("level.wav"))
            .set_int("volume", 50),
    );
    stage.still(&stage.a);
    // SAFETY: libobs runs; the callback needs no parameter and is removed
    // below, before it goes.
    unsafe {
        sys::obs_add_raw_audio_callback(0, std::ptr::null(), Some(hear), std::ptr::null_mut());
    }
    let listen = || {
        *HEARD.lock().unwrap() = (0.0, None);
    };
    let heard = || *HEARD.lock().unwrap();
    listen();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(heard().0, 0.0, "nothing before a switch");

    for to in [&stage.b, &stage.a] {
        listen();
        let start = Instant::now();
        assert!(stage.transition.transition_start(0, to));
        std::thread::sleep(Duration::from_millis(2000));
        let (peak, last) = heard();
        // Half of half the full level (a mono file on two channels).
        assert!((0.1..=0.27).contains(&peak), "peak {peak}");
        // It rings out after the transition, then stops: once, not looped.
        let end = last.unwrap() - start;
        assert!(
            (Duration::from_millis(700)..Duration::from_millis(1500)).contains(&end),
            "until {end:?}"
        );
    }
    // Taken off the program while it plays, it doesn't come back.
    assert!(stage.transition.transition_start(0, &stage.b));
    std::thread::sleep(Duration::from_millis(200));
    stage.ctx.set_output_source(0, None);
    std::thread::sleep(Duration::from_millis(400));
    listen();
    stage.transition.transition_set(Some(&stage.a));
    stage.ctx.set_output_source(0, Some(&stage.transition));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(heard().0, 0.0, "no sound without a switch");
    // SAFETY: as added above.
    unsafe { sys::obs_remove_raw_audio_callback(0, Some(hear), std::ptr::null_mut()) };
    stage
        .transition
        .update(&Data::new().set_string("sound", ""));
}

/// The file, the look and the canvas change while it runs.
fn survives_changes(stage: &Stage<'_>) {
    stage.style("full.png", Data::new().set_string("movement", "fade"));
    assert_pixel(&stage.held(&stage.a, &stage.b, 0.5), 160, 90, YELLOW);
    let file = |name: &str| {
        let path = stage.files.path(name);
        stage
            .transition
            .update(&Data::new().set_string("file", &path));
    };
    file("still.gif");
    assert_pixel(&stage.frame(), 160, 90, GREEN);
    file("gone.png");
    assert_pixel(&stage.frame(), 300, 170, [HALF, 0, HALF]);
    file("three.gif");
    stage
        .transition
        .update(&Data::new().set_string("pictures", "many"));
    assert!(hue(stage) < 3);
    stage.transition.set_transition_size((W / 2, H / 2));
    stage.frame();
    stage.transition.set_transition_size((W, H));
    // Ended by a switch at once, it lets go of the picture.
    assert_same(&stage.still(&stage.a), &stage.still(&stage.a), "at once");
    std::thread::sleep(Duration::from_millis(200));
}
