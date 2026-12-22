//! One client's conversation: login, requests and batches, without the
//! socket.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::auth;
use crate::events::intent;
use crate::fields::Fields;
use crate::json;
use crate::model::{App, Failure, State, status};
use crate::requests::{self, Call, WEBSOCKET_VERSION};

/// The one protocol version there is.
const RPC_VERSION: u64 = 1;

/// More requests than any client sends at once (Companion asks nine
/// things of every source in one batch).
const MAX_BATCH: usize = 5000;

mod op {
    pub(super) const HELLO: u64 = 0;
    pub(super) const IDENTIFY: u64 = 1;
    pub(super) const IDENTIFIED: u64 = 2;
    pub(super) const REIDENTIFY: u64 = 3;
    pub(super) const EVENT: u64 = 5;
    pub(super) const REQUEST: u64 = 6;
    pub(super) const RESPONSE: u64 = 7;
    pub(super) const BATCH: u64 = 8;
    pub(super) const BATCH_RESPONSE: u64 = 9;
}

/// The protocol's WebSocket close codes.
pub(crate) mod close {
    pub(crate) const MESSAGE_DECODE_ERROR: u16 = 4002;
    pub(crate) const MISSING_DATA_FIELD: u16 = 4003;
    pub(crate) const INVALID_DATA_FIELD_TYPE: u16 = 4004;
    pub(crate) const INVALID_DATA_FIELD_VALUE: u16 = 4005;
    pub(crate) const UNKNOWN_OP_CODE: u16 = 4006;
    pub(crate) const NOT_IDENTIFIED: u16 = 4007;
    pub(crate) const ALREADY_IDENTIFIED: u16 = 4008;
    pub(crate) const AUTHENTICATION_FAILED: u16 = 4009;
    pub(crate) const UNSUPPORTED_RPC_VERSION: u16 = 4010;
}

/// Why the connection ends.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Close {
    pub(crate) code: u16,
    pub(crate) reason: String,
}

fn ends<T>(code: u16, reason: impl Into<String>) -> Result<T, Close> {
    Err(Close {
        code,
        reason: reason.into(),
    })
}

/// What a session needs of the server.
pub(crate) trait Host {
    fn app(&self) -> &dyn App;
    /// The app's state now; `None` while it can't answer.
    fn state(&self) -> Option<Arc<State>>;
    /// The login worked: events of these kinds go out from now on. Also
    /// called when the client changes them.
    fn identified(&self, subscriptions: u32);
    fn broadcast(&self, data: Value);
    /// Waits; false if the connection ended meanwhile.
    fn wait(&self, time: Duration) -> bool;
    /// How much a batch may answer; see [`json::weight`].
    fn batch_limit(&self) -> usize;
    /// Messages in and out so far.
    fn messages(&self) -> (u64, u64);
}

pub(crate) struct Session {
    password: Arc<str>,
    salt: String,
    challenge: String,
    identified: bool,
}

/// An event as a message.
pub(crate) fn event(name: &str, intent: u32, data: &Value) -> Value {
    json!({
        "op": op::EVENT,
        "d": {"eventType": name, "eventIntent": intent, "eventData": data},
    })
}

impl Session {
    /// `None` if Windows gives no random numbers: no login without.
    pub(crate) fn new(password: Arc<str>) -> Option<Self> {
        Some(Self {
            password,
            salt: auth::nonce()?,
            challenge: auth::nonce()?,
            identified: false,
        })
    }

    pub(crate) fn is_identified(&self) -> bool {
        self.identified
    }

    /// The first message.
    pub(crate) fn hello(&self, version: &str) -> Value {
        json!({
            "op": op::HELLO,
            "d": {
                "obsStudioVersion": version,
                "obsWebSocketVersion": WEBSOCKET_VERSION,
                "rpcVersion": RPC_VERSION,
                "authentication": {"challenge": self.challenge, "salt": self.salt},
            },
        })
    }

