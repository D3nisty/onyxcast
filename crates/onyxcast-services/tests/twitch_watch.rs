//! Reads and moderates other channels' chats on the mock server
//! (`docs/concept.md` §5.43), so it is ignored by default. Start
//! `node tools/twitch-mock.mjs` afresh, set
//! `ONYXCAST_TWITCH_MOCK=http://127.0.0.1:8099`, then:
//!
//!     cargo test -p onyxcast-services --test twitch_watch -- --ignored
//!
//! Without the variable it does nothing: it never talks to the real Twitch.
#![cfg(debug_assertions)]

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use onyxcast_services::{
    ActionError, Connection, ModRequest, ModUpdate, ModeChange, NoteKind, Service, ServiceEvent,
    Twitch, TwitchUpdate, WatchChat, WatchNews, WatchRequest, WatchState,
};

const GRACE: &str = "2000";
const ADA: &str = "2001";
const DENNIS: &str = "3001";
const BARBARA: &str = "3002";

/// The first event `pick` takes, within half a minute.
fn wait<T>(rx: &Receiver<ServiceEvent>, mut pick: impl FnMut(ServiceEvent) -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let event = rx.recv_timeout(left).expect("the event came in time");
        if let Some(found) = pick(event) {
            return found;
        }
    }
}

fn news<T>(rx: &Receiver<ServiceEvent>, mut pick: impl FnMut(WatchNews) -> Option<T>) -> T {
    wait(rx, |e| match e {
        ServiceEvent::Watch(news) => pick(news),
        ServiceEvent::Chat(chat) => panic!("“{}” came as the streamer's own chat", chat.text),
        ServiceEvent::Moderation(ModUpdate::Held(_) | ModUpdate::Done(..)) => {
            panic!("another chat's news came as the streamer's own")
        }
        _ => None,
    })
}

