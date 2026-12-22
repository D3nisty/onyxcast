//! Talks to the built program with `--simulate`, as Onyxcast does.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Helper {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    seen: Vec<Value>,
}

impl Helper {
    fn start(arguments: &[&str], control: Option<&Path>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_onyxcast-sony-camera"));
        command.args(arguments);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        if let Some(control) = control {
            command.env("ONYXCAST_CAMERA_SIM_CONTROL", control);
        }
        let mut child = command.spawn().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = sender.send(serde_json::from_str(&line).unwrap());
            }
        });
        Self {
            stdin: child.stdin.take(),
            child,
            lines,
            seen: Vec::new(),
        }
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn wait(&mut self, what: &str, fits: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let Ok(line) = self.lines.recv_timeout(left) else {
                panic!("no {what} in {:#?}", self.seen);
            };
            self.seen.push(line.clone());
            if fits(&line) {
                return line;
            }
        }
    }

    fn reply(&mut self, id: u64) -> Value {
        self.wait("reply", |m| m["id"] == id)
    }

    fn property(&mut self, id: &str, fits: impl Fn(&Value) -> bool) -> Value {
        let find = |m: &Value| {
            let changed = m["changed"].as_array()?;
            changed.iter().find(|p| p["id"] == id && fits(p)).cloned()
        };
        let line = self.wait(id, |m| find(m).is_some());
        find(&line).unwrap()
    }

    fn connect_usb(&mut self) {
        self.send(
            json!({"id": 1, "cmd": "connect", "camera": "c", "target": {"key": "usb:SIM0001"}}),
        );
        assert_eq!(self.reply(1)["ok"], true);
    }

    fn set(&mut self, id: u64, property: &str, value: &str) -> Value {
        self.send(
            json!({"id": id, "cmd": "set", "camera": "c", "property": property, "value": value}),
        );
        self.reply(id)
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn control(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, "").unwrap();
    path
}

#[test]
fn says_hello_and_ends_with_stdin() {
    let mut helper = Helper::start(&["--simulate"], None);
    let hello = helper.wait("hello", |m| m["event"] == "hello");
    assert_eq!(
        (&hello["protocol"], &hello["simulated"]),
        (&json!(1), &json!(true))
    );
    drop(helper.stdin.take());
    let end = Instant::now() + Duration::from_secs(5);
    while helper.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end, "still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(not(feature = "sdk"))]
#[test]
fn without_the_library_it_says_so() {
    let mut helper = Helper::start(&[], None);
    let hello = helper.wait("hello", |m| m["event"] == "hello");
    assert_eq!(hello["library"], Value::Null);
    helper.send(json!({"id": 1, "cmd": "search"}));
    assert_eq!(helper.reply(1)["error"], "no_library");
}

#[test]
fn finds_connects_and_sets() {
    let mut helper = Helper::start(&["--simulate"], None);
    helper.send(json!({"id": 9, "cmd": "search"}));
    let found = helper.reply(9);
    assert_eq!(found["cameras"].as_array().unwrap().len(), 2);
    assert_eq!(found["cameras"][0]["connection"], "usb");

    helper.connect_usb();
    let aperture = helper.property("aperture", |_| true);
    assert_eq!(aperture["value"], "2.8");
    assert!(aperture["values"].as_array().unwrap().contains(&json!("4")));

    assert_eq!(helper.set(2, "aperture", "4")["ok"], true);
    assert_eq!(helper.set(3, "aperture", "4.2")["error"], "refused");
    assert_eq!(helper.set(4, "sharpness", "1")["error"], "unknown_property");
    // Offered, but the camera ignores it.
    assert_eq!(helper.set(5, "iso", "25600")["error"], "refused");

    // The mode decides what can be set.
    assert_eq!(helper.set(6, "exposure_mode", "p")["ok"], true);
    assert_eq!(helper.set(7, "aperture", "8")["error"], "refused");
}

#[test]
fn acts() {
    let mut helper = Helper::start(&["--simulate"], None);
    helper.connect_usb();
    helper.send(json!({"id": 2, "cmd": "act", "camera": "c", "action": "record", "value": 1}));
    helper.property("recording", |p| p["value"] == "yes");
    helper.send(json!({"id": 3, "cmd": "act", "camera": "c", "action": "autofocus", "value": 1}));
    helper.property("autofocus", |p| p["value"] == "on");
    helper.send(json!({"id": 4, "cmd": "act", "camera": "c", "action": "zoom", "value": 99}));
    helper.property("zoom", |p| p["value"] == "8");
    helper.property("zoom_position", |_| true);
    helper.send(json!({"id": 5, "cmd": "act", "camera": "c", "action": "zoom", "value": 0}));
    helper.property("zoom", |p| p["value"] == "0");
    // Autofocus is on, so the focus can't be moved by hand.
    helper.send(json!({"id": 6, "cmd": "act", "camera": "c", "action": "focus", "value": 1}));
    assert_eq!(helper.reply(6)["error"], "refused");
    assert_eq!(helper.set(7, "focus_mode", "mf")["ok"], true);
    helper.send(json!({"id": 8, "cmd": "act", "camera": "c", "action": "focus", "value": 1}));
    assert_eq!(helper.reply(8)["ok"], true);
}

#[test]
fn a_network_camera_wants_fingerprint_and_login() {
    let mut helper = Helper::start(&["--simulate"], None);
    let mut target = json!({"address": "192.0.2.10", "model": "ILME-FX3", "login": true, "user": "admin", "password": "wrong"});
    helper.send(json!({"id": 1, "cmd": "fingerprint", "target": target}));
    let fingerprint = helper.reply(1)["fingerprint"].clone();
    helper.send(json!({"id": 2, "cmd": "connect", "camera": "c", "target": target}));
    assert_eq!(helper.reply(2)["error"], "fingerprint");
    target["fingerprint"] = fingerprint;
    helper.send(json!({"id": 3, "cmd": "connect", "camera": "c", "target": target}));
    assert_eq!(helper.reply(3)["error"], "login");
    target["password"] = "secret".into();
    helper.send(json!({"id": 4, "cmd": "connect", "camera": "c", "target": target}));
    assert_eq!(helper.reply(4)["ok"], true);
    target["address"] = "192.0.2.66".into();
    helper.send(json!({"id": 5, "cmd": "connect", "camera": "d", "target": target}));
    assert_eq!(helper.reply(5)["error"], "rejected");
}

#[test]
fn unplugging_is_reported() {
    let control = control("unplug.txt");
    let mut helper = Helper::start(&["--simulate"], Some(&control));
    helper.connect_usb();
    std::fs::write(&control, "unplug").unwrap();
    let gone = helper.wait("disconnected", |m| m["state"] == "disconnected");
    assert_eq!(gone["error"], "lost");
    helper
        .send(json!({"id": 2, "cmd": "connect", "camera": "c", "target": {"key": "usb:SIM0001"}}));
    assert_eq!(helper.reply(2)["error"], "not_found");
    std::fs::write(&control, "").unwrap();
    std::thread::sleep(Duration::from_millis(400));
    helper.connect_usb();
}
