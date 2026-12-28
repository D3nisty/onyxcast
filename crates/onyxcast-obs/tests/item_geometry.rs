//! Where items are drawn, against `SceneItem::item_box`: turned, mirrored,
//! cropped and in bounding boxes, read back from the program. Needs a
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test item_geometry -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

use std::sync::Arc;
use std::time::Duration;

use onyxcast_obs::{
    AudioSettings, BoundsKind, Context, Crop, Frame, FrameSink, FrameSource, FrameSourceType,
    ItemBox, RuntimePaths, SceneItem, Screenshot, SettingsView, StartupOptions, Transform, Turn,
    VideoSettings, align, outstanding_allocations,
};

const W: u32 = 320;
const H: u32 = 180;
const SIZE: (u32, u32) = (64, 48);
/// libobs puts items and their boxes on half pixels.
const ROUNDED: f32 = 0.3;

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const WHITE: [u8; 3] = [255, 255, 255];

/// A picture with a colour in each quarter.
struct Pattern;

impl FrameSource for Pattern {
    fn update(&mut self, _settings: &SettingsView<'_>) {}
}

fn pattern(sink: FrameSink) -> Box<dyn FrameSource> {
    let mut rgba = Vec::new();
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            let [r, g, b] = match (x < SIZE.0 / 2, y < SIZE.1 / 2) {
                (true, true) => RED,
                (false, true) => GREEN,
                (true, false) => BLUE,
                (false, false) => WHITE,
            };
            rgba.extend([r, g, b, 255]);
        }
    }
    sink.show(Frame {
        width: SIZE.0,
        height: SIZE.1,
        rgba,
    });
    Box::new(Pattern)
}

fn frame(ctx: &Context) -> Screenshot {
    // A few frames for the change to arrive.
    std::thread::sleep(Duration::from_millis(100));
    ctx.screenshot().unwrap()
}

