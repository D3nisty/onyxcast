//! A projector's display for a scene renders into a projector window's view
//! for a while, is turned off and on as when minimised, and is dropped
//! cleanly, with no libobs allocations left. Needs a GPU, so it
//! is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test projector -- --ignored
//!
//! The projector window is created hidden and never shown, so it takes no
//! focus and puts nothing on the screen.

#![cfg(any(windows, target_os = "macos"))]

mod main_thread;

use std::time::Duration;

use onyxcast_obs::{
    AudioSettings, Context, NativeWindow, ProjectorWindow, RuntimePaths, StartupOptions,
    VideoSettings, outstanding_allocations,
};

fn main() {
    main_thread::run(
        "hidden_scene_projector_drops_cleanly",
        || ProjectorWindow::new("Windowed Projector (Scene) - Test", |_| {}).unwrap(),
        |window| (window.view(), window.view_size()),
        hidden_scene_projector_drops_cleanly,
    );
}

fn hidden_scene_projector_drops_cleanly((view, (width, height)): (NativeWindow, (u32, u32))) {
    let ctx = Context::startup(StartupOptions::new(RuntimePaths::dev())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: 640,
        base_height: 360,
        output_width: 640,
        output_height: 360,
        fps_num: 30,
        ..VideoSettings::default()
    })
    .unwrap();

    let scene = ctx.create_scene("Projected").unwrap();
    let display = ctx.create_display(view, width, height, [0, 0, 0]).unwrap();
    display.set_source(Some(&scene));
    std::thread::sleep(Duration::from_millis(300));
    // Minimised: no rendering; restored at another size.
    display.set_enabled(false);
    assert!(!display.is_enabled());
    std::thread::sleep(Duration::from_millis(100));
    display.set_enabled(true);
    display.resize(300, 500);
    std::thread::sleep(Duration::from_millis(200));
    // Back to the program, as a projector of the main view.
    display.set_source(None);
    std::thread::sleep(Duration::from_millis(100));
    drop(display);
    drop(scene);

    drop(ctx);
    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");
}
