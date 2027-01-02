//! What viewers wish for with a command of the chat bot (`docs/concept.md`
//! §5.66): games, maps, whatever the streamer asks for. Plain rules; the UI
//! shows the list. Nothing of it is said in the chat.

use serde::{Deserialize, Serialize};

use crate::clean_alert_text;

/// The most that are kept.
const MOST: usize = 500;
/// The longest wish.
const LONGEST: usize = 100;

/// Something somebody wished for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wish {
    /// The command it came with, without the "!".
    pub command: String,
    pub text: String,
    /// Who wants it: everyone who wished for the same.
    pub from: Vec<String>,
}

/// Why a wish isn't taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WishRefusal {
    /// It says nothing.
    Empty,
    /// Too many are waiting.
    Full,
    /// This viewer has as many waiting as one can have.
    Viewer,
    /// They wished for that already.
    There,
}

/// `wishes.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wishes {
    pub all: Vec<Wish>,
}

impl Wishes {
    /// Takes a wish; `each` is how many one viewer can have waiting with
    /// this command (0: any).
    pub fn add(
        &mut self,
        command: &str,
        text: &str,
        from: &str,
        each: u32,
    ) -> Result<(), WishRefusal> {
        // Typed in a hurry: spaces twice are the same wish.
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let text = clean_alert_text(&text, LONGEST);
        if text.is_empty() {
            return Err(WishRefusal::Empty);
        }
        let wants = |wish: &Wish| wish.from.iter().any(|f| f == from);
        let same = (self.all.iter())
            .position(|w| w.command == command && w.text.to_lowercase() == text.to_lowercase());
        if same.is_some_and(|i| wants(&self.all[i])) {
            return Err(WishRefusal::There);
        }
        let waiting = (self.all.iter()).filter(|w| w.command == command && wants(w));
        if each > 0 && waiting.count() >= each as usize {
            return Err(WishRefusal::Viewer);
        }
        if let Some(i) = same {
            self.all[i].from.push(from.to_owned());
            return Ok(());
        }
        if self.all.len() >= MOST {
            return Err(WishRefusal::Full);
        }
        self.all.push(Wish {
            command: command.to_owned(),
            text,
            from: vec![from.to_owned()],
        });
        Ok(())
    }

    /// One of the wishes with this command (`None`: of all), by chance.
    /// More people wanting it make it more likely.
    pub fn draw(&self, command: Option<&str>, random: u64) -> Option<usize> {
        let counts = || {
            (self.all.iter().enumerate())
                .filter(|(_, w)| command.is_none_or(|c| w.command == c))
                .map(|(i, w)| (i, w.from.len().max(1) as u128))
        };
        let all: u128 = counts().map(|(_, n)| n).sum();
        let mut place = (u128::from(random) * all) >> 64;
        for (i, count) in counts() {
            if place < count {
                return Some(i);
            }
            place -= count;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_wishes() {
        let mut wishes = Wishes::default();
        assert_eq!(wishes.add("game", " ", "Ada", 2), Err(WishRefusal::Empty));
        assert_eq!(wishes.add("game", "Elden  Ring", "Ada", 2), Ok(()));
        let again = wishes.add("game", "elden ring", "Ada", 2);
        assert_eq!(again, Err(WishRefusal::There));
        // Somebody else wants it too.
        assert_eq!(wishes.add("game", "elden ring", "Bob", 2), Ok(()));
        assert_eq!(wishes.all.len(), 1);
        assert_eq!(wishes.all[0].from, ["Ada", "Bob"]);
        assert_eq!(wishes.add("game", "Portal", "Ada", 2), Ok(()));
        let third = wishes.add("game", "Tetris", "Ada", 2);
        assert_eq!(third, Err(WishRefusal::Viewer));
        // Another command counts for itself.
        assert_eq!(wishes.add("map", "Tetris", "Ada", 2), Ok(()));
        assert_eq!(wishes.add("game", "Tetris", "Ada", 0), Ok(()));
        let long = "x".repeat(LONGEST * 2);
        wishes.add("game", &long, "Bob", 0).unwrap();
        assert!(wishes.all.last().unwrap().text.chars().count() <= LONGEST + 1);
    }

    #[test]
    fn draws_one() {
        let mut wishes = Wishes::default();
        assert_eq!(wishes.draw(None, 5), None);
        for (command, text, from) in [
            ("game", "A", "Ada"),
            ("game", "A", "Bob"),
            ("game", "B", "Ada"),
            ("map", "C", "Ada"),
        ] {
            wishes.add(command, text, from, 0).unwrap();
        }
        let third = u64::MAX / 3;
        assert_eq!(wishes.draw(Some("game"), 0), Some(0));
        assert_eq!(wishes.draw(Some("game"), third), Some(0));
        assert_eq!(wishes.draw(Some("game"), third * 2 + 9), Some(1));
        assert_eq!(wishes.draw(Some("map"), u64::MAX), Some(2));
        assert_eq!(wishes.draw(None, u64::MAX), Some(2));
        assert_eq!(wishes.draw(Some("other"), 0), None);
    }
}
