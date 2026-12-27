//! What the playlist plays, and in which order. No libobs here;
//! `playlist.rs` plays it.

use std::cmp::Ordering;
use std::path::Path;

/// The files a folder in the list gives, by their extensions.
pub(crate) const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "mov", "webm", "avi", "m4v", "ts", "flv", "wmv", "mpg", "mpeg", "gif", "mp3",
    "m4a", "aac", "ogg", "opus", "flac", "wav", "wma",
];

/// The order the list is played in, and where it is.
#[derive(Debug, Default)]
pub(crate) struct Order {
    /// Places in the list, each once.
    order: Vec<usize>,
    at: usize,
    shuffle: bool,
    random: u64,
}

impl Order {
    /// The order for a list of `len`, at `now` if that is in it.
    pub(crate) fn new(len: usize, shuffle: bool, seed: u64, now: Option<usize>) -> Self {
        let mut order = Self {
            order: (0..len).collect(),
            at: 0,
            shuffle,
            // The generator stands still at 0.
            random: seed | 1,
        };
        let now = now.filter(|i| *i < len);
        if shuffle {
            order.mix();
            // The rest is still to come.
            if let Some(place) = now.and_then(|n| order.order.iter().position(|i| *i == n)) {
                order.order.swap(0, place);
            }
        } else {
            order.at = now.unwrap_or(0);
        }
        order
    }

    /// The place in the list it is at; `None` for an empty list.
    pub(crate) fn now(&self) -> Option<usize> {
        self.order.get(self.at).copied()
    }

    /// Goes on by one; `None` at the end, where it stays.
    pub(crate) fn next(&mut self, again: bool) -> Option<usize> {
        if self.at + 1 < self.order.len() {
            self.at += 1;
        } else if again {
            let last = self.now();
            self.mix();
            // Not the same one twice in a row.
            if self.shuffle && self.order.len() > 1 && self.order.first().copied() == last {
                let end = self.order.len() - 1;
                self.order.swap(0, end);
            }
            self.at = 0;
        } else {
            return None;
        }
        self.now()
    }

    /// Goes back by one; at the start to the end if it goes round, else it
    /// stays.
    pub(crate) fn previous(&mut self, again: bool) -> Option<usize> {
        if self.at > 0 {
            self.at -= 1;
        } else if again {
            self.at = self.order.len().saturating_sub(1);
        }
        self.now()
    }

    /// Back to the start, in a new order if it is mixed.
    pub(crate) fn restart(&mut self) -> Option<usize> {
        self.mix();
        self.at = 0;
        self.now()
    }

    fn mix(&mut self) {
        if !self.shuffle {
            return;
        }
        // Fisher-Yates with xorshift64: good enough for songs.
        for i in (1..self.order.len()).rev() {
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            self.order.swap(i, (self.random % (i as u64 + 1)) as usize);
        }
    }
}

/// Whether an entry of the list is an address rather than a file.
pub(crate) fn is_address(entry: &str) -> bool {
    entry.contains("://")
}

/// The files and addresses behind the list's entries: a folder gives the
/// media files in it by name (not those of its folders), and what isn't
/// there is left out. Reads the disk.
pub(crate) fn playable(entries: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in entries {
        let path = Path::new(entry);
        if is_address(entry) || path.is_file() {
            out.push(entry.clone());
        } else if let Ok(folder) = std::fs::read_dir(path) {
            let mut files: Vec<String> = (folder.filter_map(Result::ok))
                .map(|e| e.path())
                .filter(|p| is_media(p) && p.is_file())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .collect();
            files.sort_by(|a, b| by_name(a, b));
            out.extend(files);
        }
    }
    out
}

fn is_media(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        let e = e.to_string_lossy();
        MEDIA_EXTENSIONS.iter().any(|m| e.eq_ignore_ascii_case(m))
    })
}

