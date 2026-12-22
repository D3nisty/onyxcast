//! Tips from Streamlabs (Socket API, Socket.IO v2) and StreamElements (the
//! Astro gateway, topic `channel.tips`).

use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use onyxcast_i18n::tr;
use serde_json::{Value, json};
use tungstenite::Message;

use crate::net::{self, Backoff, Read, StopFlag};
use crate::{Activity, ActivityKind, Connection, EventSink, Service, ServiceEvent};

/// A running tip connection; dropping it stops the thread.
pub(crate) struct TipThread {
    stop: StopFlag,
    thread: Option<JoinHandle<()>>,
}

impl TipThread {
    pub(crate) fn start(service: Service, token: String, events: EventSink) -> Self {
        let stop = StopFlag::default();
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name(format!("{} tips", service.label()))
            .spawn(move || run(service, &token, &events, &flag))
            .ok();
        Self { stop, thread }
    }
}

impl Drop for TipThread {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// How a session ended.
enum End {
    /// Stopped by the app.
    Stopped,
    /// Connection lost; worth retrying.
    Lost(String),
    /// The service refused the token; retrying won't help.
    Refused(String),
}

fn run(service: Service, token: &str, events: &EventSink, stop: &StopFlag) {
    let mut backoff = Backoff::new();
    loop {
        events(ServiceEvent::Connection(service, Connection::Connecting));
        let started = Instant::now();
        let end = match service {
            Service::Streamlabs => streamlabs(token, events, stop),
            Service::StreamElements => streamelements(token, events, stop),
            Service::Twitch | Service::YouTube | Service::Kick => return,
        };
        match end {
            End::Stopped => return,
            End::Refused(reason) => {
                log::warn!("{}: token refused", service.label());
                events(ServiceEvent::Connection(
                    service,
                    Connection::Failed { reason },
                ));
                return;
            }
            End::Lost(reason) => {
                log::info!("{}: connection lost: {reason}", service.label());
                if started.elapsed() > Duration::from_secs(60) {
                    backoff.reset();
                }
                events(ServiceEvent::Connection(
                    service,
                    Connection::Retrying { reason },
                ));
                if stop.sleep(backoff.next()) {
                    return;
                }
            }
        }
    }
}

// --- Streamlabs ---------------------------------------------------------------------

fn streamlabs(token: &str, events: &EventSink, stop: &StopFlag) -> End {
    let url = format!(
        "wss://sockets.streamlabs.com/socket.io/?token={}&EIO=3&transport=websocket",
        net::encode(token)
    );
    let mut socket = match net::connect(&url) {
        Ok(socket) => socket,
        // The server answers a bad token at the HTTP upgrade.
        Err(e) if e.starts_with("HTTP 4") => return End::Refused(tr!("token refused ({0})", e)),
        Err(e) => return End::Lost(e),
    };
    // Engine.IO 3: the client pings, the server answers "3".
    let mut ping_every = Duration::from_secs(25);
    let mut last_ping = Instant::now();
    let mut last_seen = Instant::now();
    loop {
        if stop.is_stopped() {
            let _ = socket.close(None);
            return End::Stopped;
        }
        if last_ping.elapsed() >= ping_every {
            if socket.send(Message::text("2")).is_err() {
                return End::Lost(tr!("could not send").into());
            }
            last_ping = Instant::now();
        }
        if last_seen.elapsed() > ping_every * 2 + Duration::from_secs(10) {
            return End::Lost(tr!("no answer").into());
        }
        let text = match net::read(&mut socket) {
            Read::Text(text) => text,
            Read::Idle => continue,
            Read::Closed(reason) => return End::Lost(reason),
        };
        last_seen = Instant::now();
        match socketio_packet(&text) {
            SocketIo::Open { ping_interval } => {
                ping_every = ping_interval;
            }
            SocketIo::Connected => {
                events(ServiceEvent::Connection(
                    Service::Streamlabs,
                    Connection::Connected {
                        account: String::new(),
                    },
                ));
            }
            SocketIo::Event(name, data) if name == "event" => {
                for tip in streamlabs_tips(&data) {
                    log::info!("Streamlabs: tip");
                    events(ServiceEvent::Activity(tip));
                }
            }
            SocketIo::Error(message) => return End::Refused(message),
            SocketIo::Event(..) | SocketIo::Other => {}
        }
    }
}

#[derive(Debug, PartialEq)]
enum SocketIo {
    Open { ping_interval: Duration },
    Connected,
    Event(String, Value),
    Error(String),
    Other,
}

/// Parses one Engine.IO 3 / Socket.IO 2 text packet.
fn socketio_packet(text: &str) -> SocketIo {
    if let Some(json) = text.strip_prefix('0') {
        let ms = serde_json::from_str::<Value>(json)
            .ok()
            .and_then(|v| v["pingInterval"].as_u64())
            .unwrap_or(25_000);
        return SocketIo::Open {
            ping_interval: Duration::from_millis(ms.clamp(5_000, 120_000)),
        };
    }
    if text == "40" || text.starts_with("40{") {
        return SocketIo::Connected;
    }
    if let Some(json) = text.strip_prefix("44") {
        let message = serde_json::from_str::<Value>(json)
            .ok()
            .and_then(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .or_else(|| v["message"].as_str().map(str::to_owned))
            })
            .unwrap_or_else(|| tr!("refused").into());
        return SocketIo::Error(message);
    }
    if let Some(json) = text.strip_prefix("42")
        && let Ok(Value::Array(mut parts)) = serde_json::from_str::<Value>(json)
        && parts.len() >= 2
        && let Some(name) = parts[0].as_str().map(str::to_owned)
    {
        return SocketIo::Event(name, parts.swap_remove(1));
    }
    SocketIo::Other
}

