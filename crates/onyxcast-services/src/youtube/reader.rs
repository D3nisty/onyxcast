//! Reads one broadcast's live chat until it ends.
//!
//! `liveChatMessages.streamList` sends messages as they come and is cut off
//! after about 10 s; the next request goes on where it stopped. It costs as
//! much quota as one `liveChatMessages.list`, which stands in for it should
//! Google not offer it.

use std::io::Read as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use super::api::{ApiError, Session};
use super::parse::{self, Objects};
use crate::link::Seen;
use crate::net::{Backoff, StopFlag};
use crate::{ChatLink, EventSink, Service, ServiceEvent};

/// The first answer repeats the chat's last messages. Older ones than this
/// are left out: nobody wants alerts and plugins to replay the past.
const HISTORY: Duration = Duration::from_secs(5 * 60);

/// So many streams without a single answer from the start mean that this
/// isn't the format expected: `list` then.
const SILENT_STREAMS: u32 = 3;

/// Why reading stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum End {
    /// By the app.
    Stopped,
    /// With the broadcast.
    Ended,
    Disabled,
    Quota,
    Unauthorized,
    /// Something the user must change first.
    Blocked(String),
}

pub(super) struct Reader {
    pub session: Arc<Session>,
    pub chat_id: String,
    pub events: EventSink,
    pub seen: Arc<Mutex<Seen>>,
    pub stop: StopFlag,
}

/// Where the reader is in the chat.
#[derive(Default)]
struct Place {
    page: Option<String>,
    /// Anything was understood so far.
    answered: bool,
    offline: bool,
    /// The pause the server asks for (`list` only).
    pause: Duration,
}

impl Reader {
    /// Reports unless the reader was stopped: a stream can't be cut short,
    /// so its thread may go on for some seconds after its stop.
    fn report(&self, event: ServiceEvent) {
        if !self.stop.is_stopped() {
            (self.events)(event);
        }
    }

    pub(super) fn run(self) -> End {
        let mut place = Place::default();
        let mut backoff = Backoff::new();
        let mut streams = true;
        let mut silent = 0;
        let mut link = ChatLink::Searching;
        loop {
            if self.stop.is_stopped() {
                return End::Stopped;
            }
            let started = Instant::now();
            let result = if streams {
                self.stream(&mut place)
            } else {
                self.list(&mut place)
            };
            let (now, wait) = match result {
                Ok(()) => {
                    backoff.reset();
                    if place.offline {
                        return End::Ended;
                    }
                    if streams && !place.answered {
                        silent += 1;
                        streams = silent < SILENT_STREAMS;
                    }
                    let pace = self.session.pace().max(place.pause);
                    (ChatLink::Reading, pace.saturating_sub(started.elapsed()))
                }
                Err(ApiError::Unknown) if streams => {
                    log::info!("YouTube: no chat stream; asking for the messages instead");
                    streams = false;
                    continue;
                }
                Err(ApiError::ChatEnded) => return End::Ended,
                Err(ApiError::ChatDisabled) => return End::Disabled,
                Err(ApiError::Quota) => return End::Quota,
                Err(ApiError::Unauthorized) => return End::Unauthorized,
                Err(ApiError::Blocked(why)) => return End::Blocked(why),
                Err(e) => {
                    if e == ApiError::PageToken {
                        // From the last messages on; those seen are skipped.
                        place.page = None;
                    }
                    let reason = e.to_string();
                    // At least the pace: a failed request may count as well.
                    (
                        ChatLink::Interrupted { reason },
                        backoff.next().max(self.session.pace()),
                    )
                }
            };
            if now != link {
                link = now.clone();
                self.report(ServiceEvent::ChatLink(Service::YouTube, now));
            }
            if self.stop.sleep(wait) {
                return End::Stopped;
            }
        }
    }

    fn list(&self, place: &mut Place) -> Result<(), ApiError> {
        let answer = (self.session).messages(&self.chat_id, place.page.as_deref())?;
        self.take(&answer, place);
        let millis = answer["pollingIntervalMillis"].as_u64().unwrap_or(0);
        place.pause = Duration::from_millis(millis.min(300_000));
        Ok(())
    }

    fn stream(&self, place: &mut Place) -> Result<(), ApiError> {
        let mut response = (self.session).stream(&self.chat_id, place.page.as_deref())?;
        // Open: that counts as reading, also while nobody writes.
        self.report(ServiceEvent::ChatLink(Service::YouTube, ChatLink::Reading));
        let mut body = response.body_mut().as_reader();
        let mut objects = Objects::default();
        let mut buffer = [0; 8192];
        while !self.stop.is_stopped() {
            match body.read(&mut buffer) {
                // Cut off is as good as closed: the next one goes on there.
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for answer in objects.feed(&buffer[..n]) {
                        self.take(&answer, place);
                    }
                }
            }
        }
        Ok(())
    }

    fn take(&self, answer: &Value, place: &mut Place) {
        let oldest = (!place.answered).then(|| SystemTime::now() - HISTORY);
        place.answered = true;
        if let Some(page) = answer["nextPageToken"].as_str() {
            place.page = Some(page.to_owned());
        }
        place.offline |= answer["offlineAt"].is_string();
        for item in answer["items"].as_array().into_iter().flatten() {
            let old = oldest.is_some_and(|limit| parse::published(item).is_some_and(|t| t < limit));
            let id = item["id"].as_str().unwrap_or_default();
            let new = self.seen.lock().is_ok_and(|mut seen| seen.is_new(id));
            if old || !new {
                continue;
            }
            for event in parse::events(item) {
                self.report(event);
            }
        }
    }
}
