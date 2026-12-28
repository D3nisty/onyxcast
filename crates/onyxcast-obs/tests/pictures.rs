//! Pictures libobs can't show as they are: a damaged GIF, which would hang
//! it, never reaches a source, and an animated WebP is reported. Needs a
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test pictures -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::time::Duration;

use onyxcast_obs::{
    AudioSettings, Context, Data, PictureProblem, RuntimePaths, StartupOptions, VideoSettings,
    outstanding_allocations,
};

const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];

/// A GIF of two 1×1 pictures.
fn gif() -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend([1, 0, 1, 0, 0x80, 0, 0]);
    out.extend([0, 255, 0, 0, 0, 255]);
    for _ in 0..2 {
        out.extend([0x21, 0xF9, 4, 0, 20, 0, 0, 0]);
        out.extend([0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        out.extend([2, 2, 0x44, 0x01, 0]);
    }
    out.push(0x3B);
    out
}

/// A WebP of 16×16 pictures of one colour each; more than one is an
/// animation.
fn webp_file(path: &Path, colors: &[[u8; 3]]) {
    // Bits, lowest first, as WebP's lossless format wants them.
    let picture = |[r, g, b]: [u8; 3]| {
        let mut bits: Vec<bool> = Vec::new();
        let mut put = |value: u32, n: u32| bits.extend((0..n).map(|i| value >> i & 1 == 1));
        // The size less one, no alpha, version 0; no transform, colour cache
        // or further codes.
        for (value, n) in [(15, 14), (15, 14), (0, 1), (0, 3), (0, 1), (0, 1), (0, 1)] {
            put(value, n);
        }
        // Five codes of one symbol each (of eight bits): a pixel takes none.
        for symbol in [g, r, b, 255, 0] {
            put(0b101, 3);
            put(u32::from(symbol), 8);
        }
        let mut out = vec![0x2F];
        out.extend(bits.chunks(8).map(|byte| {
            let set = byte.iter().enumerate().filter(|(_, on)| **on);
            set.map(|(i, _)| 1u8 << i).sum::<u8>()
        }));
        chunk(b"VP8L", &out)
    };
    fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = name.to_vec();
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        out.extend(vec![0; data.len() % 2]);
        out
    }
    let mut body = b"WEBP".to_vec();
    if let [color] = colors {
        body.extend(picture(*color));
    } else {
        body.extend(chunk(b"VP8X", &[2, 0, 0, 0, 15, 0, 0, 15, 0, 0]));
        body.extend(chunk(b"ANIM", &[0; 6]));
        for color in colors {
            // At the top left, 16×16, for 200 ms.
            let mut frame = vec![0, 0, 0, 0, 0, 0, 15, 0, 0, 15, 0, 0, 200, 0, 0, 0];
            frame.extend(picture(*color));
            body.extend(chunk(b"ANMF", &frame));
        }
    }
    std::fs::write(path, chunk(b"RIFF", &body)).unwrap();
}

struct Files(PathBuf);

impl Files {
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().replace('\\', "/")
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "needs a GPU"]
fn pictures_libobs_cannot_show() {
    let dir = std::env::temp_dir().join(format!("onyxcast-bad-pictures-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let files = Files(dir);
    let runtime = RuntimePaths::dev();
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: 64,
        base_height: 64,
        output_width: 64,
        output_height: 64,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);
    damaged_gifs_never_reach_a_source(&ctx, &files);
    webp_pictures(&ctx, &files);
    damaged_while_shown(&ctx, &files);
    ctx.set_output_source(0, None);
    drop(ctx);
    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");
}

/// However the image source and the picture of a mask get their file.
fn damaged_gifs_never_reach_a_source(ctx: &Context, files: &Files) {
    let whole = gif();
    let file = |name: &str, bytes: &[u8]| {
        let path = files.path(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let mut wrong_block = whole.clone();
    // Where the first picture starts.
    wrong_block[19 + 8] = 9;
    let damaged = [
        file("cut.gif", &whole[..32]),
        file("block.gif", &wrong_block),
        file("empty.gif", b""),
    ];
    let whole = file("whole.gif", &whole);
    let told = |file: &str| {
        let want = [PictureProblem::Damaged(file.to_owned())];
        assert_eq!(ctx.take_picture_problems(), want);
    };
    ctx.take_picture_problems();
    for (i, damaged) in damaged.iter().enumerate() {
        let set = |file: &str| {
            Data::new()
                .set_string("file", file)
                .set_bool("unload", false)
        };
        let image = ctx.create_source("image_source", &format!("Made {i}"), &set(damaged));
        let image = image.unwrap();
        told(damaged);
        assert_eq!(image.setting_string("file"), "");
        image.update(&set(&whole));
        assert_eq!(ctx.take_picture_problems(), []);
        assert_eq!(image.setting_string("file"), whole);
        image.update(&set(damaged));
        told(damaged);
        assert_eq!(image.setting_string("file"), "");

        // From a scene collection, with a filter.
        let json = format!(
            r#"{{"sources": [{{"id": "image_source", "versioned_id": "image_source",
                "name": "Loaded {i}", "settings": {{"file": "{damaged}"}},
                "filters": [{{"id": "mask_filter", "versioned_id": "mask_filter_v2",
                    "name": "Mask {i}", "settings": {{"image_path": "{damaged}"}}}}]}}]}}"#
        );
        let loaded = ctx.load_sources(&json).unwrap();
        told(damaged);
        assert_eq!(loaded[0].setting_string("file"), "");
    }
}

