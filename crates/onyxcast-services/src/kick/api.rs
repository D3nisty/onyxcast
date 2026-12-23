//! Kick's OAuth (authorization code with PKCE) and its public API.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use data_encoding::{BASE64, BASE64URL_NOPAD};
use onyxcast_i18n::tr;
use ring::rand::{SecureRandom as _, SystemRandom};
use serde_json::{Value, json};

use super::parse::{EVENTS, PublicKey};
use crate::net::{encode, no_answer};
use crate::{SecretKey, SecretStore};

/// Where Kick is.
pub(super) struct Endpoints {
    oauth: String,
    api: String,
}

impl Endpoints {
    pub(super) fn kick() -> Self {
        Self {
            oauth: "https://id.kick.com/oauth".into(),
            api: "https://api.kick.com/public/v1".into(),
        }
    }

    /// A stand-in on this PC, at `http://127.0.0.1:<port>`.
    #[cfg(debug_assertions)]
    pub(super) fn at(base: &str) -> Self {
        Self {
            oauth: format!("{base}/kick/oauth"),
            api: format!("{base}/kick/public/v1"),
        }
    }
}

/// Who the user is, sending chat, and subscribing to the channel's events.
const SCOPES: &str = "user:read chat:write events:subscribe";

/// A started login: the browser opens `uri` and comes back with a code and
/// this `state`.
pub(super) struct BrowserLogin {
    pub uri: String,
    pub state: String,
    verifier: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct User {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ApiError {
    /// The login ended or was withdrawn: connect again.
    Unauthorized,
    /// Retrying won't help until the user does something.
    Blocked(String),
    /// Anything else, for the user.
    Other(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unauthorized => tr!("Kick ended the login; connect again"),
            Self::Blocked(message) | Self::Other(message) => message,
        })
    }
}

struct Access {
    token: String,
    expires: Instant,
}

/// The connected account, shared by the Kick threads.
pub(super) struct Session {
    agent: ureq::Agent,
    endpoints: Endpoints,
    client_id: String,
    redirect: String,
    secrets: Arc<dyn SecretStore>,
    access: Mutex<Option<Access>>,
    /// Held while renewing: each refresh token works once.
    renewing: Mutex<()>,
}

impl Session {
    pub(super) fn new(
        client_id: String,
        redirect: String,
        secrets: Arc<dyn SecretStore>,
        endpoints: Endpoints,
        agent: ureq::Agent,
    ) -> Self {
        Self {
            agent,
            endpoints,
            client_id,
            redirect,
            secrets,
            access: Mutex::new(None),
            renewing: Mutex::new(()),
        }
    }

    fn secret(&self) -> Option<String> {
        (self.secrets.load(SecretKey::KickClientSecret)).filter(|s| !s.is_empty())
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
        (self.secrets.load(SecretKey::KickRefreshToken)).is_some_and(|t| !t.is_empty())
    }

    pub(super) fn start_login(&self) -> Result<BrowserLogin, String> {
        if self.secret().is_none() {
            return Err(tr!("Enter the client secret first").into());
        }
        let random = || {
            let mut bytes = [0; 32];
            (SystemRandom::new().fill(&mut bytes)).map(|()| BASE64URL_NOPAD.encode(&bytes))
        };
        let (Ok(verifier), Ok(state)) = (random(), random()) else {
            return Err(tr!("Windows gave no random number").into());
        };
        let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
        let uri = format!(
            "{}/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}\
             &code_challenge={}&code_challenge_method=S256&state={state}",
            self.endpoints.oauth,
            encode(&self.client_id),
            encode(&self.redirect),
            encode(SCOPES),
            BASE64URL_NOPAD.encode(digest.as_ref()),
        );
        Ok(BrowserLogin {
            uri,
            state,
            verifier,
        })
    }

    /// Trades the code the browser brought for the login.
    pub(super) fn finish_login(&self, login: &BrowserLogin, code: &str) -> Result<(), ApiError> {
        let secret = self.secret().unwrap_or_default();
        let result = self.form(
            "/token",
            &[
                ("grant_type", "authorization_code"),
                ("client_id", &self.client_id),
                ("client_secret", &secret),
                ("redirect_uri", &self.redirect),
                ("code_verifier", &login.verifier),
                ("code", code),
            ],
        );
        match result {
            Ok((200, body)) => self.take(&body).map(drop),
            Ok((status, body)) => Err(ApiError::Blocked(oauth_message(status, &body))),
            Err(e) => Err(ApiError::Other(e)),
        }
    }