    /// The answer to a client's message, or why it ends the connection.
    pub(crate) fn handle(&mut self, message: &Value, host: &dyn Host) -> Result<Value, Close> {
        let Some(message) = message.as_object() else {
            return ends(
                close::MESSAGE_DECODE_ERROR,
                "Your message is not an object.",
            );
        };
        let Some(op) = message.get("op") else {
            if message.contains_key("request-type") {
                return ends(
                    close::UNSUPPORTED_RPC_VERSION,
                    "You appear to be attempting to connect with the pre-5.0.0 plugin protocol. \
                     Check to make sure your client is updated.",
                );
            }
            return ends(close::UNKNOWN_OP_CODE, "Your request is missing an `op`.");
        };
        let Some(op) = op.as_u64() else {
            return ends(close::UNKNOWN_OP_CODE, "Your `op` is not a number.");
        };
        if !self.identified && op != op::IDENTIFY {
            return ends(
                close::NOT_IDENTIFIED,
                "You attempted to send a non-Identify message while not identified.",
            );
        }
        let empty = Value::Object(serde_json::Map::new());
        let data = message.get("d").unwrap_or(&empty);
        if !data.is_object() {
            return ends(
                close::INVALID_DATA_FIELD_TYPE,
                "Your payload's `d` is not an object.",
            );
        }
        match op {
            op::IDENTIFY if self.identified => ends(
                close::ALREADY_IDENTIFIED,
                "You are already Identified with the obs-websocket server.",
            ),
            op::IDENTIFY => self.identify(data, host),
            op::REIDENTIFY => {
                if let Some(subscriptions) = subscriptions(data)? {
                    host.identified(subscriptions);
                }
                Ok(identified())
            }
            op::REQUEST => {
                let id = &data["requestId"];
                if data["requestType"].is_null() || id.is_null() {
                    return ends(
                        close::MISSING_DATA_FIELD,
                        "Your payload's data is missing a `requestType` or `requestId`.",
                    );
                }
                if !data["requestType"].is_string() || !id.is_string() {
                    return ends(
                        close::INVALID_DATA_FIELD_TYPE,
                        "Your `requestType` or `requestId` is not a string.",
                    );
                }
                let response = respond(data, host, None).0;
                Ok(json!({"op": op::RESPONSE, "d": response}))
            }
            op::BATCH => batch(data, host),
            _ => ends(close::UNKNOWN_OP_CODE, format!("Unknown OpCode: {op}")),
        }
    }

    fn identify(&mut self, data: &Value, host: &dyn Host) -> Result<Value, Close> {
        let given = match &data["authentication"] {
            Value::String(given) => given,
            Value::Null => {
                return ends(
                    close::AUTHENTICATION_FAILED,
                    "Your payload's data is missing an `authentication` string, \
                     however authentication is required.",
                );
            }
            _ => {
                return ends(
                    close::INVALID_DATA_FIELD_TYPE,
                    "Your `authentication` is not a string.",
                );
            }
        };
        let expected = auth::answer(&self.password, &self.salt, &self.challenge);
        if !auth::matches(given, &expected) {
            return ends(close::AUTHENTICATION_FAILED, "Authentication failed.");
        }
        // Checked after the password: before it a client learns nothing.
        match &data["rpcVersion"] {
            Value::Null => {
                return ends(
                    close::MISSING_DATA_FIELD,
                    "Your payload's data is missing an `rpcVersion`.",
                );
            }
            version if version.as_f64().is_none() => {
                return ends(
                    close::INVALID_DATA_FIELD_TYPE,
                    "Your `rpcVersion` is not a number.",
                );
            }
            version if version.as_f64() != Some(RPC_VERSION as f64) => {
                return ends(
                    close::UNSUPPORTED_RPC_VERSION,
                    "Your requested RPC version is not supported by this server.",
                );
            }
            _ => {}
        }
        let subscriptions = subscriptions(data)?.unwrap_or(intent::ALL);
        self.identified = true;
        host.identified(subscriptions);
        Ok(identified())
    }
}

fn identified() -> Value {
    json!({"op": op::IDENTIFIED, "d": {"negotiatedRpcVersion": RPC_VERSION}})
}

fn subscriptions(data: &Value) -> Result<Option<u32>, Close> {
    let given = &data["eventSubscriptions"];
    if given.is_null() {
        return Ok(None);
    }
    match given.as_u64() {
        // Bits there are no events for don't matter.
        Some(bits) => Ok(Some(bits as u32)),
        None => ends(
            close::INVALID_DATA_FIELD_TYPE,
            "Your `eventSubscriptions` is not an unsigned number.",
        ),
    }
}

/// How a batch's requests run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Execution {
    Realtime,
    Frame,
    /// Done one after another too: the app does one thing at a time.
    Parallel,
}

