//! The chat bot (`docs/concept.md` §5.38): what it answers and when. Plain
//! rules without a connection; the UI asks them for every chat message and
//! sends what they say.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use serde::{Deserialize, Serialize};

use crate::alert_text::{clean, fill_placeholders};

/// The longest text of a command or message, and of what is sent (Twitch
/// takes 500 characters).
pub const MAX_BOT_TEXT: usize = 400;
const MAX_SENT: usize = 500;
pub const MAX_BOT_ENTRIES: usize = 100;
/// The longest name of a command, without the "!".
const MAX_NAME: usize = 25;
const MAX_COOLDOWN: u32 = 3600;
const MAX_EACH: u32 = 100;
/// The most messages that wait to be sent.
const MAX_WAITING: usize = 10;
/// How often a message can come by itself.
const MINUTES: std::ops::RangeInclusive<u32> = 5..=240;
const MAX_LINES: u32 = 100;
/// The least time between two messages of the bot. Twitch takes 20 in 30
/// seconds, and the streamer writes too.
const GAP: Duration = Duration::from_secs(2);
/// The least time between two messages that come by themselves.
const TIMED_GAP: Duration = Duration::from_secs(60);
/// How long the bot's own messages are waited for to come back.
const ECHO: Duration = Duration::from_secs(30);

/// Who can use a command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotWho {
    #[default]
    Everyone,
    /// Subscribers, VIPs and moderators.
    Subs,
    /// Moderators and the streamer.
    Mods,
}

impl BotWho {
    pub const ALL: [Self; 3] = [Self::Everyone, Self::Subs, Self::Mods];

    pub fn label(self) -> &'static str {
        match self {
            Self::Everyone => tr!("Everyone"),
            Self::Subs => tr!("Subscribers, VIPs and moderators"),
            Self::Mods => tr!("Moderators and you"),
        }
    }

    /// What somebody with these chat badges may use at most.
    pub fn of_badges<'b>(badges: impl IntoIterator<Item = &'b str>) -> Self {
        (badges.into_iter())
            .map(|badge| match badge {
                "broadcaster" | "moderator" | "lead_moderator" | "staff" | "admin" => Self::Mods,
                "subscriber" | "founder" | "vip" => Self::Subs,
                _ => Self::Everyone,
            })
            .max()
            .unwrap_or_default()
    }
}

/// What a command does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotDoes {
    /// Says its text.
    #[default]
    Answer,
    /// Puts what the viewer wrote after it on the list of wishes
    /// (`crate::Wishes`), and says its text if it has one.
    Wish,
}

/// `!name` in the chat gets `text` as the answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotCommand {
    /// Without the "!", in small letters.
    pub name: String,
    pub does: BotDoes,
    pub text: String,
    pub who: BotWho,
    /// Seconds until it answers again.
    pub cooldown: u32,
    /// How many wishes of one viewer can wait; 0: any number.
    pub each: u32,
    /// How often it was used, for `{count}`.
    pub count: u64,
    pub off: bool,
}

impl Default for BotCommand {
    fn default() -> Self {
        Self {
            name: String::new(),
            does: BotDoes::Answer,
            text: String::new(),
            who: BotWho::Everyone,
            cooldown: 10,
            each: 3,
            count: 0,
            off: false,
        }
    }
}

/// A message that comes by itself while streaming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotMessage {
    pub text: String,
    pub minutes: u32,
    /// Only after so many chat messages since the last time, so the bot
    /// doesn't talk to itself.
    pub lines: u32,
    pub off: bool,
}

impl Default for BotMessage {
    fn default() -> Self {
        Self {
            text: String::new(),
            minutes: 15,
            lines: 5,
            off: false,
        }
    }
}

/// `[bot]` in `settings.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotSettings {
    /// It writes in the user's name, so it is off until they want it.
    pub on: bool,
    pub commands: Vec<BotCommand>,
    pub messages: Vec<BotMessage>,
}

