//! What plugins may change in scenes and profiles (API 4): checks for their
//! input, the shapes they see transforms in, and limits on how often they
//! may ask, so a script can't flood the engine.

use std::time::Instant;

use rhai::{Dynamic, FLOAT, INT, Map};
use serde_json::Value;

/// The source kinds `add_source` takes (`onyxcast_core::SourceKind::id`).
pub const SOURCE_KINDS: [&str; 29] = [
    "display",
    "window",
    "game",
    "camera",
    "image",
    "slideshow",
    "media",
    "playlist",
    "color",
    "text",
    "browser",
    "audio_input",
    "audio_output",
    "app_audio",
    "chat",
    "captions",
    "now_playing",
    "pngtuber",
    "vtube_studio",
    "timer",
    "label",
    "credits",
    "counter",
    "lol_history",
    "train",
    "wheel",
    "jar",
    "scenery",
    "visualizer",
];

/// How a source fills its bounding box (`onyxcast_core::BoundsKind::name`).
pub const BOUNDS_TYPES: [&str; 7] = [
    "none",
    "stretch",
    "scale_inner",
    "scale_outer",
    "scale_to_width",
    "scale_to_height",
    "max_only",
];

/// Characters in a source, scene or profile name.
const MAX_NAME_CHARS: usize = 100;
/// Size of a new source's settings as JSON.
const MAX_SETTINGS_BYTES: usize = 64 * 1024;
/// Nesting of a new source's settings.
const MAX_SETTINGS_DEPTH: usize = 16;
/// How far from the canvas origin a source may be placed, in pixels.
const MAX_POSITION: FLOAT = 100_000.0;
/// The largest scale (either sign; negative flips).
const MAX_SCALE: FLOAT = 1000.0;
/// The largest bounding box side and crop, in pixels.
const MAX_SIZE: FLOAT = 100_000.0;

/// Where `move_source` moves a source in its scene's stacking order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceOrder {
    Up,
    Down,
    Top,
    Bottom,
}

impl SourceOrder {
    pub(crate) fn parse(name: &str) -> Result<Self, String> {
        Ok(match name {
            "up" => Self::Up,
            "down" => Self::Down,
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            _ => return Err(format!("“{name}” is not up, down, top or bottom")),
        })
    }
}

/// A source's transform as plugins see it, in canvas pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceTransform {
    /// Where the source's alignment point is (its top-left corner for
    /// sources placed in Onyxcast).
    pub x: f32,
    pub y: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    /// Degrees, clockwise.
    pub rotation: f32,
    /// One of [`BOUNDS_TYPES`].
    pub bounds: String,
    pub bounds_width: f32,
    pub bounds_height: f32,
    pub crop_left: u32,
    pub crop_top: u32,
    pub crop_right: u32,
    pub crop_bottom: u32,
}

impl SourceTransform {
    /// `#{ x, y, scale_x, scale_y, rotation, crop: #{ left, top, right,
    /// bottom }, bounds: #{ type, width, height } }`, the shape
    /// `set_transform` takes.
    pub(crate) fn to_map(&self) -> Map {
        let float = |v: f32| Dynamic::from_float(FLOAT::from(v));
        let int = |v: u32| Dynamic::from_int(INT::from(v));
        let mut crop = Map::new();
        crop.insert("left".into(), int(self.crop_left));
        crop.insert("top".into(), int(self.crop_top));
        crop.insert("right".into(), int(self.crop_right));
        crop.insert("bottom".into(), int(self.crop_bottom));
        let mut bounds = Map::new();
        bounds.insert("type".into(), Dynamic::from(self.bounds.clone()));
        bounds.insert("width".into(), float(self.bounds_width));
        bounds.insert("height".into(), float(self.bounds_height));
        let mut map = Map::new();
        map.insert("x".into(), float(self.x));
        map.insert("y".into(), float(self.y));
        map.insert("scale_x".into(), float(self.scale_x));
        map.insert("scale_y".into(), float(self.scale_y));
        map.insert("rotation".into(), float(self.rotation));
        map.insert("crop".into(), Dynamic::from_map(crop));
        map.insert("bounds".into(), Dynamic::from_map(bounds));
        map
    }
}

/// The parts of a transform `set_transform` changes; `None` keeps a part.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransformChange {
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub scale_x: Option<f32>,
    pub scale_y: Option<f32>,
    pub rotation: Option<f32>,
    /// One of [`BOUNDS_TYPES`].
    pub bounds: Option<String>,
    pub bounds_width: Option<f32>,
    pub bounds_height: Option<f32>,
    pub crop_left: Option<u32>,
    pub crop_top: Option<u32>,
    pub crop_right: Option<u32>,
    pub crop_bottom: Option<u32>,
}

