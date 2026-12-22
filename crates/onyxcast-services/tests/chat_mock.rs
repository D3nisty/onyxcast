//! Runs the YouTube and Kick connections against the mock server on this PC
//! (`docs/concept.md` §5.6), so it is ignored by default. Start
//! `node tools/chat-mock.mjs`, set `ONYXCAST_CHAT_MOCK=http://127.0.0.1:8098`,
//! then:
//!
//!     cargo test -p onyxcast-services --test chat_mock -- --ignored --test-threads=1
//!
//! Without the variable it does nothing: it never talks to the real ones.
#![cfg(debug_assertions)]

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use onyxcast_services::{
    Activity, ChatLink, ChatMessage, Connection, EventSink, Kick, SecretKey, SecretStore, Service,
    ServiceEvent, YouTube,
};

#[derive(Default)]
struct Memory(Mutex<HashMap<SecretKey, String>>);

impl SecretStore for Memory {
    fn load(&self, key: SecretKey) -> Option<String> {
        self.0.lock().unwrap().get(&key).cloned()
    }

    fn store(&self, key: SecretKey, value: &str) {
        self.0.lock().unwrap().insert(key, value.to_owned());
    }
}

impl Memory {
    fn is_empty(&self) -> bool {
        self.0.lock().unwrap().values().all(String::is_empty)
    }
}

/// Asks the mock for `/mock/<path>`.
fn mock(path: &str) -> String {
    let base = std::env::var("ONYXCAST_CHAT_MOCK").unwrap();
    let address = base.trim_end_matches('/').strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    let path = path.replace(' ', "%20");
    write!(
        stream,
        "GET /mock/{path} HTTP/1.1\r\nHost: mock\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    answer
}

struct Events(Receiver<ServiceEvent>);

impl Events {
    /// The first event `pick` takes, within half a minute.
    fn wait<T>(&self, what: &str, pick: impl Fn(&ServiceEvent) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let event = (self.0.recv_timeout(left)).unwrap_or_else(|_| panic!("no {what} came"));
            if let Some(found) = pick(&event) {
                return found;
            }
        }
    }

    fn chat(&self) -> ChatMessage {
        self.wait("message", |e| match e {
            ServiceEvent::Chat(message) => Some(message.clone()),
            _ => None,
        })
    }

    fn activity(&self) -> Activity {
        self.wait("activity", |e| match e {
            ServiceEvent::Activity(activity) => Some(activity.clone()),
            _ => None,
        })
    }

    fn link(&self, what: &str, is: impl Fn(&ChatLink) -> bool) -> ChatLink {
        self.wait(what, |e| match e {
            ServiceEvent::ChatLink(_, link) if is(link) => Some(link.clone()),
            _ => None,
        })
    }

    fn connection(&self, what: &str, is: impl Fn(&Connection) -> bool) -> Connection {
        self.wait(what, |e| match e {
            ServiceEvent::Connection(_, state) if is(state) => Some(state.clone()),
            _ => None,
        })
    }

    fn problem(&self) -> String {
        self.wait("problem", |e| match e {
            ServiceEvent::Problem(_, text) => Some(text.clone()),
            _ => None,
        })
    }

    /// No message comes for `time`.
    fn silent(&self, time: Duration) {
        let end = Instant::now() + time;
        while let Ok(event) = self
            .0
            .recv_timeout(end.saturating_duration_since(Instant::now()))
        {
            assert!(
                !matches!(event, ServiceEvent::Chat(_) | ServiceEvent::Activity(_)),
                "{event:?}"
            );
        }
    }
}

/// The mock from the start, or `None` without one.
fn start() -> Option<(Arc<Memory>, EventSink, Events)> {
    if std::env::var_os("ONYXCAST_CHAT_MOCK").is_none() {
        eprintln!("ONYXCAST_CHAT_MOCK is not set: skipped");
        return None;
    }
    onyxcast_services::init_tls();
    mock("reset");
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let sink = Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    Some((Arc::default(), sink, Events(rx)))
}

