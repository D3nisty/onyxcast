//! Phase 1 pipeline test: plugins, a scene, x264 + AAC into MKV, clean
//! shutdown. Needs a GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test record -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

mod main_thread;

use std::time::Duration;

use onyxcast_obs::{
    AudioSettings, Context, Data, PropertyKind, RuntimePaths, StartupOptions, VideoSettings,
    outstanding_allocations,
};

/// obs-ffmpeg and obs-nvenc start helper programs from the folder of the
/// running executable. onyxcast.exe gets them from the build script; a test
/// binary lives elsewhere, so it puts them next to itself.
fn stage_helpers(runtime: &RuntimePaths) {
    // On macOS `RuntimePaths::dev` does that.
    if !cfg!(windows) {
        return;
    }
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    for helper in ["obs-ffmpeg-mux.exe", "obs-nvenc-test.exe"] {
        let target = exe_dir.join(helper);
        if !target.exists() {
            std::fs::copy(runtime.bin_dir.join(helper), &target).unwrap();
        }
    }
}

#[cfg(windows)]
const SOUND: [&str; 2] = ["wasapi_output_capture", "wasapi_input_capture"];
#[cfg(target_os = "macos")]
const SOUND: [&str; 2] = ["coreaudio_output_capture", "coreaudio_input_capture"];

#[cfg(windows)]
const CAMERAS: &str = "win-dshow";
#[cfg(target_os = "macos")]
const CAMERAS: &str = "mac-avcapture";

fn main() {
    main_thread::run(
        "record_color_source_to_mkv",
        || {},
        |()| {},
        record_color_source_to_mkv,
    );
}

fn record_color_source_to_mkv((): ()) {
    if std::env::var_os("DEBUG_LOG").is_some() {
        let _ = log::set_logger(&Stderr);
        log::set_max_level(log::LevelFilter::Debug);
    }
    let runtime = RuntimePaths::dev();
    stage_helpers(&runtime);
    let file = std::env::temp_dir().join(format!("onyxcast-test-{}.mkv", std::process::id()));
    let _ = std::fs::remove_file(&file);

    let options = StartupOptions::new(runtime.clone());
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder, under Windows (upstream bug, once per config folder).
    // Allow exactly that.
    let config = options.module_config_dir.clone().unwrap();
    let known_leaks =
        i64::from(cfg!(windows) && !config.join("rtmp-services").join("services.json").exists());

    let ctx = Context::startup(options).unwrap();
    let video = VideoSettings {
        base_width: 640,
        base_height: 360,
        output_width: 640,
        output_height: 360,
        fps_num: 30,
        ..VideoSettings::default()
    };
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&video).unwrap();

    let report = ctx.load_modules(&runtime, &[]);
    println!("{report}");
    for needed in ["image-source", "obs-ffmpeg", "obs-x264", CAMERAS] {
        assert!(
            report.loaded.iter().any(|m| m == needed),
            "{needed} not loaded"
        );
    }
    assert!(
        report.skipped.iter().any(|(m, _)| m == "frontend-tools"),
        "Qt plugin frontend-tools should be skipped"
    );

    // The audio devices, as the settings list them. The list starts with
    // "Default"; a PC without speakers or a mic has no more.
    for kind in SOUND {
        let devices = ctx.type_list_items(kind, "device_id");
        println!("{kind}: {devices:?}");
        assert!(devices.iter().any(|d| d.value == "default"), "{kind}");
    }
    assert!(ctx.type_list_items("no_such_type", "device_id").is_empty());

    {
        let color = ctx
            .create_source(
                "color_source_v3",
                "Color",
                &Data::new()
                    .set_int("color", 0xFF3080FF)
                    .set_int("width", 640)
                    .set_int("height", 360),
            )
            .unwrap();
        let scene = ctx.create_scene("Scene").unwrap();
        scene.add(&color).unwrap().fit_to(640, 360);
        ctx.set_output_source(0, Some(&scene));

        let venc = ctx
            .create_video_encoder(
                "obs_x264",
                "Video",
                &Data::new().set_string("preset", "ultrafast"),
            )
            .unwrap();
        let aenc = ctx
            .create_audio_encoder("ffmpeg_aac", "Audio", &Data::new(), 0)
            .unwrap();
        let output = ctx
            .create_output(
                "ffmpeg_muxer",
                "Recording",
                &Data::new().set_string("path", &file.to_string_lossy().replace('\\', "/")),
            )
            .unwrap();
        output.set_video_encoder(&venc);
        output.set_audio_encoder(&aenc, 0);

        output.start().unwrap();
        std::thread::sleep(Duration::from_secs(2));
        assert!(output.is_active());
        output.stop();
        let stopped = output
            .wait_stopped(Duration::from_secs(15))
            .expect("stop signal");
        assert!(stopped.is_success(), "{stopped:?}");

        // The virtual camera output (win-dshow) runs without encoders. The
        // plugin only offers it once the camera is installed.
        assert_eq!(
            ctx.has_output_type("virtualcam_output"),
            onyxcast_obs::is_virtual_camera_installed()
        );
        assert!(ctx.has_output_type("ffmpeg_muxer"));
    }
    {
        let browser = ctx
            .create_source(
                "browser_source",
                "Browser",
                &Data::new()
                    .set_string(
                        "url",
                        "data:text/html,<body style='background:red'>hi</body>",
                    )
                    .set_int("width", 320)
                    .set_int("height", 180),
            )
            .unwrap();
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(browser.size(), (320, 180));
        // Browser docks reload with this button.
        assert!(
            browser
                .properties()
                .iter()
                .any(|p| p.name == "refreshnocache" && matches!(p.kind, PropertyKind::Button)),
            "obs-browser has no refreshnocache button"
        );
        browser.press_button("refreshnocache");
    }
    if ctx.has_output_type("virtualcam_output") {
        let camera = ctx
            .create_output("virtualcam_output", "Virtual Camera", &Data::new())
            .unwrap();
        camera.use_main_media();
        camera.start().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(camera.is_active());
        camera.stop();
        camera
            .wait_stopped(Duration::from_secs(5))
            .expect("virtual camera stop signal");
    }
    drop(ctx);
    assert_eq!(
        outstanding_allocations(),
        known_leaks,
        "libobs leaked memory (known first-run rtmp-services leaks: {known_leaks})"
    );

    let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    let _ = std::fs::remove_file(&file);
    assert!(size > 10_000, "recording is only {size} bytes");

    // A handle that outlives its core must leak (with a warning), not touch
    // the dead core.
    let ctx = Context::startup(StartupOptions::new(runtime)).unwrap();
    let late_scene = ctx.create_scene("Outlives the core").unwrap();
    drop(ctx);
    drop(late_scene);
}

/// Prints libobs' log while debugging this test (`DEBUG_LOG=1`).
struct Stderr;
impl log::Log for Stderr {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        eprintln!("[{}] {}", record.level(), record.args());
    }
    fn flush(&self) {}
}
