//! The helper's line protocol, version 1. Everything it sends is read
//! leniently: what isn't understood is left out.

use std::fmt;

use serde_json::{Map, Value, json};

pub(crate) const PROTOCOL: u64 = 1;

/// Which camera to connect to.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Target {
    /// From a search; empty for a camera added by its address.
    pub key: String,
    pub address: String,
    pub model: String,
    /// It wants the user name and password, and its fingerprint confirmed.
    pub login: bool,
    pub user: String,
    pub password: String,
    pub fingerprint: String,
}

/// Without the login, as this may end up in a log.
impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Target")
            .field("key", &self.key)
            .field("address", &self.address)
            .field("model", &self.model)
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

/// A camera a search found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub key: String,
    pub name: String,
    pub model: String,
    pub address: String,
    pub usb: bool,
    pub login: bool,
    /// It has to be paired with this PC first.
    pub pairing: bool,
}

/// Something a camera has: a setting, a state, or an action it can do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Property {
    pub id: String,
    pub value: Option<String>,
    pub writable: bool,
    /// The values it takes now.
    pub values: Vec<String>,
    /// Smallest value, largest value and step, instead of a list.
    pub range: Option<[i64; 3]>,
}

impl Property {
    /// Whether the camera would take `value` now.
    pub fn offers(&self, value: &str) -> bool {
        if !self.writable {
            return false;
        }
        match self.range {
            Some([low, high, step]) => value.parse::<i64>().is_ok_and(|value| {
                (low..=high).contains(&value) && (value - low) % step.max(1) == 0
            }),
            None => self.values.iter().any(|v| v == value),
        }
    }

    /// The value `by` places after `from` (or before, if negative), as far
    /// as there are any.
    pub fn neighbour(&self, from: Option<&str>, by: i64) -> Option<String> {
        if !self.writable {
            return None;
        }
        if let Some([low, high, step]) = self.range {
            let step = step.max(1);
            let from = from.and_then(|v| v.parse::<i64>().ok()).unwrap_or(low);
            let place = (from.clamp(low, high) - low) / step + by;
            let last = (high - low) / step;
            return Some((low + place.clamp(0, last) * step).to_string());
        }
        let last = i64::try_from(self.values.len()).ok()? - 1;
        if last < 0 {
            return None;
        }
        let place = from.and_then(|from| self.place(from));
        // From a value that isn't in the list, the first step goes to an end.
        let place = match place {
            Some(place) => place + by,
            None if by > 0 => 0,
            None => last,
        };
        self.values
            .get(usize::try_from(place.clamp(0, last)).ok()?)
            .cloned()
    }

