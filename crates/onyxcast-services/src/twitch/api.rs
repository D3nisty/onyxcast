//! Twitch OAuth (device code flow as a public client) and the Helix API.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use onyxcast_i18n::tr;
use serde_json::{Value, json};

use crate::net::encode;
use crate::{SecretKey, SecretStore};

const ID: &str = "https://id.twitch.tv/oauth2";
const HELIX: &str = "https://api.twitch.tv/helix";

/// What Onyxcast asks for: reading and sending chat, follows, subs, bits,
/// changing the title and category, and listing the emotes the user may
/// send (the emote picker).
pub(crate) const SCOPES: &str = "user:read:chat user:write:chat moderator:read:followers \
     channel:read:subscriptions bits:read channel:manage:broadcast user:read:emotes";

/// Listing every emote the user may use ("Get User Emotes"). Logins from
/// before the emote picker lack it.
pub(crate) const EMOTES_SCOPE: &str = "user:read:emotes";

/// A started device login: the user enters `user_code` at `uri`.
pub(crate) struct DeviceLogin {
    pub device_code: String,
    pub user_code: String,
    pub uri: String,
    pub interval: Duration,
    pub expires_in: Duration,
}

/// Tokens from Twitch. The refresh token is single-use.
pub(crate) struct Tokens {
    pub access: String,
    pub refresh: String,
    /// What the login allows (Twitch lists it with every token).
    pub scopes: Vec<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tokens(hidden)")
    }
}

/// The result of polling a device login.
pub(crate) enum Poll {
    Pending,
    Done(Tokens),
    /// Expired, denied or invalid: start again.
    Failed(String),
}

#[derive(Debug)]
pub(crate) enum ApiError {
    /// The token was refused even after a refresh: log in again.
    Unauthorized,
    /// Anything else, for the user.
    Other(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => f.write_str(tr!("Twitch refused the login; connect again")),
            Self::Other(message) => f.write_str(message),
        }
    }
}

/// The logged-in account and its tokens, shared by the Twitch threads.
pub(crate) struct Session {
    agent: ureq::Agent,
    client_id: String,
    secrets: Arc<dyn SecretStore>,
    tokens: Mutex<Option<Tokens>>,
    /// The account: user id, login and display name.
    pub user: Mutex<Option<User>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct User {
    pub id: String,
    pub login: String,
    pub display_name: String,
}

impl Session {
    pub(crate) fn new(client_id: String, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            agent: crate::net::agent(),
            client_id,
            secrets,
            tokens: Mutex::new(None),
            user: Mutex::new(None),
        }
    }

    pub(crate) fn user(&self) -> Option<User> {
        self.user.lock().ok()?.clone()
    }

    /// Whether the current login allows `scope`.
    pub(crate) fn has_scope(&self, scope: &str) -> bool {
        (self.tokens.lock().ok()).is_some_and(|t| {
            t.as_ref()
                .is_some_and(|t| t.scopes.iter().any(|s| s == scope))
        })
    }

    fn form(&self, url: &str, fields: &[(&str, &str)]) -> Result<(u16, Value), String> {
        let mut response = self
            .agent
            .post(url)
            .send_form(fields.iter().copied())
            .map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_json::<Value>()
            .unwrap_or(Value::Null);
        Ok((status, body))
    }

    // --- Login ----------------------------------------------------------------------

    pub(crate) fn start_device_login(&self) -> Result<DeviceLogin, String> {
        let (status, body) = self.form(
            &format!("{ID}/device"),
            &[("client_id", &self.client_id), ("scopes", SCOPES)],
        )?;
        if status != 200 {
            return Err(error_message(&body, status));
        }
        let field = |key: &str| body[key].as_str().map(str::to_owned);
        Ok(DeviceLogin {
            device_code: field("device_code").ok_or(tr!("no device code"))?,
            user_code: field("user_code").ok_or(tr!("no user code"))?,
            uri: field("verification_uri").ok_or(tr!("no verification URI"))?,
            interval: Duration::from_secs(body["interval"].as_u64().unwrap_or(5).max(1)),
            expires_in: Duration::from_secs(body["expires_in"].as_u64().unwrap_or(1800)),
        })
    }