impl TransformChange {
    /// Reads a map like the one [`SourceTransform`] gives, with any parts
    /// left out. Unknown keys and numbers out of range are errors.
    pub(crate) fn parse(map: &Map) -> Result<Self, String> {
        let mut change = Self::default();
        for (key, value) in map {
            match key.as_str() {
                "x" => change.x = Some(number(key, value, -MAX_POSITION, MAX_POSITION)?),
                "y" => change.y = Some(number(key, value, -MAX_POSITION, MAX_POSITION)?),
                "scale_x" => change.scale_x = Some(number(key, value, -MAX_SCALE, MAX_SCALE)?),
                "scale_y" => change.scale_y = Some(number(key, value, -MAX_SCALE, MAX_SCALE)?),
                "rotation" => change.rotation = Some(number(key, value, -3600.0, 3600.0)?),
                "crop" => change.parse_crop(&sub_map(key, value)?)?,
                "bounds" => change.parse_bounds(&sub_map(key, value)?)?,
                _ => return Err(format!("unknown key `{key}`")),
            }
        }
        if change == Self::default() {
            return Err("nothing to change".into());
        }
        Ok(change)
    }

    fn parse_crop(&mut self, map: &Map) -> Result<(), String> {
        for (key, value) in map {
            let side = Some(crop_side(key, value)?);
            match key.as_str() {
                "left" => self.crop_left = side,
                "top" => self.crop_top = side,
                "right" => self.crop_right = side,
                "bottom" => self.crop_bottom = side,
                _ => return Err(format!("unknown key `crop.{key}`")),
            }
        }
        Ok(())
    }

    fn parse_bounds(&mut self, map: &Map) -> Result<(), String> {
        for (key, value) in map {
            match key.as_str() {
                "type" => {
                    let kind = value.clone().into_string().unwrap_or_default();
                    if !BOUNDS_TYPES.contains(&kind.as_str()) {
                        return Err(format!(
                            "`bounds.type` must be one of {}",
                            BOUNDS_TYPES.join(", ")
                        ));
                    }
                    self.bounds = Some(kind);
                }
                "width" => self.bounds_width = Some(number("bounds.width", value, 1.0, MAX_SIZE)?),
                "height" => {
                    self.bounds_height = Some(number("bounds.height", value, 1.0, MAX_SIZE)?);
                }
                _ => return Err(format!("unknown key `bounds.{key}`")),
            }
        }
        Ok(())
    }
}

fn sub_map(key: &str, value: &Dynamic) -> Result<Map, String> {
    value
        .clone()
        .try_cast::<Map>()
        .ok_or_else(|| format!("`{key}` must be a map"))
}

/// A finite number from `min` to `max`.
fn number(key: &str, value: &Dynamic, min: FLOAT, max: FLOAT) -> Result<f32, String> {
    let v = value
        .as_float()
        .or_else(|_| value.as_int().map(|i| i as FLOAT))
        .map_err(|_| format!("`{key}` must be a number"))?;
    if !v.is_finite() || v < min || v > max {
        return Err(format!("`{key}` must be from {min} to {max}"));
    }
    Ok(v as f32)
}

fn crop_side(key: &str, value: &Dynamic) -> Result<u32, String> {
    let max = MAX_SIZE as INT;
    match value.as_int() {
        Ok(v) if (0..=max).contains(&v) => Ok(u32::try_from(v).unwrap_or_default()),
        _ => Err(format!(
            "`crop.{key}` must be a whole number from 0 to {max}"
        )),
    }
}

/// A source, scene or profile name, trimmed: not empty, at most 100
/// characters, no control characters.
pub(crate) fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        Err("the name is empty".into())
    } else if name.chars().count() > MAX_NAME_CHARS {
        Err(format!(
            "the name is longer than {MAX_NAME_CHARS} characters"
        ))
    } else if name.chars().any(char::is_control) {
        Err("the name contains control characters".into())
    } else {
        Ok(name.to_owned())
    }
}

pub(crate) fn check_kind(kind: &str) -> Result<(), String> {
    if SOURCE_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(format!(
            "unknown source kind “{kind}” ({})",
            SOURCE_KINDS.join(", ")
        ))
    }
}

