//! Runs the Twitch quick actions against the mock server on this PC
//! (`docs/concept.md` §5.22), so it is ignored by default. Start
//! `node tools/twitch-mock.mjs` afresh, set
//! `ONYXCAST_TWITCH_MOCK=http://127.0.0.1:8099`, then:
//!
//!     cargo test -p onyxcast-services --test twitch_mock -- --ignored
//!
//! Without the variable it does nothing: it never talks to the real Twitch.
#![cfg(debug_assertions)]

use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use onyxcast_services::{
    Connection, NewPoll, POLL_LIMITS, PREDICTION_LIMITS, PollInfo, PollStatus, Service,
    ServiceEvent, Twitch, TwitchDone, TwitchRequest, TwitchUpdate,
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
    assert_eq!(
        done(TwitchRequest::Raid(target.clone())),
        Ok(TwitchDone::RaidPending(target))
    );
    assert_eq!(done(TwitchRequest::CancelRaid), Ok(TwitchDone::Done));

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
}
