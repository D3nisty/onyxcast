//! Presets: which of a camera's values one keeps, and the order they are set
//! in.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::protocol::Property;

/// The settings a preset can hold, by property. In this order they are also
/// applied: what decides which others can be set comes first.
const ORDER: [&str; 14] = [
    "exposure_mode",
    "focus_mode",
    "picture_profile",
    "creative_look",
    "white_balance",
    "color_temperature",
    "aperture",
    "shutter",
    "shutter_angle",
    "iso",
    "exposure_index",
    "gain",
    "exposure_compensation",
    "focus_area",
];

/// After a value was taken, the camera needs a moment to say what else can
/// be set now.
const SETTLE: Duration = Duration::from_millis(1500);

/// A preset's values by property.
pub type PresetValues = BTreeMap<String, String>;

/// What a preset made now keeps: the settings that can be changed at the
/// moment. The others follow from these.
pub fn preset_values(properties: &BTreeMap<String, Property>) -> PresetValues {
    ORDER
        .iter()
        .filter_map(|id| {
            let property = properties.get(*id)?;
            let value = property.value.clone()?;
            property.offers(&value).then(|| ((*id).to_owned(), value))
        })
        .collect()
}

/// A preset being applied, one value after the other.
#[derive(Debug)]
pub(crate) struct Applying {
    pub(crate) name: String,
    /// In reverse, so that the next one is the last.
    left: Vec<(String, String)>,
    /// The value sent last, until the camera answers.
    pub(crate) current: Option<(u64, String, String)>,
    taken_at: Option<Instant>,
    pub(crate) skipped: Vec<(String, String)>,
}

/// What to do next for a preset.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    Set(String, String),
    /// Look again at this time, or when the camera says something.
    Wait(Instant),
    Answer,
    Done,
}

impl Applying {
    pub(crate) fn new(name: String, values: PresetValues) -> Self {
        let place = |id: &str| ORDER.iter().position(|o| *o == id).unwrap_or(ORDER.len());
        let mut left: Vec<(String, String)> = values.into_iter().collect();
        left.sort_by_key(|(id, _)| std::cmp::Reverse(place(id)));
        Self {
            name,
            left,
            current: None,
            taken_at: None,
            skipped: Vec::new(),
        }
    }

    pub(crate) fn next(&mut self, properties: &BTreeMap<String, Property>, now: Instant) -> Next {
        if self.current.is_some() {
            return Next::Answer;
        }
        while let Some((id, value)) = self.left.last() {
            let property = properties.get(id);
            if property.is_some_and(|p| p.value.as_ref() == Some(value)) {
                self.left.pop();
                continue;
            }
            if property.is_some_and(|p| p.offers(value)) {
                let (id, value) = self.left.pop().expect("there is a last one");
                return Next::Set(id, value);
            }
            if let Some(until) = self.taken_at.map(|at| at + SETTLE)
                && until > now
            {
                return Next::Wait(until);
            }
            self.skipped.extend(self.left.pop());
        }
        Next::Done
    }

    /// The camera answered the value sent last.
    pub(crate) fn answered(&mut self, taken: bool, now: Instant) {
        if let Some((_, id, value)) = self.current.take() {
            if taken {
                self.taken_at = Some(now);
            } else {
                self.skipped.push((id, value));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn property(id: &str, value: &str, writable: bool, values: &[&str]) -> (String, Property) {
        let property = Property {
            id: id.into(),
            value: Some(value.into()),
            writable,
            values: values.iter().map(|v| (*v).into()).collect(),
            range: None,
        };
        (id.into(), property)
    }

    #[test]
    fn keeps_what_can_be_set() {
        let properties = BTreeMap::from([
            property("iso", "800", true, &["400", "800"]),
            property("aperture", "2.8", false, &["2.8"]),
            property("battery", "80", true, &["80"]),
            // The camera shows a value it doesn't offer.
            property("shutter", "1/33", true, &["1/50"]),
        ]);
        let values = preset_values(&properties);
        assert_eq!(values, BTreeMap::from([("iso".into(), "800".into())]));
    }

    #[test]
    fn sets_the_mode_first_and_waits_for_what_follows() {
        let now = Instant::now();
        let values = [
            ("aperture", "4"),
            ("exposure_mode", "m"),
            ("iso", "800"),
            ("shutter", "1/50"),
        ];
        let values = values.map(|(id, value)| (id.into(), value.into()));
        let mut applying = Applying::new("Talk".into(), values.into());
        let mut properties = BTreeMap::from([
            property("exposure_mode", "p", true, &["m", "p"]),
            property("aperture", "2.8", false, &[]),
            property("iso", "800", true, &["800"]),
        ]);
        let set = |id: &str, value: &str| Next::Set(id.into(), value.into());
        assert_eq!(applying.next(&properties, now), set("exposure_mode", "m"));
        applying.current = Some((1, "exposure_mode".into(), "m".into()));
        assert_eq!(applying.next(&properties, now), Next::Answer);
        applying.answered(true, now);
        // The camera hasn't said yet that the aperture is free now.
        assert_eq!(applying.next(&properties, now), Next::Wait(now + SETTLE));
        properties.extend([property("aperture", "2.8", true, &["2.8", "4"])]);
        assert_eq!(applying.next(&properties, now), set("aperture", "4"));
        applying.current = Some((2, "aperture".into(), "4".into()));
        applying.answered(false, now);
        // ISO is right already, and there is no shutter to set.
        assert_eq!(applying.next(&properties, now + SETTLE), Next::Done);
        let skipped = [("aperture", "4"), ("shutter", "1/50")];
        let skipped = skipped.map(|(id, value)| (id.to_owned(), value.to_owned()));
        assert_eq!(applying.skipped, skipped);
    }
}