/// The tips in a Streamlabs `event` (its `message` is a list).
fn streamlabs_tips(data: &Value) -> Vec<Activity> {
    if data["type"] != "donation" {
        return Vec::new();
    }
    let messages = match &data["message"] {
        Value::Array(list) => list.iter().collect(),
        single @ Value::Object(_) => vec![single],
        _ => Vec::new(),
    };
    messages
        .into_iter()
        .filter_map(|m| {
            // The amount comes as a number or a string.
            let value = m["amount"]
                .as_f64()
                .or_else(|| m["amount"].as_str().and_then(|s| s.parse().ok()))?;
            let currency = m["currency"].as_str().unwrap_or_default().to_owned();
            let amount = m["formatted_amount"]
                .as_str()
                .map_or_else(|| format_amount(value, &currency), str::to_owned);
            Some(Activity {
                service: Service::Streamlabs,
                kind: ActivityKind::Tip {
                    amount,
                    value,
                    currency,
                },
                user: m["name"].as_str().map(str::to_owned),
                message: m["message"].as_str().unwrap_or_default().to_owned(),
                channel: None,
                at: SystemTime::now(),
            })
        })
        .collect()
}

// --- StreamElements -----------------------------------------------------------------

const ASTRO: &str = "wss://astro.streamelements.com/";