    fn take(&self, body: &Value) -> Result<String, ApiError> {
        let missing = || ApiError::Other(tr!("Kick sent no token").into());
        let token = body["access_token"].as_str().ok_or_else(missing)?;
        // Each refresh token works once.
        if let Some(refresh) = body["refresh_token"].as_str() {
            self.secrets.store(SecretKey::KickRefreshToken, refresh);
        }
        // Said to be a number; text would do too.
        let lasts = (body["expires_in"].as_u64())
            .or_else(|| body["expires_in"].as_str()?.parse().ok())
            .unwrap_or(3600);
        if let Ok(mut access) = self.access.lock() {
            *access = Some(Access {
                token: token.to_owned(),
                expires: Instant::now() + Duration::from_secs(lasts.saturating_sub(60)),
            });
        }
        Ok(token.to_owned())
    }

    /// The access token, renewed when it is about to run out.
    fn token(&self) -> Result<String, ApiError> {
        self.current().map_or_else(|| self.renew(None), Ok)
    }

    fn current(&self) -> Option<String> {
        let access = self.access.lock().ok()?;
        let access = access.as_ref().filter(|a| a.expires > Instant::now())?;
        Some(access.token.clone())
    }

    /// A new access token in place of `refused` (or of one run out), unless
    /// another thread got one meanwhile.
    fn renew(&self, refused: Option<&str>) -> Result<String, ApiError> {
        let _renewing = self.renewing.lock();
        if let Some(token) = self.current().filter(|t| Some(t.as_str()) != refused) {
            return Ok(token);
        }
        let refresh = (self.secrets.load(SecretKey::KickRefreshToken))
            .filter(|t| !t.is_empty())
            .ok_or(ApiError::Unauthorized)?;
        let secret = self.secret().unwrap_or_default();
        let result = self.form(
            "/token",
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &self.client_id),
                ("client_secret", &secret),
                ("refresh_token", &refresh),
            ],
        );
        match result {
            Ok((200, body)) => self.take(&body),
            Ok((_, body)) if body["error"] == "invalid_client" => {
                Err(ApiError::Blocked(oauth_message(401, &body)))
            }
            Ok((400 | 401, _)) => Err(ApiError::Unauthorized),
            Ok((status, body)) => Err(ApiError::Other(oauth_message(status, &body))),
            Err(e) => Err(ApiError::Other(e)),
        }
    }

    /// Withdraws the login at Kick and deletes it here, with the client
    /// secret.
    pub(super) fn forget(&self) {
        let refresh = (self.secrets.load(SecretKey::KickRefreshToken)).filter(|t| !t.is_empty());
        if let Some(refresh) = refresh {
            let secret = self.secret().unwrap_or_default();
            let login = BASE64.encode(format!("{}:{secret}", self.client_id).as_bytes());
            let result = (self.agent)
                .post(format!("{}/revoke", self.endpoints.oauth))
                .header("Authorization", format!("Basic {login}"))
                .send_form([("token", &*refresh), ("token_type_hint", "refresh_token")]);
            if let Err(e) = result {
                log::info!("Kick: the login could not be withdrawn: {}", no_answer(&e));
            }
        }
        if let Ok(mut access) = self.access.lock() {
            *access = None;
        }
        self.secrets.store(SecretKey::KickRefreshToken, "");
        self.secrets.store(SecretKey::KickClientSecret, "");
    }

    // --- The API --------------------------------------------------------------------

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, ApiError> {
        let url = format!("{}{path}", self.endpoints.api);
        let send = |token: &str| {
            let bearer = format!("Bearer {token}");
            match method {
                "POST" => (self.agent.post(&url).header("Authorization", bearer))
                    .send_json(body.unwrap_or(&Value::Null)),
                "DELETE" => (self.agent.delete(&url))
                    .header("Authorization", bearer)
                    .call(),
                _ => (self.agent.get(&url))
                    .header("Authorization", bearer)
                    .call(),
            }
            .map_err(|e| ApiError::Other(no_answer(&e)))
        };
        let token = self.token()?;
        let mut response = send(&token)?;
        if response.status().as_u16() == 401 {
            response = send(&self.renew(Some(&token))?)?;
        }
        let status = response.status().as_u16();
        let body = (response.body_mut().read_json::<Value>()).unwrap_or(Value::Null);
        match status {
            200..=299 => Ok(body),
            401 => Err(ApiError::Unauthorized),
            429 => Err(ApiError::Other(
                tr!("Kick wants a pause; try again in a moment").into(),
            )),
            _ => {
                let text = short(body["message"].as_str().unwrap_or_default());
                Err(ApiError::Other(if text.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("{text} ({status})")
                }))
            }
        }
    }

    pub(super) fn user(&self) -> Result<User, ApiError> {
        let body = self.call("GET", "/users", None)?;
        let user = &body["data"][0];
        match (user["user_id"].as_u64(), user["name"].as_str()) {
            (Some(id), Some(name)) => Ok(User {
                id,
                name: name.to_owned(),
            }),
            _ => Err(ApiError::Other(tr!("Kick sent no account").into())),
        }
    }

    /// Sends a message to the user's own channel; returns its id.
    pub(super) fn send_chat(&self, user: &User, text: &str) -> Result<String, ApiError> {
        let message = json!({
            "type": "user", "broadcaster_user_id": user.id, "content": text,
        });
        let body = self.call("POST", "/chat", Some(&message))?;
        if body["data"]["is_sent"] == false {
            return Err(ApiError::Other(tr!("Kick did not take the message").into()));
        }
        Ok((body["data"]["message_id"].as_str().unwrap_or_default()).to_owned())
    }

    pub(super) fn public_key(&self) -> Result<PublicKey, ApiError> {
        let body = self.call("GET", "/public-key", None)?;
        (body["data"]["public_key"].as_str())
            .and_then(PublicKey::parse)
            .ok_or_else(|| ApiError::Other(tr!("Kick sent no key to check its events with").into()))
    }

    /// The ids of this app's subscriptions to the channel, by event.
    fn subscriptions(&self) -> Result<Vec<(String, String)>, ApiError> {
        let body = self.call("GET", "/events/subscriptions", None)?;
        Ok((body["data"].as_array().into_iter().flatten())
            .filter_map(|s| {
                Some((
                    s["event"].as_str()?.to_owned(),
                    s["id"].as_str()?.to_owned(),
                ))
            })
            .collect())
    }

    /// Asks Kick for the channel's events, those it doesn't send already.
    pub(super) fn subscribe(&self) -> Result<(), ApiError> {
        let present = self.subscriptions()?;
        let missing: Vec<Value> = (EVENTS.iter())
            .filter(|event| !present.iter().any(|(name, _)| name == *event))
            .map(|event| json!({ "name": event, "version": 1 }))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let request = json!({ "method": "webhook", "events": missing });
        let body = self.call("POST", "/events/subscriptions", Some(&request))?;
        let refused = (body["data"].as_array().into_iter().flatten())
            .find_map(|s| s["error"].as_str().filter(|e| !e.is_empty()));
        match refused {
            Some(why) => Err(ApiError::Blocked(tr!(
                "Kick doesn't send the events: {0}",
                short(why)
            ))),
            None => Ok(()),
        }
    }

    pub(super) fn unsubscribe(&self) -> Result<(), ApiError> {
        let ids: Vec<String> = (self.subscriptions()?.iter())
            .filter(|(event, _)| EVENTS.contains(&event.as_str()))
            .map(|(_, id)| format!("id={}", encode(id)))
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let path = format!("/events/subscriptions?{}", ids.join("&"));
        self.call("DELETE", &path, None).map(drop)
    }
}

