//! The background removal filter in libobs: on a drawn person in front of a
//! drawn room, over a magenta canvas that shows where the picture became
//! transparent. Needs a GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test background -- --ignored --nocapture

#![cfg(any(windows, target_os = "macos"))]

mod figure;

use std::path::Path;
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, BACKGROUND_FILTER, BackgroundTexts, Context, Data, PropertyKind, PropertyValue,
    RuntimePaths, Screenshot, Source, StartupOptions, VideoSettings, outstanding_allocations,
};

const SIZE: (usize, usize) = (1280, 720);
const MAGENTA: [u8; 3] = [255, 0, 255];

const TEXTS: BackgroundTexts<'static> = BackgroundTexts {
    name: "Background removal",
    mode: "Background",
    remove: "Transparent",
    blur: "Blurred",
    strength: "Blur strength",
    threshold: "Threshold",
    softness: "Edge softness",
    smoothing: "Smoothing",
    rate: "Updates per second",
    info: "What it does",
};

fn save(path: &Path, width: usize, height: usize, rgba: Vec<u8>) {
    let shot = Screenshot {
        width: width as u32,
        height: height as u32,
        rgba,
    };
    shot.save_png(path).unwrap();
}

fn image(ctx: &Context, name: &str, path: &Path) -> Source {
    let settings = Data::new().set_string("file", path.to_str().unwrap());
    ctx.create_source("image_source", name, &settings).unwrap()
}

fn near(a: [u8; 3], b: [u8; 3], by: u8) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= by)
}

fn at(rgba: &[u8], i: usize) -> [u8; 3] {
    [rgba[i * 4], rgba[i * 4 + 1], rgba[i * 4 + 2]]
}

