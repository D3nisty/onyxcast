//! Platform connections (`docs/concept.md` §5.6): Twitch login, chat,
//! events and channel info, the chats of YouTube and Kick with their events,
//! and tips from Streamlabs and StreamElements.
//!
//! Every connection runs on its own blocking thread with its own reconnect
//! and backoff, and reports [`ServiceEvent`]s through a callback. Secrets
//! (the Twitch refresh token and the tip tokens) go through a
//! [`SecretStore`] the app provides; they never reach a log, and the
//! `Debug` output of anything holding one hides it.

mod cache;
mod images;
mod kick;
mod link;
mod lol;
#[cfg(debug_assertions)]
mod mock;
mod net;
mod shared_video;
mod speech;
mod tips;
mod twitch;
mod updates;
mod video_page;
mod vts;
mod youtube;

use std::sync::Arc;
use std::time::SystemTime;

use onyxcast_i18n::{tr, trn};

pub use cache::{DiskCache, Lru};
pub use images::{
    DISK_BUDGET, Frames, ImageStore, MEMORY_BUDGET, RemoteImage, SMALL, STILL,
    decode as decode_image, decode_sized as decode_image_sized, loaded as loaded_image,
};
pub use kick::{KICK_PORT, KICK_REDIRECT, KICK_WEBHOOK, Kick};
pub use link::ChatLink;
pub use lol::{LolClient, LolEvent, LolGame, LolMoment, LolState};
#[cfg(debug_assertions)]
pub use mock::{secrets as mock_secrets, visit as visit_mock};
pub use shared_video::{AboutVideo, SharedVideo, VideoRefusal, VideoSite};
pub use speech::{DownloadHandle, SpeechDownload, SpeechPaths, SpeechStore, speech_model_page};
pub use twitch::Twitch;
pub use twitch::actions::{
    AD_LENGTHS, ActionError, AdClock, AdPhase, AdSchedule, Blocked, NewPoll, POLL_LIMITS,
    PREDICTION_LIMITS, PollChoice, PollInfo, PollLimits, PollStatus, RAID_COUNTDOWN, RaidStream,
    RaidTarget, TwitchAccess, TwitchAction, TwitchDone, TwitchRequest, TwitchUpdate, blocked,
};
pub use twitch::enhanced::ask_for_qualities;
pub use twitch::ingests::{Ingest, nearest_ingests};
#[cfg(debug_assertions)]
pub use twitch::mock::secrets as twitch_mock_secrets;
pub use twitch::moderation::{
    ChatModes, HeldMessage, HeldReason, ModRequest, ModUpdate, ModeChange,
};
pub use twitch::notes::{ChatNote, NoteKind};
pub use twitch::rewards::{
    MAX_REWARDS, REWARD_COOLDOWN, REWARD_COST, REWARD_PROMPT, REWARD_TITLE, Reward, RewardNews,
    RewardParts, RewardRequest,
};
pub use twitch::watch::{
    WatchChannel, WatchChat, WatchNews, WatchRequest, WatchState, WatchStream,
};
pub use updates::{
    NewVersion, is_newer_version, may_look_for_versions, newer_version, release_page,
};
pub use video_page::{VideoNews, VideoPage, VideoSink};
pub use vts::{VTS_PORT, Vts, VtsModel, VtsNews, VtsSink, VtsState};
pub use youtube::YouTube;

/// Where the secrets live (the Windows Credential Manager in the app).
pub trait SecretStore: Send + Sync {
    fn load(&self, key: SecretKey) -> Option<String>;
    /// Stores `value`; an empty value deletes the secret.
    fn store(&self, key: SecretKey, value: &str);
}

/// The secrets the services keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKey {
    TwitchRefreshToken,
    StreamlabsSocketToken,
    StreamElementsJwt,
    YouTubeClientSecret,
    YouTubeRefreshToken,
    KickClientSecret,
    KickRefreshToken,
    VTubeStudioToken,
}

impl SecretKey {
    /// A stable name, e.g. for a credential target.
    pub fn name(self) -> &'static str {
        match self {
            Self::TwitchRefreshToken => "twitch-refresh-token",
            Self::StreamlabsSocketToken => "streamlabs-socket-token",
            Self::StreamElementsJwt => "streamelements-jwt",
            Self::YouTubeClientSecret => "youtube-client-secret",
            Self::YouTubeRefreshToken => "youtube-refresh-token",
            Self::KickClientSecret => "kick-client-secret",
            Self::KickRefreshToken => "kick-refresh-token",
            Self::VTubeStudioToken => "vtube-studio-token",
        }
    }
}

/// A platform or tip service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Service {
    Twitch,
    Streamlabs,
    StreamElements,
    YouTube,
    Kick,
}

