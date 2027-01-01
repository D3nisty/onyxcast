//! The token schema: every design token a theme can set, its type, and how
//! its value is written in `theme.toml`.

use std::collections::HashMap;
use std::fmt;

/// An sRGB colour with alpha, written `#RRGGBB` or `#RRGGBBAA`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// This colour with `part` (0 to 1) of `other` mixed in.
    fn mix(self, other: Self, part: f32) -> Self {
        let mix =
            |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * part).round() as u8;
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
            a: self.a,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        match hex.len() {
            6 => Some(Self::rgb(byte(0)?, byte(2)?, byte(4)?)),
            8 => Some(Self {
                r: byte(0)?,
                g: byte(2)?,
                b: byte(4)?,
                a: byte(6)?,
            }),
            _ => None,
        }
    }

    /// WCAG 2 relative luminance (alpha ignored).
    pub fn luminance(self) -> f64 {
        let channel = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }

    /// WCAG 2 contrast ratio between two opaque colours, 1–21.
    pub fn contrast(self, other: Color) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02X}{:02X}{:02X}", self.r, self.g, self.b)?;
        if self.a != 255 {
            write!(f, "{:02X}", self.a)?;
        }
        Ok(())
    }
}

/// A drop shadow, written `"<x> <y> <blur> <colour>"`, e.g. `"0 8 24 #00000080"`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub color: Color,
}

impl Shadow {
    fn parse(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.split_whitespace().collect();
        let [x, y, blur, color] = parts.as_slice() else {
            return None;
        };
        let length = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite());
        let blur = length(blur).filter(|b| *b >= 0.0)?;
        Some(Self {
            x: length(x)?,
            y: length(y)?,
            blur,
            color: Color::parse(color)?,
        })
    }
}

/// Whether the theme is light or dark. Standard widgets (scroll bars,
/// focus rings) follow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Dark,
    Light,
}

/// How audio meters are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeterStyle {
    Segmented,
    Smooth,
}

/// The type of a token, which decides how its value is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Color,
    /// A length in logical pixels, 0–512.
    Size,
    /// A font family name.
    Family,
    Flag,
    Shadow,
    Scheme,
    MeterStyle,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Color => "a colour (#RRGGBB or #RRGGBBAA)",
            Kind::Size => "a size in pixels (0–512)",
            Kind::Family => "a font family name",
            Kind::Flag => "true or false",
            Kind::Shadow => "a shadow (\"<x> <y> <blur> <colour>\")",
            Kind::Scheme => "\"dark\" or \"light\"",
            Kind::MeterStyle => "\"segmented\" or \"smooth\"",
        })
    }
}

/// A checked token value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Color(Color),
    Size(f32),
    Text(String),
    Flag(bool),
    Shadow(Shadow),
    Scheme(Scheme),
    MeterStyle(MeterStyle),
}

impl Value {
    pub(crate) fn kind(&self) -> Kind {
        match self {
            Value::Color(_) => Kind::Color,
            Value::Size(_) => Kind::Size,
            Value::Text(_) => Kind::Family,
            Value::Flag(_) => Kind::Flag,
            Value::Shadow(_) => Kind::Shadow,
            Value::Scheme(_) => Kind::Scheme,
            Value::MeterStyle(_) => Kind::MeterStyle,
        }
    }
}

impl Kind {
    /// Checks a raw TOML value against this kind.
    pub(crate) fn parse(self, raw: &toml::Value) -> Result<Value, String> {
        let wrong = || format!("expected {self}, found {raw}");
        let text = raw.as_str();
        let value = match self {
            Kind::Color => text.and_then(Color::parse).map(Value::Color),
            Kind::Size => raw
                .as_integer()
                .map(|i| i as f64)
                .or_else(|| raw.as_float())
                .filter(|v| (0.0..=512.0).contains(v))
                .map(|v| Value::Size(v as f32)),
            Kind::Family => text
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Value::Text(s.to_owned())),
            Kind::Flag => raw.as_bool().map(Value::Flag),
            Kind::Shadow => text.and_then(Shadow::parse).map(Value::Shadow),
            Kind::Scheme => match text {
                Some("dark") => Some(Value::Scheme(Scheme::Dark)),
                Some("light") => Some(Value::Scheme(Scheme::Light)),
                _ => None,
            },
            Kind::MeterStyle => match text {
                Some("segmented") => Some(Value::MeterStyle(MeterStyle::Segmented)),
                Some("smooth") => Some(Value::MeterStyle(MeterStyle::Smooth)),
                _ => None,
            },
        };
        value.ok_or_else(wrong)
    }

    /// Used only if even the root theme lacks a token, which tests rule out.
    pub(crate) fn fallback(self) -> Value {
        match self {
            Kind::Color => Value::Color(Color::rgb(0xFF, 0x00, 0xFF)),
            Kind::Size => Value::Size(0.0),
            Kind::Family => Value::Text("Segoe UI".into()),
            Kind::Flag => Value::Flag(false),
            Kind::Shadow => Value::Shadow(Shadow {
                x: 0.0,
                y: 0.0,
                blur: 0.0,
                color: Color::rgb(0, 0, 0),
            }),
            Kind::Scheme => Value::Scheme(Scheme::Dark),
            Kind::MeterStyle => Value::MeterStyle(MeterStyle::Segmented),
        }
    }
}