/// Takes screenshots until `done` likes one, for ten seconds at most.
fn wait(ctx: &Context, what: &str, done: impl Fn(&Screenshot) -> bool) -> Screenshot {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let shot = ctx.screenshot().unwrap();
        if done(&shot) {
            return shot;
        }
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The share of the pixels (of those `which` picks) that `test` accepts.
fn share(
    picture: &[u8],
    shot: &Screenshot,
    which: impl Fn(usize) -> bool,
    test: impl Fn([u8; 3], [u8; 3]) -> bool,
) -> f32 {
    let picked: Vec<usize> = (0..picture.len() / 4).filter(|i| which(*i)).collect();
    let good = (picked.iter())
        .filter(|i| test(at(&shot.rgba, **i), at(picture, **i)))
        .count();
    good as f32 / picked.len() as f32
}

#[test]
#[ignore = "needs a GPU"]
fn removes_and_blurs_the_background() {
    let runtime = RuntimePaths::dev();
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: SIZE.0 as u32,
        base_height: SIZE.1 as u32,
        output_width: SIZE.0 as u32,
        output_height: SIZE.1 as u32,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);
    ctx.register_background_filter(&TEXTS);

    let dir = std::env::temp_dir().join(format!("onyxcast-background-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    {
        // Not in the middle, so a mirrored mask wouldn't fit.
        let (wide, person) = figure::figure(SIZE.0, SIZE.1, -0.15);
        let wide_file = dir.join("wide.png");
        save(&wide_file, SIZE.0, SIZE.1, wide.clone());
        let canvas = ctx
            .create_source(
                "color_source_v3",
                "Canvas",
                &Data::new()
                    .set_int("color", 0xFFFF_00FF)
                    .set_int("width", SIZE.0 as i64)
                    .set_int("height", SIZE.1 as i64),
            )
            .unwrap();
        ctx.set_output_source(0, Some(&canvas));
        let camera = image(&ctx, "Camera", &wide_file);

        // It is offered for pictures, and its settings are there.
        let types = ctx.filter_types_for(&camera);
        let offered = types.iter().find(|t| t.id == BACKGROUND_FILTER).unwrap();
        assert!(!offered.audio && offered.name == TEXTS.name);
        let filter = ctx
            .add_filter(&camera, BACKGROUND_FILTER, "Background removal")
            .unwrap();
        let shown = |filter: &Source| filter.properties().len();
        assert_eq!(shown(&filter), 6, "the blur strength is hidden");
        assert!(matches!(
            filter.properties()[0].kind,
            PropertyKind::List { .. }
        ));

        // Well inside the person or the room, away from the edge.
        let inside = |i: usize, want: bool| {
            let (x, y) = (i % SIZE.0, i / SIZE.0);
            [(-20, 0), (20, 0), (0, -20), (0, 20), (0, 0)]
                .iter()
                .all(|(dx, dy)| {
                    let x = (x as i32 + dx).clamp(0, SIZE.0 as i32 - 1) as usize;
                    let y = (y as i32 + dy).clamp(0, SIZE.1 as i32 - 1) as usize;
                    person[y * SIZE.0 + x] == want
                })
        };
        // The room never shows, not even for the first frames.
        let corner = 40 * SIZE.0 + 1200;
        ctx.set_output_source(1, Some(&camera));
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            let pixel = at(&ctx.screenshot().unwrap().rgba, corner);
            assert!(!near(pixel, at(&wide, corner), 20), "the room showed");
        }

        let middle = 500 * SIZE.0 + SIZE.0 * 35 / 100;
        let shot = wait(&ctx, "the person", |shot| {
            near(at(&shot.rgba, middle), at(&wide, middle), 3)
        });
        if let Ok(to) = std::env::var("ONYXCAST_TEST_SHOTS") {
            shot.save_png(&Path::new(&to).join("removed.png")).unwrap();
        }
        let kept = share(
            &wide,
            &shot,
            |i| inside(i, true),
            |got, want| near(got, want, 4),
        );
        let gone = share(
            &wide,
            &shot,
            |i| inside(i, false),
            |got, _| near(got, MAGENTA, 4),
        );
        println!("removed: kept {kept:.3} of the person, removed {gone:.3} of the room");
        assert!(kept > 0.95 && gone > 0.95);

        // Blurred: the person stays, the books behind lose their edges but
        // nothing is transparent.
        filter.set_property("mode", &PropertyValue::Text("blur".into()));
        filter.set_property("blur_strength", &PropertyValue::Int(100));
        assert_eq!(shown(&filter), 7);
        let shot = wait(&ctx, "the blur", |shot| {
            !near(at(&shot.rgba, corner), MAGENTA, 60)
        });
        if let Ok(to) = std::env::var("ONYXCAST_TEST_SHOTS") {
            shot.save_png(&Path::new(&to).join("blurred.png")).unwrap();
        }
        let kept = share(
            &wide,
            &shot,
            |i| inside(i, true),
            |got, want| near(got, want, 4),
        );
        let changes = |rgba: &[u8]| -> u32 {
            // Along a line through the books.
            (80..310)
                .map(|x| {
                    let i = 200 * SIZE.0 + x;
                    u32::from(at(rgba, i)[0].abs_diff(at(rgba, i + 1)[0]))
                })
                .sum()
        };
        let (sharp, soft) = (changes(&wide), changes(&shot.rgba));
        println!("blurred: kept {kept:.3} of the person, changes {sharp} -> {soft}");
        assert!(kept > 0.95);
        assert!(soft * 2 < sharp);
        let wall = share(
            &wide,
            &shot,
            |i| inside(i, false),
            |got, want| near(got, want, 70),
        );
        assert!(wall > 0.95, "{wall}");

        // Off: the picture as it was.
        filter.set_enabled(false);
        wait(&ctx, "the plain picture", |shot| {
            share(&wide, shot, |i| i % 97 == 0, |got, want| near(got, want, 3)) > 0.99
        });

        // Hidden for a while and shown with another picture: the old mask
        // doesn't show the room.
        filter.set_enabled(true);
        filter.set_property("mode", &PropertyValue::Text("remove".into()));
        wait(&ctx, "the person again", |shot| {
            near(at(&shot.rgba, corner), MAGENTA, 4)
        });
        ctx.set_output_source(1, None);
        std::thread::sleep(Duration::from_millis(700));
        let (square, person) = figure::figure(960, 720, 0.1);
        let square_file = dir.join("square.png");
        save(&square_file, 960, 720, square.clone());
        camera.set_property(
            "file",
            &PropertyValue::Text(square_file.to_str().unwrap().into()),
        );
        ctx.set_output_source(1, Some(&camera));
        let wall = 100 * 960 + 330;
        assert!(!person[wall]);
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            let pixel = at(&ctx.screenshot().unwrap().rgba, 100 * SIZE.0 + 330);
            assert!(!near(pixel, at(&square, wall), 20), "the room showed");
        }
        // A 4:3 picture goes through the other model.
        let face = (288, 576);
        wait(&ctx, "the person in 4:3", |shot| {
            let (y, x) = face;
            near(at(&shot.rgba, y * SIZE.0 + x), at(&square, y * 960 + x), 4)
        });

        // Taken off while it works.
        camera.remove_filter(&filter);
        drop(filter);
        wait(&ctx, "the picture without the filter", |shot| {
            near(at(&shot.rgba, 100 * SIZE.0 + 330), at(&square, wall), 3)
        });

        // A camera delivers its frames by itself; so does the media source,
        // which plays the picture as a video of one frame.
        ctx.set_output_source(1, None);
        let settings = Data::new()
            .set_string("local_file", wide_file.to_str().unwrap())
            .set_bool("looping", true)
            .set_bool("clear_on_media_end", false);
        let media = ctx
            .create_source("ffmpeg_source", "Media", &settings)
            .unwrap();
        ctx.add_filter(&media, BACKGROUND_FILTER, "Background removal")
            .unwrap();
        ctx.set_output_source(1, Some(&media));
        wait(&ctx, "the person in the video", |shot| {
            near(at(&shot.rgba, middle), at(&wide, middle), 6)
                && near(at(&shot.rgba, corner), MAGENTA, 4)
        });

        // Two at once, still there when everything goes.
        for name in ["one", "two"] {
            ctx.add_filter(&camera, BACKGROUND_FILTER, name).unwrap();
        }
        std::thread::sleep(Duration::from_millis(300));
        let stats = ctx.render_stats();
        println!("{stats:?}");
        ctx.set_output_source(1, None);
        ctx.set_output_source(0, None);
    }
    drop(ctx);
    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");
    std::fs::remove_dir_all(dir).unwrap();
}
