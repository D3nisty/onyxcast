//! The tooltip of a web page (an element with a `title` under the pointer)
//! must not bring the program down (`src/qt_core.rs`). Needs a GPU,
//! so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test web_tooltip -- --ignored
//!
//! A failure here is a crash of the whole test program.

#![cfg(any(windows, target_os = "macos"))]

mod main_thread;

use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, Data, Modifiers, RuntimePaths, StartupOptions, VideoSettings,
    outstanding_allocations,
};

/// Red until the pointer is over it, then green.
const PAGE: &str = "data:text/html,<body style='margin:0' title='A tooltip'>\
    <div id=a title='Another' style='background:red;height:180px' \
    onmousemove=\"this.style.background='lime'\"></div></body>";

fn main() {
    main_thread::run(
        "a_page_with_a_tooltip",
        || {},
        |()| {},
        a_page_with_a_tooltip,
    );
}

fn a_page_with_a_tooltip((): ()) {
    let runtime = RuntimePaths::dev();
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: 320,
        base_height: 180,
        output_width: 320,
        output_height: 180,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);
    {
        let settings = Data::new()
            .set_string("url", PAGE)
            .set_int("width", 320)
            .set_int("height", 180);
        let page = ctx
            .create_source("browser_source", "Page", &settings)
            .unwrap();
        let scene = ctx.create_scene("Scene").unwrap();
        let _item = scene.add(&page).unwrap();
        ctx.set_output_source(0, Some(&scene));
        let shows = |want: [u8; 3]| {
            let pixel = ctx.screenshot().unwrap().pixel(160, 90).unwrap();
            (0..3).all(|i| pixel[i].abs_diff(want[i]) < 40)
        };
        let until = |want: [u8; 3], act: &dyn Fn(i32)| {
            let end = Instant::now() + Duration::from_secs(15);
            let mut n = 0;
            while !shows(want) {
                assert!(Instant::now() < end, "the page never showed {want:?}");
                act(n);
                n += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        until([255, 0, 0], &|_| {});
        // The page took the pointer.
        until([0, 255, 0], &|n| {
            page.send_mouse_move(100 + n % 9, 90, Modifiers::default(), false);
        });
        // Chromium asks for the tooltip once the pointer rests, and takes it
        // back as it leaves.
        for i in 0..3 {
            page.send_mouse_move(120 + i, 90, Modifiers::default(), false);
            std::thread::sleep(Duration::from_millis(1200));
            page.send_mouse_move(0, 0, Modifiers::default(), true);
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(shows([0, 255, 0]));
        ctx.set_output_source(0, None);
    }
    drop(ctx);
    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");
}
