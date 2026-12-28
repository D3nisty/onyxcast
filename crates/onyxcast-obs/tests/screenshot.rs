//! A screenshot of the program: a colour source on the canvas comes back as
//! a PNG of the canvas size in that colour. Needs a GPU, so it
//! is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test screenshot -- --ignored

#![cfg(any(windows, target_os = "macos"))]

use std::time::{Duration, Instant};

use onyxcast_obs::{AudioSettings, Context, Data, RuntimePaths, StartupOptions, VideoSettings};

#[test]
#[ignore = "needs a GPU"]
fn screenshot_of_a_colour_source() {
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
    let file = std::env::temp_dir().join(format!("onyxcast-screenshot-{}.png", std::process::id()));
    {
        // libobs colours are 0xAABBGGRR: red 255, green 128, blue 48.
        let color = ctx
            .create_source(
                "color_source_v3",
                "Color",
                &Data::new()
                    .set_int("color", 0xFF3080FF)
                    .set_int("width", 320)
                    .set_int("height", 180),
            )
            .unwrap();
        ctx.set_output_source(0, Some(&color));

        // Wait for a rendered frame with the colour in it.
        let deadline = Instant::now() + Duration::from_secs(10);
        let shot = loop {
            std::thread::sleep(Duration::from_millis(100));
            let shot = ctx.screenshot().unwrap();
            if shot.pixel(160, 90).is_some_and(|p| p[0] > 200) || Instant::now() > deadline {
                break shot;
            }
        };
        ctx.set_output_source(0, None);
        assert_eq!((shot.width, shot.height), (320, 180));
        shot.save_png(&file).unwrap();
    }

    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&file).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), (320, 180));
    assert_eq!(info.color_type, png::ColorType::Rgb);
    let at = (90 * 320 + 160) * 3;
    let [r, g, b] = [pixels[at], pixels[at + 1], pixels[at + 2]];
    let near = |got: u8, want: u8| got.abs_diff(want) <= 2;
    assert!(
        near(r, 255) && near(g, 128) && near(b, 48),
        "pixel is {r},{g},{b}"
    );
    std::fs::remove_file(file).unwrap();
}
