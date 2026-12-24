//! Moderates the mock server's chat (`docs/concept.md` §5.34), so it is
//! ignored by default. Start `node tools/twitch-mock.mjs` afresh, set
//! `ONYXCAST_TWITCH_MOCK=http://127.0.0.1:8099`, then:
//!
//!     cargo test -p onyxcast-services --test twitch_moderation -- --ignored
//!
//! Without the variable it does nothing: it never talks to the real Twitch.
#![cfg(debug_assertions)]

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use onyxcast_services::{
    ActionError, ChatMessage, ChatModes, Connection, HeldReason, ModRequest, ModUpdate, ModeChange,
    Service, ServiceEvent, Twitch, TwitchAccess, TwitchUpdate,
};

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

/// Asks the mock for `/mock/<path>`.
fn mock(path: &str) {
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
}

fn moderation(event: ServiceEvent) -> Option<ModUpdate> {
    match event {
        ServiceEvent::Moderation(update) => Some(update),
        _ => None,
    }
}

#[test]
#[ignore = "needs tools/twitch-mock.mjs"]
fn moderates_the_mocks_chat() {
    let Some(secrets) = onyxcast_services::twitch_mock_secrets() else {
        eprintln!("ONYXCAST_TWITCH_MOCK is not set: skipped");
        return;
    };
    onyxcast_services::init_tls();
    mock("set?slow=45&before_moderation=0");
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let events = std::sync::Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    let twitch = Twitch::start("", secrets, events);
    let update = || wait(&rx, moderation);
    let modes = || {
        wait(&rx, |e| match moderation(e) {
            Some(ModUpdate::Modes(modes)) => Some(modes),
            _ => None,
        })
    };
    let access = || -> TwitchAccess {
        wait(&rx, |e| match e {
            ServiceEvent::Twitch(TwitchUpdate::Access(access)) => Some(access),
            _ => None,
        })
    };
    let chat = |text: &str| -> ChatMessage {
        wait(&rx, |e| match e {
            ServiceEvent::Chat(chat) if chat.text == text => Some(chat),
            _ => None,
        })
    };
    let done = |request: ModRequest| {
        twitch.moderate(request.clone());
        wait(&rx, |e| match moderation(e) {
            Some(ModUpdate::Done(of, result)) if of == request => Some(result),
            _ => None,
        })
    };
    let why = |result: Result<(), ActionError>| result.unwrap_err().to_string();

    // The modes come by themselves after the login.
    assert!(access().moderates());
    assert_eq!(modes().slow, Some(45));
    assert_eq!(update(), ModUpdate::Shield(false));

    // Deleting: the event tells, whoever did it.
    mock("chat?from=ada&text=one");
    let one = chat("one");
    twitch.moderate(ModRequest::DeleteMessage(one.id.clone()));
    assert_eq!(update_deleted(&rx), one.id);
    mock("chat?from=ada&text=two");
    let two = chat("two");
    mock("delete");
    assert_eq!(update_deleted(&rx), two.id);
    let again = done(ModRequest::DeleteMessage(two.id));
    assert!(why(again).contains("gone already"));
    mock("chat?from=mia&text=mods");
    let mods = done(ModRequest::DeleteMessage(chat("mods").id));
    assert!(why(mods).contains("moderators"));

    // The removal came first: no ordinary message.
    mock("chat?from=ada&text=late&removed_first=1");
    let late = wait(&rx, |e| match e {
        ServiceEvent::Chat(chat) => panic!("{} came as an ordinary message", chat.id),
        ServiceEvent::Moderation(ModUpdate::RemovedMessage(chat)) => Some(chat.text),
        _ => None,
    });
    assert_eq!(late, "late");

    // Sent twice by Twitch, it shows once.
    mock("chat?from=ada&text=double&twice=1");
    mock("chat?from=ada&text=after");
    let mut doubles = 0;
    wait(&rx, |e| match e {
        ServiceEvent::Chat(chat) if chat.text == "double" => {
            doubles += 1;
            None
        }
        ServiceEvent::Chat(chat) => (chat.text == "after").then_some(()),
        _ => None,
    });
    assert_eq!(doubles, 1);

    // A time-out and a ban, both lifted again.
    let ada = one.user_id;
    let timeout = ModRequest::Timeout {
        user_id: ada.clone(),
        seconds: 600,
    };
    twitch.moderate(timeout);
    let cleared = ModUpdate::UserCleared {
        user_id: ada.clone(),
    };
    assert_eq!(update(), cleared);
    let ban = ModRequest::Ban {
        user_id: ada.clone(),
    };
    let unban = ModRequest::Unban {
        user_id: ada.clone(),
    };
    assert_eq!(done(ban.clone()), Ok(()));
    twitch.moderate(ban);
    wait(&rx, |e| {
        (moderation(e)?
            == ModUpdate::Banned {
                user_id: ada.clone(),
            })
        .then_some(())
    });
    assert_eq!(done(unban.clone()), Ok(()));
    assert_eq!(done(unban), Ok(()), "not banned is what was wanted");
    // Written after it all, it counts again.
    mock("chat?from=ada&text=back");
    assert_eq!(chat("back").user_id, ada);
    mock("chat?from=sam&text=staff");
    let user_id = chat("staff").user_id;
    assert!(why(done(ModRequest::Ban { user_id })).contains("staff"));
    mock("timeout?user=grace");
    assert_eq!(
        wait(&rx, moderation),
        ModUpdate::UserCleared {
            user_id: "2000".into()
        }
    );
    assert_eq!(done(ModRequest::ClearChat), Ok(()));

    // The modes, from here and from elsewhere.
    assert_eq!(done(ModRequest::SetMode(ModeChange::Slow(None))), Ok(()));
    twitch.moderate(ModRequest::SetMode(ModeChange::Followers(Some(10))));
    let followers = ChatModes {
        followers: Some(10),
        ..ChatModes::default()
    };
    wait(&rx, |e| {
        (moderation(e)? == ModUpdate::Modes(followers)).then_some(())
    });
    mock("set?followers=off&unique=1");
    let unique = ChatModes {
        unique: true,
        ..ChatModes::default()
    };
    wait(&rx, |e| {
        (moderation(e)? == ModUpdate::Modes(unique)).then_some(())
    });
    assert_eq!(done(ModRequest::Shield(true)), Ok(()));
    mock("set?shield=0");
    wait(&rx, |e| {
        (moderation(e)? == ModUpdate::Shield(false)).then_some(())
    });

    // AutoMod.
    let held = |reason: HeldReason| {
        wait(&rx, |e| match e {
            ServiceEvent::Chat(chat) => panic!("{} came before it was allowed", chat.id),
            ServiceEvent::Moderation(ModUpdate::Held(held)) => {
                assert_eq!(held.reason, reason);
                Some(held)
            }
            _ => None,
        })
    };
    let decide = |id: &str, allow| ModRequest::Decide {
        id: id.to_owned(),
        allow,
    };
    mock("hold?from=ada&text=rude");
    let rude = held(HeldReason::AutoMod);
    assert_eq!((rude.user.as_str(), rude.text.as_str()), ("Ada", "rude"));
    assert_eq!(done(decide(&rude.id, true)), Ok(()));
    assert_eq!(chat("rude").id, rude.id, "allowed, it comes as usual");
    mock("hold?reason=blocked_term");
    let second = held(HeldReason::BlockedTerm);
    mock("decide?allow=0");
    wait(&rx, |e| {
        (moderation(e)?
            == ModUpdate::Decided {
                id: second.id.clone(),
            })
        .then_some(())
    });
    mock("hold?reason=blocked_link");
    let third = held(HeldReason::Link);
    mock("set?expire=1");
    assert!(why(done(decide(&third.id, true))).contains("time ran out"));

    // Changed while the connection was lost.
    mock("set?drop=1");
    mock("set?slow=20&unique=0");
    assert_eq!(
        modes(),
        ChatModes {
            slow: Some(20),
            ..ChatModes::default()
        }
    );

    // A login from before: it still sees removals, but asks for nothing.
    mock("set?before_moderation=1");
    drop(twitch);
    while rx.try_recv().is_ok() {}
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let events = std::sync::Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    let secrets = onyxcast_services::twitch_mock_secrets().unwrap();
    let twitch = Twitch::start("", secrets, events);
    wait(&rx, |e| match e {
        ServiceEvent::Twitch(TwitchUpdate::Access(access)) => {
            assert!(!access.moderates());
            Some(())
        }
        _ => None,
    });
    wait(&rx, |e| {
        matches!(
            e,
            ServiceEvent::Connection(Service::Twitch, Connection::Connected { .. })
        )
        .then_some(())
    });
    twitch.moderate(ModRequest::ClearChat);
    wait(&rx, |e| match moderation(e) {
        Some(ModUpdate::Done(ModRequest::ClearChat, result)) => {
            assert_eq!(result, Err(ActionError::MissingScope));
            Some(())
        }
        Some(ModUpdate::Shield(_)) => panic!("no scope to know that"),
        _ => None,
    });
    mock("chat?from=ada&text=old");
    let id = wait(&rx, |e| match e {
        ServiceEvent::Chat(chat) => Some(chat.id),
        _ => None,
    });
    mock("delete");
    assert_eq!(update_deleted(&rx), id);
    mock("set?before_moderation=0&slow=off");
}

/// The next message that is deleted.
fn update_deleted(rx: &Receiver<ServiceEvent>) -> String {
    wait(rx, |e| match moderation(e) {
        Some(ModUpdate::MessageDeleted { id }) => Some(id),
        _ => None,
    })
}
