//! Words the user doesn't want in the captions.
//!
//! Text comes in pieces, so the start of a hidden word can arrive before
//! its end. What could still become one is held back until it is clear.

/// What a hidden word is replaced with.
const MASK: &str = "***";

/// The user's list, ready to compare with.
#[derive(Debug, Clone, Default)]
pub(super) struct HiddenWords(Vec<Vec<Pattern>>);

/// One word of an entry, with `*` at either end or both.
#[derive(Debug, Clone)]
struct Pattern {
    text: String,
    any_before: bool,
    any_after: bool,
}

impl Pattern {
    fn new(word: &str) -> Option<Self> {
        let text = plain(word.trim_matches('*'));
        (!text.is_empty()).then(|| Self {
            text,
            any_before: word.starts_with('*'),
            any_after: word.ends_with('*'),
        })
    }

    fn matches(&self, word: &str) -> bool {
        match (self.any_before, self.any_after) {
            (false, false) => word == self.text,
            (false, true) => word.starts_with(&self.text),
            (true, false) => word.ends_with(&self.text),
            (true, true) => word.contains(&self.text),
        }
    }

    /// Whether `word` could match with more letters after it.
    fn may_match(&self, word: &str) -> bool {
        self.any_before || self.text.starts_with(word)
    }
}

/// How words are compared: lower case, "ss" for "ß", and without the
/// punctuation around them.
fn plain(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
        .replace('ß', "ss")
}

impl HiddenWords {
    pub(super) fn new(entries: &[String]) -> Self {
        Self(
            entries
                .iter()
                .map(|e| e.split_whitespace().filter_map(Pattern::new).collect())
                .filter(|e: &Vec<Pattern>| !e.is_empty())
                .collect(),
        )
    }

    /// Blanks out `words`. While more are to come (`open`), the last one
    /// may still grow, and words at the end that could be the start of a
    /// hidden one are left out for now.
    pub(super) fn apply(&self, words: &[String], open: bool) -> Vec<String> {
        let plains: Vec<String> = words.iter().map(|w| plain(w)).collect();
        let mut out = words.to_vec();
        for entry in &self.0 {
            for (i, window) in plains.windows(entry.len()).enumerate() {
                let hit = if let [pattern] = &entry[..] {
                    pattern.matches(&window[0]) || window[0].split('-').any(|p| pattern.matches(p))
                } else {
                    entry.iter().zip(window).all(|(p, w)| p.matches(w))
                };
                if hit {
                    for word in &mut out[i..i + entry.len()] {
                        *word = masked(word);
                    }
                }
            }
        }
        if open {
            let keep = (0..words.len())
                .find(|&i| self.0.iter().any(|entry| undecided(entry, &plains[i..])))
                .unwrap_or(words.len());
            out.truncate(keep);
        }
        out
    }
}

/// Whether `rest`, the last words so far, could still become `entry`.
fn undecided(entry: &[Pattern], rest: &[String]) -> bool {
    let Some((last, before)) = rest.split_last() else {
        return false;
    };
    let Some(end) = entry.get(before.len()) else {
        return false;
    };
    let last = last.rsplit('-').next().unwrap_or(last);
    entry.iter().zip(before).all(|(p, w)| p.matches(w))
        // Complete already: masked, unless more words belong to it.
        && (end.may_match(last) && !(before.len() + 1 == entry.len() && end.matches(last))
            || before.len() + 1 < entry.len() && end.matches(last))
}

/// `word` as asterisks, keeping its punctuation.
fn masked(word: &str) -> String {
    let core = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '*');
    if core.is_empty() {
        return MASK.into();
    }
    word.replacen(core, MASK, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(entries: &[&str], text: &str, open: bool) -> String {
        let entries: Vec<String> = entries.iter().map(|e| (*e).into()).collect();
        let words: Vec<String> = text.split_whitespace().map(Into::into).collect();
        HiddenWords::new(&entries).apply(&words, open).join(" ")
    }

    #[test]
    fn words_become_asterisks() {
        assert_eq!(
            apply(&["damn"], "Oh Damn, that hurt", false),
            "Oh ***, that hurt"
        );
        assert_eq!(
            apply(&["damn"], "goddamn damnation", false),
            "goddamn damnation"
        );
        assert_eq!(apply(&["*damn*"], "goddamn damnation!", false), "*** ***!");
        assert_eq!(
            apply(&["scheiss*"], "Scheiße, Scheiß-Spiel", false),
            "***, ***"
        );
        assert_eq!(apply(&["mist"], "So ein Mist-Spiel", false), "So ein ***");
        assert_eq!(apply(&[], "all stays", true), "all stays");
        assert_eq!(apply(&["", " * ", "**"], "all stays", true), "all stays");
    }

    #[test]
    fn phrases_need_all_their_words() {
        let hide = &["Max Mustermann"];
        assert_eq!(apply(hide, "Hi Max Mustermann!", false), "Hi *** ***!");
        assert_eq!(apply(hide, "Hi Max", false), "Hi Max");
    }

    /// Nothing of a hidden word shows while it comes in.
    #[test]
    fn beginnings_wait() {
        assert_eq!(apply(&["bastard"], "you ba", true), "you");
        assert_eq!(apply(&["bastard"], "you bastard", true), "you ***");
        assert_eq!(apply(&["bastard"], "you bat", true), "you bat");
        assert_eq!(apply(&["bastard"], "you ba", false), "you ba");
        let name = &["Max Mustermann"];
        assert_eq!(apply(name, "Hi Max", true), "Hi");
        assert_eq!(apply(name, "Hi Max Muster", true), "Hi");
        assert_eq!(apply(name, "Hi Max Mustermann", true), "Hi *** ***");
        assert_eq!(apply(name, "Hi Max is here", true), "Hi Max is here");
        // Any word could still end like this.
        assert_eq!(apply(&["*damn"], "oh god", true), "oh");
        assert_eq!(apply(&["*damn"], "oh god no", false), "oh god no");
    }
}