#[test]
#[ignore = "needs tools/chat-mock.mjs"]
fn youtube_against_the_mock() {
    let Some((secrets, sink, events)) = start() else {
        return;
    };
    // Off without a Client ID, and the login needs the secret.
    let off = YouTube::start("", false, secrets.clone(), sink.clone());
    events.connection("off", |c| *c == Connection::Off);
    off.login();
    events.connection("no Client ID", |c| matches!(c, Connection::Failed { .. }));
    drop(off);
    let youtube = YouTube::start("mock-client", false, secrets.clone(), sink);
    youtube.login();
    events.connection("no secret", |c| matches!(c, Connection::Failed { .. }));
    secrets.store(SecretKey::YouTubeClientSecret, "mock-secret");

    // A declined login, a cancelled one, and one that works.
    mock("set?approve=deny");
    youtube.login();
    events.connection("declined", |c| matches!(c, Connection::Failed { .. }));
    mock("set?approve=1");
    youtube.login();
    let code = events.connection("code", |c| matches!(c, Connection::Authorizing { .. }));
    assert!(matches!(code, Connection::Authorizing { code, .. } if code == "MOCK-CODE"));
    youtube.logout();
    events.connection("off", |c| *c == Connection::Off);
    // Only cancelled: the secret is still there.
    assert!(!secrets.is_empty());
    youtube.login();
    let connected = events.connection("login", |c| matches!(c, Connection::Connected { .. }));
    assert_eq!(
        connected,
        Connection::Connected {
            account: "Mock Channel".into()
        }
    );
    events.link("waiting", |l| *l == ChatLink::WaitingForStream);

    // Nothing is asked for while nobody streams, and nothing is sent.
    youtube.send_chat("too early");
    assert!(events.problem().contains("not sent"));
    assert!(!mock("log").contains("liveChat"));

    // The chat opens with the stream; the last messages come along, but
    // none from long ago.
    mock("chat?on=youtube&user=Old&text=yesterday&late=90000");
    mock("chat?on=youtube&user=Ada&text=just now&role=mod");
    youtube.set_live(true);
    events.link("open chat", |l| *l == ChatLink::Reading);
    let first = events.chat();
    assert_eq!(
        (first.user.as_str(), first.text.as_str()),
        ("Ada", "just now")
    );
    assert_eq!(first.service, Service::YouTube);
    assert_eq!(first.badges[0].name, "moderator");

    // Messages come as they are written, not once the stream is cut off.
    let sent = Instant::now();
    mock("chat?on=youtube&user=Bo&text=hello&twice=1");
    assert_eq!(events.chat().text, "hello");
    assert!(
        sent.elapsed() < Duration::from_secs(3),
        "{:?}",
        sent.elapsed()
    );
    events.silent(Duration::from_millis(500));

    // Sent messages come back with the others.
    youtube.send_chat("  hi all ");
    let own = events.chat();
    assert_eq!(
        (own.user.as_str(), own.text.as_str()),
        ("Mock Channel", "hi all")
    );
    youtube.send_chat(&"x".repeat(201));
    assert!(events.problem().contains("200"));

    for (kind, summary) in [
        ("superchat&amount=5", "Ada sent a Super Chat: €5.00"),
        ("sticker&amount=2", "Ada sent a Super Chat: €2.00"),
        ("member&text=Gold", "Ada became a member (Gold)"),
        ("milestone&amount=12", "Ada has been a member for 12 months"),
        ("gift&amount=5", "Ada gifted 5 memberships"),
    ] {
        mock(&format!("event?on=youtube&kind={kind}"));
        assert_eq!(events.activity().summary(), summary);
    }

    // Across a cut and new tokens, no message is lost or doubled.
    mock("set?expire=1&drop=1");
    mock("chat?on=youtube&text=after the cut");
    assert_eq!(events.chat().text, "after the cut");
    events.silent(Duration::from_secs(1));

    // Trouble shows and passes by itself.
    mock("set?fail=/liveChat/messages/stream:503:backendError&drop=1");
    events.link("trouble", |l| matches!(l, ChatLink::Interrupted { .. }));
    mock("chat?on=youtube&text=back again");
    assert_eq!(events.chat().text, "back again");

    // The broadcast ends; the next one is looked for.
    mock("set?chat=ended");
    events.link("search", |l| *l == ChatLink::Searching);
    youtube.set_live(false);
    events.link("waiting", |l| *l == ChatLink::WaitingForStream);

    // On request, without a stream: once without a broadcast, once with.
    mock("set?chat=on&broadcast=0");
    youtube.open_chat();
    assert!(events.problem().contains("No running broadcast"));
    mock("set?broadcast=1");
    youtube.open_chat();
    events.link("open chat", |l| *l == ChatLink::Reading);
    youtube.close_chat();
    events.link("waiting", |l| *l == ChatLink::WaitingForStream);
    mock("chat?on=youtube&text=nobody reads this");
    events.silent(Duration::from_secs(1));

    // A chat that is turned off, and a quota used up.
    mock("set?chat=off");
    youtube.open_chat();
    events.link("no chat", |l| matches!(l, ChatLink::Unavailable { .. }));
    mock("set?chat=on&quota=1");
    youtube.open_chat();
    events.link("no quota", |l| matches!(l, ChatLink::QuotaUsed { .. }));
    assert!(events.problem().contains("quota"));
    let asked = mock("log").matches("GET /youtube").count();
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(mock("log").matches("GET /youtube").count(), asked);

    // A login withdrawn at Google.
    mock("set?quota=0&revoke=youtube");
    youtube.open_chat();
    events.connection("lost login", |c| matches!(c, Connection::Failed { .. }));

    // Disconnecting deletes everything stored.
    mock("reset");
    youtube.login();
    events.connection("login", |c| matches!(c, Connection::Connected { .. }));
    youtube.logout();
    events.connection("off", |c| *c == Connection::Off);
    assert!(secrets.is_empty());
    assert!(mock("log").contains("/google/revoke"));
}