impl Service {
    pub fn label(self) -> &'static str {
        match self {
            Self::Twitch => "Twitch",
            Self::Streamlabs => "Streamlabs",
            Self::StreamElements => "StreamElements",
            Self::YouTube => "YouTube",
            Self::Kick => "Kick",
        }
    }

    /// The name for plugins and the UI's models: `"twitch"`, `"youtube"`, …
    pub fn id(self) -> &'static str {
        match self {
            Self::Twitch => "twitch",
            Self::Streamlabs => "streamlabs",
            Self::StreamElements => "streamelements",
            Self::YouTube => "youtube",
            Self::Kick => "kick",
        }
    }

    /// Another platform than Twitch, whose chat and events must not show in
    /// the picture: it may go to Twitch, whose simulcasting rules forbid
    /// that (Terms of Service, section 11).
    pub fn is_foreign(self) -> bool {
        matches!(self, Self::YouTube | Self::Kick)
    }
}

/// A connection's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    /// Not set up (no login or token).
    Off,
    /// Waiting for the user to approve the login on the platform's site.
    /// Without a `code` there is none to enter there.
    Authorizing {
        code: String,
        uri: String,
    },
    Connecting,
    /// Connected; for a platform, as this channel.
    Connected {
        account: String,
    },
    /// Lost; retrying in a moment. The reason is for the user.
    Retrying {
        reason: String,
    },
    /// Stopped for good until the user acts (e.g. a token was refused).
    Failed {
        reason: String,
    },
}

/// A chat message.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub service: Service,
    /// The platform's message id.
    pub id: String,
    pub user: String,
    /// Who wrote it, as the platform's user id; empty if it isn't known.
    pub user_id: String,
    /// The name's colour as `#rrggbb`, if the user chose one.
    pub color: Option<String>,
    pub badges: Vec<Badge>,
    /// The whole message as plain text (emotes by name).
    pub text: String,
    /// The message split into text and emotes, in order.
    pub parts: Vec<ChatPart>,
    pub at: SystemTime,
}

/// A chat badge, e.g. moderator or subscriber.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    /// The badge set, e.g. `"broadcaster"`, `"moderator"`, `"subscriber"`.
    pub name: String,
    /// The badge picture (https), once the badge list is loaded.
    pub image: Option<String>,
}

/// A piece of a chat message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatPart {
    Text(String),
    /// An emote: its name (the text it stands for) and its picture (https).
    Emote {
        name: String,
        image: String,
    },
}

/// Where an emote comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmoteProvider {
    Twitch,
    SevenTv,
}

/// An emote the user can send: typing `name` in chat shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emote {
    pub provider: EmoteProvider,
    /// The code to type, e.g. `"Kappa"`.
    pub name: String,
    /// Its picture for the picker (https; animated where the emote is;
    /// 7TV's end in [`SMALL`]).
    pub image: String,
    /// The channel it comes from: an index into its list's groups.
    pub group: usize,
}

/// The emotes of one channel, or the global ones, in the picker's channel
/// filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmoteGroup {
    /// The channel's name; empty for the global emotes.
    pub name: String,
    /// The channel's profile picture (https, small), if known.
    pub image: Option<String>,
}

/// The emotes for the picker, after login and on each refresh.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmoteLists {
    /// Every Twitch emote the user may use (subscriptions, follower, bits,
    /// globals…), the channel's own first. Without `user:read:emotes` only
    /// the channel's own and the global ones.
    pub twitch: Vec<Emote>,
    /// The channels of `twitch`, in its order: the user's own, the others
    /// by name, then the global emotes.
    pub twitch_groups: Vec<EmoteGroup>,
    /// The channel's 7TV set, then 7TV's global set.
    pub seventv: Vec<Emote>,
    /// The groups of `seventv`: the channel's set, then the global one.
    pub seventv_groups: Vec<EmoteGroup>,
    /// The login lacks `user:read:emotes`: logging in again lists the
    /// emotes of the user's subscriptions too.
    pub needs_login: bool,
    /// The channel has a 7TV account (else only global 7TV emotes).
    pub seventv_channel: bool,
}

