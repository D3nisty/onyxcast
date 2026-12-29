//! What alerts say (`docs/concept.md` §5.7): the user's own text for a kind
//! of event with placeholders like `{name}`, or Onyxcast's wording in the
//! app's language. What viewers wrote is put in as it is and never looked
//! through for placeholders.

use onyxcast_i18n::{integer_in, language, tr, trn};

use crate::AlertEvent;

/// The longest text of the user's own, in characters.
pub const MAX_ALERT_TEXT: usize = 100;
/// The longest name or the like in a text.
pub const MAX_VALUE: usize = 80;
/// The longest title with Onyxcast's wording, with a text of the user's
/// own, and a name or message in the latter.
const MAX_TITLE: usize = 80;
const MAX_OWN_TITLE: usize = 160;
/// The longest message under the title.
const MAX_MESSAGE: usize = 200;

/// What the placeholders of one alert stand for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AlertWords {
    pub name: String,
    /// Bits, months, viewers or gifted subs; a reward's price.
    pub count: i64,
    /// A tip as its service writes it, e.g. "$5.00".
    pub amount: String,
    pub reward: String,
    pub message: String,
}

/// A piece of an alert's title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertRun {
    pub text: String,
    /// The viewer's name, which can have a colour of its own.
    pub is_name: bool,
}

impl From<&str> for AlertRun {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            is_name: false,
        }
    }
}

impl AlertEvent {
    /// The placeholders a text for this event can have, without braces.
    pub fn placeholders(self) -> &'static [&'static str] {
        match self {
            Self::Follow | Self::Giveaway => &["name"],
            Self::Sub => &["name", "message"],
            Self::Resub => &["name", "months", "message"],
            Self::Gift => &["name", "amount"],
            Self::Cheer | Self::Tip => &["name", "amount", "message"],
            Self::Raid => &["name", "viewers"],
            Self::Redemption => &["name", "reward", "amount", "message"],
        }
    }

    /// The placeholders as the user writes them: "{name}, {amount}".
    pub fn placeholder_list(self) -> String {
        let all: Vec<String> = (self.placeholders().iter())
            .map(|p| format!("{{{p}}}"))
            .collect();
        all.join(", ")
    }

    /// Onyxcast's wording with placeholders, but for the count: one of a
    /// thing takes the singular.
    fn wording(self, count: i64) -> String {
        let who = "{name}";
        match self {
            Self::Follow => tr!("{0} followed!", who),
            Self::Sub => tr!("{0} subscribed!", who),
            Self::Resub => trn!(
                "{0} resubscribed for {n} month!",
                "{0} resubscribed for {n} months!",
                count,
                who
            ),
            Self::Gift => trn!("{0} gifted a sub!", "{0} gifted {n} subs!", count, who),
            Self::Cheer => trn!("{0} cheered {n} bit!", "{0} cheered {n} bits!", count, who),
            Self::Raid => trn!(
                "{0} is raiding with {n} viewer!",
                "{0} is raiding with {n} viewers!",
                count,
                who
            ),
            Self::Tip => tr!("{0} tipped {1}!", who, "{amount}"),
            Self::Redemption => tr!("{0} redeemed “{1}”!", who, "{reward}"),
            Self::Giveaway => tr!("{0} wins the giveaway!", who),
        }
    }

    /// Onyxcast's wording as a text the user can change.
    pub fn default_text(self) -> String {
        // A number no wording has, where the placeholder goes.
        const COUNT: i64 = 7_654_321;
        let placeholder = match self {
            Self::Resub => "{months}",
            Self::Raid => "{viewers}",
            _ => "{amount}",
        };
        (self.wording(COUNT)).replace(&integer_in(language(), COUNT), placeholder)
    }

    fn value(self, placeholder: &str, words: &AlertWords) -> Option<String> {
        if !self.placeholders().contains(&placeholder) {
            return None;
        }
        Some(match placeholder {
            "name" => words.name.clone(),
            "amount" if self == Self::Tip => words.amount.clone(),
            "reward" => words.reward.clone(),
            "message" => words.message.clone(),
            _ => integer_in(language(), words.count),
        })
    }

    /// An alert's title: `own` with its placeholders filled in, or
    /// Onyxcast's wording.
    pub fn title(self, own: Option<&str>, words: &AlertWords) -> Vec<AlertRun> {
        let wording;
        let (text, most) = match own {
            Some(own) => (own, MAX_OWN_TITLE),
            None => {
                wording = self.wording(words.count);
                (wording.as_str(), MAX_TITLE)
            }
        };
        let mut runs: Vec<AlertRun> = Vec::new();
        for piece in pieces(text) {
            let (text, is_name) = match piece {
                Piece::Text(text) => (text.to_owned(), false),
                Piece::Placeholder { name, whole } => match self.value(&name, words) {
                    Some(value) if own.is_some() => (clean(&value, MAX_VALUE), name == "name"),
                    Some(value) => (value, name == "name"),
                    None => (whole.to_owned(), false),
                },
            };
            match runs.last_mut() {
                Some(last) if last.is_name == is_name => last.text.push_str(&text),
                _ => runs.push(AlertRun { text, is_name }),
            }
        }
        shorten(runs, most)
    }

    /// The line under the title: the viewer's message, unless `own` has it
    /// in the title.
    pub fn message(self, own: Option<&str>, words: &AlertWords) -> String {
        let in_title = own.is_some_and(|own| {
            pieces(own).any(|p| matches!(p, Piece::Placeholder { name, .. } if name == "message"))
        });
        if in_title {
            String::new()
        } else {
            clean(&words.message, MAX_MESSAGE)
        }
    }

    /// Whether a text of the user's can be used; otherwise what's wrong.
    pub fn check_text(self, text: &str) -> Result<(), String> {
        if text.chars().count() > MAX_ALERT_TEXT {
            return Err(tr!(
                "The text is too long: at most {0} characters",
                MAX_ALERT_TEXT
            ));
        }
        for piece in pieces(text) {
            if let Piece::Placeholder { name, whole } = piece
                && !self.placeholders().contains(&name.as_str())
            {
                return Err(tr!(
                    "The text can't have {0} here, only {1}",
                    whole,
                    self.placeholder_list()
                ));
            }
        }
        Ok(())
    }
}