    /// Where `value` is in the list, or the number nearest to it.
    fn place(&self, value: &str) -> Option<i64> {
        let place = self.values.iter().position(|v| v == value).or_else(|| {
            let value = number(value)?;
            let distance = |v: &String| number(v).map(|v| (v - value).abs());
            let places = self.values.iter().enumerate();
            places
                .filter_map(|(i, v)| Some((i, distance(v)?)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
        })?;
        i64::try_from(place).ok()
    }
}

/// "2.8", "1/50" or "+0.7" as a number.
fn number(text: &str) -> Option<f64> {
    match text.split_once('/') {
        Some((top, bottom)) => Some(top.parse::<f64>().ok()? / bottom.parse::<f64>().ok()?),
        None => text.parse().ok(),
    }
}

/// Why something failed: the protocol's word, and the camera library's own
/// number (0 for none).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fault {
    pub reason: String,
    pub code: u32,
}

impl Fault {
    pub fn new(reason: &str) -> Self {
        Self {
            reason: reason.into(),
            code: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Request {
    Ping,
    Search,
    Fingerprint(Target),
    Connect {
        camera: String,
        target: Target,
    },
    Disconnect {
        camera: String,
    },
    Set {
        camera: String,
        property: String,
        value: String,
    },
    Act {
        camera: String,
        action: String,
        value: i64,
    },
}

impl Request {
    pub(crate) fn line(&self, id: u64) -> String {
        let mut message = match self {
            Self::Ping => json!({"cmd": "ping"}),
            Self::Search => json!({"cmd": "search"}),
            Self::Fingerprint(t) => {
                json!({"cmd": "fingerprint", "target": {
                    "key": t.key, "address": t.address, "model": t.model, "login": true,
                }})
            }
            Self::Connect { camera, target: t } => {
                let mut target = json!({
                    "key": t.key, "address": t.address, "model": t.model, "login": t.login,
                });
                if t.login {
                    target["user"] = t.user.clone().into();
                    target["password"] = t.password.clone().into();
                    target["fingerprint"] = t.fingerprint.clone().into();
                }
                json!({"cmd": "connect", "camera": camera, "target": target})
            }
            Self::Disconnect { camera } => json!({"cmd": "disconnect", "camera": camera}),
            Self::Set {
                camera,
                property,
                value,
            } => json!({"cmd": "set", "camera": camera, "property": property, "value": value}),
            Self::Act {
                camera,
                action,
                value,
            } => json!({"cmd": "act", "camera": camera, "action": action, "value": value}),
        };
        message["id"] = id.into();
        message.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkState {
    Connected,
    Reconnecting,
    Disconnected(Fault),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Incoming {
    Hello {
        protocol: u64,
        library: Option<String>,
        simulated: bool,
        models: Vec<String>,
    },
    Reply {
        id: u64,
        result: Result<Answer, Fault>,
    },
    Connection {
        camera: String,
        state: LinkState,
    },
    Properties {
        camera: String,
        changed: Vec<Property>,
        gone: Vec<String>,
    },
    Log(String),
}

/// What a reply brings along.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    pub(crate) cameras: Vec<Found>,
    pub(crate) fingerprint: String,
}

/// `None` for a line that can't be read or means nothing here.
pub(crate) fn parse(line: &str) -> Option<Incoming> {
    let Value::Object(message) = serde_json::from_str(line).ok()? else {
        return None;
    };
    if let Some(id) = message.get("id").and_then(Value::as_u64) {
        let result = if flag(&message, "ok") {
            Ok(Answer {
                cameras: objects(&message, "cameras").map(found).collect(),
                fingerprint: text(&message, "fingerprint"),
            })
        } else {
            Err(fault(&message))
        };
        return Some(Incoming::Reply { id, result });
    }
    let camera = text(&message, "camera");
    match message.get("event")?.as_str()? {
        "hello" => Some(Incoming::Hello {
            protocol: message.get("protocol").and_then(Value::as_u64)?,
            library: optional(&message, "library"),
            simulated: flag(&message, "simulated"),
            models: texts(&message, "models"),
        }),
        "connection" => {
            let state = match text(&message, "state").as_str() {
                "connected" => LinkState::Connected,
                "reconnecting" => LinkState::Reconnecting,
                "disconnected" => LinkState::Disconnected(fault(&message)),
                _ => return None,
            };
            Some(Incoming::Connection { camera, state })
        }
        "properties" => Some(Incoming::Properties {
            camera,
            changed: objects(&message, "changed").filter_map(property).collect(),
            gone: texts(&message, "gone"),
        }),
        "log" => Some(Incoming::Log(text(&message, "text"))),
        _ => None,
    }
}

type Object = Map<String, Value>;

fn optional(object: &Object, key: &str) -> Option<String> {
    Some(object.get(key)?.as_str()?.to_owned())
}

fn text(object: &Object, key: &str) -> String {
    optional(object, key).unwrap_or_default()
}

fn flag(object: &Object, key: &str) -> bool {
    object.get(key).and_then(Value::as_bool).unwrap_or_default()
}

fn items<'a>(object: &'a Object, key: &str) -> impl Iterator<Item = &'a Value> {
    let list = object.get(key).and_then(Value::as_array);
    list.into_iter().flatten()
}

fn objects<'a>(object: &'a Object, key: &str) -> impl Iterator<Item = &'a Object> {
    items(object, key).filter_map(Value::as_object)
}

fn texts(object: &Object, key: &str) -> Vec<String> {
    let texts = items(object, key).filter_map(Value::as_str);
    texts.map(Into::into).collect()
}

fn fault(object: &Object) -> Fault {
    let code = object.get("code").and_then(Value::as_u64);
    Fault {
        reason: optional(object, "error").unwrap_or_else(|| "failed".into()),
        code: code.and_then(|c| u32::try_from(c).ok()).unwrap_or(0),
    }
}

fn found(object: &Object) -> Found {
    Found {
        key: text(object, "key"),
        name: text(object, "name"),
        model: text(object, "model"),
        address: text(object, "address"),
        usb: text(object, "connection") == "usb",
        login: flag(object, "login"),
        pairing: flag(object, "pairing"),
    }
}

fn property(object: &Object) -> Option<Property> {
    let numbers: Vec<i64> = items(object, "range").filter_map(Value::as_i64).collect();
    Some(Property {
        id: optional(object, "id")?,
        value: optional(object, "value"),
        writable: flag(object, "writable"),
        values: texts(object, "values"),
        range: <[i64; 3]>::try_from(numbers)
            .ok()
            .filter(|[low, high, _]| low < high),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(values: &[&str]) -> Property {
        Property {
            id: "aperture".into(),
            writable: true,
            values: values.iter().map(|v| (*v).into()).collect(),
            ..Property::default()
        }
    }

    #[test]
    fn steps_stay_in_the_list() {
        let p = list(&["2.8", "4", "5.6"]);
        let step = |from, by| p.neighbour(from, by).unwrap();
        assert_eq!(step(Some("2.8"), 1), "4");
        assert_eq!(step(Some("2.8"), -1), "2.8");
        assert_eq!(step(Some("4"), 5), "5.6");
        // Not in the list: from the nearest one, or an end.
        assert_eq!(step(Some("4.5"), 1), "5.6");
        assert_eq!(step(None, 1), "2.8");
        assert_eq!(step(Some("auto"), -1), "5.6");
        assert_eq!(list(&[]).neighbour(None, 1), None);
        let fixed = Property {
            writable: false,
            ..p
        };
        assert_eq!(fixed.neighbour(Some("4"), 1), None);
    }

    #[test]
    fn ranges_step_and_check() {
        let p = Property {
            range: Some([2500, 9900, 100]),
            ..list(&[])
        };
        assert_eq!(p.neighbour(Some("5600"), 1).unwrap(), "5700");
        assert_eq!(p.neighbour(Some("9900"), 1).unwrap(), "9900");
        assert_eq!(p.neighbour(None, 1).unwrap(), "2600");
        assert!(p.offers("3200") && !p.offers("3250") && !p.offers("warm"));
    }

    #[test]
    fn reads_what_it_knows_and_leaves_out_the_rest() {
        let line = r#"{"event":"properties","camera":"a","new":1,"gone":["iso"],"changed":[
            {"id":"aperture","value":"2.8","writable":true,"values":["2.8",4]},
            {"value":"nameless"},
            {"id":"battery","value":null,"range":[9,1,1]}]}"#;
        let Some(Incoming::Properties { changed, gone, .. }) = parse(line) else {
            panic!();
        };
        assert_eq!(gone, ["iso"]);
        assert_eq!(changed.len(), 2);
        assert_eq!(changed[0].values, ["2.8"]);
        assert_eq!((&changed[1].value, changed[1].range), (&None, None));

        for line in [
            "",
            "[]",
            "{",
            r#"{"event":"party"}"#,
            r#"{"event":"hello"}"#,
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
        assert_eq!(
            parse(r#"{"id":3,"ok":false}"#),
            Some(Incoming::Reply {
                id: 3,
                result: Err(Fault::new("failed")),
            })
        );
    }

    #[test]
    fn the_password_goes_to_the_camera_only() {
        let target = Target {
            address: "192.0.2.1".into(),
            user: "admin".into(),
            password: "geheim".into(),
            ..Target::default()
        };
        assert!(!format!("{target:?}").contains("geheim"));
        let connect = |login| Request::Connect {
            camera: "a".into(),
            target: Target {
                login,
                ..target.clone()
            },
        };
        assert!(connect(true).line(1).contains("geheim"));
        assert!(!connect(false).line(1).contains("geheim"));
        assert!(!Request::Fingerprint(target).line(1).contains("geheim"));
    }
}