/// What a text can have in it, without braces.
const PLACEHOLDERS: [&str; 9] = [
    "user", "target", "uptime", "title", "game", "song", "time", "count", "commands",
];
/// These need somebody who used a command.
const OF_COMMANDS: [&str; 3] = ["user", "target", "count"];

/// The placeholders as the user writes them: "{user}, {target}".
pub fn bot_placeholders(command: bool) -> String {
    let all: Vec<String> = (PLACEHOLDERS.iter())
        .filter(|p| command || !OF_COMMANDS.contains(p))
        .map(|p| format!("{{{p}}}"))
        .collect();
    all.join(", ")
}

fn check_text(text: &str, command: bool) -> Result<String, String> {
    let text = clean(text, MAX_SENT);
    if text.is_empty() {
        return Err(tr!("Write what the bot says.").into());
    }
    if text.chars().count() > MAX_BOT_TEXT {
        return Err(tr!(
            "The text is too long: at most {0} characters",
            MAX_BOT_TEXT
        ));
    }
    if text.starts_with('/') {
        return Err(tr!("The bot can't give Twitch commands such as /ban.").into());
    }
    if !command && let Some(wrong) = OF_COMMANDS.iter().find(|p| has_placeholder(&text, p)) {
        return Err(tr!(
            "{0} only works in the answer to a command",
            format!("{{{wrong}}}")
        ));
    }
    Ok(text)
}

/// Whether `text` has this placeholder.
fn has_placeholder(text: &str, name: &str) -> bool {
    let found = std::cell::Cell::new(false);
    fill_placeholders(text, 1, |p| {
        found.set(found.get() || p == name);
        None
    });
    found.get()
}

fn check_number(
    value: u32,
    range: std::ops::RangeInclusive<u32>,
    what: &str,
) -> Result<(), String> {
    if range.contains(&value) {
        return Ok(());
    }
    Err(tr!(
        "{0}: a number from {1} to {2}",
        what,
        range.start(),
        range.end()
    ))
}

impl BotCommand {
    /// The command as it is saved, or what is wrong with it. `others` are
    /// the names of the other commands.
    pub fn check<'o>(mut self, mut others: impl Iterator<Item = &'o str>) -> Result<Self, String> {
        let name = self.name.trim().trim_start_matches('!').to_lowercase();
        if name.is_empty() {
            return Err(tr!("Write what viewers type, e.g. !discord.").into());
        }
        if name.chars().count() > MAX_NAME || name.chars().any(|c| !c.is_alphanumeric() && c != '_')
        {
            return Err(tr!(
                "A command is one word of letters and digits, at most {0}",
                MAX_NAME
            ));
        }
        if others.any(|other| other == name) {
            return Err(tr!("There is already a command !{0}", name));
        }
        self.name = name;
        self.text = match self.does {
            BotDoes::Wish if self.text.trim().is_empty() => String::new(),
            _ => check_text(&self.text, true)?,
        };
        check_number(
            self.each,
            0..=MAX_EACH,
            tr!("Wishes one viewer can have waiting"),
        )?;
        check_number(
            self.cooldown,
            0..=MAX_COOLDOWN,
            tr!("Seconds until it answers again"),
        )?;
        Ok(self)
    }
}

impl BotMessage {
    pub fn check(mut self) -> Result<Self, String> {
        self.text = check_text(&self.text, false)?;
        check_number(self.minutes, MINUTES, tr!("Every so many minutes"))?;
        check_number(
            self.lines,
            0..=MAX_LINES,
            tr!("Only after so many chat messages"),
        )?;
        Ok(self)
    }
}

impl BotSettings {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether a text that is used has this placeholder.
    pub fn uses(&self, placeholder: &str) -> bool {
        self.on
            && (self.commands.iter().filter(|c| !c.off).map(|c| &c.text))
                .chain(self.messages.iter().filter(|m| !m.off).map(|m| &m.text))
                .any(|text| has_placeholder(text, placeholder))
    }

