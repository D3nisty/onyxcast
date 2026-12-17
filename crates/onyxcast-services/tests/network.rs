//! Talks to the real services without an account, so it is ignored by
//! default:
//!
//!     cargo test -p onyxcast-services --test network -- --ignored

use std::sync::{Arc, Mutex};
use std::time::Duration;

use onyxcast_services::{Connection, SecretKey, SecretStore, Service, ServiceEvent, Twitch};

#[derive(Default)]
struct Memory(Mutex<Vec<(SecretKey, String)>>);

impl SecretStore for Memory {
    fn load(&self, key: SecretKey) -> Option<String> {
        let list = self.0.lock().unwrap();
        list.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
    }
    fn store(&self, key: SecretKey, value: &str) {
        let mut list = self.0.lock().unwrap();
        list.retain(|(k, _)| *k != key);
        if !value.is_empty() {
            list.push((key, value.to_owned()));
        }
    }
}

/// TLS works and Twitch answers: a made-up Client ID is refused with a
/// readable reason instead of a connection error.
#[test]
#[ignore = "needs the internet"]
fn twitch_refuses_an_unknown_client_id() {
    onyxcast_services::init_tls();
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let twitch = Twitch::start(
        "onyxcast-test-not-a-client-id",
        Arc::new(Memory::default()),
        Arc::new(move |e| {
            let _ = tx.lock().unwrap().send(e);
        }),
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ServiceEvent::Connection(Service::Twitch, Connection::Off)
    );
    twitch.login();
    let reason = match rx.recv_timeout(Duration::from_secs(20)).unwrap() {
        ServiceEvent::Connection(Service::Twitch, Connection::Failed { reason }) => reason,
        other => panic!("unexpected {other:?}"),
    };
    assert!(reason.starts_with("Twitch: "), "{reason}");
}