    pub(crate) fn poll_device_login(&self, login: &DeviceLogin) -> Poll {
        let result = self.form(
            &format!("{ID}/token"),
            &[
                ("client_id", &self.client_id),
                ("scopes", SCOPES),
                ("device_code", &login.device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ],
        );
        match result {
            Ok((200, body)) => match tokens(&body) {
                Some(tokens) => Poll::Done(tokens),
                None => Poll::Failed(tr!("Twitch sent no token").into()),
            },
            Ok((_, body)) if body["message"] == "authorization_pending" => Poll::Pending,
            // "slow_down" and network trouble: try again at the next tick.
            Ok((_, body)) if body["message"] == "slow_down" => Poll::Pending,
            Ok((status, body)) => Poll::Failed(error_message(&body, status)),
            Err(_) => Poll::Pending,
        }
    }

    /// Takes new tokens: stores the refresh token and looks up the account.
    pub(crate) fn accept(&self, tokens: Tokens) -> Result<User, ApiError> {
        self.secrets
            .store(SecretKey::TwitchRefreshToken, &tokens.refresh);
        if let Ok(mut slot) = self.tokens.lock() {
            *slot = Some(tokens);
        }
        let body = self.helix("GET", "/users", None)?;
        let u = &body["data"][0];
        let user = User {
            id: u["id"].as_str().unwrap_or_default().to_owned(),
            login: u["login"].as_str().unwrap_or_default().to_owned(),
            display_name: u["display_name"].as_str().unwrap_or_default().to_owned(),
        };
        if user.id.is_empty() {
            return Err(ApiError::Other(tr!("Twitch sent no account").into()));
        }
        if let Ok(mut slot) = self.user.lock() {
            *slot = Some(user.clone());
        }
        Ok(user)
    }

    /// Logs in with the stored refresh token, if there is one.
    pub(crate) fn resume(&self) -> Option<Result<User, ApiError>> {
        let refresh = self
            .secrets
            .load(SecretKey::TwitchRefreshToken)
            .filter(|t| !t.is_empty())?;
        Some(match self.refresh_with(&refresh) {
            Ok(tokens) => self.accept(tokens),
            Err(e) => Err(e),
        })
    }

    /// Forgets the login here and at Twitch.
    pub(crate) fn logout(&self) {
        let tokens = self.tokens.lock().ok().and_then(|mut t| t.take());
        if let Some(tokens) = tokens {
            let _ = self.form(
                &format!("{ID}/revoke"),
                &[("client_id", &self.client_id), ("token", &tokens.access)],
            );
        }
        if let Ok(mut user) = self.user.lock() {
            *user = None;
        }
        self.secrets.store(SecretKey::TwitchRefreshToken, "");
    }

    fn refresh_with(&self, refresh: &str) -> Result<Tokens, ApiError> {
        let result = self.form(
            &format!("{ID}/token"),
            &[
                ("client_id", &self.client_id),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
            ],
        );
        match result {
            Ok((200, body)) => {
                tokens(&body).ok_or(ApiError::Other(tr!("Twitch sent no token").into()))
            }
            Ok((400 | 401, _)) => Err(ApiError::Unauthorized),
            Ok((status, body)) => Err(ApiError::Other(error_message(&body, status))),
            Err(e) => Err(ApiError::Other(e)),
        }
    }

    /// Replaces the access token (and the single-use refresh token).
    fn refresh(&self) -> Result<(), ApiError> {
        let mut slot = self.tokens.lock().map_err(|_| ApiError::Unauthorized)?;
        let refresh = slot.as_ref().ok_or(ApiError::Unauthorized)?.refresh.clone();
        let tokens = self.refresh_with(&refresh)?;
        self.secrets
            .store(SecretKey::TwitchRefreshToken, &tokens.refresh);
        *slot = Some(tokens);
        Ok(())
    }

    // --- Helix ----------------------------------------------------------------------

    /// Calls Helix; refreshes the token once if it expired.
    pub(crate) fn helix(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ApiError> {
        for attempt in 0..2 {
            let access = self
                .tokens
                .lock()
                .ok()
                .and_then(|t| t.as_ref().map(|t| t.access.clone()))
                .ok_or(ApiError::Unauthorized)?;
            let url = format!("{HELIX}{path}");
            let auth = format!("Bearer {access}");
            let request = |method: &str| match method {
                "POST" => self.agent.post(&url),
                "PATCH" => self.agent.patch(&url),
                _ => self.agent.post(&url),
            };
            let result = match (method, body) {
                ("GET", _) => self
                    .agent
                    .get(&url)
                    .header("Client-Id", &self.client_id)
                    .header("Authorization", &auth)
                    .call(),
                (_, Some(body)) => request(method)
                    .header("Client-Id", &self.client_id)
                    .header("Authorization", &auth)
                    .send_json(body),
                (_, None) => request(method)
                    .header("Client-Id", &self.client_id)
                    .header("Authorization", &auth)
                    .send_empty(),
            };
            let mut response = result.map_err(|e| ApiError::Other(e.to_string()))?;
            let status = response.status().as_u16();
            let value = response
                .body_mut()
                .read_json::<Value>()
                .unwrap_or(Value::Null);
            match status {
                200..=299 => return Ok(value),
                401 if attempt == 0 => self.refresh()?,
                401 => return Err(ApiError::Unauthorized),
                _ => return Err(ApiError::Other(error_message(&value, status))),
            }
        }
        Err(ApiError::Unauthorized)
    }

    pub(crate) fn send_chat(&self, text: &str) -> Result<(), ApiError> {
        let user = self.user().ok_or(ApiError::Unauthorized)?;
        let body = json!({ "broadcaster_id": user.id, "sender_id": user.id, "message": text });
        let reply = self.helix("POST", "/chat/messages", Some(&body))?;
        let sent = &reply["data"][0];
        if sent["is_sent"] == false {
            let why = sent["drop_reason"]["message"]
                .as_str()
                .unwrap_or(tr!("Twitch did not send the message"));
            return Err(ApiError::Other(why.to_owned()));
        }
        Ok(())
    }

    pub(crate) fn channel(&self) -> Result<(String, crate::Category), ApiError> {
        let user = self.user().ok_or(ApiError::Unauthorized)?;
        let body = self.helix(
            "GET",
            &format!("/channels?broadcaster_id={}", user.id),
            None,
        )?;
        let c = &body["data"][0];
        Ok((
            c["title"].as_str().unwrap_or_default().to_owned(),
            crate::Category {
                id: c["game_id"].as_str().unwrap_or_default().to_owned(),
                name: c["game_name"].as_str().unwrap_or_default().to_owned(),
            },
        ))
    }

    pub(crate) fn set_channel(&self, title: &str, category_id: &str) -> Result<(), ApiError> {
        let user = self.user().ok_or(ApiError::Unauthorized)?;
        let mut body = json!({ "title": title });
        if !category_id.is_empty() {
            body["game_id"] = json!(category_id);
        }
        self.helix(
            "PATCH",
            &format!("/channels?broadcaster_id={}", user.id),
            Some(&body),
        )
        .map(drop)
    }

    pub(crate) fn search_categories(&self, query: &str) -> Result<Vec<crate::Category>, ApiError> {
        let body = self.helix(
            "GET",
            &format!("/search/categories?first=8&query={}", encode(query)),
            None,
        )?;
        Ok(body["data"]
            .as_array()
            .map(|list| {
                list.iter()
                    .map(|c| crate::Category {
                        id: c["id"].as_str().unwrap_or_default().to_owned(),
                        name: c["name"].as_str().unwrap_or_default().to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Subscribes the EventSub WebSocket session to an event.
    pub(crate) fn subscribe(
        &self,
        session_id: &str,
        kind: &str,
        version: &str,
        condition: Value,
    ) -> Result<(), ApiError> {
        let body = json!({
            "type": kind,
            "version": version,
            "condition": condition,
            "transport": { "method": "websocket", "session_id": session_id },
        });
        self.helix("POST", "/eventsub/subscriptions", Some(&body))
            .map(drop)
    }
}

/// Tokens from a token reply. `scope` is a list; a missing one counts as
/// no scopes, so features that need one ask for a new login.
fn tokens(body: &Value) -> Option<Tokens> {
    Some(Tokens {
        access: body["access_token"].as_str()?.to_owned(),
        refresh: body["refresh_token"].as_str()?.to_owned(),
        scopes: (body["scope"].as_array().into_iter().flatten())
            .filter_map(|s| s.as_str().map(str::to_owned))
            .collect(),
    })
}

/// Twitch's error body (`{"status":400,"message":"…"}`) for the user.
fn error_message(body: &Value, status: u16) -> String {
    match body["message"].as_str() {
        Some(message) if !message.is_empty() => format!("Twitch: {message} ({status})"),
        _ => tr!("Twitch answered {0}", status),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoSecrets;

    impl SecretStore for NoSecrets {
        fn load(&self, _: SecretKey) -> Option<String> {
            None
        }
        fn store(&self, _: SecretKey, _: &str) {}
    }

    #[test]
    fn asks_for_the_emotes_scope() {
        assert!(SCOPES.split_whitespace().any(|s| s == EMOTES_SCOPE));
    }

    #[test]
    fn scopes_come_with_the_tokens() {
        let reply = json!({
            "access_token": "a", "refresh_token": "r",
            "scope": ["user:read:chat", "user:read:emotes"], "token_type": "bearer"
        });
        let session = Session::new("id".into(), Arc::new(NoSecrets));
        assert!(!session.has_scope(EMOTES_SCOPE));
        *session.tokens.lock().unwrap() = tokens(&reply);
        assert!(session.has_scope(EMOTES_SCOPE));
        assert!(!session.has_scope("channel:bot"));
        // A login from before the picker: no emotes scope.
        let old = json!({ "access_token": "a", "refresh_token": "r", "scope": ["user:read:chat"] });
        *session.tokens.lock().unwrap() = tokens(&old);
        assert!(!session.has_scope(EMOTES_SCOPE));
        // No scope list at all counts as none.
        let bare = tokens(&json!({ "access_token": "a", "refresh_token": "r" })).unwrap();
        assert!(bare.scopes.is_empty());
        assert!(tokens(&json!({ "access_token": "a" })).is_none());
    }
}