    /// The commands `who` can use: "!discord, !uptime".
    fn names_for(&self, who: BotWho, more: &[String]) -> String {
        let mut names: Vec<String> = (self.commands.iter())
            .filter(|c| !c.off && c.who <= who)
            .map(|c| format!("!{}", c.name))
            .chain(more.iter().cloned())
            .collect();
        names.sort();
        names.join(", ")
    }

    /// Whether there is a command of the user's with this name.
    pub fn has(&self, name: &str) -> bool {
        self.on && self.commands.iter().any(|c| !c.off && c.name == name)
    }

    /// `text` with its placeholders filled in, for somebody who may use as
    /// much as `who`. `more`: the commands that aren't in the settings of
    /// the bot, as viewers type them. `value` knows the placeholders this
    /// doesn't.
    pub fn say(
        &self,
        text: &str,
        who: BotWho,
        more: &[String],
        value: impl Fn(&str) -> Option<String>,
    ) -> String {
        let said = fill_placeholders(text, MAX_SENT, |name| match name {
            "commands" => Some(self.names_for(who, more)),
            _ => value(name),
        });
        clean(&said, MAX_SENT)
    }
}

/// A chat message as the bot sees it.
#[derive(Debug, Clone, Copy)]
pub struct BotHears<'m> {
    pub text: &'m str,
    pub who: BotWho,
}

/// A command somebody used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotAnswer {
    /// Its place in the settings.
    pub command: usize,
    /// The name after the command, if there is one: `!hug @Ada`.
    pub target: Option<String>,
    /// All that was written after the command. Never said in the chat.
    pub rest: String,
    /// The command answers; `false`: a wish counts, but the last answer
    /// was just now.
    pub answers: bool,
}

/// What the bot remembers while it runs.
#[derive(Debug, Default)]
pub struct Bot {
    /// When a command answered last, by name.
    answered: HashMap<String, Instant>,
    /// What is to be sent, one after the other.
    waiting: VecDeque<String>,
    /// What it sent and didn't hear back yet.
    echoes: VecDeque<(String, Instant)>,
    last_sent: Option<Instant>,
    last_timed: Option<Instant>,
    /// Since when the stream is on.
    live: Option<Instant>,
    /// For each message that comes by itself: when it came last and the
    /// chat messages since.
    timed: Vec<(Instant, u32)>,
}

impl Bot {
    /// The stream went on or off.
    pub fn set_live(&mut self, live: bool, now: Instant) {
        if live != self.live.is_some() {
            self.live = live.then_some(now);
            self.timed.clear();
        }
    }

    /// The messages were changed: their times start anew.
    pub fn messages_changed(&mut self) {
        self.timed.clear();
    }

    fn fill_timed(&mut self, settings: &BotSettings, now: Instant) {
        let count = settings.messages.len();
        if self.timed.len() != count {
            self.timed = vec![(now, 0); count];
        }
    }

    /// Whether this message from the bot's account is one of its own, come
    /// back like everyone's. Never an answer to those, or it would talk to
    /// itself. Asked once for every message.
    pub fn is_echo(&mut self, text: &str, now: Instant) -> bool {
        self.echoes
            .retain(|(_, at)| now.saturating_duration_since(*at) < ECHO);
        let text = text.trim();
        let Some(i) = self.echoes.iter().position(|(sent, _)| sent == text) else {
            return false;
        };
        self.echoes.remove(i);
        true
    }