/// A Rust type that holds one kind of token.
trait Token: Sized {
    const KIND: Kind;
    fn from_value(value: &Value) -> Option<Self>;
    /// The value as written in `theme.toml` (a TOML literal).
    fn write(&self) -> String;
}

/// A TOML basic string.
pub(crate) fn quoted(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A length without needless decimals: `12`, `12.5`.
fn number(value: f32) -> String {
    if value.fract() == 0.0 && value.abs() < 1e6 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

impl Color {
    fn write_token(&self) -> String {
        quoted(&self.to_string())
    }
}

impl Shadow {
    fn write_token(&self) -> String {
        quoted(&format!(
            "{} {} {} {}",
            number(self.x),
            number(self.y),
            number(self.blur),
            self.color
        ))
    }
}

macro_rules! token_type {
    ($ty:ty, $kind:ident, $variant:ident, $write:expr) => {
        impl Token for $ty {
            const KIND: Kind = Kind::$kind;
            fn from_value(value: &Value) -> Option<Self> {
                match value {
                    Value::$variant(v) => Some(v.clone()),
                    _ => None,
                }
            }
            fn write(&self) -> String {
                let write: fn(&$ty) -> String = $write;
                write(self)
            }
        }
    };
}

token_type!(Color, Color, Color, |c| c.write_token());
token_type!(f32, Size, Size, |v| number(*v));
token_type!(String, Family, Text, |s| quoted(s));
token_type!(bool, Flag, Flag, |b| b.to_string());
token_type!(Shadow, Shadow, Shadow, |s| s.write_token());
token_type!(Scheme, Scheme, Scheme, |s| match s {
    Scheme::Dark => quoted("dark"),
    Scheme::Light => quoted("light"),
});
token_type!(MeterStyle, MeterStyle, MeterStyle, |m| match m {
    MeterStyle::Segmented => quoted("segmented"),
    MeterStyle::Smooth => quoted("smooth"),
});

macro_rules! tokens {
    ($( $(#[$doc:meta])* $field:ident: $ty:ty = $key:literal, )*) => {
        /// A fully resolved theme: every token has a valid value.
        #[derive(Debug, Clone, PartialEq)]
        pub struct Tokens {
            $( $(#[$doc])* pub $field: $ty, )*
        }

        /// Every token key and its kind, in declaration order.
        pub const SCHEMA: &[(&str, Kind)] = &[ $( ($key, <$ty as Token>::KIND), )* ];

        impl Tokens {
            /// Every token as `(key, TOML literal)`, in declaration order.
            pub fn written(&self) -> Vec<(&'static str, String)> {
                vec![ $( ($key, Token::write(&self.$field)), )* ]
            }

            /// Builds the struct from resolved values. Missing or mistyped
            /// values (impossible after resolution) get the kind's fallback.
            pub(crate) fn from_values(values: &HashMap<&'static str, Value>) -> Self {
                Self {
                    $( $field: values
                        .get($key)
                        .and_then(<$ty as Token>::from_value)
                        .or_else(|| <$ty as Token>::from_value(&<$ty as Token>::KIND.fallback()))
                        .expect("fallback matches its kind"), )*
                }
            }
        }
    };
}

tokens! {
    /// Light or dark; standard widgets follow it.
    scheme: Scheme = "color.scheme",
    /// The window background.
    bg_app: Color = "color.bg.app",
    /// Panels.
    bg_panel: Color = "color.bg.panel",
    /// Hovered rows, buttons and other raised surfaces.
    bg_raised: Color = "color.bg.raised",
    fg_primary: Color = "color.fg.primary",
    /// Secondary text: titles, hints, hidden sources.
    fg_muted: Color = "color.fg.muted",
    /// Text on accent-coloured surfaces (primary buttons).
    fg_on_accent: Color = "color.fg.on_accent",
    accent: Color = "color.accent",
    /// Streaming indicator.
    live: Color = "color.live",
    /// Recording indicator.
    rec: Color = "color.rec",
    border: Color = "color.border",
    /// Keyboard focus outline.
    focus: Color = "color.focus",
    /// The colours of the kinds of panels, for `panel.plates`.
    kind_stream: Color = "color.kind.stream",
    kind_picture: Color = "color.kind.picture",
    kind_sound: Color = "color.kind.sound",
    kind_community: Color = "color.kind.community",
    kind_extras: Color = "color.kind.extras",
    kind_watching: Color = "color.kind.watching",
    /// Panels have a name plate and a frame in the colour of their kind,
    /// instead of a line under the shown tab.
    panel_plates: bool = "panel.plates",
    family_ui: String = "type.family.ui",
    family_mono: String = "type.family.mono",
    size_sm: f32 = "type.size.sm",
    size_md: f32 = "type.size.md",
    size_lg: f32 = "type.size.lg",
    space_xs: f32 = "space.xs",
    space_sm: f32 = "space.sm",
    space_md: f32 = "space.md",
    space_lg: f32 = "space.lg",
    radius_sm: f32 = "radius.sm",
    radius_md: f32 = "radius.md",
    radius_lg: f32 = "radius.lg",
    shadow_popup: Shadow = "shadow.popup",
    meter_style: MeterStyle = "meter.style",
    meter_green: Color = "meter.green",
    meter_yellow: Color = "meter.yellow",
    meter_red: Color = "meter.red",
    meter_peak_hold: bool = "meter.peak_hold",
    /// The empty part of a meter (it must stand out from `color.bg.panel`).
    meter_trough: Color = "meter.trough",
    /// The line around the preview.
    preview_frame: Color = "preview.frame",
    /// Around the letterboxed canvas inside the preview.
    preview_background: Color = "preview.background",
    /// The safe-area guides over the canvas (drawn by libobs).
    preview_safe_areas: Color = "preview.safe_areas",
}

impl Tokens {
    /// The colours of the kinds of panels: stream, picture, sound,
    /// community, extras, watching. They are also the names of the tabs
    /// beside a name plate, so a colour that can't be read on the panels (an
    /// own light theme without kinds of its own) moves towards `fg.primary`.
    pub fn kinds(&self) -> [Color; 6] {
        [
            self.kind_stream,
            self.kind_picture,
            self.kind_sound,
            self.kind_community,
            self.kind_extras,
            self.kind_watching,
        ]
        .map(|kind| self.readable_on(kind, &[self.bg_panel]))
    }

    /// How much of its kind's colour a card's frame shows, the rest is
    /// `bg.panel`: all of it in a theme whose own borders are as strong as
    /// text (High Contrast), where a quiet frame would be lost.
    pub fn frame_share(&self) -> f32 {
        if self.border.contrast(self.bg_panel) >= 7.0 {
            1.0
        } else {
            0.36
        }
    }

    /// The accent for text and glyphs: moved towards `fg.primary` just as far
    /// as it takes to read at 4.5:1 on the three backgrounds.
    pub fn accent_text(&self) -> Color {
        self.readable(self.accent)
    }

    /// The live red for text and glyphs, as [`Self::accent_text`].
    pub fn live_text(&self) -> Color {
        self.readable(self.live)
    }

    fn readable(&self, colour: Color) -> Color {
        self.readable_on(colour, &[self.bg_app, self.bg_panel, self.bg_raised])
    }

    fn readable_on(&self, colour: Color, backgrounds: &[Color]) -> Color {
        (0..=20u8)
            .map(|step| colour.mix(self.fg_primary, f32::from(step) / 20.0))
            .find(|c| backgrounds.iter().all(|bg| c.contrast(*bg) >= 4.5))
            .unwrap_or(self.fg_primary)
    }

    /// The text colour that reads best on `fill`.
    pub fn text_on(&self, fill: Color) -> Color {
        [self.fg_on_accent, self.bg_app, self.fg_primary]
            .into_iter()
            .max_by(|a, b| a.contrast(fill).total_cmp(&b.contrast(fill)))
            .expect("three colours")
    }
}

pub(crate) fn kind_of(key: &str) -> Option<Kind> {
    SCHEMA
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, kind)| *kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours() {
        assert_eq!(Color::parse("#0E0F12"), Some(Color::rgb(14, 15, 18)));
        assert_eq!(
            Color::parse("#00000080"),
            Some(Color {
                r: 0,
                g: 0,
                b: 0,
                a: 0x80
            })
        );
        for bad in ["0E0F12", "#0E0F1", "#GG0000", "#0E0F12A", ""] {
            assert_eq!(Color::parse(bad), None, "{bad}");
        }
        assert_eq!(Color::rgb(0x7C, 0x5C, 0xFF).to_string(), "#7C5CFF");
        let (black, white) = (Color::rgb(0, 0, 0), Color::rgb(255, 255, 255));
        assert!((black.contrast(white) - 21.0).abs() < 1e-9);
    }

    #[test]
    fn values() {
        let v = |s: &str| toml::Value::String(s.into());
        assert!(Kind::Shadow.parse(&v("0 8 24 #00000080")).is_ok());
        assert!(Kind::Shadow.parse(&v("0 8 #000")).is_err());
        assert_eq!(
            Kind::Size.parse(&toml::Value::Integer(12)),
            Ok(Value::Size(12.0))
        );
        assert!(Kind::Size.parse(&toml::Value::Integer(-1)).is_err());
        assert!(Kind::Size.parse(&v("12")).is_err());
        assert!(Kind::Scheme.parse(&v("dim")).is_err());
        assert!(Kind::Family.parse(&v("  ")).is_err());
    }

    #[test]
    fn schema_keys_are_unique() {
        let mut keys: Vec<_> = SCHEMA.iter().map(|(k, _)| *k).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), SCHEMA.len());
    }
}