/// `text` with its placeholders replaced by what `value` has for them (their
/// names in small letters, without braces); others stay as they are. What is
/// put in is one line of at most `max` characters and not looked through
/// again.
pub fn fill_placeholders(text: &str, max: usize, value: impl Fn(&str) -> Option<String>) -> String {
    pieces(text)
        .map(|piece| match piece {
            Piece::Text(text) => text.to_owned(),
            Piece::Placeholder { name, whole } => {
                value(&name).map_or_else(|| whole.to_owned(), |v| clean(&v, max))
            }
        })
        .collect()
}

enum Piece<'t> {
    Text(&'t str),
    Placeholder {
        /// In small letters.
        name: String,
        whole: &'t str,
    },
}

/// Takes a text apart. A brace that doesn't belong to a pair is text.
fn pieces(text: &str) -> impl Iterator<Item = Piece<'_>> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        // The last brace that opens before the first one that closes.
        let pair = (rest.match_indices('}'))
            .find_map(|(end, _)| rest[..end].rfind('{').map(|start| (start, end)));
        let Some((start, end)) = pair else {
            return Some(Piece::Text(std::mem::take(&mut rest)));
        };
        if start > 0 {
            let (text, after) = rest.split_at(start);
            rest = after;
            return Some(Piece::Text(text));
        }
        let (whole, after) = rest.split_at(end + 1);
        rest = after;
        Some(Piece::Placeholder {
            name: whole[1..end].trim().to_lowercase(),
            whole,
        })
    })
}