/// Asks the mock for `/mock/<path>`; returns its answer.
fn mock(path: &str) -> String {
    let base = std::env::var("ONYXCAST_TWITCH_MOCK").unwrap();
    let address = base.trim_end_matches('/').strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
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

fn reads(channel: &str, moderator: bool) -> WatchChat {
    WatchChat {
        channel: channel.into(),
        moderator,
    }
}

fn start() -> (Twitch, Receiver<ServiceEvent>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let events = std::sync::Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    let secrets = onyxcast_services::twitch_mock_secrets().unwrap();
    (Twitch::start("", secrets, events), rx)
}

fn connected(rx: &Receiver<ServiceEvent>) {
    wait(rx, |e| {
        matches!(
            e,
            ServiceEvent::Connection(Service::Twitch, Connection::Connected { .. })
        )
        .then_some(())
    });
}

#[test]
#[ignore = "needs tools/twitch-mock.mjs"]
fn watches_and_moderates_other_channels() {
    if onyxcast_services::twitch_mock_secrets().is_none() {
        eprintln!("ONYXCAST_TWITCH_MOCK is not set: skipped");
        return;
    }
    onyxcast_services::init_tls();
    mock("set?before_watching=0&before_moderation=0");
    mock("set?in=grace&slow=30");
    let (twitch, rx) = start();
    connected(&rx);
    let state = |wanted: &str| {
        news(&rx, |n| match n {
            WatchNews::State { channel, state } if channel == wanted => {
                (state != WatchState::Connecting).then_some(state)
            }
            _ => None,
        })
    };
    let chat = |of: &str, text: &str| {
        news(&rx, |n| match n {
            WatchNews::Chat {
                channel, message, ..
            } if message.text == text => {
                assert_eq!(channel, of);
                Some(message)
            }
            _ => None,
        })
    };
    let update = |of: &str| {
        news(&rx, |n| match n {
            WatchNews::Moderation { channel, update } if channel == of => Some(update),
            _ => None,
        })
    };
    let until = |of: &str, wanted: &ModUpdate| while update(of) != *wanted {};
    let done = |of: &str, request: ModRequest| {
        twitch.watch(WatchRequest::Moderate {
            channel: of.into(),
            request: request.clone(),
        });
        news(&rx, |n| match n {
            WatchNews::Moderation {
                channel,
                update: ModUpdate::Done(what, result),
            } if channel == of && what == request => Some(result),
            _ => None,
        })
    };

    // The lists: who is live, the most watched first, and who may be moderated.
    twitch.watch(WatchRequest::Channels);
    let moderated = news(&rx, |n| match n {
        WatchNews::Moderated(list) => Some(list),
        _ => None,
    });
    let names: Vec<_> = moderated.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Grace", "Linus"]);
    assert!(
        moderated
            .iter()
            .all(|c| c.picture.starts_with("https://static-cdn.jtvnw.net/"))
    );
    assert_eq!(moderated[0].live.as_ref().unwrap().viewers, 1234);
    assert_eq!(moderated[1].live, None);
    let followed = news(&rx, |n| match n {
        WatchNews::Followed(list) => Some(list),
        _ => None,
    });
    let viewers: Vec<_> = (followed.iter())
        .map(|c| c.live.as_ref().unwrap().viewers)
        .collect();
    assert_eq!(viewers, [25310, 1234, 312, 87], "offline ones are left out");
    assert_eq!(followed[1].live.as_ref().unwrap().category, "Minecraft");

    let find = |name: &str| {
        twitch.watch(WatchRequest::Find(name.into()));
        news(&rx, |n| match n {
            WatchNews::Found(found) => Some(found),
            _ => None,
        })
    };
    assert_eq!(find("https://www.twitch.tv/Ada").unwrap().id, ADA);
    assert_eq!(find("mock_streamer").unwrap().id, "1000", "the own one too");
    assert!(
        find("nobody_here")
            .unwrap_err()
            .to_string()
            .contains("no Twitch channel")
    );
    assert!(find("not a name!").is_err());

    // Two chats at once, one of them as a moderator.
    twitch.watch(WatchRequest::Chats(vec![
        reads(GRACE, true),
        reads(ADA, false),
    ]));
    assert_eq!(state(GRACE), WatchState::Reading);
    let ModUpdate::Modes(modes) = update(GRACE) else {
        panic!("the modes come first");
    };
    assert_eq!(modes.slow, Some(30));
    assert_eq!(update(GRACE), ModUpdate::Shield(false));
    assert_eq!(state(ADA), WatchState::Reading);
    assert!(matches!(update(ADA), ModUpdate::Modes(_)));
    mock("chat?in=grace&from=ada&text=hello");
    let hello = chat(GRACE, "hello");
    mock("chat?in=ada&from=grace&text=there");
    let there = chat(ADA, "there");
    // The own chat stays what it was.
    mock("chat?from=ada&text=mine");
    let mine = wait(&rx, |e| match e {
        ServiceEvent::Chat(chat) => Some(chat.text),
        ServiceEvent::Watch(WatchNews::Chat { .. }) => panic!("the own chat came as another's"),
        _ => None,
    });
    assert_eq!(mine, "mine");

    // What stands beside the messages, with and without one.
    let noted = |of: &str| {
        news(&rx, |n| match n {
            WatchNews::Chat {
                channel,
                message,
                note: Some(note),
            } if channel == of => Some((note, message)),
            _ => None,
        })
    };
    mock("notice?in=ada&from=grace&kind=watch_streak&amount=5&points=450&text=hey");
    let (note, message) = noted(ADA);
    assert_eq!(note.kind, NoteKind::Points);
    assert!(note.text.starts_with("Grace has watched 5 streams"));
    assert_eq!(
        (message.user.as_str(), message.text.as_str()),
        ("Grace", "hey")
    );
    // The gifts of one notice don't have a line each.
    mock("notice?in=ada&from=grace&kind=community_sub_gift&amount=3");
    let (note, message) = noted(ADA);
    assert_eq!(note.text, "Grace gifted 3 Tier 1 subs");
    assert_eq!(message.text, "");
    mock("chat?in=ada&from=grace&text=look&highlighted=1");
    let (note, message) = noted(ADA);
    assert_eq!(
        (note.kind, message.text.as_str()),
        (NoteKind::Points, "look")
    );

    // Moderating where the user may, and where they may not.
    let delete = ModRequest::DeleteMessage(hello.id.clone());
    twitch.watch(WatchRequest::Moderate {
        channel: GRACE.into(),
        request: delete,
    });
    until(GRACE, &ModUpdate::MessageDeleted { id: hello.id });
    let refused = done(ADA, ModRequest::DeleteMessage(there.id));
    assert!(refused.unwrap_err().to_string().contains("not a moderator"));
    let user_id = hello.user_id;
    let timeout = ModRequest::Timeout {
        user_id: user_id.clone(),
        seconds: 60,
    };
    assert_eq!(done(GRACE, timeout), Ok(()));
    assert_eq!(done(GRACE, ModRequest::Unban { user_id }), Ok(()));
    let slow = ModRequest::SetMode(ModeChange::Slow(None));
    assert_eq!(done(GRACE, slow), Ok(()));
    mock("hold?in=grace&from=ada&text=rude");
    let held = loop {
        if let ModUpdate::Held(held) = update(GRACE) {
            break held;
        }
    };
    let decide = ModRequest::Decide {
        id: held.id,
        allow: true,
    };
    assert_eq!(done(GRACE, decide), Ok(()));
    chat(GRACE, "rude");

    // Writing there, and where nobody lets the user.
    let send = |channel: &str, text: &str| {
        twitch.watch(WatchRequest::Send {
            channel: channel.into(),
            text: text.into(),
        });
    };
    send(ADA, "from me");
    assert_eq!(chat(ADA, "from me").user_id, "1000");
    send(DENNIS, "anyone?");
    let (channel, error) = news(&rx, |n| match n {
        WatchNews::NotSent { channel, error } => Some((channel, error)),
        _ => None,
    });
    assert_eq!(channel, DENNIS);
    assert!(error.to_string().contains("not permitted"), "{error}");

    // One leaves, one joins that can't be read; what was open stays open.
    twitch.watch(WatchRequest::Chats(vec![
        reads(GRACE, true),
        reads(BARBARA, false),
    ]));
    assert!(matches!(state(BARBARA), WatchState::Refused(_)));
    assert!(
        !mock("subscriptions").contains("in 2001"),
        "Ada's chat is left"
    );
    mock("chat?in=ada&from=grace&text=unheard");
    mock("chat?in=grace&from=ada&text=heard");
    chat(GRACE, "heard");

    // The connection is lost: it comes back with the same chats.
    mock("set?drop=1");
    let lost = news(&rx, |n| match n {
        WatchNews::State { state, .. } => Some(state),
        _ => None,
    });
    assert!(matches!(lost, WatchState::Retrying(_)));
    while state(GRACE) != WatchState::Reading {}
    mock("chat?in=grace&from=ada&text=again");
    chat(GRACE, "again");

    // Nothing to read: the connection is closed, the own one stays.
    twitch.watch(WatchRequest::Chats(Vec::new()));
    let end = Instant::now() + Duration::from_secs(10);
    while mock("subscriptions").contains("in 2000") {
        assert!(Instant::now() < end, "still connected");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(twitch);

    // A login from before: names can be looked up, the lists can't be read.
    mock("set?before_watching=1");
    let (twitch, rx) = start();
    let access = wait(&rx, |e| match e {
        ServiceEvent::Twitch(TwitchUpdate::Access(access)) => Some(access),
        _ => None,
    });
    assert!(!access.lists_channels() && access.moderates());
    twitch.watch(WatchRequest::Channels);
    let error = news(&rx, |n| match n {
        WatchNews::NoChannels(error) => Some(error),
        _ => None,
    });
    assert_eq!(error, ActionError::MissingScope);
    mock("set?before_watching=0");
}