/// A new source's settings as a JSON object: from a map, or a string with
/// JSON in it. `()` or an empty object give `""` (no settings).
pub(crate) fn settings_json(value: &Dynamic) -> Result<String, String> {
    let json = if value.is_unit() {
        return Ok(String::new());
    } else if value.is_string() {
        let text = value.clone().into_string().unwrap_or_default();
        if text.len() > MAX_SETTINGS_BYTES {
            return Err("the settings are too large".into());
        }
        let json: Value =
            serde_json::from_str(&text).map_err(|e| format!("the settings aren't JSON: {e}"))?;
        check_json(&json, 0)?;
        json
    } else {
        to_json(value, 0)?
    };
    let Value::Object(fields) = &json else {
        return Err("the settings must be a map (a JSON object)".into());
    };
    if fields.is_empty() {
        return Ok(String::new());
    }
    let text = json.to_string();
    if text.len() > MAX_SETTINGS_BYTES {
        return Err("the settings are too large".into());
    }
    Ok(text)
}

/// A script value as JSON: maps, arrays, strings, numbers, bools and `()`.
fn to_json(value: &Dynamic, depth: usize) -> Result<Value, String> {
    if depth > MAX_SETTINGS_DEPTH {
        return Err("the settings are nested too deeply".into());
    }
    if value.is_unit() {
        Ok(Value::Null)
    } else if let Ok(b) = value.as_bool() {
        Ok(Value::Bool(b))
    } else if let Ok(i) = value.as_int() {
        Ok(Value::from(i))
    } else if let Ok(f) = value.as_float() {
        serde_json::Number::from_f64(f)
            .map(Value::Number)
            .ok_or_else(|| "the settings contain a number that isn't finite".to_owned())
    } else if value.is_string() {
        let text = value.clone().into_string().unwrap_or_default();
        no_nul(&text)?;
        Ok(Value::String(text))
    } else if value.is_array() {
        let list = value.clone().into_array().unwrap_or_default();
        list.iter().map(|v| to_json(v, depth + 1)).collect()
    } else if value.is_map() {
        let map = value.clone().try_cast::<Map>().unwrap_or_default();
        map.iter()
            .map(|(k, v)| {
                no_nul(k)?;
                Ok((k.to_string(), to_json(v, depth + 1)?))
            })
            .collect::<Result<serde_json::Map<_, _>, String>>()
            .map(Value::Object)
    } else {
        Err(format!("the settings can't hold a {}", value.type_name()))
    }
}

/// Parsed JSON that libobs can take: not nested too deeply, no NUL.
fn check_json(value: &Value, depth: usize) -> Result<(), String> {
    if depth > MAX_SETTINGS_DEPTH {
        return Err("the settings are nested too deeply".into());
    }
    match value {
        Value::String(s) => no_nul(s),
        Value::Array(list) => list.iter().try_for_each(|v| check_json(v, depth + 1)),
        Value::Object(map) => map.iter().try_for_each(|(k, v)| {
            no_nul(k)?;
            check_json(v, depth + 1)
        }),
        _ => Ok(()),
    }
}

fn no_nul(text: &str) -> Result<(), String> {
    if text.contains('\0') {
        Err("the settings contain a NUL character".into())
    } else {
        Ok(())
    }
}

// --- Rate limits ------------------------------------------------------------------

/// What a limited host function does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Limit {
    /// `add_source`, `remove_source`: 10 at once, then 2 a second.
    Sources,
    /// `move_source`, `set_transform`: 60 at once, then 30 a second
    /// (enough to follow a slider).
    Layout,
    /// `select_profile`: 2 at once, then one every 5 seconds.
    Profile,
}

impl Limit {
    /// (burst, refill per second)
    fn rate(self) -> (f64, f64) {
        match self {
            Self::Sources => (10.0, 2.0),
            Self::Layout => (60.0, 30.0),
            Self::Profile => (2.0, 0.2),
        }
    }
}

/// A token bucket per [`Limit`].
#[derive(Debug)]
pub(crate) struct Limits {
    buckets: [(f64, Instant); 3],
}

impl Limits {
    pub(crate) fn new(now: Instant) -> Self {
        let full = |limit: Limit| (limit.rate().0, now);
        Self {
            buckets: [
                full(Limit::Sources),
                full(Limit::Layout),
                full(Limit::Profile),
            ],
        }
    }

