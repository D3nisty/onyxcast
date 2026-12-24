//! Runs the Twitch quick actions against the mock server on this PC
//! (`docs/concept.md` §5.22), so it is ignored by default. Start
//! `node tools/twitch-mock.mjs` afresh, set
//! `ONYXCAST_TWITCH_MOCK=http://127.0.0.1:8099`, then:
//!
//!     cargo test -p onyxcast-services --test twitch_mock -- --ignored
//!
//! Without the variable it does nothing: it never talks to the real Twitch.
#![cfg(debug_assertions)]

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use onyxcast_services::{
    ActionError, ActivityKind, Connection, NewPoll, POLL_LIMITS, PREDICTION_LIMITS, PollInfo,
    PollStatus, RaidTarget, RewardNews, RewardParts, RewardRequest, Service, ServiceEvent, Twitch,
    TwitchDone, TwitchRequest, TwitchUpdate,
};

/// The first event `pick` takes, within half a minute.
fn wait<T>(rx: &Receiver<ServiceEvent>, pick: impl Fn(ServiceEvent) -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let event = rx.recv_timeout(left).expect("the event came in time");
        if let Some(found) = pick(event) {
            return found;
        }
    }
}

/// Changes what the mock plays: `/mock/set?<query>`.
fn set(query: &str) {
    mock(&format!("set?{query}"));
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

#[test]
#[ignore = "needs tools/twitch-mock.mjs"]
fn every_action_against_the_mock() {
    let Some(secrets) = onyxcast_services::twitch_mock_secrets() else {
        eprintln!("ONYXCAST_TWITCH_MOCK is not set: skipped");
        return;
    };
    onyxcast_services::init_tls();
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let events = std::sync::Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    // No Client ID: without the mock there would be no Twitch at all.
    let twitch = Twitch::start("", secrets, events);
    wait(&rx, |e| {
        matches!(
            e,
            ServiceEvent::Connection(Service::Twitch, Connection::Connected { .. })
        )
        .then_some(())
    });
    let done = |request: TwitchRequest| {
        let wanted = request.action().unwrap();
        twitch.act(request);
        wait(&rx, |e| match e {
            ServiceEvent::Twitch(TwitchUpdate::Done(action, result)) if action == wanted => {
                Some(result)
            }
            _ => None,
        })
    };
    let poll = |over: bool| {
        wait(&rx, |e| match e {
            ServiceEvent::Twitch(TwitchUpdate::Poll(p)) if p.status.is_over() == over => Some(p),
            _ => None,
        })
    };
    let prediction = |status: PollStatus| -> PollInfo {
        wait(&rx, |e| match e {
            ServiceEvent::Twitch(TwitchUpdate::Prediction(p)) if p.status == status => Some(p),
            _ => None,
        })
    };

    twitch.act(TwitchRequest::Refresh);
    let schedule = wait(&rx, |e| match e {
        ServiceEvent::Twitch(TwitchUpdate::Ads(schedule)) => Some(schedule),
        _ => None,
    });
    assert!(schedule.next_ad_at.is_some());

    let marker = done(TwitchRequest::Marker("Boss fight".into()));
    assert!(matches!(marker, Ok(TwitchDone::Marker { position }) if position > 0));
    let clip = done(TwitchRequest::Clip);
    assert!(matches!(clip, Ok(TwitchDone::Clip { url }) if url.contains("MockClip")));

    assert_eq!(done(TwitchRequest::Snooze), Ok(TwitchDone::Done));
    assert!(matches!(
        done(TwitchRequest::AdBreak(30)),
        Ok(TwitchDone::Ad { seconds: 30, .. })
    ));
    assert!(done(TwitchRequest::AdBreak(30)).is_err(), "too soon");

    assert!(done(TwitchRequest::FindRaid("nobody_here".into())).is_err());
    let Ok(TwitchDone::RaidTarget(target)) = done(TwitchRequest::FindRaid("@Grace".into())) else {
        panic!("no raid target");
    };
    assert!(target.live.is_some());
    set("raid_after=2&raid_twice=1");
    assert_eq!(
        done(TwitchRequest::Raid(target.clone())),
        Ok(TwitchDone::RaidPending(target))
    );
    assert_eq!(done(TwitchRequest::CancelRaid), Ok(TwitchDone::Done));
    // Raids that happen are reported, each once; the cancelled one isn't.
    let raided = || {
        wait(&rx, |e| match e {
            ServiceEvent::Twitch(TwitchUpdate::Raided(target)) => Some(target.login),
            _ => None,
        })
    };
    let ada = TwitchRequest::FindRaidAgain {
        id: "2001".into(),
        login: "ada".into(),
    };
    let Ok(TwitchDone::RaidTarget(target)) = done(ada) else {
        panic!("no raid target");
    };
    twitch.act(TwitchRequest::Raid(target));
    assert_eq!(raided(), "ada");
    // Started on Twitch's site.
    set("raid=linus");
    assert_eq!(raided(), "linus");
    set("raid=grace&raid_twice=0");
    assert_eq!(raided(), "grace");

    let ids = ["2000", "2001", "3000", "nobody"];
    let ids = ids.iter().map(|id| (*id).to_owned()).collect();
    twitch.act(TwitchRequest::LiveChannels(ids));
    let mut live = wait(&rx, |e| match e {
        ServiceEvent::Twitch(TwitchUpdate::LiveChannels(live)) => Some(live),
        _ => None,
    });
    live.sort();
    assert_eq!(live, [("2000".into(), 1234), ("2001".into(), 87)]);

    let viewers = |query: &str| {
        set(query);
        twitch.act(TwitchRequest::Viewers);
        wait(&rx, |e| match e {
            ServiceEvent::Twitch(TwitchUpdate::Viewers(viewers)) => Some(viewers),
            _ => None,
        })
    };
    assert_eq!(viewers("live=1&viewers=1234"), Some(1234));
    assert_eq!(viewers("live=0"), None);
    set("live=1&viewers=42");

    // Raids to this channel come with who raided, each once.
    let raider = || {
        wait(&rx, |e| match e {
            ServiceEvent::Activity(a) => {
                let ActivityKind::Raid { viewers } = a.kind else {
                    return None;
                };
                let age = a.at.elapsed().unwrap_or_default().as_secs();
                a.channel.map(|c| (c, viewers, age))
            }
            _ => None,
        })
    };
    mock("raid?from=grace&viewers=12&twice=1");
    let (grace, viewers, age) = raider();
    assert_eq!((grace.id.as_str(), grace.login.as_str()), ("2000", "grace"));
    assert_eq!((viewers, age), (12, 0));
    mock("raid?from=ada&viewers=3&late=3600");
    let (ada, _, age) = raider();
    assert_eq!(ada.login, "ada", "grace's second message is dropped");
    assert!(age >= 3600, "an old one keeps its time");

    // Shoutouts, with both pauses short.
    let shout = |channel: &RaidTarget| done(TwitchRequest::Shoutout(channel.clone()));
    let shown = || {
        wait(&rx, |e| match e {
            ServiceEvent::Twitch(TwitchUpdate::ShoutoutSent { id, next, same }) => {
                Some((id, next, same))
            }
            _ => None,
        })
    };
    set("shoutout_every=2&shoutout_same=6&viewers=0");
    assert!(matches!(shout(&grace), Err(ActionError::Other(_))));
    set("viewers=42");
    assert_eq!(shout(&grace), Ok(TwitchDone::Shoutout(grace.clone())));
    assert_eq!(shown(), ("2000".into(), Some(2), Some(6)));
    let limit = |same_channel| Err(ActionError::ShoutoutLimit { same_channel });
    assert_eq!(shout(&ada), limit(false));
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(shout(&grace), limit(true));
    assert_eq!(shout(&ada), Ok(TwitchDone::Shoutout(ada.clone())));
    assert_eq!(shown().0, "2001");
    // Sent on Twitch's site.
    set("shoutout=linus");
    assert_eq!(shown().0, "3000");

    let choices = ["Yes".to_owned(), "No".to_owned()];
    let new = NewPoll::check(POLL_LIMITS, "Again?", &choices, 60).unwrap();
    twitch.act(TwitchRequest::StartPoll(new));
    let running = poll(false);
    // Votes only come through EventSub.
    wait(&rx, |e| match e {
        ServiceEvent::Twitch(TwitchUpdate::Poll(p)) => {
            p.choices.iter().any(|c| c.amount > 0).then_some(())
        }
        _ => None,
    });
    twitch.act(TwitchRequest::EndPoll(running.id.clone()));
    assert_eq!(poll(true).id, running.id);

    let new = NewPoll::check(PREDICTION_LIMITS, "Win?", &choices, 60).unwrap();
    twitch.act(TwitchRequest::StartPrediction(new));
    let running = prediction(PollStatus::Active);
    assert!(
        running.ends_at.is_some(),
        "the countdown knows when it locks"
    );
    twitch.act(TwitchRequest::LockPrediction(running.id.clone()));
    prediction(PollStatus::Locked);
    let outcome = running.choices[1].id.clone();
    let resolved = done(TwitchRequest::ResolvePrediction {
        id: running.id,
        outcome: outcome.clone(),
    });
    assert_eq!(resolved, Ok(TwitchDone::Done));
    let end = prediction(PollStatus::Ended);
    assert_eq!(end.winner, Some(outcome));

    // Without the subscription the app is told that raids go unseen.
    let watched = || {
        wait(&rx, |e| match e {
            ServiceEvent::Twitch(TwitchUpdate::RaidEvents(on)) => Some(on),
            _ => None,
        })
    };
    set("raid_events=0&drop=1");
    assert!(!watched(), "the connection is lost");
    assert!(!watched(), "back, but without raids");
    set("raid_events=1&drop=1");
    assert!(!watched());
    assert!(watched());
}

/// Channel points against the mock (`docs/concept.md` §5.35).
#[test]
#[ignore = "needs tools/twitch-mock.mjs"]
fn channel_points_against_the_mock() {
    let Some(secrets) = onyxcast_services::twitch_mock_secrets() else {
        eprintln!("ONYXCAST_TWITCH_MOCK is not set: skipped");
        return;
    };
    onyxcast_services::init_tls();
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let events = std::sync::Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    let twitch = Twitch::start("", secrets, events);
    wait(&rx, |e| {
        matches!(
            e,
            ServiceEvent::Connection(Service::Twitch, Connection::Connected { .. })
        )
        .then_some(())
    });
    let news = |pick: &dyn Fn(RewardNews) -> Option<RewardNews>| {
        wait(&rx, |e| match e {
            ServiceEvent::Twitch(TwitchUpdate::Rewards(news)) => pick(news),
            _ => None,
        })
    };
    let done = |request: RewardRequest| {
        twitch.rewards(request.clone());
        match news(&|n| matches!(&n, RewardNews::Done(r, _) if *r == request).then_some(n)) {
            RewardNews::Done(_, result) => result,
            _ => unreachable!(),
        }
    };
    let list = || {
        twitch.rewards(RewardRequest::Load);
        match news(&|n| matches!(n, RewardNews::List(_)).then_some(n)) {
            RewardNews::List(list) => list,
            _ => unreachable!(),
        }
    };
    let redeemed = || {
        wait(&rx, |e| match e {
            ServiceEvent::Activity(a) => match a.kind {
                ActivityKind::Redemption { id, reward, .. } => {
                    let age = a.at.elapsed().unwrap_or_default().as_secs();
                    Some((id, reward, a.user, a.message, age))
                }
                _ => None,
            },
            _ => None,
        })
    };

    // One made on Twitch's site can be seen but not changed.
    let site = list().into_iter().find(|r| r.parts.title == "Say hi");
    let site = site.expect("the mock's own reward");
    assert!(!site.managed && !site.can_settle());
    let off = RewardRequest::Enable {
        id: site.id.clone(),
        on: false,
    };
    assert!(matches!(done(off), Err(ActionError::Other(_))));

    let title = format!("Test {}", std::process::id());
    let parts = RewardParts {
        title: title.clone(),
        cost: 250,
        cooldown: 60,
        needs_text: true,
        ..RewardParts::default()
    };
    assert_eq!(done(RewardRequest::Create(parts.clone())), Ok(()));
    let again = done(RewardRequest::Create(parts.clone()));
    assert!(
        matches!(again, Err(ActionError::Other(_))),
        "the same title"
    );
    let made = list().into_iter().find(|r| r.parts.title == title).unwrap();
    assert!(made.can_settle());
    assert_eq!(made.parts, parts);
    let changed = RewardParts { cost: 300, ..parts };
    let change = RewardRequest::Change {
        id: made.id.clone(),
        parts: changed.clone(),
    };
    assert_eq!(done(change), Ok(()));
    let pause = |on| RewardRequest::Pause {
        id: made.id.clone(),
        on,
    };
    assert_eq!(done(pause(true)), Ok(()));
    let now = list().into_iter().find(|r| r.id == made.id).unwrap();
    assert!(now.paused && now.parts == changed);
    assert_eq!(done(pause(false)), Ok(()));

    // Each redemption once, with what was typed, cleaned.
    let encoded = title.replace(' ', "%20");
    mock(&format!(
        "redeem?reward={encoded}&from=Grace&text=a%0Ab&twice=1"
    ));
    let (first, reward, user, text, _) = redeemed();
    assert_eq!((reward, user), (title.clone(), Some("Grace".into())));
    assert_eq!(text, "a b");
    mock(&format!("redeem?reward={encoded}&late=3600"));
    let (second, _, _, _, age) = redeemed();
    assert_ne!(first, second, "the second message is dropped");
    assert!(age >= 3600);

    let settle = |id: &str, done| RewardRequest::Settle {
        reward: made.id.clone(),
        redemptions: vec![id.to_owned()],
        done,
    };
    assert_eq!(done(settle(&first, true)), Ok(()));
    assert_eq!(done(settle(&second, false)), Ok(()));
    let twice = done(settle(&first, false));
    assert_eq!(twice, Err(ActionError::Settled));

    // What happens on Twitch's site comes by event.
    mock(&format!("reward?change={encoded}&enabled=0"));
    news(&|n| matches!(&n, RewardNews::Changed(r) if !r.enabled).then_some(n));
    assert_eq!(done(RewardRequest::Delete(made.id.clone())), Ok(()));
    news(&|n| matches!(&n, RewardNews::Removed(id) if *id == made.id).then_some(n));
    assert!(list().iter().all(|r| r.id != made.id));
}