    /// Hears a chat message that isn't an echo; says which command to
    /// answer, if any.
    pub fn hear(
        &mut self,
        settings: &BotSettings,
        message: BotHears<'_>,
        now: Instant,
    ) -> Option<BotAnswer> {
        if !settings.on {
            return None;
        }
        self.fill_timed(settings, now);
        for (_, lines) in &mut self.timed {
            *lines = lines.saturating_add(1);
        }
        let (name, rest) = bot_command(message.text)?;
        let (index, command) = (settings.commands.iter().enumerate())
            .find(|(_, c)| !c.off && c.name == name && c.who <= message.who)?;
        let since = |at: &Instant| now.saturating_duration_since(*at);
        let cooldown = Duration::from_secs(u64::from(command.cooldown));
        let answers =
            !self.is_full() && !(self.answered.get(&name)).is_some_and(|at| since(at) < cooldown);
        if answers {
            self.answered.insert(name, now);
        } else if command.does == BotDoes::Answer {
            return None;
        }
        Some(BotAnswer {
            command: index,
            target: rest.split_whitespace().next().and_then(target),
            rest: rest.to_owned(),
            answers,
        })
    }

    /// The message that is due, as its place in the settings.
    pub fn due(&mut self, settings: &BotSettings, now: Instant) -> Option<usize> {
        if !settings.on || self.live.is_none() {
            return None;
        }
        self.fill_timed(settings, now);
        let waits = |at: Option<Instant>, time| {
            at.is_some_and(|at| now.saturating_duration_since(at) < time)
        };
        if waits(self.last_timed, TIMED_GAP)
            || waits(self.last_sent, GAP)
            || !self.waiting.is_empty()
        {
            return None;
        }
        let due = |(message, (at, lines)): (&BotMessage, &(Instant, u32))| {
            let time = Duration::from_secs(u64::from(message.minutes) * 60);
            let late = now.saturating_duration_since(*at).checked_sub(time)?;
            (!message.off && *lines >= message.lines).then_some(late)
        };
        // The one that waits longest.
        let (_, index) = (settings.messages.iter().zip(&self.timed).enumerate())
            .filter_map(|(i, both)| Some((due(both)?, i)))
            .max_by_key(|(late, i)| (*late, std::cmp::Reverse(*i)))?;
        self.timed[index] = (now, 0);
        self.last_timed = Some(now);
        Some(index)
    }

    /// So much waits to be sent that nothing more is taken.
    pub fn is_full(&self) -> bool {
        self.waiting.len() >= MAX_WAITING
    }

    /// Puts a message behind those that wait to be sent.
    pub fn queue(&mut self, text: String) {
        if !text.is_empty() && !self.is_full() {
            self.waiting.push_back(text);
        }
    }

    /// What is to be sent now: not two messages at once.
    pub fn next_to_send(&mut self, now: Instant) -> Option<String> {
        if (self.last_sent).is_some_and(|at| now.saturating_duration_since(at) < GAP) {
            return None;
        }
        let text = self.waiting.pop_front()?;
        self.sent(&text, now);
        Some(text)
    }

    pub fn waits_to_send(&self) -> bool {
        !self.waiting.is_empty()
    }

    fn sent(&mut self, text: &str, now: Instant) {
        self.last_sent = Some(now);
        self.echoes.push_back((text.trim().to_owned(), now));
    }
}

/// The command in a chat message, in small letters without the "!", and what
/// is written after it.
pub fn bot_command(text: &str) -> Option<(String, &str)> {
    let text = text.trim().strip_prefix('!')?;
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (!name.is_empty()).then(|| (name.to_lowercase(), rest.trim()))
}