/// The response to a request (in a batch without a `requestId` if it has
/// none), and whether it worked.
fn respond(request: &Value, host: &dyn Host, batch: Option<Execution>) -> (Value, bool) {
    let name = request["requestType"].as_str().unwrap_or_default();
    let result = if name.is_empty() {
        Err(Failure::new(
            status::MISSING_REQUEST_TYPE,
            "Your request is missing a `requestType`.",
        ))
    } else {
        run(name, &request["requestData"], host, batch)
    };
    let mut response = json!({"requestType": name});
    if let Some(id) = request.get("requestId") {
        response["requestId"] = id.clone();
    }
    let worked = result.is_ok();
    match result {
        Ok(data) => {
            response["requestStatus"] = json!({"result": true, "code": status::SUCCESS});
            if let Some(data) = data {
                response["responseData"] = data;
            }
        }
        Err(failure) => {
            log::debug!("remote request {name} failed: {}", failure.code);
            response["requestStatus"] =
                json!({"result": false, "code": failure.code, "comment": failure.comment});
        }
    }
    (response, worked)
}

fn run(
    name: &str,
    data: &Value,
    host: &dyn Host,
    batch: Option<Execution>,
) -> Result<Option<Value>, Failure> {
    if !data.is_null() && !data.is_object() {
        return Err(Failure::new(
            status::INVALID_REQUEST_FIELD_TYPE,
            "Your `requestData` is not an object.",
        ));
    }
    let state = host.state().ok_or_else(Failure::not_ready)?;
    let fields = Fields(data.as_object());
    if name == "Sleep"
        && let Some(execution) = batch
    {
        return sleep(&fields, &state, host, execution).map(|()| None);
    }
    requests::run(
        name,
        &Call {
            app: host.app(),
            state,
            fields,
            latest: &|| host.state(),
            broadcast: &|data| host.broadcast(data),
            messages: host.messages(),
        },
    )
}

fn sleep(
    fields: &Fields,
    state: &State,
    host: &dyn Host,
    execution: Execution,
) -> Result<(), Failure> {
    let ms = match execution {
        Execution::Realtime => fields.number("sleepMillis", 0.0..=50_000.0)?,
        Execution::Frame => {
            let frames = fields.number("sleepFrames", 0.0..=10_000.0)?;
            let video = &state.video;
            frames * 1000.0 * f64::from(video.fps_den.max(1)) / f64::from(video.fps_num.max(1))
        }
        Execution::Parallel => {
            return Err(Failure::new(
                status::UNSUPPORTED_BATCH_EXECUTION_TYPE,
                "Sleep does not work in parallel batches.",
            ));
        }
    };
    host.wait(Duration::from_secs_f64(ms / 1000.0));
    Ok(())
}

/// The last answer of a batch that has asked for too much.
fn too_much(request: &Value) -> Value {
    json!({
        "requestType": request["requestType"],
        "requestStatus": {
            "result": false,
            "code": status::REQUEST_PROCESSING_FAILED,
            "comment": "The batch's answer is too large; it ends here.",
        },
    })
}

fn batch(data: &Value, host: &dyn Host) -> Result<Value, Close> {
    let id = &data["requestId"];
    let requests = &data["requests"];
    if id.is_null() || requests.is_null() {
        return ends(
            close::MISSING_DATA_FIELD,
            "Your payload's data is missing a `requestId` or `requests`.",
        );
    }
    let halt = &data["haltOnFailure"];
    let (Value::String(_), Value::Array(requests), true) =
        (id, requests, halt.is_null() || halt.is_boolean())
    else {
        return ends(
            close::INVALID_DATA_FIELD_TYPE,
            "Your `requestId`, `requests` or `haltOnFailure` has the wrong type.",
        );
    };
    let halt = halt.as_bool().unwrap_or(false);
    let execution = match &data["executionType"] {
        Value::Null => Execution::Realtime,
        kind => match kind.as_i64() {
            Some(0) => Execution::Realtime,
            Some(1) => Execution::Frame,
            Some(2) => Execution::Parallel,
            _ => {
                return ends(
                    close::INVALID_DATA_FIELD_VALUE,
                    "Your `executionType` has an invalid value.",
                );
            }
        },
    };
    if requests.len() > MAX_BATCH {
        return ends(
            close::INVALID_DATA_FIELD_VALUE,
            format!("A batch can have at most {MAX_BATCH} requests."),
        );
    }
    let mut results = Vec::with_capacity(requests.len());
    let mut room = host.batch_limit();
    for request in requests {
        let (response, worked) = respond(request, host, Some(execution));
        let weight = json::weight(&response);
        if weight > room {
            results.push(too_much(request));
            break;
        }
        room -= weight;
        results.push(response);
        // The client has gone: whatever is left isn't wanted any more.
        if (halt && !worked) || !host.wait(Duration::ZERO) {
            break;
        }
    }
    Ok(json!({"op": op::BATCH_RESPONSE, "d": {"requestId": id, "results": results}}))
}