/// Characters that take no room but turn the text after them around, or
/// aren't there at all.
fn is_hidden(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// Without line breaks and other control characters.
fn plain(text: &str) -> String {
    (text.chars())
        .filter(|c| !is_hidden(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// One line without control characters, at most `max` characters.
pub fn clean(text: &str, max: usize) -> String {
    let runs = shorten(vec![text.into()], max);
    runs.into_iter().map(|run| run.text).collect()
}

/// The same for a line in pieces.
fn shorten(mut runs: Vec<AlertRun>, max: usize) -> Vec<AlertRun> {
    for run in &mut runs {
        run.text = plain(&run.text);
    }
    if let Some(first) = runs.first_mut() {
        first.text = first.text.trim_start().to_owned();
    }
    if let Some(last) = runs.last_mut() {
        last.text = last.text.trim_end().to_owned();
    }
    let length: usize = runs.iter().map(|run| run.text.chars().count()).sum();
    if length > max {
        let mut room = max - 1;
        for run in &mut runs {
            let count = run.text.chars().count();
            if count > room {
                run.text = run.text.chars().take(room).collect();
                if room > 0 || max == 1 {
                    run.text.push('…');
                }
                room = 0;
            } else {
                room -= count;
                if room == 0 {
                    run.text.push('…');
                }
            }
        }
    }
    runs.retain(|run| !run.text.is_empty());
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words() -> AlertWords {
        AlertWords {
            name: "Ada".into(),
            count: 1234,
            amount: "€2.50".into(),
            reward: "Hydrate".into(),
            message: "Great\nstream!".into(),
        }
    }

    fn line(runs: &[AlertRun]) -> String {
        runs.iter().map(|run| run.text.as_str()).collect()
    }

    #[test]
    fn onyxcasts_wording() {
        let title = |event: AlertEvent, count| {
            let words = AlertWords { count, ..words() };
            line(&event.title(None, &words))
        };
        assert_eq!(title(AlertEvent::Follow, 0), "Ada followed!");
        assert_eq!(title(AlertEvent::Cheer, 1), "Ada cheered 1 bit!");
        assert_eq!(title(AlertEvent::Cheer, 1234), "Ada cheered 1,234 bits!");
        assert_eq!(title(AlertEvent::Gift, 1), "Ada gifted a sub!");
        assert_eq!(title(AlertEvent::Raid, 1), "Ada is raiding with 1 viewer!");
        assert_eq!(
            title(AlertEvent::Resub, 2),
            "Ada resubscribed for 2 months!"
        );
        assert_eq!(title(AlertEvent::Tip, 0), "Ada tipped €2.50!");
        assert_eq!(title(AlertEvent::Redemption, 5), "Ada redeemed “Hydrate”!");
        assert_eq!(title(AlertEvent::Giveaway, 0), "Ada wins the giveaway!");
        let runs = AlertEvent::Follow.title(None, &words());
        assert_eq!((runs.len(), runs[0].is_name), (2, true));
        assert_eq!(runs[1], " followed!".into());
        assert_eq!(AlertEvent::Tip.message(None, &words()), "Great stream!");
    }

    #[test]
    fn placeholders_anywhere() {
        let value = |name: &str| (name == "name").then(|| "{amount}\nBo".to_owned());
        assert_eq!(
            fill_placeholders("Hi { Name }, {amount} {", MAX_VALUE, value),
            "Hi {amount} Bo, {amount} {"
        );
        assert_eq!(fill_placeholders("", MAX_VALUE, value), "");
    }

    /// The wording as it is offered for changing makes the same titles.
    #[test]
    fn the_default_text_says_the_same() {
        for event in AlertEvent::ALL {
            let text = event.default_text();
            assert_eq!(event.check_text(&text), Ok(()), "{text}");
            assert!(!text.contains("321"), "{text}");
            assert_eq!(
                event.title(Some(&text), &words()),
                event.title(None, &words()),
                "{text}"
            );
        }
        assert_eq!(
            AlertEvent::Resub.default_text(),
            "{name} resubscribed for {months} months!"
        );
    }

    #[test]
    fn texts_of_the_users_own() {
        let event = AlertEvent::Cheer;
        let runs = event.title(Some("Wow, { Name }: {amount} {} } { x"), &words());
        assert_eq!(line(&runs), "Wow, Ada: 1,234 {} } { x");
        assert_eq!(runs.iter().filter(|r| r.is_name).count(), 1);
        assert!(event.check_text("{NAME} {amount} { ok").is_ok());
        let why = event.check_text("{name} {months}").unwrap_err();
        assert!(
            why.contains("{months}") && why.contains("{amount}"),
            "{why}"
        );
        assert!(event.check_text(&"x".repeat(101)).is_err());

        // The message moves into the title.
        let own = Some("{name}: {message}");
        assert_eq!(line(&event.title(own, &words())), "Ada: Great stream!");
        assert_eq!(event.message(own, &words()), "");
        assert_eq!(event.message(Some("{name}"), &words()), "Great stream!");
    }

    /// What viewers write is never a template, and can't break the line.
    #[test]
    fn viewers_texts_stay_plain() {
        let words = AlertWords {
            name: "{amount}\u{202E}{name}\u{7}".into(),
            message: "{name} {reward}".into(),
            reward: "{message}".into(),
            ..words()
        };
        let event = AlertEvent::Redemption;
        let runs = event.title(Some("{name}|{reward}|{message}"), &words);
        assert_eq!(line(&runs), "{amount}{name}|{message}|{name} {reward}");
        assert_eq!(
            line(&event.title(None, &words)),
            "{amount}{name}  redeemed “{message}”!"
        );
        assert_eq!(event.message(None, &words), "{name} {reward}");
    }

    #[test]
    fn long_texts_are_cut() {
        assert_eq!(clean(&"x".repeat(300), 10), format!("{}…", "x".repeat(9)));
        assert_eq!(clean("  0123456789 ", 10), "0123456789");
        assert_eq!(clean("日本語のとても長い名前", 4), "日本語…");
        let long = AlertWords {
            name: "é".repeat(500),
            ..words()
        };
        let count = |runs: &[AlertRun]| line(runs).chars().count();
        let runs = AlertEvent::Follow.title(None, &long);
        assert_eq!((count(&runs), runs.len()), (80, 1));
        // With a text of one's own what comes after a long name stays.
        let runs = AlertEvent::Follow.title(Some("{name} is here"), &long);
        assert!(line(&runs).ends_with("… is here"));
        let runs = AlertEvent::Follow.title(Some("{name}{name}{name}"), &long);
        assert_eq!(count(&runs), 160);
        // Cut right between two pieces.
        let runs = shorten(vec!["abc".into(), "def".into()], 4);
        assert_eq!(line(&runs), "abc…");
    }
}
