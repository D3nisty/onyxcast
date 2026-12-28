//! Blending, scaling and deinterlacing, read back from the program's
//! picture. Needs a GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test look -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Blending, Context, Data, Deinterlacing, Interlacing, ItemLook, RuntimePaths,
    Scaling, Source, StartupOptions, VideoSettings, outstanding_allocations,
};

const SIZE: u32 = 32;

/// A GIF whose lines are red and blue in turns: two fields of a colour each.
fn striped_gif() -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend([32, 0, 32, 0, 0x80 | 6, 0, 0]);
    out.extend([255, 0, 0, 0, 0, 255]);
    out.extend([0; 126 * 3]);
    for _ in 0..4 {
        out.extend([0x21, 0xF9, 4, 0, 10, 0, 0, 0]);
        out.extend([0x2C, 0, 0, 0, 0, 32, 0, 32, 0, 0]);
        let mut codes = Vec::new();
        for pixel in 0..32 * 32u32 {
            // A new table before the codes get longer.
            if pixel % 100 == 0 {
                codes.push(128);
            }
            codes.push((pixel / 32 % 2) as u8);
        }
        codes.push(129);
        out.push(7);
        for block in codes.chunks(255) {
            out.push(block.len() as u8);
            out.extend(block);
        }
        out.push(0);
    }
    out.push(0x3B);
    out
}

fn color(ctx: &Context, name: &str, color: i64, size: i64) -> Source {
    let settings = Data::new()
        .set_int("color", color)
        .set_int("width", size)
        .set_int("height", size);
    ctx.create_source("color_source", name, &settings).unwrap()
}

/// The program's lines 8 to 23 in the middle, once `right` likes them.
#[track_caller]
fn lines(ctx: &Context, what: &str, right: impl Fn(&[[u8; 3]]) -> bool) -> Vec<[u8; 3]> {
    let start = Instant::now();
    loop {
        let shot = ctx.screenshot().unwrap();
        let lines: Vec<[u8; 3]> = (8..24)
            .map(|y| {
                let [r, g, b, _] = shot.pixel(16, y).unwrap();
                [r, g, b]
            })
            .collect();
        if right(&lines) {
            return lines;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{what}: {lines:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) < 6)
}

fn blends(ctx: &Context) {
    let scene = ctx.create_scene("Blending").unwrap();
    let below = color(ctx, "Below", 0xFF00_80FF, 32);
    let above = color(ctx, "Above", 0xFFFF_8000, 32);
    scene.add(&below).unwrap();
    let item = scene.add(&above).unwrap();
    ctx.set_output_source(0, Some(&scene));
    assert_eq!(item.look(), ItemLook::default());
    // Red 255, green 128, blue 0 and the other way round (0xAABBGGRR).
    let (below, above) = ([255u8, 128, 0], [0u8, 128, 255]);
    let show = |blending| {
        let look = ItemLook {
            blending,
            srgb_off: true,
            ..ItemLook::default()
        };
        item.set_look(look);
        assert_eq!(item.look(), look);
    };
    for &blending in Blending::ALL {
        show(blending);
        let mixed: Vec<u8> = (0..3)
            .map(|i| {
                let (a, b) = (f32::from(above[i]) / 255.0, f32::from(below[i]) / 255.0);
                let c = match blending {
                    Blending::Normal => a,
                    Blending::Additive => a + b,
                    Blending::Subtract => b - a,
                    Blending::Screen => a + b - a * b,
                    Blending::Multiply => a * b,
                    Blending::Lighten => a.max(b),
                    Blending::Darken => a.min(b),
                };
                (c.clamp(0.0, 1.0) * 255.0).round() as u8
            })
            .collect();
        let want = [mixed[0], mixed[1], mixed[2]];
        lines(ctx, &format!("{blending:?} {want:?}"), |l| {
            l.iter().all(|c| near(*c, want))
        });
    }
    // By light, the two greens (128, a fifth of the light each) make 176.
    let look = ItemLook {
        blending: Blending::Additive,
        ..ItemLook::default()
    };
    item.set_look(look);
    lines(ctx, "additive by light", |l| {
        l.iter().all(|c| c[1].abs_diff(176) < 6)
    });
    ctx.set_output_source(0, None);
}

/// Every filter works, and Point alone keeps hard edges.
fn scales_and_deinterlaces(ctx: &Context) {
    let dir = std::env::temp_dir().join(format!("onyxcast-look-t-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("striped.gif");
    std::fs::write(&path, striped_gif()).unwrap();
    let settings = Data::new()
        .set_string("local_file", &path.to_string_lossy())
        .set_bool("looping", true)
        .set_bool("hw_decode", false);
    let clip = ctx
        .create_source("ffmpeg_source", "Clip", &settings)
        .unwrap();
    let scene = ctx.create_scene("Clip scene").unwrap();
    let item = scene.add(&clip).unwrap();
    ctx.set_output_source(0, Some(&scene));

    let red = |c: &[u8; 3]| c[0] > 200 && c[2] < 60;
    let blue = |c: &[u8; 3]| c[2] > 200 && c[0] < 60;
    let striped = |l: &[[u8; 3]]| {
        (l.iter().enumerate()).all(|(i, c)| if i % 2 == 0 { red(c) } else { blue(c) })
    };
    lines(ctx, "both fields", striped);
    assert_eq!(clip.interlacing(), Some(Interlacing::default()));
    for &mode in Deinterlacing::ALL.iter().skip(1) {
        for bottom_first in [false, true] {
            let to = Interlacing { mode, bottom_first };
            clip.set_interlacing(to);
            assert_eq!(clip.interlacing(), Some(to));
            lines(ctx, &format!("{to:?}"), |l| match mode {
                Deinterlacing::Off => striped(l),
                // Both fields at once.
                Deinterlacing::Blend | Deinterlacing::Blend2x => {
                    l.iter().all(|c| near(*c, [188, 0, 188]))
                }
                // The first field alone: the red lines or the blue ones.
                Deinterlacing::Discard | Deinterlacing::Linear | Deinterlacing::Yadif => l
                    .iter()
                    .all(|c| if bottom_first { red(c) } else { blue(c) }),
                // One field after the other.
                Deinterlacing::Retro | Deinterlacing::Linear2x | Deinterlacing::Yadif2x => {
                    l.iter().all(red) || l.iter().all(blue)
                }
            });
        }
    }
    clip.set_interlacing(Interlacing::default());
    lines(ctx, "both fields again", striped);

    // A quarter larger: lines fall between others.
    item.fit_to(40, 40);
    for &scaling in Scaling::ALL {
        let look = ItemLook {
            scaling,
            ..ItemLook::default()
        };
        item.set_look(look);
        assert_eq!(item.look(), look);
        let hard = |l: &[[u8; 3]]| l.iter().all(|c| red(c) || blue(c));
        lines(ctx, &format!("{scaling:?}"), |l| {
            hard(l) == (scaling == Scaling::Point)
        });
    }
    ctx.set_output_source(0, None);
    drop((item, scene, clip));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs a GPU"]
fn sources_are_drawn_as_chosen() {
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
    blends(&ctx);
    scales_and_deinterlaces(&ctx);
    // Nothing to deinterlace in a colour.
    let still = color(&ctx, "Still", 0xFFFF_FFFF, 8);
    let to = Interlacing {
        mode: Deinterlacing::Blend,
        bottom_first: false,
    };
    still.set_interlacing(to);
    assert_eq!(still.interlacing(), None);
    drop(still);
    ctx.wait_for_destroyed();
    drop(ctx);
    assert_eq!(outstanding_allocations(), 0);
}
