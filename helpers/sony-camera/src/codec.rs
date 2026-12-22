//! Turns the camera's numbers into the protocol's words and back.
//!
//! Numbers become text a person can read ("2.8", "1/50", "auto"), so that
//! Onyxcast can show them and presets stay valid with another camera or
//! another version of the library. The way back needs no second set of rules:
//! only values the camera offers can be set, so the one with the same text is
//! looked up.

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::backend::Raw;

/// A property in the protocol's words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    pub id: String,
    /// `None` when the camera has no value at the moment.
    pub value: Option<String>,
    pub writable: bool,
    /// The values that can be set, in a natural order.
    pub values: Vec<String>,
    /// Smallest, largest and step, for a property without a list.
    pub range: Option<[i64; 3]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// Hundredths.
    Aperture,
    /// Numerator and denominator in 16 bits each, in seconds.
    Shutter,
    /// Thousandths of a degree.
    Angle,
    /// 24 bits of value, 4 of noise reduction.
    Iso,
    /// Thousandths of a stop, with sign.
    Stops,
    Kelvin,
    Percent,
    Seconds,
    Number,
    Named,
}

fn format(id: &str) -> Format {
    match id {
        "aperture" => Format::Aperture,
        "shutter" => Format::Shutter,
        "shutter_angle" => Format::Angle,
        "iso" => Format::Iso,
        "exposure_compensation" => Format::Stops,
        "color_temperature" => Format::Kelvin,
        "battery" => Format::Percent,
        "media1_time" | "media2_time" => Format::Seconds,
        "exposure_index" | "gain" | "zoom_position" => Format::Number,
        _ => Format::Named,
    }
}

pub struct Codec {
    names: HashMap<(String, i64), String>,
}

impl Codec {
    pub fn new(tokens: Vec<(String, String, i64)>) -> Self {
        Self {
            names: tokens
                .into_iter()
                .map(|(id, token, value)| ((id, value), token))
                .collect(),
        }
    }

    /// `value` in words; `None` if it stands for "nothing".
    pub fn text(&self, id: &str, value: i64) -> Option<String> {
        match format(id) {
            Format::Aperture => match value {
                0 | 0xFFFE | 0xFFFF => None,
                0xFFFD => Some("closed".into()),
                _ => Some(decimal(value as f64 / 100.0, 2)),
            },
            Format::Shutter => shutter(value),
            Format::Angle => match value {
                0 | 0xFFFF_FFFF => None,
                _ => Some(decimal(value as f64 / 1000.0, 2)),
            },
            Format::Iso => {
                let number = value & 0xFF_FFFF;
                let base = match number {
                    0 => return None,
                    0xFF_FFFF => "auto".to_owned(),
                    _ => number.to_string(),
                };
                Some(match (value >> 24) & 0xF {
                    1 => format!("{base}+nr"),
                    2 => format!("{base}+nr2"),
                    _ => base,
                })
            }
            Format::Stops => {
                let stops = (value as f64 / 100.0).round() / 10.0;
                Some(if stops == 0.0 {
                    "0".into()
                } else {
                    format!(
                        "{}{}",
                        if stops > 0.0 { "+" } else { "" },
                        decimal(stops, 1)
                    )
                })
            }
            // Below and above what the camera can show.
            Format::Kelvin => (value != 0 && value != 0xFFFF).then(|| value.to_string()),
            Format::Percent => (0..=100).contains(&value).then(|| value.to_string()),
            Format::Seconds => (value != 0xFFFF_FFFF).then(|| value.to_string()),
            Format::Number => Some(value.to_string()),
            Format::Named => {
                // The second card slot's words are the first one's.
                let id = if id == "media2" { "media1" } else { id };
                let known = self.names.get(&(id.to_owned(), value));
                Some(known.cloned().unwrap_or_else(|| format!("0x{value:X}")))
            }
        }
    }

    pub fn property(&self, raw: &Raw) -> Property {
        let mut values: Vec<(i64, String)> = Vec::new();
        if !raw.range {
            for &value in &raw.values {
                if let Some(text) = self.text(&raw.name, value)
                    && !values.iter().any(|(_, t)| *t == text)
                {
                    values.push((value, text));
                }
            }
            sort(&raw.name, &mut values);
        }
        let range = match raw.values[..] {
            [low, high, step] if raw.range && low < high => Some([low, high, step.max(1)]),
            _ => None,
        };
        Property {
            id: raw.name.clone(),
            value: self.text(&raw.name, raw.value),
            // Without anything to choose from it can't be set from here.
            writable: raw.writable && (!values.is_empty() || range.is_some()),
            values: values.into_iter().map(|(_, text)| text).collect(),
            range,
        }
    }

    /// The camera's number for `text`, if it offers that value now.
    pub fn number(&self, raw: &Raw, text: &str) -> Option<i64> {
        if raw.range {
            let [low, high, step] = raw.values[..] else {
                return None;
            };
            let value: i64 = text.parse().ok()?;
            let fits = (low..=high).contains(&value) && (value - low) % step.max(1) == 0;
            return fits.then_some(value);
        }
        let mut values = raw.values.iter().copied();
        values.find(|&value| self.text(&raw.name, value).as_deref() == Some(text))
    }
}

