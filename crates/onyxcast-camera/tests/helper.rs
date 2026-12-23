//! The client with the real helper and its simulated cameras. Runs only if
//! `ONYXCAST_CAMERA_SIM` names the helper's program:
//! `cargo build` in `helpers/sony-camera` makes it, no SDK needed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use onyxcast_camera::{
    CameraConfig, Client, Helper, Link, Note, Order, Program, Report, Target, View, preset_values,
};

struct Stage {
    client: Client,
    reports: Receiver<Report>,
    view: Arc<View>,
    notes: Vec<Note>,
}

impl Stage {
    fn start(path: PathBuf, control: Option<&Path>) -> Self {
        let (sender, reports) = mpsc::channel();
        let program = Program {
            path,
            arguments: vec![match control {
                Some(file) => format!("--simulate={}", file.display()),
                None => "--simulate".into(),
            }],
        };
        let report = move |report| {
            let _ = sender.send(report);
        };
        Self {
            client: Client::start(program, |_| None, report).unwrap(),
            reports,
            view: Arc::default(),
            notes: Vec::new(),
        }
    }

    fn until(&mut self, what: &str, fits: impl Fn(&Self) -> bool) {
        self.within(20, what, fits);
    }

    fn within(&mut self, seconds: u64, what: &str, fits: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(seconds);
        while !fits(self) {
            let left = end.saturating_duration_since(Instant::now());
            match self.reports.recv_timeout(left) {
                Ok(Report::View(view)) => self.view = view,
                Ok(Report::Note(note)) => self.notes.push(note),
                Err(_) => panic!("{what} didn't happen: {:#?}\n{:#?}", self.view, self.notes),
            }
        }
    }

    fn connect(&self) {
        self.client.order(Order::Cameras(vec![CameraConfig {
            id: "a".into(),
            target: Target {
                key: "usb:SIM0001".into(),
                ..Target::default()
            },
        }]));
        self.client.order(Order::Run(true));
    }

    fn link(&self) -> Option<&Link> {
        self.view.cameras.first().map(|c| &c.link)
    }

    fn value(&self, id: &str) -> Option<&str> {
        let camera = self.view.cameras.first()?;
        camera.properties.get(id)?.value.as_deref()
    }

    fn set(&self, property: &str, value: &str) {
        self.client.order(Order::Set {
            camera: "a".into(),
            property: property.into(),
            value: value.into(),
        });
    }
}

fn helper() -> Option<PathBuf> {
    let path = std::env::var_os("ONYXCAST_CAMERA_SIM").map(PathBuf::from);
    if path.is_none() {
        eprintln!("ONYXCAST_CAMERA_SIM is not set: skipped");
    }
    path
}

#[test]
fn a_missing_program_is_reported() {
    let mut stage = Stage::start(Path::new("no-such-camera-helper.exe").into(), None);
    stage.client.order(Order::Run(true));
    stage.until("missing", |s| s.view.helper == Helper::Missing);
}

#[test]
fn works_with_the_simulated_camera() {
    let Some(path) = helper() else { return };
    let mut stage = Stage::start(path, None);
    stage.connect();
    stage.client.order(Order::Search);
    stage.until("search", |s| {
        s.view.found.as_ref().is_some_and(|f| f.len() == 2)
    });
    stage.until("connection", |s| s.value("aperture") == Some("2.8"));

    let preset = preset_values(&stage.view.cameras[0].properties);
    assert_eq!(preset["shutter"], "1/50");
    assert_eq!(preset["color_temperature"], "5600");

    // Change what the others depend on, then go back with the preset.
    stage.set("white_balance", "auto");
    stage.set("exposure_mode", "p");
    stage.until("the changes", |s| {
        let camera = &s.view.cameras[0].properties;
        !camera["aperture"].writable && !camera["color_temperature"].writable
    });
    stage.client.order(Order::Apply {
        camera: "a".into(),
        preset: "Talk".into(),
        values: preset.clone(),
    });
    stage.until("the preset", |s| !s.notes.is_empty());
    assert!(
        matches!(&stage.notes[0], Note::Applied { skipped, .. } if skipped.is_empty()),
        "{:?}",
        stage.notes
    );
    assert_eq!(preset_values(&stage.view.cameras[0].properties), preset);

    stage.notes.clear();
    stage.set("iso", "25600");
    stage.until("the refusal", |s| !s.notes.is_empty());
    assert!(matches!(stage.notes[0], Note::Refused { .. }));
    stage.until("the old value", |s| s.value("iso") == Some("800"));

    stage.client.stop(Duration::from_secs(3));
}

#[test]
fn comes_back_after_a_pulled_cable_and_a_crash() {
    let Some(path) = helper() else { return };
    let control = Path::new(env!("CARGO_TARGET_TMPDIR")).join("camera-control.txt");
    std::fs::write(&control, "").unwrap();
    let mut stage = Stage::start(path, Some(&control));
    stage.connect();
    let connected = |s: &Stage| s.link() == Some(&Link::Connected);
    stage.until("connection", connected);
    std::fs::write(&control, "unplug").unwrap();
    stage.until("the loss", |s| matches!(s.link(), Some(Link::Waiting(_))));
    std::fs::write(&control, "").unwrap();
    stage.until("the camera's return", connected);
    std::fs::write(&control, "crash").unwrap();
    stage.until("the crash", |s| s.view.helper == Helper::Restarting);
    std::fs::write(&control, "").unwrap();
    stage.until("the helper's return", connected);
    stage.client.stop(Duration::from_secs(3));
}

#[test]
#[ignore = "takes most of a minute"]
fn a_hanging_helper_is_replaced() {
    let Some(path) = helper() else { return };
    let control = Path::new(env!("CARGO_TARGET_TMPDIR")).join("camera-hang.txt");
    std::fs::write(&control, "").unwrap();
    let mut stage = Stage::start(path, Some(&control));
    stage.connect();
    let connected = |s: &Stage| s.link() == Some(&Link::Connected);
    stage.until("connection", connected);
    std::fs::write(&control, "hang").unwrap();
    stage.within(60, "the end", |s| s.view.helper == Helper::Restarting);
    std::fs::write(&control, "").unwrap();
    stage.until("the helper's return", connected);

    // The app's end doesn't wait for one that hangs, either.
    std::fs::write(&control, "hang").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let start = Instant::now();
    stage.client.stop(Duration::from_millis(1500));
    assert!(start.elapsed() < Duration::from_secs(3));
}