/// What Kick's OAuth server says went wrong.
fn oauth_message(status: u16, body: &Value) -> String {
    match body["error"].as_str() {
        Some("invalid_client" | "unauthorized_client") => {
            tr!("Kick refused the Client ID or the client secret").into()
        }
        other => {
            let text = (body["error_description"].as_str())
                .or(body["message"].as_str())
                .or(other)
                .map(short);
            text.map_or_else(|| format!("HTTP {status}"), |t| format!("{t} ({status})"))
        }
    }
}

fn short(text: &str) -> String {
    let text = text.chars().filter(|c| !c.is_control());
    text.take(200).collect::<String>().trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed;

    impl SecretStore for Fixed {
        fn load(&self, _: SecretKey) -> Option<String> {
            Some("SECRET".into())
        }

        fn store(&self, _: SecretKey, _: &str) {}
    }

    #[test]
    fn a_login_is_bound_to_this_app() {
        let session = Session::new(
            "id&x".into(),
            "http://localhost:1/kick/callback".into(),
            Arc::new(Fixed),
            Endpoints::kick(),
            crate::net::agent(),
        );
        let (a, b) = (
            session.start_login().unwrap(),
            session.start_login().unwrap(),
        );
        assert!(a.state != b.state && a.verifier != b.verifier);
        // PKCE wants 43 to 128 characters.
        assert_eq!(a.verifier.len(), 43);
        assert!(a.uri.starts_with("https://id.kick.com/oauth/authorize?"));
        assert!(a.uri.contains("client_id=id%26x&"));
        assert!(
            a.uri
                .contains("redirect_uri=http%3A%2F%2Flocalhost%3A1%2Fkick%2Fcallback&")
        );
        assert!(a.uri.contains("code_challenge_method=S256"));
        // Neither secret is in the address the browser gets.
        assert!(!a.uri.contains(&a.verifier) && !a.uri.contains("SECRET"));
    }

    #[test]
    fn login_errors_are_readable() {
        let wrong = json!({ "error": "invalid_client" });
        assert!(oauth_message(401, &wrong).contains("client secret"));
        assert_eq!(oauth_message(400, &json!({ "message": "No" })), "No (400)");
        assert_eq!(oauth_message(502, &Value::Null), "HTTP 502");
    }
}