fn streamelements(token: &str, events: &EventSink, stop: &StopFlag) -> End {
    let mut url = ASTRO.to_owned();
    loop {
        let mut socket = match net::connect(&url) {
            Ok(socket) => socket,
            Err(e) => return End::Lost(e),
        };
        // A resumed session keeps its subscriptions.
        if url == ASTRO {
            let subscribe = json!({
                "type": "subscribe",
                "nonce": "onyxcast-tips",
                "data": { "topic": "channel.tips", "token": token, "token_type": "jwt" },
            });
            if socket.send(Message::text(subscribe.to_string())).is_err() {
                return End::Lost(tr!("could not subscribe").into());
            }
        }
        loop {
            if stop.is_stopped() {
                let _ = socket.close(None);
                return End::Stopped;
            }
            let text = match net::read(&mut socket) {
                Read::Text(text) => text,
                Read::Idle => continue,
                Read::Closed(reason) => return End::Lost(reason),
            };
            match astro_message(&text) {
                Astro::Subscribed => events(ServiceEvent::Connection(
                    Service::StreamElements,
                    Connection::Connected {
                        account: String::new(),
                    },
                )),
                Astro::Refused(reason) => return End::Refused(reason),
                Astro::Tip(tip) => {
                    log::info!("StreamElements: tip");
                    events(ServiceEvent::Activity(*tip));
                }
                Astro::Reconnect(reconnect_token) => {
                    url = format!("{ASTRO}?reconnect_token={}", net::encode(&reconnect_token));
                    break;
                }
                Astro::Other => {}
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Astro {
    Subscribed,
    Refused(String),
    Tip(Box<Activity>),
    Reconnect(String),
    Other,
}

fn astro_message(text: &str) -> Astro {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Astro::Other;
    };
    match v["type"].as_str() {
        Some("response") => match v["error"].as_str() {
            None => Astro::Subscribed,
            Some(code) => {
                let detail = v["data"]["message"].as_str().unwrap_or(code);
                if matches!(code, "err_unauthorized" | "err_bad_request") {
                    Astro::Refused(tr!("token refused: {0}", detail))
                } else {
                    Astro::Other
                }
            }
        },
        Some("reconnect") => v["data"]["reconnect_token"]
            .as_str()
            .map_or(Astro::Other, |t| Astro::Reconnect(t.to_owned())),
        Some("message") if v["topic"] == "channel.tips" => {
            let d = &v["data"]["donation"];
            let Some(value) = d["amount"].as_f64() else {
                return Astro::Other;
            };
            let currency = d["currency"].as_str().unwrap_or_default().to_owned();
            Astro::Tip(Box::new(Activity {
                service: Service::StreamElements,
                kind: ActivityKind::Tip {
                    amount: format_amount(value, &currency),
                    value,
                    currency,
                },
                user: d["user"]["username"].as_str().map(str::to_owned),
                message: d["message"].as_str().unwrap_or_default().to_owned(),
                channel: None,
                at: SystemTime::now(),
            }))
        }
        _ => Astro::Other,
    }
}

/// "$5.00", "€4.20", or "12.00 SEK".
fn format_amount(value: f64, currency: &str) -> String {
    match currency {
        "USD" | "CAD" | "AUD" | "NZD" => format!("${value:.2}"),
        "EUR" => format!("€{value:.2}"),
        "GBP" => format!("£{value:.2}"),
        "" => format!("{value:.2}"),
        other => format!("{value:.2} {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_streamlabs_packets() {
        assert_eq!(
            socketio_packet(r#"0{"sid":"x","pingInterval":25000,"pingTimeout":60000}"#),
            SocketIo::Open {
                ping_interval: Duration::from_secs(25)
            }
        );
        assert_eq!(socketio_packet("40"), SocketIo::Connected);
        assert_eq!(socketio_packet("3"), SocketIo::Other);
        let SocketIo::Event(name, data) = socketio_packet(
            r#"42["event",{"type":"donation","message":[{"name":"Ada","amount":"5.0000000000","formatted_amount":"$5.00","currency":"USD","message":"gg"}],"event_id":"e"}]"#,
        ) else {
            panic!("not an event");
        };
        assert_eq!(name, "event");
        let tips = streamlabs_tips(&data);
        assert_eq!(tips.len(), 1);
        assert_eq!(tips[0].user.as_deref(), Some("Ada"));
        assert_eq!(tips[0].message, "gg");
        assert_eq!(tips[0].summary(), "Ada tipped $5.00");
        // Numbers work too, and other event types are skipped.
        let data = json!({"type":"donation","message":[{"name":"Bo","amount":3,"currency":"EUR"}]});
        assert_eq!(streamlabs_tips(&data)[0].summary(), "Bo tipped €3.00");
        assert!(streamlabs_tips(&json!({"type":"follow","message":[{"name":"x"}]})).is_empty());
    }

    #[test]
    fn parses_astro_messages() {
        assert_eq!(
            astro_message(
                r#"{"type":"response","nonce":"n","data":{"message":"successfully subscribed to topic","topic":"channel.tips"}}"#
            ),
            Astro::Subscribed
        );
        assert!(matches!(
            astro_message(
                r#"{"type":"response","error":"err_unauthorized","data":{"message":"invalid token"}}"#
            ),
            Astro::Refused(r) if r.contains("invalid token")
        ));
        let Astro::Tip(tip) = astro_message(
            r#"{"type":"message","topic":"channel.tips","room":"r","data":{"donation":{"user":{"username":"Cy","email":"hidden"},"message":"hi","amount":4.2,"currency":"USD"}}}"#,
        ) else {
            panic!("not a tip");
        };
        assert_eq!(tip.summary(), "Cy tipped $4.20");
        assert_eq!(tip.message, "hi");
        assert_eq!(
            astro_message(r#"{"type":"reconnect","data":{"reconnect_token":"t"}}"#),
            Astro::Reconnect("t".into())
        );
    }
}