/// Something that happened on the channel.
#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub service: Service,
    pub kind: ActivityKind,
    /// Who did it; `None` for anonymous gifts and cheers.
    pub user: Option<String>,
    /// A message that came with it (resub, cheer or tip), may be empty.
    pub message: String,
    /// The channel a raid came from.
    pub channel: Option<RaidTarget>,
    pub at: SystemTime,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ActivityKind {
    Follow,
    /// A new subscription; `tier` is 1, 2 or 3 (Prime counts as 1), and 0
    /// here and below on platforms without tiers.
    Subscription {
        tier: u8,
    },
    Resubscription {
        tier: u8,
        months: u32,
    },
    GiftSubs {
        tier: u8,
        count: u32,
    },
    Cheer {
        bits: u32,
    },
    Raid {
        viewers: u32,
    },
    /// A tip; `amount` as the service formatted it, e.g. "$5.00".
    Tip {
        amount: String,
        value: f64,
        currency: String,
    },
    /// YouTube: a paid message or sticker.
    SuperChat {
        amount: String,
        value: f64,
        currency: String,
    },
    /// YouTube: a new member, or a higher level; `level` may be empty.
    Membership {
        level: String,
    },
    /// YouTube: a member's message for so many months.
    MemberMilestone {
        months: u32,
    },
    /// YouTube: memberships given to others.
    GiftMemberships {
        count: u32,
    },
    /// Kick: KICKs, its paid currency.
    Kicks {
        amount: u32,
    },
    /// Twitch: a viewer spent channel points on a reward. What they typed
    /// with it is the activity's message.
    Redemption {
        /// The redemption's own id, to mark it done or give the points back.
        id: String,
        reward_id: String,
        /// The reward's title.
        reward: String,
        cost: u32,
    },
}

impl ActivityKind {
    /// A short name for logs and plugins: `"follow"`, `"tip"`, …
    pub fn name(&self) -> &'static str {
        match self {
            Self::Follow => "follow",
            Self::Subscription { .. } => "subscription",
            Self::Resubscription { .. } => "resubscription",
            Self::GiftSubs { .. } => "gift",
            Self::Cheer { .. } => "cheer",
            Self::Raid { .. } => "raid",
            Self::Tip { .. } => "tip",
            Self::SuperChat { .. } => "superchat",
            Self::Membership { .. } => "membership",
            Self::MemberMilestone { .. } => "membership_milestone",
            Self::GiftMemberships { .. } => "membership_gift",
            Self::Kicks { .. } => "kicks",
            Self::Redemption { .. } => "redemption",
        }
    }
}

impl Activity {
    /// One line for the activity list, e.g. "Ada subscribed (Tier 1)".
    pub fn summary(&self) -> String {
        let who = self.user.as_deref().unwrap_or(tr!("Anonymous"));
        match &self.kind {
            ActivityKind::Follow => tr!("{0} followed", who),
            ActivityKind::Subscription { tier: 0 } => tr!("{0} subscribed", who),
            ActivityKind::Resubscription { tier: 0, months } => trn!(
                "{0} resubscribed for {n} month",
                "{0} resubscribed for {n} months",
                *months,
                who
            ),
            ActivityKind::GiftSubs { tier: 0, count } => {
                trn!("{0} gifted {n} sub", "{0} gifted {n} subs", *count, who)
            }
            ActivityKind::Subscription { tier } => tr!("{0} subscribed (Tier {1})", who, tier),
            ActivityKind::Resubscription { tier, months } => trn!(
                "{0} resubscribed for {n} month (Tier {1})",
                "{0} resubscribed for {n} months (Tier {1})",
                *months,
                who,
                tier
            ),
            ActivityKind::GiftSubs { tier, count } => trn!(
                "{0} gifted {n} Tier {1} sub",
                "{0} gifted {n} Tier {1} subs",
                *count,
                who,
                tier
            ),
            ActivityKind::Cheer { bits } => {
                trn!("{0} cheered {n} bit", "{0} cheered {n} bits", *bits, who)
            }
            ActivityKind::Raid { viewers } => trn!(
                "{0} raided with {n} viewer",
                "{0} raided with {n} viewers",
                *viewers,
                who
            ),
            ActivityKind::Tip { amount, .. } => tr!("{0} tipped {1}", who, amount),
            ActivityKind::SuperChat { amount, .. } => {
                tr!("{0} sent a Super Chat: {1}", who, amount)
            }
            ActivityKind::Membership { level } if level.is_empty() => {
                tr!("{0} became a member", who)
            }
            ActivityKind::Membership { level } => tr!("{0} became a member ({1})", who, level),
            ActivityKind::MemberMilestone { months } => trn!(
                "{0} has been a member for {n} month",
                "{0} has been a member for {n} months",
                *months,
                who
            ),
            ActivityKind::GiftMemberships { count } => trn!(
                "{0} gifted {n} membership",
                "{0} gifted {n} memberships",
                *count,
                who
            ),
            ActivityKind::Kicks { amount } => {
                trn!("{0} sent {n} KICK", "{0} sent {n} KICKs", *amount, who)
            }
            ActivityKind::Redemption { reward, .. } => tr!("{0} redeemed “{1}”", who, reward),
        }
    }
}

/// A Twitch game or category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    pub id: String,
    pub name: String,
}