    /// Uses up one call of `limit`, or says the script asks too often.
    pub(crate) fn take(&mut self, limit: Limit, now: Instant) -> Result<(), String> {
        let (burst, per_sec) = limit.rate();
        let (tokens, last) = &mut self.buckets[limit as usize];
        let refill = now.saturating_duration_since(*last).as_secs_f64() * per_sec;
        *tokens = (*tokens + refill).min(burst);
        *last = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err("called too often; try again later".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn map(script: &str) -> Map {
        rhai::Engine::new().eval::<Map>(script).unwrap()
    }

    #[test]
    fn names() {
        assert_eq!(check_name("  Cam ").unwrap(), "Cam");
        assert!(check_name("   ").is_err());
        assert!(check_name("a\0b").is_err());
        assert!(check_name("line\nbreak").is_err());
        assert!(check_name(&"x".repeat(101)).is_err());
        assert!(check_name(&"ü".repeat(100)).is_ok());
        assert!(check_kind("audio_input").is_ok());
        assert!(check_kind("monitor_capture").is_err());
        assert_eq!(SourceOrder::parse("top"), Ok(SourceOrder::Top));
        assert!(SourceOrder::parse("Top").is_err());
    }

    #[test]
    fn settings() {
        assert_eq!(settings_json(&Dynamic::UNIT).unwrap(), "");
        assert_eq!(settings_json(&Dynamic::from("{}")).unwrap(), "");
        let from_map = settings_json(&Dynamic::from_map(map(
            r#"#{ url: "https://x", width: 800, zoom: 1.5, on: true, list: [1, ()], font: #{ size: 9 } }"#,
        )))
        .unwrap();
        let parsed: Value = serde_json::from_str(&from_map).unwrap();
        assert_eq!(parsed["url"], "https://x");
        assert_eq!(parsed["width"], 800);
        assert_eq!(parsed["list"][1], Value::Null);
        assert_eq!(parsed["font"]["size"], 9);
        assert_eq!(
            settings_json(&Dynamic::from(r#"{"text": "hi"}"#)).unwrap(),
            r#"{"text":"hi"}"#
        );
        // Not an object, not JSON, NUL, too deep, too large.
        assert!(settings_json(&Dynamic::from("[1]")).is_err());
        assert!(settings_json(&Dynamic::from("{nope")).is_err());
        assert!(settings_json(&Dynamic::from(r#"{"a": "\u0000"}"#)).is_err());
        assert!(settings_json(&Dynamic::from_map(map(r#"#{ a: "b" }"#)).clone()).is_ok());
        let deep = format!("{}1{}", "[".repeat(20), "]".repeat(20));
        assert!(settings_json(&Dynamic::from(format!(r#"{{"a": {deep}}}"#))).is_err());
        let big = format!(r#"{{"a": "{}"}}"#, "x".repeat(70_000));
        assert!(settings_json(&Dynamic::from(big)).is_err());
        assert!(settings_json(&Dynamic::from_int(3)).is_err());
    }

    #[test]
    fn transform_changes() {
        let change = TransformChange::parse(&map(
            r#"#{ x: 10, y: 2.5, rotation: 90, crop: #{ left: 4 }, bounds: #{ type: "stretch", width: 640 } }"#,
        ))
        .unwrap();
        assert_eq!(
            change,
            TransformChange {
                x: Some(10.0),
                y: Some(2.5),
                rotation: Some(90.0),
                crop_left: Some(4),
                bounds: Some("stretch".into()),
                bounds_width: Some(640.0),
                ..TransformChange::default()
            }
        );
        for bad in [
            "#{}",
            "#{ z: 1 }",
            r#"#{ x: "left" }"#,
            "#{ x: 1e9 }",
            "#{ scale_x: 5000 }",
            "#{ crop: #{ left: -1 } }",
            "#{ crop: #{ left: 1.5 } }",
            "#{ crop: #{ middle: 1 } }",
            "#{ crop: 3 }",
            r#"#{ bounds: #{ type: "huge" } }"#,
            "#{ bounds: #{ width: 0 } }",
        ] {
            assert!(TransformChange::parse(&map(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn transform_maps_round_trip() {
        let t = SourceTransform {
            x: 1.0,
            y: 2.0,
            scale_x: 0.5,
            scale_y: 0.5,
            rotation: 0.0,
            bounds: "none".into(),
            bounds_width: 1.0,
            bounds_height: 1.0,
            crop_left: 0,
            crop_top: 3,
            crop_right: 0,
            crop_bottom: 0,
        };
        let change = TransformChange::parse(&t.to_map()).unwrap();
        assert_eq!(change.crop_top, Some(3));
        assert_eq!(change.bounds.as_deref(), Some("none"));
        assert_eq!(change.scale_x, Some(0.5));
    }

    #[test]
    fn limits_refill_over_time() {
        let start = Instant::now();
        let mut limits = Limits::new(start);
        for _ in 0..2 {
            limits.take(Limit::Profile, start).unwrap();
        }
        assert!(limits.take(Limit::Profile, start).is_err());
        // Other limits are separate.
        limits.take(Limit::Sources, start).unwrap();
        assert!(
            limits
                .take(Limit::Profile, start + Duration::from_secs(2))
                .is_err()
        );
        limits
            .take(Limit::Profile, start + Duration::from_secs(6))
            .unwrap();
        let mut n = 0;
        while limits.take(Limit::Layout, start).is_ok() {
            n += 1;
        }
        assert_eq!(n, 60);
    }
}