/// Where Google doesn't stream the chat, it is asked for every few seconds,
/// never faster than the server allows.
#[test]
#[ignore = "needs tools/chat-mock.mjs"]
fn youtube_falls_back_to_asking() {
    let Some((secrets, sink, events)) = start() else {
        return;
    };
    secrets.store(SecretKey::YouTubeClientSecret, "mock-secret");
    secrets.store(SecretKey::YouTubeRefreshToken, "mock-google-refresh");
    mock("set?stream=none&interval=12000");
    let youtube = YouTube::start("mock-client", true, secrets, sink);
    events.link("open chat", |l| *l == ChatLink::Reading);
    let asked = Instant::now();
    mock("chat?on=youtube&text=asked for");
    assert_eq!(events.chat().text, "asked for");
    let after = asked.elapsed();
    assert!(after > Duration::from_secs(10), "{after:?}");
    let closing = Instant::now();
    drop(youtube);
    assert!(closing.elapsed() < Duration::from_secs(2));
}

#[test]
#[ignore = "needs tools/chat-mock.mjs"]
fn kick_against_the_mock() {
    let Some((secrets, sink, events)) = start() else {
        return;
    };
    secrets.store(SecretKey::KickClientSecret, "mock-secret");
    let kick = Kick::start("mock-client", false, secrets.clone(), sink);
    let login = || {
        kick.login();
        let state = events.connection("page", |c| matches!(c, Connection::Authorizing { .. }));
        let Connection::Authorizing { uri, .. } = state else {
            unreachable!()
        };
        assert!(onyxcast_services::visit_mock(&uri));
    };
    mock("set?kick_login=deny");
    login();
    events.connection("declined", |c| matches!(c, Connection::Failed { .. }));
    mock("set?kick_login=ok");
    login();
    let connected = events.connection("login", |c| matches!(c, Connection::Connected { .. }));
    assert_eq!(
        connected,
        Connection::Connected {
            account: "mock_kicker".into()
        }
    );
    events.link("sending", |l| *l == ChatLink::SendOnly);

    // Without a tunnel: a message shows once it is sent, and the port is free.
    kick.send_chat("hello kick");
    let own = events.chat();
    assert_eq!(
        (own.user.as_str(), own.text.as_str()),
        ("mock_kicker", "hello kick")
    );
    assert_eq!(own.service, Service::Kick);
    let port = (std::net::Ipv4Addr::LOCALHOST, onyxcast_services::KICK_PORT);
    assert!(TcpStream::connect_timeout(&port.into(), Duration::from_secs(1)).is_err());

    // Webhooks turned off in the Kick app.
    mock("set?kick_hooks=0");
    kick.set_receive(true);
    let failed = events.link("refusal", |l| matches!(l, ChatLink::ReceiveFailed { .. }));
    assert!(matches!(failed, ChatLink::ReceiveFailed { reason } if reason.contains("webhooks")));
    kick.set_receive(false);
    mock("set?kick_hooks=1");
    kick.set_receive(true);
    events.link("subscriptions", |l| *l == ChatLink::WaitingForEvents);

    // Forged ones count for nothing.
    assert!(mock("chat?on=kick&text=forged&bad=1").contains("401"));
    mock("chat?on=kick&user=Bo&text=hey [emote:37226:KEKW]&role=mod&twice=1");
    events.link("first event", |l| *l == ChatLink::Reading);
    let chat = events.chat();
    assert_eq!((chat.user.as_str(), chat.text.as_str()), ("Bo", "hey KEKW"));
    assert_eq!(chat.badges[0].name, "moderator");
    mock("chat?on=kick&text=hours ago&late=7200");
    // Kick's copy of a message sent from here comes too.
    kick.send_chat("only once");
    assert_eq!(events.chat().text, "only once");
    events.silent(Duration::from_secs(1));

    for (kind, summary) in [
        ("follow", "Ada followed"),
        ("sub", "Ada subscribed"),
        ("renewal&amount=3", "Ada resubscribed for 3 months"),
        ("gift&amount=5&anonymous=1", "Anonymous gifted 5 subs"),
        ("kicks&amount=500", "Ada sent 500 KICKs"),
    ] {
        mock(&format!("event?on=kick&kind={kind}"));
        assert_eq!(events.activity().summary(), summary);
    }

    // New tokens; the old refresh token is used up by then.
    mock("set?expire=1");
    kick.send_chat("one");
    assert_eq!(events.chat().text, "one");
    mock("set?expire=1");
    kick.send_chat("two");
    assert_eq!(events.chat().text, "two");
    mock("set?fail=/chat:429");
    kick.send_chat("three");
    assert!(events.problem().contains("pause"));

    // Disconnecting ends the events and deletes everything stored.
    kick.logout();
    events.connection("off", |c| *c == Connection::Off);
    assert!(secrets.is_empty());
    assert!(mock("state").contains("\"hooks\":[]"));
    assert!(TcpStream::connect_timeout(&port.into(), Duration::from_secs(1)).is_err());
}