/// What the services report. Sent from their threads.
#[derive(Debug, Clone, PartialEq)]
pub enum ServiceEvent {
    Connection(Service, Connection),
    /// YouTube's or Kick's chat opened, closed or has trouble.
    ChatLink(Service, ChatLink),
    Chat(ChatMessage),
    Activity(Activity),
    /// The channel's current title and category.
    ChannelInfo {
        title: String,
        category: Category,
    },
    /// Results of a category search, best first.
    Categories(Vec<Category>),
    /// The emotes the user can send (after login and refreshes).
    Emotes(EmoteLists),
    /// News for the quick actions (clips, ads, raids, polls, …).
    Twitch(TwitchUpdate),
    /// News for moderating the Twitch chat (removed messages, modes, …).
    Moderation(ModUpdate),
    /// News about other people's channels. Their messages come only here:
    /// nothing that plays into the stream listens to it.
    Watch(WatchNews),
    /// Something the user asked for failed (sending chat, changing the
    /// title, …). For a notice.
    Problem(Service, String),
}

/// The callback that receives events. Called from service threads.
pub type EventSink = Arc<dyn Fn(ServiceEvent) + Send + Sync>;

/// Installs the TLS crypto provider (ring) for the process. Call once at
/// start, before any service connects; later calls do nothing.
pub fn init_tls() {
    // ring rather than aws-lc-rs, which needs cmake and NASM to build on
    // Windows. rustls deprecates ring for lacking post-quantum key exchange;
    // Twitch and the tip services are fine without it.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let _ = provider.install_default();
}

/// Tip services: one thread each while a token is set.
pub struct Tips {
    streamlabs: Option<tips::TipThread>,
    streamelements: Option<tips::TipThread>,
    secrets: Arc<dyn SecretStore>,
    events: EventSink,
}

impl Tips {
    /// Connects the tip services whose tokens are stored.
    pub fn start(secrets: Arc<dyn SecretStore>, events: EventSink) -> Self {
        let mut tips = Self {
            streamlabs: None,
            streamelements: None,
            secrets,
            events,
        };
        tips.restart(Service::Streamlabs);
        tips.restart(Service::StreamElements);
        tips
    }

    /// Whether a token is stored for this tip service.
    pub fn has_token(&self, service: Service) -> bool {
        tip_key(service)
            .and_then(|key| self.secrets.load(key))
            .is_some_and(|t| !t.is_empty())
    }

    /// Stores a new token (empty removes it) and reconnects.
    pub fn set_token(&mut self, service: Service, token: &str) {
        if let Some(key) = tip_key(service) {
            self.secrets.store(key, token.trim());
            self.restart(service);
        }
    }

    fn restart(&mut self, service: Service) {
        let slot = match service {
            Service::Streamlabs => &mut self.streamlabs,
            Service::StreamElements => &mut self.streamelements,
            Service::Twitch | Service::YouTube | Service::Kick => return,
        };
        // Dropping the old thread's handle stops it.
        *slot = None;
        let token = tip_key(service)
            .and_then(|key| self.secrets.load(key))
            .filter(|t| !t.trim().is_empty());
        match token {
            Some(token) => {
                *slot = Some(tips::TipThread::start(service, token, self.events.clone()))
            }
            None => (self.events)(ServiceEvent::Connection(service, Connection::Off)),
        }
    }
}

fn tip_key(service: Service) -> Option<SecretKey> {
    match service {
        Service::Streamlabs => Some(SecretKey::StreamlabsSocketToken),
        Service::StreamElements => Some(SecretKey::StreamElementsJwt),
        Service::Twitch | Service::YouTube | Service::Kick => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_summaries() {
        let a = |kind, user: Option<&str>| Activity {
            service: Service::Twitch,
            kind,
            user: user.map(Into::into),
            message: String::new(),
            channel: None,
            at: SystemTime::now(),
        };
        assert_eq!(
            a(ActivityKind::Follow, Some("Ada")).summary(),
            "Ada followed"
        );
        assert_eq!(
            a(ActivityKind::GiftSubs { tier: 1, count: 5 }, None).summary(),
            "Anonymous gifted 5 Tier 1 subs"
        );
        assert_eq!(
            a(ActivityKind::Raid { viewers: 1 }, Some("Bo")).summary(),
            "Bo raided with 1 viewer"
        );
        // One of a thing takes the singular (QA F36).
        assert_eq!(
            a(ActivityKind::Cheer { bits: 1 }, Some("Di")).summary(),
            "Di cheered 1 bit"
        );
        assert_eq!(
            a(
                ActivityKind::Resubscription { tier: 2, months: 1 },
                Some("Ed")
            )
            .summary(),
            "Ed resubscribed for 1 month (Tier 2)"
        );
        let tip = ActivityKind::Tip {
            amount: "$5.00".into(),
            value: 5.0,
            currency: "USD".into(),
        };
        assert_eq!(a(tip, Some("Cy")).summary(), "Cy tipped $5.00");
    }
}
