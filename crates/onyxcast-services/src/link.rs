//! What the YouTube and Kick chats share: their state besides the login, and
//! which messages were seen already.

use std::collections::VecDeque;
use std::time::SystemTime;

/// How a chat stands while its account is connected. Twitch has none: there
/// the login and the chat are one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ChatLink {
    /// No login.
    #[default]
    Off,
    /// YouTube: the chat opens with the stream, or on request.
    WaitingForStream,
    /// YouTube: no running broadcast yet; looking again soon.
    Searching,
    /// Messages come in and can be sent.
    Reading,
    /// Lost; trying again soon. The reason is for the user.
    Interrupted { reason: String },
    /// The platform's daily quota is used up until then.
    QuotaUsed { until: SystemTime },
    /// No chat for this broadcast or account. The reason is for the user.
    Unavailable { reason: String },
    /// Kick: receiving is off, sending works.
    SendOnly,
    /// Kick: set up, but nothing came through the tunnel yet.
    WaitingForEvents,
    /// Kick: receiving can't be set up; sending works.
    ReceiveFailed { reason: String },
}

impl ChatLink {
    /// Whether a message can be sent now.
    pub fn can_send(&self) -> bool {
        matches!(
            self,
            Self::Reading
                | Self::Interrupted { .. }
                | Self::SendOnly
                | Self::WaitingForEvents
                | Self::ReceiveFailed { .. }
        )
    }

    /// The state without the reason's text, for the log.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WaitingForStream => "waiting for the stream",
            Self::Searching => "looking for the broadcast",
            Self::Reading => "reading",
            Self::Interrupted { .. } => "interrupted",
            Self::QuotaUsed { .. } => "quota used up",
            Self::Unavailable { .. } => "unavailable",
            Self::SendOnly => "sending only",
            Self::WaitingForEvents => "waiting for the first event",
            Self::ReceiveFailed { .. } => "receiving failed",
        }
    }
}

/// The ids of the last messages. Both platforms may deliver one again.
#[derive(Default)]
pub(crate) struct Seen(VecDeque<String>);

impl Seen {
    const KEPT: usize = 2000;

    /// Whether `id` is new; it counts as seen from now on. Without an id
    /// nothing can be told apart, so that is always new.
    pub(crate) fn is_new(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        if self.0.iter().any(|known| known == id) {
            return false;
        }
        self.0.push_back(id.to_owned());
        if self.0.len() > Self::KEPT {
            self.0.pop_front();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_counts_once() {
        let mut seen = Seen::default();
        assert!(seen.is_new("a") && !seen.is_new("a") && seen.is_new("b"));
        assert!(seen.is_new("") && seen.is_new(""));
        for i in 0..Seen::KEPT {
            seen.is_new(&i.to_string());
        }
        assert_eq!(seen.0.len(), Seen::KEPT);
    }

    #[test]
    fn sending_needs_an_open_chat() {
        assert!(ChatLink::Reading.can_send() && ChatLink::SendOnly.can_send());
        for closed in [
            ChatLink::Off,
            ChatLink::WaitingForStream,
            ChatLink::Searching,
            ChatLink::QuotaUsed {
                until: SystemTime::UNIX_EPOCH,
            },
        ] {
            assert!(!closed.can_send(), "{closed:?}");
        }
    }
}