/// What isn't black: from left and top, to right and bottom.
fn drawn(shot: &Screenshot) -> [u32; 4] {
    let (mut x0, mut y0, mut x1, mut y1) = (W, H, 0, 0);
    for y in 0..H {
        for x in 0..W {
            if shot.pixel(x, y).unwrap()[..3].iter().any(|&c| c > 40) {
                (x0, y0) = (x0.min(x), y0.min(y));
                (x1, y1) = (x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    [x0, y0, x1, y1]
}

/// What isn't black covers the item's box, and each quarter is where the
/// box and the scale's signs say.
#[track_caller]
fn drawn_as_told(ctx: &Context, item: &SceneItem, what: &str) {
    let shot = frame(ctx);
    let [x0, y0, x1, y1] = drawn(&shot);
    let r = item.rect();
    let off = [
        r.x - x0 as f32,
        r.y - y0 as f32,
        r.x + r.width - x1 as f32,
        r.y + r.height - y1 as f32,
    ];
    let t = item.transform();
    assert!(
        off.iter().all(|d| d.abs() < 2.0),
        "{what}: drawn from {x0},{y0} to {x1},{y1}, but {r:?}; {t:?}"
    );
    if t.crop != Crop::default() {
        return;
    }
    let b = item.item_box();
    let (w, h) = (b.width / 4.0, b.height / 4.0);
    let (w, h) = (w * t.scale_x.signum(), h * t.scale_y.signum());
    for (at, color) in [
        ((-w, -h), RED),
        ((w, -h), GREEN),
        ((-w, h), BLUE),
        ((w, h), WHITE),
    ] {
        let (x, y) = b.on_canvas(at);
        let got = shot.pixel(x as u32, y as u32).unwrap();
        let near = got.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 8);
        assert!(near, "{what}: {got:?} at {x},{y}, not {color:?}; {t:?}");
    }
}

fn near(a: &ItemBox, b: &ItemBox) -> bool {
    let turn = (a.rotation - b.rotation).rem_euclid(360.0);
    [
        a.x - b.x,
        a.y - b.y,
        a.width - b.width,
        a.height - b.height,
        turn.min(360.0 - turn),
    ]
    .iter()
    .all(|d| d.abs() < ROUNDED)
}

#[test]
#[ignore = "needs a GPU"]
fn boxes_are_where_libobs_draws() {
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
    ctx.register_frame_source(&FrameSourceType {
        id: "test_pattern",
        name: "Pattern",
        settings: Vec::new(),
        hides: None,
        gpu: false,
        linear: false,
        create: Arc::new(pattern),
    });
    {
        let sources = ctx
            .load_sources(
                r#"{"sources": [
                    {"id": "test_pattern", "versioned_id": "test_pattern", "name": "Pattern"},
                    {"id": "scene", "versioned_id": "scene", "name": "Scene", "settings": {
                        "items": [{"name": "Pattern", "visible": true}]}}]}"#,
            )
            .unwrap();
        let scene = (sources.iter().find(|s| s.name() == "Scene"))
            .and_then(|s| s.as_scene())
            .unwrap();
        ctx.set_output_source(0, Some(&scene));
        let items = scene.items();
        checks(&ctx, &items[0]);
        ctx.set_output_source(0, None);
    }
    drop(ctx);
    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");
}

fn checks(ctx: &Context, item: &SceneItem) {
    let plain = Transform {
        x: 150.0,
        y: 80.0,
        scale_x: 1.0,
        scale_y: 1.0,
        alignment: align::LEFT | align::TOP,
        ..Transform::default()
    };
    let stretched = Transform {
        bounds: BoundsKind::Stretch,
        bounds_width: 70.0,
        bounds_height: 40.0,
        ..plain
    };
    let crop = Crop {
        left: 20,
        top: 6,
        right: 4,
        bottom: 0,
    };
    let mut cases = Vec::new();
    for start in [plain, stretched] {
        for (rotation, scale_x, scale_y, alignment) in [
            (0.0, 1.0, 1.0, plain.alignment),
            (0.0, -1.2, 0.8, plain.alignment),
            (90.0, 1.0, 1.0, plain.alignment),
            (90.0, 1.0, -1.0, align::CENTER),
            (270.0, -1.0, 1.0, align::RIGHT | align::BOTTOM),
            (33.0, 0.9, -0.7, align::BOTTOM),
        ] {
            cases.push(Transform {
                rotation,
                scale_x,
                scale_y,
                alignment,
                ..start
            });
        }
    }
    for start in cases {
        item.set_transform(&start);
        drawn_as_told(ctx, item, "as it is");
        for turn in [
            Turn::Right,
            Turn::Left,
            Turn::Half,
            Turn::FlipHorizontal,
            Turn::FlipVertical,
        ] {
            item.set_transform(&start);
            let (was, before) = (item.rect(), frame(ctx));
            item.turn(turn);
            drawn_as_told(ctx, item, "turned");
            let is = item.rect();
            assert!((was.x - is.x).abs() < ROUNDED && (was.y - is.y).abs() < ROUNDED);
            // Mirrored as the user sees it. Not to be told by the pixels of
            // a tilted item: its box keeps the tilt.
            let flips = [Turn::FlipHorizontal, Turn::FlipVertical].contains(&turn);
            if flips && start.rotation % 90.0 == 0.0 {
                let after = frame(ctx);
                let (x, y) = (is.x + is.width / 4.0, is.y + is.height / 4.0);
                let (mx, my) = if turn == Turn::FlipHorizontal {
                    (is.x + is.width * 0.75, y)
                } else {
                    (x, is.y + is.height * 0.75)
                };
                assert_eq!(
                    after.pixel(x as u32, y as u32),
                    before.pixel(mx as u32, my as u32),
                    "{turn:?} of {start:?}"
                );
            }
        }
        item.set_transform(&start);
        let was = item.item_box();
        item.turn_to(17.0);
        drawn_as_told(ctx, item, "turned to an angle");
        let to = ItemBox {
            rotation: 17.0,
            ..was
        };
        assert!(near(&item.item_box(), &to), "around the middle");
        let to = ItemBox {
            x: 200.0,
            y: 90.0,
            width: 60.0,
            height: 90.0,
            rotation: 140.0,
        };
        item.set_item_box(&to);
        assert!(near(&item.item_box(), &to));
        drawn_as_told(ctx, item, "placed");
        item.move_by(-20.0, 5.0);
        drawn_as_told(ctx, item, "moved");

        // Cropped, the rest of the picture stays where it is.
        item.set_transform(&start);
        let before = frame(ctx);
        item.crop_to(crop);
        assert_eq!(item.crop(), crop);
        drawn_as_told(ctx, item, "cropped");
        let after = frame(ctx);
        let b = item.item_box();
        let (x, y) = b.on_canvas((b.width / 3.0, b.height / 3.0));
        assert_eq!(
            after.pixel(x as u32, y as u32),
            before.pixel(x as u32, y as u32)
        );
        // And back again: as before, but for rounding twice more.
        item.crop_to(Crop::default());
        let is = item.item_box();
        assert!((is.x - was.x).abs() < 3.0 * ROUNDED && (is.y - was.y).abs() < 3.0 * ROUNDED);
        assert!((is.width - was.width).abs() < 0.05 && (is.height - was.height).abs() < 0.05);
        drawn_as_told(ctx, item, "uncropped");
    }

    // Without its bounding box the picture stays, wherever it is in there.
    for bounds in [
        BoundsKind::ScaleInner,
        BoundsKind::ScaleToWidth,
        BoundsKind::ScaleToHeight,
        BoundsKind::MaxOnly,
        BoundsKind::ScaleOuter,
    ] {
        for (rotation, scale_x) in [(0.0, 1.0), (90.0, -1.5), (33.0, -1.0)] {
            item.set_transform(&Transform {
                bounds,
                rotation,
                scale_x,
                bounds_width: 90.0,
                bounds_height: 50.0,
                ..plain
            });
            let before = drawn(&frame(ctx));
            item.drop_bounds();
            let after = drawn(&frame(ctx));
            assert!(
                before.iter().zip(after).all(|(a, b)| a.abs_diff(b) <= 1),
                "{bounds:?} at {rotation}: {before:?}, then {after:?}"
            );
            drawn_as_told(ctx, item, "without its box");
        }
    }

    // The canvas filled, whichever way round the picture is.
    for rotation in [0.0, 90.0, 180.0, 270.0] {
        item.set_transform(&Transform {
            rotation,
            scale_x: -1.0,
            ..plain
        });
        item.stretch_to(W, H);
        let r = item.rect();
        assert_eq!((r.x, r.y), (0.0, 0.0));
        assert_eq!((r.width, r.height), (W as f32, H as f32));
        drawn_as_told(ctx, item, "stretched to the canvas");
        item.fit_to(W, H);
        assert!(item.is_fit_to(W, H) && !item.is_fit_to(W, H - 20));
        item.drop_bounds();
        drawn_as_told(ctx, item, "fitted into the canvas");
        let r = item.rect();
        assert!(r.x >= -ROUNDED && r.y.abs() < ROUNDED && (r.height - H as f32).abs() < ROUNDED);
        assert!(((r.x + r.width / 2.0) - W as f32 / 2.0).abs() < ROUNDED);
        item.cover(W, H);
        assert!(!item.is_fit_to(W, H));
    }
    // A tilted one fits inside as a whole.
    item.set_transform(&Transform {
        rotation: 30.0,
        ..plain
    });
    item.fit_to(W, H);
    assert!(item.is_fit_to(W, H));
    drawn_as_told(ctx, item, "tilted and fitted");
    let r = item.rect();
    assert!(r.x >= -ROUNDED && r.y >= -ROUNDED && r.x + r.width <= W as f32 + ROUNDED);
    item.reset_transform();
    assert_eq!(item.item_box().rotation, 0.0);
    drawn_as_told(ctx, item, "reset");
}
