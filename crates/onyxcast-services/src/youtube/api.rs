//! Google's OAuth (device flow) and the YouTube Live Streaming API.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onyxcast_i18n::tr;
use serde_json::{Value, json};

use super::quota::{self, Budget};
use crate::net::{encode, no_answer};
use crate::{SecretKey, SecretStore};

/// Where Google and YouTube are.
pub(super) struct Endpoints {
    oauth: String,
    api: String,
}

impl Endpoints {
    pub(super) fn google() -> Self {
        Self {
            oauth: "https://oauth2.googleapis.com".into(),
            api: "https://youtube.googleapis.com/youtube/v3".into(),
        }
    }

    /// A stand-in on this PC, at `http://127.0.0.1:<port>`.
    #[cfg(debug_assertions)]
    pub(super) fn at(base: &str) -> Self {
        Self {
            oauth: format!("{base}/google"),
            api: format!("{base}/youtube/v3"),
        }
    }
}

/// The one scope of the device flow that also allows sending. Google words
/// it as "Manage your YouTube account"; the settings say what it's for.
const SCOPE: &str = "https://www.googleapis.com/auth/youtube";

/// Longer than Google keeps a chat stream open (30 s at most).
const STREAM_LIMIT: Duration = Duration::from_secs(45);

/// A started device login: the user enters `user_code` at `uri`.
pub(super) struct DeviceLogin {
    device_code: String,
    pub user_code: String,
    pub uri: String,
    pub interval: Duration,
    pub expires_in: Duration,
}

pub(super) enum Poll {
    Pending,
    /// Asked too often.
    SlowDown,
    Done,
    Failed(String),
}

/// The running broadcast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Broadcast {
    pub chat_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ApiError {
    /// The login ended or was withdrawn: connect again.
    Unauthorized,
    /// The day's quota is used up.
    Quota,
    /// Too many requests just now.
    RateLimited,
    /// The chat ended with the broadcast.
    ChatEnded,
    ChatDisabled,
    /// The place in the chat isn't known any more.
    PageToken,
    /// Google doesn't know this request (`streamList`).
    Unknown,
    /// Retrying won't help until the user does something.
    Blocked(String),
    /// Anything else, for the user.
    Other(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unauthorized => tr!("Google ended the login; connect again"),
            Self::Quota => tr!("YouTube's daily quota is used up"),
            Self::RateLimited => tr!("YouTube wants a pause; try again in a moment"),
            Self::ChatEnded => tr!("The live chat has ended"),
            Self::ChatDisabled => tr!("The chat is turned off for this broadcast"),
            Self::PageToken | Self::Unknown => tr!("YouTube refused the request"),
            Self::Blocked(message) | Self::Other(message) => message,
        })
    }
}

struct Access {
    token: String,
    expires: Instant,
}

/// The connected account, shared by the YouTube threads.
pub(super) struct Session {
    agent: ureq::Agent,
    endpoints: Endpoints,
    client_id: String,
    secrets: Arc<dyn SecretStore>,
    access: Mutex<Option<Access>>,
    budget: Mutex<Budget>,
}

impl Session {
    pub(super) fn new(
        client_id: String,
        secrets: Arc<dyn SecretStore>,
        endpoints: Endpoints,
        agent: ureq::Agent,
    ) -> Self {
        Self {
            agent,
            endpoints,
            client_id,
            secrets,
            access: Mutex::new(None),
            budget: Mutex::default(),
        }
    }

    fn secret(&self) -> Option<String> {
        (self.secrets.load(SecretKey::YouTubeClientSecret)).filter(|s| !s.is_empty())
    }

    /// The time from one look into the chat to the next, so that the day's
    /// quota lasts.
    pub(super) fn pace(&self) -> Duration {
        (self.budget.lock()).map_or(Duration::from_secs(30), |b| b.pace(unix_now()))
    }

    fn spend(&self, units: u32) {
        if let Ok(mut budget) = self.budget.lock() {
            budget.spend(units, unix_now());
        }
    }

    fn form(&self, path: &str, fields: &[(&str, &str)]) -> Result<(u16, Value), String> {
        let mut response = (self.agent)
            .post(format!("{}{path}", self.endpoints.oauth))
            .send_form(fields.iter().copied())
            .map_err(|e| no_answer(&e))?;
        let status = response.status().as_u16();
        let body = response.body_mut().read_json::<Value>();
        Ok((status, body.unwrap_or(Value::Null)))
    }

    // --- Login ----------------------------------------------------------------------

    pub(super) fn has_login(&self) -> bool {
        (self.secrets.load(SecretKey::YouTubeRefreshToken)).is_some_and(|t| !t.is_empty())
    }

