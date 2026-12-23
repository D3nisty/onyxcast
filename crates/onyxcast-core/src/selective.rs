//! Selective recording: who sees a source, the stream, the recording or
//! both (`docs/concept.md`, "Only in the stream or the recording"). What
//! libobs does with it is in `engine::selective`.

use serde::{Deserialize, Serialize};

/// Which pictures a source, the alerts or the goal bar are in. The preview,
/// the virtual camera, screenshots and the vertical picture count as the
/// stream, the replay buffer as the recording.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShownIn {
    #[default]
    Both,
    Stream,
    Recording,
}

impl ShownIn {
    pub fn in_stream(self) -> bool {
        self != Self::Recording
    }

    pub fn in_recording(self) -> bool {
        self != Self::Stream
    }

    /// How a source's private settings keep it.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Both => "",
            Self::Stream => "stream",
            Self::Recording => "recording",
        }
    }

    /// Anything else, as from a newer version, is both.
    pub(crate) fn from_key(key: &str) -> Self {
        match key {
            "stream" => Self::Stream,
            "recording" => Self::Recording,
            _ => Self::Both,
        }
    }
}

/// One way to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Attempt {
    /// From the recording's own picture instead of the stream's.
    pub(crate) own_picture: bool,
    /// With x264 instead of the encoder the profile has.
    pub(crate) software: bool,
}

/// How to record, the best first. A picture of its own that can't be
/// encoded as wished is encoded otherwise; if that fails too, the file
/// shows what the stream shows, which is still better than none.
pub(crate) fn attempts(own_picture: bool, hardware: bool) -> Vec<Attempt> {
    let plain = Attempt {
        own_picture: false,
        software: false,
    };
    if !own_picture {
        return vec![plain];
    }
    let own = Attempt {
        own_picture: true,
        ..plain
    };
    let software = Attempt {
        software: true,
        ..own
    };
    let mut ways = vec![own];
    ways.extend(hardware.then_some(software));
    ways.push(plain);
    ways
}

/// The first of `ways` that works, with what it gave and why the one before
/// it didn't work; if none does, why the last one didn't.
pub(crate) fn first_working<T>(
    ways: Vec<Attempt>,
    mut start: impl FnMut(Attempt) -> Result<T, String>,
) -> Result<(Attempt, T, Option<String>), String> {
    let mut why = None;
    for way in ways {
        match start(way) {
            Ok(started) => return Ok((way, started, why)),
            Err(err) => {
                log::warn!("{way:?} doesn't work: {err}");
                why = Some(err);
            }
        }
    }
    Err(why.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_as_text_that_older_versions_pass_over() {
        for shown in [ShownIn::Both, ShownIn::Stream, ShownIn::Recording] {
            assert_eq!(ShownIn::from_key(shown.key()), shown);
        }
        assert_eq!(ShownIn::from_key("preview"), ShownIn::Both);
        // Nothing is written for the usual case.
        assert_eq!(ShownIn::default().key(), "");
        assert!(ShownIn::Both.in_stream() && ShownIn::Both.in_recording());
        assert!(ShownIn::Stream.in_stream() && !ShownIn::Stream.in_recording());
        assert!(!ShownIn::Recording.in_stream() && ShownIn::Recording.in_recording());
    }

    #[test]
    fn a_recording_without_its_own_picture_is_better_than_none() {
        let way = |own_picture, software| Attempt {
            own_picture,
            software,
        };
        // As ever, while nothing is chosen.
        assert_eq!(attempts(false, true), [way(false, false)]);
        let ways = attempts(true, true);
        assert_eq!(ways, [way(true, false), way(true, true), way(false, false)]);
        // The profile's encoder is x264 already.
        assert_eq!(attempts(true, false), [way(true, false), way(false, false)]);

        let ok = first_working(ways.clone(), |_| Ok::<_, String>(1));
        assert_eq!(ok, Ok((way(true, false), 1, None)));
        let software = first_working(ways.clone(), |w| {
            if w.software {
                Ok(2)
            } else {
                Err("no NVENC".to_owned())
            }
        });
        assert_eq!(software, Ok((way(true, true), 2, Some("no NVENC".into()))));
        let mut n = 0;
        let last = first_working(ways.clone(), |w| {
            n += 1;
            if w.own_picture {
                Err(n.to_string())
            } else {
                Ok(3)
            }
        });
        assert_eq!(last, Ok((way(false, false), 3, Some("2".into()))));
        let none = first_working::<()>(ways, |w| Err(format!("{}", w.software)));
        assert_eq!(none, Err("false".into()));
    }
}
