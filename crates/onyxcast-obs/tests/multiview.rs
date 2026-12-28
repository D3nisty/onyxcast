//! A multiview's pictures, frames and names, and that a scene shows only
//! while a tile has it. Its window is never shown. Needs a GPU,
//! so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test multiview -- --ignored

#![cfg(any(windows, target_os = "macos"))]

mod main_thread;

use std::time::Duration;

use onyxcast_obs::{
    AsSource, AudioSettings, Context, Data, NativeWindow, ProjectorWindow, RuntimePaths, Scene,
    Screenshot, Source, StartupOptions, Tile, TilePicture, VideoSettings,
};

#[cfg(windows)]
const TEXT: &str = "text_gdiplus_v3";
#[cfg(windows)]
const FACE: &str = "Segoe UI";
#[cfg(target_os = "macos")]
const TEXT: &str = "text_ft2_source_v2";
#[cfg(target_os = "macos")]
const FACE: &str = "Helvetica Neue";

/// 0xAABBGGRR.
const RED: i64 = 0xFF00_00FF;
const GREEN: i64 = 0xFF00_FF00;

fn scene(ctx: &Context, name: &str, color: i64) -> (Scene, Source) {
    let scene = ctx.create_scene(name).unwrap();
    // Wider than the canvas: what sticks out must not reach the neighbour.
    let settings = Data::new()
        .set_int("color", color)
        .set_int("width", 4000)
        .set_int("height", 180);
    let source = ctx
        .create_source("color_source_v3", &format!("{name} colour"), &settings)
        .unwrap();
    scene.add(&source).unwrap();
    (scene, source)
}

#[track_caller]
fn is(shot: &Screenshot, (x, y): (u32, u32), rgb: [u8; 3]) {
    let [r, g, b, _] = shot.pixel(x, y).unwrap();
    let near = [r, g, b].iter().zip(rgb).all(|(a, b)| a.abs_diff(b) <= 3);
    assert!(near, "{r},{g},{b} at {x},{y}, not {rgb:?}");
}

fn main() {
    main_thread::run(
        "tiles_with_frames_and_names",
        || ProjectorWindow::new("Multiview test", |_| {}).unwrap(),
        ProjectorWindow::view,
        tiles_with_frames_and_names,
    );
}

fn tiles_with_frames_and_names(window: NativeWindow) {
    let runtime = RuntimePaths::dev();
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: 320,
        base_height: 180,
        output_width: 320,
        output_height: 180,
        fps_num: 30,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);
    {
        let (red, red_colour) = scene(&ctx, "Red", RED);
        let (green, green_colour) = scene(&ctx, "Green", GREEN);
        ctx.set_output_source(0, Some(&red));
        let font = Data::new().set_string("face", FACE).set_int("size", 24);
        let settings = Data::new()
            .set_string("text", "Green")
            .set_obj("font", &font)
            .set_int("color", 0x00FF_FFFF);
        let name = ctx.create_private_source(TEXT, "name", &settings).unwrap();

        let view = ctx.create_multiview(window, 660, 200, [0, 0, 0]).unwrap();
        let tiles = [
            Tile {
                rect: (0, 0, 324, 184),
                picture: TilePicture::Program,
                frame: 2,
                color: [255, 128, 0],
                label: None,
                label_color: [0; 4],
            },
            Tile {
                rect: (330, 0, 324, 184),
                picture: TilePicture::Source(&green as &dyn AsSource),
                frame: 2,
                color: [40, 50, 60],
                label: Some(&name),
                label_color: [0, 0, 255, 255],
            },
        ];
        assert!(!green_colour.is_active_and_showing().1);
        view.set_tiles(&tiles);
        assert!(green_colour.is_active_and_showing().1);
        std::thread::sleep(Duration::from_millis(500));

        let shot = view.snapshot(660, 200).unwrap();
        // The program and the scene, each in its frame, cut off at the
        // canvas's edge.
        is(&shot, (160, 90), [255, 0, 0]);
        is(&shot, (0, 90), [255, 128, 0]);
        is(&shot, (327, 90), [0, 0, 0]);
        is(&shot, (331, 90), [40, 50, 60]);
        is(&shot, (490, 60), [0, 255, 0]);
        is(&shot, (657, 90), [0, 0, 0]);
        // The name at the bottom in the middle, on its own colour, and
        // white letters in it.
        let row: Vec<[u8; 4]> = (440..545).filter_map(|x| shot.pixel(x, 165)).collect();
        assert!(row.contains(&[0, 0, 255, 255]), "no name: {row:?}");
        let white = (440..545)
            .flat_map(|x| (140..182).map(move |y| (x, y)))
            .filter(|&(x, y)| shot.pixel(x, y).is_some_and(|p| p[0] > 200 && p[1] > 200))
            .count();
        assert!(white > 20, "only {white} white pixels");
        is(&shot, (340, 165), [0, 255, 0]);

        // Only the program left: the other scene rests, what is live goes on.
        view.set_tiles(&tiles[..1]);
        assert!(!green_colour.is_active_and_showing().1);
        view.set_tiles(&tiles);
        view.set_tiles(&[]);
        assert!(!green_colour.is_active_and_showing().1);
        assert_eq!(red_colour.is_active_and_showing(), (true, true));
        is(&view.snapshot(660, 200).unwrap(), (160, 90), [0, 0, 0]);

        // Dropped with its tiles, it gives them back too.
        view.set_tiles(&tiles);
        drop(view);
        assert!(!green_colour.is_active_and_showing().1);
        ctx.set_output_source(0, None);
    }
    drop(ctx);
}
