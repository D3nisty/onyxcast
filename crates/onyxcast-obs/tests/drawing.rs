//! Lines above the program's picture, read back from it. Needs a GPU, so
//! it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test drawing -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, DRAWING_FADE_NS, Data, DrawnLine, RuntimePaths, StartupOptions,
    VideoSettings, clock_ns, outstanding_allocations,
};

const SIZE: u32 = 64;
const GREY: [u8; 3] = [64, 64, 64];
const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];

/// The program's pixels at `places`, once they are `want`.
#[track_caller]
fn wait_for(ctx: &Context, what: &str, places: &[((u32, u32), [u8; 3])]) {
    let start = Instant::now();
    loop {
        let shot = ctx.screenshot().unwrap();
        let seen: Vec<_> = places
            .iter()
            .map(|((x, y), _)| {
                let [r, g, b, _] = shot.pixel(*x, *y).unwrap();
                [r, g, b]
            })
            .collect();
        let right = |(seen, (_, want)): (&[u8; 3], &(_, [u8; 3]))| {
            seen.iter().zip(want).all(|(a, b)| a.abs_diff(*b) < 6)
        };
        if seen.iter().zip(places).all(right) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "{what}: {seen:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn line(points: &[(f32, f32)], color: u32) -> DrawnLine {
    DrawnLine {
        points: points.to_vec(),
        radius: 4.0,
        color,
        fades: None,
    }
}

#[test]
#[ignore = "needs a GPU"]
fn lines_are_above_everything_until_they_go() {
    let runtime = RuntimePaths::dev();
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: SIZE,
        base_height: SIZE,
        output_width: SIZE,
        output_height: SIZE,
        fps_num: 60,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);
    ctx.register_drawing();

    let settings = Data::new()
        .set_int("color", 0xFF40_4040)
        .set_int("width", i64::from(SIZE))
        .set_int("height", i64::from(SIZE));
    let below = ctx
        .create_source("color_source", "Below", &settings)
        .unwrap();
    ctx.set_output_source(0, Some(&below));
    wait_for(&ctx, "nothing", &[((32, 32), GREY)]);

    let drawing = ctx.create_drawing("Drawing", (SIZE, SIZE)).unwrap();
    ctx.set_output_source(13, Some(drawing.source()));
    // Without a line there is nothing to see.
    wait_for(&ctx, "empty", &[((32, 32), GREY)]);

    // Across, with a sharp turn down (0xAABBGGRR).
    let red = line(&[(8.0, 16.0), (48.0, 16.0), (48.0, 48.0)], 0xFF00_00FF);
    drawing.set(1, red.clone());
    wait_for(
        &ctx,
        "red",
        &[
            ((30, 16), RED),
            ((49, 14), RED),
            ((48, 40), RED),
            ((30, 30), GREY),
            ((30, 23), GREY),
        ],
    );

    // Another one above it, and then another place for the first.
    drawing.set(2, line(&[(30.0, 4.0), (30.0, 60.0)], 0xFFFF_0000));
    wait_for(&ctx, "blue", &[((30, 16), BLUE), ((20, 16), RED)]);
    drawing.set(1, line(&[(8.0, 40.0), (48.0, 40.0)], 0xFF00_00FF));
    wait_for(
        &ctx,
        "moved",
        &[((20, 16), GREY), ((20, 40), RED), ((30, 40), BLUE)],
    );
    drawing.remove(2);
    wait_for(&ctx, "removed", &[((30, 50), GREY), ((30, 40), RED)]);

    // Half of it is left in the middle of its fade, also where its pieces
    // lie on each other.
    let mut fading = red;
    fading.fades = Some(clock_ns() + 200_000_000);
    drawing.set(1, fading.clone());
    let start = Instant::now();
    let mut halves = 0;
    while start.elapsed() < Duration::from_nanos(500_000_000 + DRAWING_FADE_NS) {
        let shot = ctx.screenshot().unwrap();
        let [a, _, _, _] = shot.pixel(30, 16).unwrap();
        let [b, _, _, _] = shot.pixel(48, 16).unwrap();
        assert!(a.abs_diff(b) < 3, "{a} and {b}");
        halves += u32::from((100..220).contains(&a));
    }
    assert!(halves > 0, "it went at once");
    wait_for(&ctx, "faded", &[((30, 16), GREY), ((48, 16), GREY)]);
    fading.fades = None;
    drawing.set(1, fading);
    wait_for(&ctx, "back", &[((30, 16), RED)]);

    ctx.set_output_source(13, None);
    drop(drawing);
    wait_for(&ctx, "gone", &[((30, 16), GREY)]);
    ctx.set_output_source(0, None);
    drop((below, settings));
    ctx.wait_for_destroyed();
    drop(ctx);
    assert_eq!(outstanding_allocations(), 0);
}