/// The image source and the mask filter load a changed file by themselves.
fn damaged_while_shown(ctx: &Context, files: &Files) {
    let path = files.path("changing.gif");
    let write = |bytes: &[u8]| {
        // They look once a second, and compare whole seconds.
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(&path, bytes).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
    };
    let shown = || {
        let pixel = ctx.screenshot().unwrap().pixel(0, 0).unwrap();
        [pixel[0], pixel[1], pixel[2]]
    };
    std::fs::write(&path, gif()).unwrap();
    let json = format!(
        r#"{{"sources": [{{"id": "image_source", "versioned_id": "image_source",
            "name": "Changing", "settings": {{"file": "{path}"}},
            "filters": [{{"id": "mask_filter", "versioned_id": "mask_filter_v2",
                "name": "Mask", "settings": {{"image_path": "{path}"}}}}]}}]}}"#
    );
    let loaded = ctx.load_sources(&json).unwrap();
    let scene = ctx.create_scene("Changing").unwrap();
    let _item = scene.add(&loaded[0]).unwrap();
    ctx.set_output_source(0, Some(&scene));
    write(&gif());
    assert_ne!(shown(), [0; 3], "the whole GIF shows");
    assert_eq!(ctx.take_picture_problems(), []);

    let woken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = woken.clone();
    ctx.on_picture_problem(Some(Box::new(move || {
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    })));
    // Half of it, as while a program is writing it.
    write(&gif()[..32]);
    assert_eq!(
        ctx.take_picture_problems(),
        [PictureProblem::Damaged(path.clone())]
    );
    assert_eq!(woken.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(shown(), [0; 3], "nothing of a damaged GIF shows");
    ctx.on_picture_problem(None);
    // Then the rest.
    write(&gif());
    assert_ne!(shown(), [0; 3], "the whole GIF is back");
    assert_eq!(ctx.take_picture_problems(), []);
}

fn webp_pictures(ctx: &Context, files: &Files) {
    let scene = ctx.create_scene("WebP").unwrap();
    ctx.set_output_source(0, Some(&scene));
    for (name, colors) in [("one.webp", &[GREEN][..]), ("two.webp", &[GREEN, BLUE])] {
        let path = files.path(name);
        webp_file(Path::new(&path), colors);
        let set = Data::new().set_string("file", &path);
        let image = ctx.create_source("image_source", name, &set).unwrap();
        let item = scene.add(&image).unwrap();
        let (told, shown) = if colors.len() > 1 {
            (vec![PictureProblem::AnimatedWebp(path.clone())], [0; 3])
        } else {
            (Vec::new(), GREEN)
        };
        assert_eq!(ctx.take_picture_problems(), told);
        std::thread::sleep(Duration::from_millis(400));
        let pixel = ctx.screenshot().unwrap().pixel(8, 8).unwrap();
        assert_eq!(pixel[..3], shown, "{name}");
        // Said once, not with every change.
        image.update(&set);
        assert_eq!(ctx.take_picture_problems(), []);
        item.set_visible(false);
    }
}