    pub(super) fn start_device_login(&self) -> Result<DeviceLogin, String> {
        if self.secret().is_none() {
            return Err(tr!("Enter the client secret first").into());
        }
        let fields = [("client_id", self.client_id.as_str()), ("scope", SCOPE)];
        let (status, body) = self.form("/device/code", &fields)?;
        if status != 200 {
            return Err(oauth_message(status, &body));
        }
        let field = |key: &str| body[key].as_str().map(str::to_owned);
        Ok(DeviceLogin {
            device_code: field("device_code").ok_or(tr!("no device code"))?,
            user_code: field("user_code").ok_or(tr!("no user code"))?,
            uri: field("verification_url")
                .or_else(|| field("verification_uri"))
                .ok_or(tr!("no verification URI"))?,
            interval: Duration::from_secs(body["interval"].as_u64().unwrap_or(5).clamp(1, 60)),
            expires_in: Duration::from_secs(body["expires_in"].as_u64().unwrap_or(1800)),
        })
    }

    pub(super) fn poll_device_login(&self, login: &DeviceLogin) -> Poll {
        let secret = self.secret().unwrap_or_default();
        let result = self.form(
            "/token",
            &[
                ("client_id", &self.client_id),
                ("client_secret", &secret),
                ("device_code", &login.device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ],
        );
        match result {
            Ok((200, body)) => {
                let Some(refresh) = body["refresh_token"].as_str() else {
                    return Poll::Failed(tr!("Google sent no token").into());
                };
                (self.secrets).store(SecretKey::YouTubeRefreshToken, refresh);
                match self.take(&body) {
                    Ok(_) => Poll::Done,
                    Err(e) => Poll::Failed(e.to_string()),
                }
            }
            Ok((status, body)) => match body["error"].as_str() {
                Some("authorization_pending") => Poll::Pending,
                Some("slow_down") => Poll::SlowDown,
                Some("access_denied") => Poll::Failed(tr!("the login was declined").into()),
                Some("expired_token") => {
                    Poll::Failed(tr!("the code expired; connect again").into())
                }
                _ if status >= 500 => Poll::Pending,
                _ => Poll::Failed(oauth_message(status, &body)),
            },
            // Network trouble: try again at the next tick.
            Err(_) => Poll::Pending,
        }
    }

    fn take(&self, body: &Value) -> Result<String, ApiError> {
        let token = (body["access_token"].as_str())
            .ok_or_else(|| ApiError::Other(tr!("Google sent no token").into()))?;
        let lasts = Duration::from_secs(body["expires_in"].as_u64().unwrap_or(3600));
        if let Ok(mut access) = self.access.lock() {
            *access = Some(Access {
                token: token.to_owned(),
                // A new one in good time, before Google refuses this one.
                expires: Instant::now() + lasts.saturating_sub(Duration::from_secs(60)),
            });
        }
        Ok(token.to_owned())
    }

    fn refresh(&self) -> Result<String, ApiError> {
        let refresh = (self.secrets.load(SecretKey::YouTubeRefreshToken))
            .filter(|t| !t.is_empty())
            .ok_or(ApiError::Unauthorized)?;
        let secret = self.secret().unwrap_or_default();
        let result = self.form(
            "/token",
            &[
                ("client_id", &self.client_id),
                ("client_secret", &secret),
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
            ],
        );
        match result {
            Ok((200, body)) => self.take(&body),
            Ok((_, body)) if body["error"] == "invalid_grant" => Err(ApiError::Unauthorized),
            Ok((status @ 400..=403, body)) => Err(ApiError::Blocked(oauth_message(status, &body))),
            Ok((status, body)) => Err(ApiError::Other(oauth_message(status, &body))),
            Err(e) => Err(ApiError::Other(e)),
        }
    }

    /// The access token, renewed when it is about to run out.
    fn token(&self) -> Result<String, ApiError> {
        let current = self.access.lock().ok().and_then(|access| {
            (access.as_ref().filter(|a| a.expires > Instant::now())).map(|a| a.token.clone())
        });
        current.map_or_else(|| self.refresh(), Ok)
    }

    /// Withdraws the login at Google and deletes it here, with the client
    /// secret.
    pub(super) fn forget(&self) {
        if let Some(refresh) =
            (self.secrets.load(SecretKey::YouTubeRefreshToken)).filter(|t| !t.is_empty())
            && let Err(e) = self.form("/revoke", &[("token", &refresh)])
        {
            log::info!("YouTube: the login could not be withdrawn: {e}");
        }
        if let Ok(mut access) = self.access.lock() {
            *access = None;
        }
        self.secrets.store(SecretKey::YouTubeRefreshToken, "");
        self.secrets.store(SecretKey::YouTubeClientSecret, "");
    }

    // --- YouTube --------------------------------------------------------------------

    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        limit: Option<Duration>,
    ) -> Result<ureq::http::Response<ureq::Body>, ApiError> {
        let url = format!("{}{path}", self.endpoints.api);
        let send = |token: &str| {
            let bearer = format!("Bearer {token}");
            let limit = limit.unwrap_or(Duration::from_secs(15));
            if method == "POST" {
                (self.agent.post(&url).header("Authorization", bearer))
                    .send_json(body.unwrap_or(&Value::Null))
            } else {
                (self.agent.get(&url).header("Authorization", bearer))
                    .config()
                    .timeout_global(Some(limit))
                    .build()
                    .call()
            }
            .map_err(|e| ApiError::Other(no_answer(&e)))
        };
        let mut response = send(&self.token()?)?;
        if response.status().as_u16() == 401 {
            // Ended early, e.g. withdrawn: a new one shows whether for good.
            response = send(&self.refresh()?)?;
        }
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(response);
        }
        let body = response.body_mut().read_json::<Value>();
        Err(api_error(status, &body.unwrap_or(Value::Null)))
    }

    fn json(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, ApiError> {
        (self.send(method, path, body, None)?.body_mut())
            .read_json::<Value>()
            .map_err(|_| ApiError::Other(tr!("YouTube sent no answer").into()))
    }

    /// The channel's name.
    pub(super) fn channel(&self) -> Result<String, ApiError> {
        self.spend(quota::LOOK_UP);
        let body = self.json("GET", "/channels?part=snippet&mine=true", None)?;
        (body["items"][0]["snippet"]["title"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| {
                ApiError::Blocked(tr!("This Google account has no YouTube channel").into())
            })
    }

    /// The account's running broadcast, the one started last.
    pub(super) fn broadcast(&self) -> Result<Option<Broadcast>, ApiError> {
        self.spend(quota::LOOK_UP);
        let path = "/liveBroadcasts?part=snippet&broadcastStatus=active&maxResults=10";
        let body = self.json("GET", path, None)?;
        let started =
            |b: &Value| (b["snippet"]["actualStartTime"].as_str().unwrap_or_default()).to_owned();
        Ok((body["items"].as_array().into_iter().flatten())
            .filter(|b| {
                b["snippet"]["liveChatId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
            })
            .max_by_key(|b| started(b))
            .and_then(|b| b["snippet"]["liveChatId"].as_str())
            .map(|id| Broadcast {
                chat_id: id.to_owned(),
            }))
    }

    /// Opens the chat as a stream: answers come as they happen, for about
    /// 10 s, at the price of one look.
    pub(super) fn stream(
        &self,
        chat_id: &str,
        page: Option<&str>,
    ) -> Result<ureq::http::Response<ureq::Body>, ApiError> {
        self.spend(quota::READ_CHAT);
        let path = chat_path("/liveChat/messages/stream", chat_id, page);
        self.send("GET", &path, None, Some(STREAM_LIMIT))
    }

    /// One look into the chat.
    pub(super) fn messages(&self, chat_id: &str, page: Option<&str>) -> Result<Value, ApiError> {
        self.spend(quota::READ_CHAT);
        self.json("GET", &chat_path("/liveChat/messages", chat_id, page), None)
    }

    pub(super) fn send_chat(&self, chat_id: &str, text: &str) -> Result<(), ApiError> {
        self.spend(quota::SEND_CHAT);
        let message = json!({ "snippet": {
            "liveChatId": chat_id,
            "type": "textMessageEvent",
            "textMessageDetails": { "messageText": text },
        }});
        match self.json("POST", "/liveChat/messages?part=snippet", Some(&message)) {
            Ok(_) => Ok(()),
            // Google's words for it are "invalid message metadata".
            Err(ApiError::Other(_) | ApiError::PageToken) if text.chars().count() > 200 => Err(
                ApiError::Other(tr!("A YouTube message has at most 200 characters").into()),
            ),
            Err(e) => Err(e),
        }
    }
}

fn chat_path(path: &str, chat_id: &str, page: Option<&str>) -> String {
    let mut path = format!(
        "{path}?liveChatId={}&part=id,snippet,authorDetails",
        encode(chat_id)
    );
    if let Some(page) = page {
        path.push_str("&pageToken=");
        path.push_str(&encode(page));
    }
    path
}

fn unix_now() -> i64 {
    (SystemTime::now().duration_since(UNIX_EPOCH)).map_or(0, |d| d.as_secs() as i64)
}

/// What Google's OAuth server says went wrong.
fn oauth_message(status: u16, body: &Value) -> String {
    match body["error"].as_str() {
        Some("invalid_client" | "unauthorized_client" | "deleted_client") => {
            tr!("Google refused the Client ID or the client secret").into()
        }
        Some("invalid_scope") => {
            tr!("The Google app must be of the type “TVs and Limited Input devices”").into()
        }
        other => {
            let text = (body["error_description"].as_str()).or(other).map(plain);
            text.map_or_else(|| format!("HTTP {status}"), |t| format!("{t} ({status})"))
        }
    }
}

fn api_error(status: u16, body: &Value) -> ApiError {
    let error = &body["error"];
    let has = |wanted: &[&str]| {
        let lists = [&error["errors"], &error["details"]];
        (lists.into_iter().filter_map(Value::as_array).flatten())
            .filter_map(|e| e["reason"].as_str())
            .chain(error["status"].as_str())
            .any(|reason| wanted.contains(&reason))
    };
    if has(&["quotaExceeded", "dailyLimitExceeded"]) {
        ApiError::Quota
    } else if status == 429 || has(&["rateLimitExceeded", "userRateLimitExceeded"]) {
        ApiError::RateLimited
    } else if status == 401 {
        ApiError::Unauthorized
    } else if has(&["liveChatEnded", "liveChatNotFound"]) {
        ApiError::ChatEnded
    } else if has(&["liveChatDisabled"]) {
        ApiError::ChatDisabled
    } else if has(&["pageTokenInvalid"]) {
        ApiError::PageToken
    } else if has(&["accessNotConfigured", "SERVICE_DISABLED"]) {
        ApiError::Blocked(tr!("Turn on “YouTube Data API v3” for your Google Cloud project").into())
    } else if has(&["liveStreamingNotEnabled"]) {
        ApiError::Blocked(tr!("Live streaming is not enabled for this YouTube channel").into())
    } else if has(&["insufficientPermissions", "insufficientLivePermissions"]) {
        ApiError::Blocked(tr!("The login lacks a permission; connect again").into())
    } else if matches!(status, 404 | 405 | 501) {
        ApiError::Unknown
    } else {
        let text = error["message"].as_str().map(plain).unwrap_or_default();
        ApiError::Other(if text.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("{text} ({status})")
        })
    }
}

/// Google's messages carry links as HTML.
fn plain(text: &str) -> String {
    let mut tag = false;
    let text = text.chars().filter(|&c| {
        let shown = !tag && c != '<' && !c.is_control();
        tag = c == '<' || (tag && c != '>');
        shown
    });
    text.take(200).collect::<String>().trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(status: u16, reason: &str) -> ApiError {
        let error = json!({ "error": {
            "code": status, "message": "The request <a href=\"/youtube\">failed</a>.",
            "errors": [{ "domain": "youtube", "reason": reason }],
        }});
        api_error(status, &error)
    }

    #[test]
    fn errors_say_what_to_do() {
        assert_eq!(refused(403, "quotaExceeded"), ApiError::Quota);
        assert_eq!(refused(403, "rateLimitExceeded"), ApiError::RateLimited);
        assert_eq!(refused(403, "liveChatEnded"), ApiError::ChatEnded);
        assert_eq!(refused(404, "liveChatNotFound"), ApiError::ChatEnded);
        assert_eq!(refused(403, "liveChatDisabled"), ApiError::ChatDisabled);
        assert_eq!(refused(400, "pageTokenInvalid"), ApiError::PageToken);
        assert_eq!(refused(401, "authError"), ApiError::Unauthorized);
        assert_eq!(refused(404, "notFound"), ApiError::Unknown);
        assert!(matches!(
            refused(403, "accessNotConfigured"),
            ApiError::Blocked(_)
        ));
        assert_eq!(
            refused(400, "badRequest").to_string(),
            "The request failed. (400)"
        );
        // The newer form names the reason under `details`.
        let new = json!({ "error": { "status": "PERMISSION_DENIED",
            "details": [{ "reason": "SERVICE_DISABLED" }] }});
        assert!(matches!(api_error(403, &new), ApiError::Blocked(_)));
        assert_eq!(api_error(500, &Value::Null).to_string(), "HTTP 500");
    }

    #[test]
    fn login_errors_are_readable() {
        let wrong = json!({ "error": "invalid_client", "error_description": "Unauthorized" });
        assert!(oauth_message(401, &wrong).contains("client secret"));
        let other = json!({ "error": "x", "error_description": "Bad <b>thing</b>" });
        assert_eq!(oauth_message(400, &other), "Bad thing (400)");
    }

    #[test]
    fn ids_are_encoded() {
        assert_eq!(
            chat_path("/x", "a&b=", Some("p+1")),
            "/x?liveChatId=a%26b%3D&part=id,snippet,authorDetails&pageToken=p%2B1"
        );
    }
}