fn shutter(value: i64) -> Option<String> {
    let (top, bottom) = ((value >> 16) & 0xFFFF, value & 0xFFFF);
    match (top, bottom) {
        (0xFFFF, 0xFFFF) => None,
        (0, 0) => Some("bulb".into()),
        (_, 0) | (0, _) => None,
        (1, _) => Some(format!("1/{bottom}")),
        // Seconds, in tenths.
        (_, 10) => Some(decimal(top as f64 / 10.0, 1)),
        (_, 1) => Some(top.to_string()),
        _ if top < bottom => Some(format!("1/{}", decimal(bottom as f64 / top as f64, 2))),
        _ => Some(decimal(top as f64 / bottom as f64, 2)),
    }
}

/// With at most `places` decimals and no zeros at the end.
fn decimal(value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// Numbers from small to large, exposure times from long to short, names in
/// the camera's order.
fn sort(id: &str, values: &mut [(i64, String)]) {
    match format(id) {
        Format::Aperture | Format::Angle | Format::Stops | Format::Kelvin | Format::Number => {
            values.sort_by_key(|(value, _)| *value);
        }
        Format::Shutter => {
            let seconds = |value: i64| match value {
                0 => f64::INFINITY,
                _ => ((value >> 16) & 0xFFFF) as f64 / (value & 0xFFFF) as f64,
            };
            values.sort_by(|(a, _), (b, _)| {
                seconds(*b)
                    .partial_cmp(&seconds(*a))
                    .unwrap_or(Ordering::Equal)
            });
        }
        // The noise reduction kinds after the plain ones, "auto" first.
        Format::Iso => values.sort_by_key(|(value, _)| {
            let number = value & 0xFF_FFFF;
            let auto = number == 0xFF_FFFF;
            ((value >> 24) & 0xF, if auto { 0 } else { number })
        }),
        Format::Percent | Format::Seconds | Format::Named => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codec() -> Codec {
        let token = |id: &str, token: &str, value| (id.to_owned(), token.to_owned(), value);
        Codec::new(vec![
            token("white_balance", "auto", 0),
            token("white_balance", "daylight", 17),
            token("media1", "none", 1),
        ])
    }

    fn list(name: &str, value: i64, values: &[i64]) -> Raw {
        Raw {
            name: name.into(),
            value,
            writable: true,
            range: false,
            values: values.into(),
        }
    }

    const fn time(top: i64, bottom: i64) -> i64 {
        (top << 16) | bottom
    }

    #[test]
    fn numbers_become_words() {
        let c = codec();
        let text = |id: &str, value| c.text(id, value).unwrap_or_else(|| "-".into());
        assert_eq!(text("aperture", 280), "2.8");
        assert_eq!(text("aperture", 1100), "11");
        assert_eq!(text("aperture", 0xFFFD), "closed");
        assert_eq!(text("aperture", 0xFFFE), "-");
        assert_eq!(text("shutter", time(1, 50)), "1/50");
        assert_eq!(text("shutter", time(4, 10)), "0.4");
        assert_eq!(text("shutter", time(300, 10)), "30");
        assert_eq!(text("shutter", time(10, 599)), "1/59.9");
        assert_eq!(text("shutter", 0), "bulb");
        assert_eq!(text("shutter", 0xFFFF_FFFF), "-");
        assert_eq!(text("shutter_angle", 172_800), "172.8");
        assert_eq!(text("iso", 800), "800");
        assert_eq!(text("iso", 0xFF_FFFF), "auto");
        assert_eq!(text("iso", 0x1000_0050), "80");
        assert_eq!(text("iso", 0x0100_0320), "800+nr");
        assert_eq!(text("exposure_compensation", 0), "0");
        assert_eq!(text("exposure_compensation", 333), "+0.3");
        assert_eq!(text("exposure_compensation", -1700), "-1.7");
        assert_eq!(text("color_temperature", 5600), "5600");
        assert_eq!(text("color_temperature", 0xFFFF), "-");
        assert_eq!(text("battery", 0xFF), "-");
        assert_eq!(text("white_balance", 17), "daylight");
        assert_eq!(text("white_balance", 0x4711), "0x4711");
        assert_eq!(text("media2", 1), "none");
    }

    #[test]
    fn lists_are_sorted_and_lead_back() {
        let c = codec();
        let raw = list(
            "shutter",
            time(1, 50),
            &[time(1, 50), time(1, 8000), time(300, 10), 0],
        );
        let property = c.property(&raw);
        assert_eq!(property.values, ["bulb", "30", "1/50", "1/8000"]);
        assert_eq!(property.value.as_deref(), Some("1/50"));
        for text in &property.values {
            let number = c.number(&raw, text).unwrap();
            assert_eq!(c.text("shutter", number).as_ref(), Some(text));
        }
        assert_eq!(c.number(&raw, "1/60"), None);

        let raw = list("iso", 0xFF_FFFF, &[0x0100_0064, 200, 100, 0xFF_FFFF]);
        assert_eq!(c.property(&raw).values, ["auto", "100", "200", "100+nr"]);
    }

    #[test]
    fn ranges_take_their_steps_only() {
        let c = codec();
        let raw = Raw {
            range: true,
            ..list("color_temperature", 5600, &[2500, 9900, 100])
        };
        let property = c.property(&raw);
        assert_eq!(property.range, Some([2500, 9900, 100]));
        assert!(property.writable && property.values.is_empty());
        assert_eq!(c.number(&raw, "3200"), Some(3200));
        assert_eq!(c.number(&raw, "3250"), None);
        assert_eq!(c.number(&raw, "10000"), None);
        assert_eq!(c.number(&raw, "warm"), None);
    }

    #[test]
    fn nothing_to_choose_is_not_writable() {
        assert!(!codec().property(&list("aperture", 280, &[])).writable);
    }
}
