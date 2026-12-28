//! The page with a video viewers asked for, over the scenes: it shows where
//! it should, moves with its settings and goes away. This test serves the
//! page itself, and it is silent. Needs a Direct3D 11 GPU, so it is ignored
//! by default:
//!
//!     cargo test -p onyxcast-core --test video_page -- --ignored

#![cfg(any(windows, target_os = "macos"))]

#[path = "../../onyxcast-obs/tests/main_thread/mod.rs"]
mod main_thread;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioSettings, ClipLook, ClipPlace, Command, Core, CoreConfig,
    Event,
};

/// Serves a green page.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut request = [0; 8192];
                if stream.read(&mut request).unwrap_or(0) == 0 {
                    return;
                }
                let page = "<body style='background: #00ff00'>";
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{page}",
                    page.len()
                );
            });
        }
    });
    address
}

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    ready: bool,
    notices: Vec<String>,
}

impl App {
    #[track_caller]
    fn until(&mut self, what: &str, is: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !is(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Event::Failed(err)) => panic!("core failed: {err}"),
                Ok(Event::Ready { .. }) => self.ready = true,
                Ok(Event::Notice(text)) => self.notices.push(text),
                Ok(_) => {}
                Err(_) => panic!("not so: {what}; {:?}", self.notices),
            }
        }
    }

    /// The colour at a place in the program, from 0 to 1.
    #[track_caller]
    fn color(&mut self, (x, y): (f32, f32)) -> [u8; 3] {
        self.notices.clear();
        self.core.send(Command::Screenshot);
        let saved = "Screenshot saved to ";
        self.until("a screenshot", |a| {
            a.notices.iter().any(|n| n.starts_with(saved))
        });
        let path = self.notices.iter().find_map(|n| n.strip_prefix(saved));
        let picture = image::open(path.unwrap()).unwrap().to_rgb8();
        let (width, height) = picture.dimensions();
        let at = |share: f32, size: u32| (share * size as f32) as u32;
        picture.get_pixel(at(x, width), at(y, height)).0
    }

    /// Waits until the picture is green there, or black.
    #[track_caller]
    fn becomes(&mut self, green: bool, at: (f32, f32)) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let [r, g, b] = self.color(at);
            if r < 40 && b < 40 && (g > 215) == green && (g < 40) != green {
                return;
            }
            assert!(Instant::now() < deadline, "{at:?} is {r} {g} {b}");
            // Another second for another file name.
            std::thread::sleep(Duration::from_millis(1100));
        }
    }
}

fn main() {
    // Pages need the main thread on a Mac.
    main_thread::run(
        "a_page_over_the_scenes",
        || (),
        |()| (),
        a_page_over_the_scenes,
    );
}

fn a_page_over_the_scenes((): ()) {
    let folder = std::env::temp_dir().join(format!("onyxcast-video-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut audio = AudioSettings::default();
    for channel in AudioChannel::ALL {
        audio.set_device(channel, AUDIO_DISABLED);
    }
    let (tx, rx) = mpsc::channel();
    let config = CoreConfig {
        plugin_config_dir: Some(folder.join("plugin-config")),
        recordings_dir: folder.clone(),
        audio,
        mixer_filters: None,
        ..CoreConfig::default()
    };
    let core = Core::spawn(config, move |event| {
        let _ = tx.send(event);
    })
    .unwrap();
    let mut app = App {
        core,
        rx,
        ready: false,
        notices: Vec::new(),
    };
    app.until("ready", |a| a.ready);

    let look = |place| ClipLook {
        place,
        volume: 0.5,
        heard: false,
    };
    let (top_right, bottom_left) = ((0.75, 0.25), (0.25, 0.75));
    app.core
        .send(Command::SetVideoLook(look(ClipPlace::TopRight)));
    app.core.send(Command::ShowVideoPage(Some(serve())));
    app.becomes(true, top_right);
    app.becomes(false, bottom_left);

    // While it is there.
    app.core
        .send(Command::SetVideoLook(look(ClipPlace::BottomLeft)));
    app.becomes(true, bottom_left);
    app.becomes(false, top_right);

    // Another one takes its place, and then it goes.
    app.core.send(Command::ShowVideoPage(Some(serve())));
    app.becomes(true, bottom_left);
    app.core.send(Command::ShowVideoPage(None));
    app.becomes(false, bottom_left);

    // Also while one shows.
    app.core.send(Command::ShowVideoPage(Some(serve())));
    app.becomes(true, bottom_left);
    app.core.shutdown();
    // The browser may still hold on to its own files for a moment.
    let _ = std::fs::remove_dir_all(folder);
}