/// A channel's name typed after a command. Nothing else a viewer types is
/// repeated: it would be said in the streamer's name.
fn target(word: &str) -> Option<String> {
    let name = word.trim_start_matches('@');
    let fits = (1..=25).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    fits.then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, text: &str) -> BotCommand {
        BotCommand {
            name: name.into(),
            text: text.into(),
            ..BotCommand::default()
        }
    }

    fn settings() -> BotSettings {
        BotSettings {
            on: true,
            commands: vec![
                command("discord", "Join: example.com"),
                BotCommand {
                    who: BotWho::Mods,
                    cooldown: 0,
                    ..command("so", "Look at {target}!")
                },
            ],
            messages: vec![BotMessage {
                text: "Follow me".into(),
                minutes: 10,
                lines: 2,
                off: false,
            }],
        }
    }

    fn hears(text: &str) -> BotHears<'_> {
        BotHears {
            text,
            who: BotWho::Everyone,
        }
    }

    fn at(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn answers_commands_only() {
        let (mut bot, all, start) = (Bot::default(), settings(), Instant::now());
        let mut hear = |text: &str, s| {
            (bot.hear(&all, hears(text), at(start, s))).map(|answer| answer.command)
        };
        assert_eq!(hear("hello !discord", 0), None);
        assert_eq!(hear("!", 0), None);
        assert_eq!(hear("!discordant", 0), None);
        assert_eq!(hear(" !DISCORD please", 0), Some(0));
        // Again only after its time.
        assert_eq!(hear("!discord", 9), None);
        assert_eq!(hear("!discord", 10), Some(0));
        // Not for everyone.
        assert_eq!(hear("!so ada", 20), None);
        let off = BotSettings { on: false, ..all };
        assert_eq!(bot.hear(&off, hears("!discord"), at(start, 60)), None);
    }

    #[test]
    fn who_and_whom() {
        let (mut bot, all, start) = (Bot::default(), settings(), Instant::now());
        let mut of = |text: &str, s| {
            let message = BotHears {
                who: BotWho::of_badges(["subscriber", "moderator"]),
                ..hears(text)
            };
            bot.hear(&all, message, at(start, s)).unwrap().target
        };
        assert_eq!(of("!so @Ada_1 now", 0), Some("Ada_1".into()));
        assert_eq!(of("!so", 1), None);
        // Nothing a viewer could make the streamer say.
        assert_eq!(of("!so https://example.com", 2), None);
        assert_eq!(BotWho::of_badges(["vip"]), BotWho::Subs);
        assert_eq!(BotWho::of_badges(["premium"]), BotWho::Everyone);
        assert_eq!(BotWho::of_badges([]), BotWho::Everyone);
    }

    #[test]
    fn never_answers_itself() {
        let (mut bot, start) = (Bot::default(), Instant::now());
        let mut all = settings();
        all.commands[0].text = "!discord".into();
        all.commands[0].cooldown = 0;
        // The streamer can use commands too.
        assert!(!bot.is_echo("!discord", start));
        assert!(bot.hear(&all, hears("!discord"), start).is_some());
        bot.queue("!discord".into());
        assert_eq!(bot.next_to_send(start).as_deref(), Some("!discord"));
        assert!(bot.is_echo("!discord", at(start, 5)));
        // The streamer again.
        assert!(!bot.is_echo("!discord", at(start, 6)));
    }

    #[test]
    fn one_message_after_the_other() {
        let (mut bot, all, start) = (Bot::default(), settings(), Instant::now());
        bot.queue(String::new());
        assert!(!bot.waits_to_send());
        for i in 0..MAX_WAITING + 3 {
            bot.queue(format!("{i}"));
        }
        assert!(bot.is_full());
        // Nothing is promised that isn't said.
        assert_eq!(bot.hear(&all, hears("!discord"), start), None);
        assert_eq!(bot.next_to_send(start).as_deref(), Some("0"));
        assert_eq!(bot.next_to_send(at(start, 1)), None);
        assert_eq!(bot.next_to_send(at(start, 2)).as_deref(), Some("1"));
        assert!(bot.hear(&all, hears("!discord"), start).is_some());
    }

    #[test]
    fn wishes_count_without_an_answer() {
        let (mut bot, mut all, start) = (Bot::default(), settings(), Instant::now());
        all.commands.push(BotCommand {
            does: BotDoes::Wish,
            ..command("game", "")
        });
        let mut hear = |text: &str, s| {
            let answer = bot.hear(&all, hears(text), at(start, s))?;
            Some((answer.rest, answer.answers))
        };
        let wish = |text: &str, answers| Some((text.to_owned(), answers));
        assert_eq!(hear("!Game  Elden Ring ", 0), wish("Elden Ring", true));
        assert_eq!(hear("!game Portal", 1), wish("Portal", false));
        assert_eq!(hear("!game", 10), wish("", true));
        assert!(all.has("game") && !all.has("map"));
        // Its text can stay empty, an answer's can't.
        let check = |c: BotCommand| c.check(std::iter::empty());
        assert!(check(all.commands[2].clone()).is_ok());
        assert!(check(command("game", "")).is_err());
        assert_eq!(bot_command("! x"), None);
        assert_eq!(bot_command("!"), None);
    }

    #[test]
    fn messages_that_come_by_themselves() {
        let (mut bot, mut all, start) = (Bot::default(), settings(), Instant::now());
        all.messages.push(BotMessage {
            text: "Second".into(),
            minutes: 10,
            lines: 0,
            off: false,
        });
        // Not while offline.
        assert_eq!(bot.due(&all, at(start, 5000)), None);
        let start = at(start, 5000);
        bot.set_live(true, start);
        assert_eq!(bot.due(&all, start), None);
        assert_eq!(bot.due(&all, at(start, 599)), None);
        // The first waits for people to write something.
        assert_eq!(bot.due(&all, at(start, 600)), Some(1));
        bot.hear(&all, hears("hi"), at(start, 610));
        bot.hear(&all, hears("ho"), at(start, 611));
        // And not right after the other.
        assert_eq!(bot.due(&all, at(start, 620)), None);
        assert_eq!(bot.due(&all, at(start, 660)), Some(0));
        assert_eq!(bot.due(&all, at(start, 1199)), None);
        assert_eq!(bot.due(&all, at(start, 1200)), Some(1));
        bot.set_live(false, at(start, 1300));
        assert_eq!(bot.due(&all, at(start, 9000)), None);
    }

    #[test]
    fn what_can_be_saved() {
        let check = |c: BotCommand| c.check(["uptime"].into_iter());
        let good = check(command(" !Discord ", " Join\nus ")).unwrap();
        assert_eq!(
            (good.name.as_str(), good.text.as_str()),
            ("discord", "Join us")
        );
        assert!(check(command("größe", "1,80 m")).is_ok());
        for (name, text) in [
            ("", "x"),
            ("two words", "x"),
            ("!uptime", "x"),
            ("a", " "),
            ("a", "/ban ada"),
        ] {
            assert!(check(command(name, text)).is_err(), "{name} {text}");
        }
        assert!(check(command("a", &"x".repeat(MAX_BOT_TEXT + 1))).is_err());
        let message = |text: &str, minutes| BotMessage {
            text: text.into(),
            minutes,
            ..BotMessage::default()
        };
        assert!(message("On for {uptime}", 5).check().is_ok());
        assert!(message("Hi {user}", 5).check().is_err());
        assert!(message("Hi", 4).check().is_err());
    }

    #[test]
    fn fills_its_texts() {
        let all = settings();
        let say = |text: &str, who| {
            all.say(text, who, &[], |name| {
                (name == "user").then(|| "Ada".to_owned())
            })
        };
        assert_eq!(
            say("Hi {user}: {commands}", BotWho::Everyone),
            "Hi Ada: !discord"
        );
        assert_eq!(say("{commands}", BotWho::Mods), "!discord, !so");
        let more = ["!gamble".to_owned()];
        let said = all.say("{commands}", BotWho::Everyone, &more, |_| None);
        assert_eq!(said, "!discord, !gamble");
        assert_eq!(say("{nothing}", BotWho::Mods), "{nothing}");
        assert!(!all.uses("song"));
        assert!(all.uses("target"));
    }
}