/// Names as people sort them: "Part 2" before "Part 10".
fn by_name(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut left, mut right) = (a.as_str(), b.as_str());
    loop {
        let (Some(x), Some(y)) = (left.chars().next(), right.chars().next()) else {
            return left.len().cmp(&right.len());
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let (n, rest) = number(left);
            let (m, other) = number(right);
            // Without leading zeros, the longer number is the larger one.
            match n.len().cmp(&m.len()).then_with(|| n.cmp(m)) {
                Ordering::Equal => (left, right) = (rest, other),
                unlike => return unlike,
            }
        } else if x == y {
            left = &left[x.len_utf8()..];
            right = &right[y.len_utf8()..];
        } else {
            return x.cmp(&y);
        }
    }
}

/// The number `text` starts with, without leading zeros, and the rest.
fn number(text: &str) -> (&str, &str) {
    let end = (text.find(|c: char| !c.is_ascii_digit())).unwrap_or(text.len());
    (text[..end].trim_start_matches('0'), &text[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(order: &mut Order, len: usize) -> Vec<usize> {
        (0..len).filter_map(|_| order.next(true)).collect()
    }

    #[test]
    fn plays_in_order_and_stops_or_goes_round() {
        let mut order = Order::new(3, false, 7, None);
        assert_eq!(order.now(), Some(0));
        assert_eq!(order.next(false), Some(1));
        assert_eq!(order.next(false), Some(2));
        assert_eq!(order.next(false), None);
        assert_eq!(order.now(), Some(2));
        assert_eq!(order.next(true), Some(0));
        assert_eq!(order.previous(false), Some(0));
        assert_eq!(order.previous(true), Some(2));
        assert_eq!(order.previous(true), Some(1));
        assert_eq!(order.restart(), Some(0));
    }

    #[test]
    fn an_empty_list_has_nothing() {
        for shuffle in [false, true] {
            let mut order = Order::new(0, shuffle, 7, Some(3));
            assert_eq!(order.now(), None);
            assert_eq!(order.next(true), None);
            assert_eq!(order.next(false), None);
            assert_eq!(order.previous(true), None);
            assert_eq!(order.restart(), None);
        }
    }

    #[test]
    fn a_mixed_list_plays_each_once() {
        for seed in 0..200 {
            let mut order = Order::new(5, true, seed, Some(3));
            assert_eq!(order.now(), Some(3), "what plays goes on");
            let mut first: Vec<usize> = vec![3];
            first.extend(round(&mut order, 4));
            let last = first[4];
            first.sort_unstable();
            assert_eq!(first, [0, 1, 2, 3, 4]);
            let mut second = round(&mut order, 5);
            assert_ne!(second[0], last, "not twice in a row");
            second.sort_unstable();
            assert_eq!(second, [0, 1, 2, 3, 4]);
        }
        let orders: std::collections::HashSet<Vec<usize>> = (0..50)
            .map(|seed| round(&mut Order::new(6, true, seed * 99, None), 6))
            .collect();
        assert!(orders.len() > 20, "the orders differ");
    }

    #[test]
    fn what_plays_keeps_its_place() {
        assert_eq!(Order::new(4, false, 7, Some(2)).now(), Some(2));
        assert_eq!(Order::new(2, false, 7, Some(2)).now(), Some(0));
        assert_eq!(Order::new(1, true, 7, Some(0)).now(), Some(0));
    }

    #[test]
    fn sorts_names_as_people_do() {
        let mut names = ["b", "Part 10.mp3", "part 2.mp3", "a", "part 002b", "Part 1"];
        names.sort_by(|a, b| by_name(a, b));
        assert_eq!(
            names,
            ["a", "b", "Part 1", "part 2.mp3", "part 002b", "Part 10.mp3"]
        );
    }

    #[test]
    fn folders_give_their_media() {
        let dir = std::env::temp_dir().join(format!("onyxcast-playlist-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("inner.mp3")).unwrap();
        for name in ["10.mp3", "9.MP4", "cover.jpg", "notes.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let folder = dir.to_string_lossy().replace('\\', "/");
        let found = playable(&[
            "http://127.0.0.1/radio".into(),
            folder.clone(),
            format!("{folder}/gone.mp3"),
            // Chosen by hand: whatever it is.
            format!("{folder}/notes.txt"),
        ]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            found,
            [
                "http://127.0.0.1/radio".to_owned(),
                format!("{folder}/9.MP4"),
                format!("{folder}/10.mp3"),
                format!("{folder}/notes.txt"),
            ]
        );
    }
}
