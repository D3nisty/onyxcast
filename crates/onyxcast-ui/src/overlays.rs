//! Overlay designs (`docs/concept.md` §5.53): a look (background, colours,
//! font, corners) and the scenes a stream usually needs, made of the app's
//! own sources. This is the plan of the scenes; `overlay_window.rs` lets
//! the user choose, `overlay_preview.rs` draws small pictures of them and
//! the core makes them ([`onyxcast_core::Command::AddScenes`]).

use onyxcast_core::{Design, Held, NewItem, NewScene, NewScenes, NewSource, SourceKind, Spot};
use onyxcast_i18n::tr;
use serde_json::{Value, json};

use crate::scenery_source;

pub(crate) type Rgb = [u8; 3];

/// A look to start from. The colours can be changed.
pub(crate) struct Theme {
    pub name: &'static str,
    pub design: Design,
    pub first: Rgb,
    pub second: Rgb,
    pub base: Rgb,
    /// One of the widgets' fonts (`look.rs`).
    pub font: &'static str,
    /// The corners are cut instead of round.
    pub cut: bool,
    /// Of frames and panels, on a canvas 1080 high.
    line: f32,
    glow: f32,
}

pub(crate) fn themes() -> [Theme; 6] {
    [
        Theme {
            name: tr!("Northern lights"),
            design: Design::Aurora,
            first: [0x7C, 0x5C, 0xFF],
            second: [0xFF, 0x4D, 0x9A],
            base: [0x14, 0x10, 0x1E],
            font: "Segoe UI",
            cut: false,
            line: 6.0,
            glow: 24.0,
        },
        Theme {
            name: tr!("Sunset"),
            design: Design::Grid,
            first: [0x8A, 0x4D, 0xFF],
            second: [0xFF, 0x5E, 0x7E],
            base: [0x12, 0x0A, 0x24],
            font: "Trebuchet MS",
            cut: true,
            line: 6.0,
            glow: 32.0,
        },
        Theme {
            name: tr!("Bubblegum"),
            design: Design::Bubbles,
            first: [0xFF, 0x7E, 0xB9],
            second: [0x7A, 0xA7, 0xFF],
            base: [0x4A, 0x2C, 0x6B],
            font: "Comic Sans MS",
            cut: false,
            line: 10.0,
            glow: 0.0,
        },
        Theme {
            name: tr!("Arena"),
            design: Design::Stripes,
            first: [0xFF, 0x46, 0x55],
            second: [0xFF, 0xA4, 0x3A],
            base: [0x14, 0x16, 0x1C],
            font: "Impact",
            cut: true,
            line: 8.0,
            glow: 0.0,
        },
        Theme {
            name: tr!("Night sky"),
            design: Design::Stars,
            first: [0x3E, 0x6B, 0xFF],
            second: [0xA2, 0x4D, 0xFF],
            base: [0x07, 0x0B, 0x1A],
            font: "Segoe UI",
            cut: false,
            line: 4.0,
            glow: 28.0,
        },
        Theme {
            name: tr!("Calm"),
            design: Design::Plain,
            first: [0x2F, 0xA3, 0x8C],
            second: [0x3B, 0x7D, 0xB8],
            base: [0x10, 0x18, 0x1A],
            font: "Verdana",
            cut: false,
            line: 3.0,
            glow: 0.0,
        },
    ]
}

/// The scenes there are to choose from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    Starting,
    Game,
    Chatting,
    Pause,
    Ending,
}

impl Part {
    pub(crate) const ALL: [Self; 5] = [
        Self::Starting,
        Self::Game,
        Self::Chatting,
        Self::Pause,
        Self::Ending,
    ];

    /// The new scene's name.
    fn name(self) -> &'static str {
        match self {
            Self::Starting => tr!("Starting soon"),
            Self::Game => tr!("Game with camera"),
            Self::Chatting => tr!("Just chatting"),
            Self::Pause => tr!("Break"),
            Self::Ending => tr!("The end"),
        }
    }
}

/// What the user chose.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Kit {
    pub canvas: (u32, u32),
    /// Its place in [`themes`].
    pub theme: usize,
    pub first: Rgb,
    pub second: Rgb,
    pub base: Rgb,
    /// The names of sources there are.
    pub camera: Option<String>,
    pub game: Option<String>,
    pub moves: bool,
}

/// x, y, width and height in pixels of the canvas.
pub(crate) type Area = (f32, f32, f32, f32);

/// Something in a scene.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Piece {
    /// Covers the canvas.
    Background,
    /// A source there is; it covers the area, or fits into it.
    Shown {
        name: String,
        area: Area,
        covers: bool,
    },
    /// Around the picture in this area.
    Frame(Area),
    Panel(Area),
    Text {
        name: &'static str,
        text: &'static str,
        px: f32,
        at: (f32, f32),
        held: Held,
    },
    Countdown {
        px: f32,
        at: (f32, f32),
    },
    /// The latest follower, `width` wide.
    Follower {
        px: f32,
        at: (f32, f32),
        width: f32,
        centred: bool,
    },
    Chat {
        px: f32,
        area: Area,
    },
    Credits {
        px: f32,
        area: Area,
    },
}

const WHITE: Rgb = [0xFF; 3];

/// 0xAABBGGRR, as OBS keeps colours.
fn abgr([r, g, b]: Rgb, alpha: u8) -> u32 {
    u32::from_le_bytes([r, g, b, alpha])
}

/// How the lines of frames and panels are drawn, in pixels of the canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Edge {
    pub line: f32,
    pub glow: f32,
    pub corner: f32,
    /// How far the source reaches beyond the area it is for.
    pub around: f32,
}

impl Kit {
    /// A theme with its own colours.
    pub(crate) fn new(theme: usize, canvas: (u32, u32)) -> Self {
        let own = &themes()[theme];
        Self {
            canvas,
            theme,
            first: own.first,
            second: own.second,
            base: own.base,
            camera: None,
            game: None,
            moves: true,
        }
    }

    pub(crate) fn theme(&self) -> Theme {
        let mut all = Vec::from(themes());
        all.swap_remove(self.theme.min(all.len() - 1))
    }

    /// Pixels of the canvas for one on a canvas 1080 high, or 1080 wide if
    /// it stands upright.
    fn unit(&self) -> f32 {
        self.canvas.0.min(self.canvas.1) as f32 / 1080.0
    }

    /// A camera's own corners aren't cut off, so its frame hides them: the
    /// line lies over the picture's edge and its corners are only as large
    /// as the line can cover.
    pub(crate) fn frame(&self) -> Edge {
        let theme = self.theme();
        let line = (theme.line * self.unit()).round().max(2.0);
        let glow = (theme.glow * self.unit()).round();
        Edge {
            line,
            glow,
            corner: (line * if theme.cut { 1.6 } else { 2.6 }).floor(),
            around: glow + 1.0 + (line * 0.2).round(),
        }
    }

    /// The line of a panel is within its area.
    pub(crate) fn panel(&self) -> Edge {
        let frame = self.frame();
        Edge {
            corner: (22.0 * self.unit()).round(),
            around: frame.glow + 1.0,
            ..frame
        }
    }

    // --- The scenes ---------------------------------------------------------

    /// What is in a scene, from the bottom to the top.
    pub(crate) fn pieces(&self, part: Part) -> Vec<Piece> {
        let (width, height) = (self.canvas.0 as f32, self.canvas.1 as f32);
        let u = self.unit();
        let margin = (48.0 * u).round();
        let middle = (width / 2.0).round();
        // Long titles must fit on a narrow canvas too.
        let title = |text, down: f32| Piece::Text {
            name: tr!("Title"),
            text,
            px: (120.0 * u).min(width * 0.075).round(),
            at: (middle, (height * down).round()),
            held: Held::Center,
        };
        let below = |text, down: f32| Piece::Text {
            name: tr!("Subtitle"),
            text,
            px: (46.0 * u).min(width * 0.035).round(),
            at: (middle, (height * down).round()),
            held: Held::Center,
        };
        let follower = Piece::Follower {
            px: (34.0 * u).round(),
            at: (middle, height - margin),
            width: (width * 0.6).round(),
            centred: true,
        };
        match part {
            Part::Starting => {
                let (w, h) = ((560.0 * u).round(), (220.0 * u).round());
                let top = (height * 0.6 - h / 2.0).round();
                vec![
                    Piece::Background,
                    title(tr!("Starting soon"), 0.34),
                    Piece::Panel((((width - w) / 2.0).round(), top, w, h)),
                    Piece::Countdown {
                        px: (130.0 * u).round(),
                        at: (middle, (top + h / 2.0).round()),
                    },
                    follower,
                ]
            }
            Part::Game => {
                let mut pieces = Vec::new();
                if let Some(name) = &self.game {
                    pieces.push(Piece::Shown {
                        name: name.clone(),
                        area: (0.0, 0.0, width, height),
                        covers: false,
                    });
                }
                let mut left = margin;
                if let Some(name) = &self.camera {
                    let w = (width * 0.24).max(420.0 * u).round();
                    let h = (w * 9.0 / 16.0).round();
                    let area = (margin, height - margin - h, w, h);
                    pieces.extend([
                        Piece::Shown {
                            name: name.clone(),
                            area,
                            covers: true,
                        },
                        Piece::Frame(area),
                    ]);
                    left += w + (28.0 * u).round();
                }
                let (w, h) = (
                    (width - left - margin).min(560.0 * u).round(),
                    (72.0 * u).round(),
                );
                let area = (left, height - margin - h, w, h);
                pieces.extend([
                    Piece::Panel(area),
                    Piece::Follower {
                        px: (30.0 * u).round(),
                        at: (area.0 + (22.0 * u).round(), (area.1 + h / 2.0).round()),
                        width: w - (44.0 * u).round(),
                        centred: false,
                    },
                ]);
                pieces
            }
            Part::Chatting => {
                let mut pieces = vec![Piece::Background];
                let gap = (40.0 * u).round();
                // Beside each other, or one below the other when upright.
                let upright = width < height;
                let room = width - 2.0 * margin;
                let (camera, chat) = if upright {
                    let h = (room * 9.0 / 16.0).round();
                    let top = margin + h + gap;
                    (
                        (margin, margin, room, h),
                        (margin, top, room, height - margin - top),
                    )
                } else {
                    let chat = (room * 0.29).round();
                    let w = room - gap - chat;
                    let h = (w * 9.0 / 16.0).round().min(height - 2.0 * margin);
                    (
                        (margin, ((height - h) / 2.0).round(), w, h),
                        (width - margin - chat, margin, chat, height - 2.0 * margin),
                    )
                };
                match &self.camera {
                    Some(name) => pieces.extend([
                        Piece::Shown {
                            name: name.clone(),
                            area: camera,
                            covers: true,
                        },
                        Piece::Frame(camera),
                    ]),
                    None => pieces.push(Piece::Text {
                        name: tr!("Title"),
                        text: tr!("Just chatting"),
                        px: (120.0 * u).min(camera.2 * 0.1).round(),
                        at: (
                            (camera.0 + camera.2 / 2.0).round(),
                            (camera.1 + camera.3 / 2.0).round(),
                        ),
                        held: Held::Center,
                    }),
                }
                let inset = (26.0 * u).round();
                pieces.extend([
                    Piece::Panel(chat),
                    Piece::Chat {
                        px: (26.0 * u).round(),
                        area: (
                            chat.0 + inset,
                            chat.1 + inset,
                            chat.2 - 2.0 * inset,
                            chat.3 - 2.0 * inset,
                        ),
                    },
                ]);
                pieces
            }
            Part::Pause => vec![
                Piece::Background,
                title(tr!("Short break"), 0.44),
                below(tr!("Back in a moment"), 0.56),
                follower,
            ],
            Part::Ending => {
                let w = (width * 0.6).max(900.0 * u).min(width).round();
                let top = (height * 0.28).round();
                vec![
                    Piece::Background,
                    title(tr!("Thanks for watching!"), 0.15),
                    Piece::Credits {
                        px: (42.0 * u).round(),
                        area: (((width - w) / 2.0).round(), top, w, height - top - margin),
                    },
                ]
            }
        }
    }

    /// The name of a part's scene.
    pub(crate) fn name(&self, part: Part) -> &'static str {
        match part {
            Part::Game if self.camera.is_none() => tr!("Game"),
            _ => part.name(),
        }
    }

    /// What the core is to make.
    pub(crate) fn scenes(&self, parts: &[Part], show: bool) -> NewScenes {
        let scenes = (parts.iter())
            .map(|part| NewScene {
                name: self.name(*part).to_owned(),
                items: (self.pieces(*part).iter()).map(|p| self.item(p)).collect(),
            })
            .collect();
        NewScenes { scenes, show }
    }

    fn scenery(&self, design: Design, (width, height): (f32, f32), edge: Edge) -> Value {
        // A background covers everything, a panel lets a little through.
        let alpha = if design == Design::Panel { 0xD9 } else { 0xFF };
        json!({
            "design": scenery_source::id(design),
            "width": width as u32,
            "height": height as u32,
            "first": abgr(self.first, 0xFF),
            "second": abgr(self.second, 0xFF),
            "base": abgr(self.base, alpha),
            "line": edge.line as u32,
            "corner": edge.corner as u32,
            "cut": self.theme().cut,
            "glow": edge.glow as u32,
            "moves": self.moves,
        })
    }

    /// The settings the widgets' texts share.
    fn look(&self, px: f32) -> Value {
        json!({
            "font": self.theme().font,
            "font_size": px as u32,
            "text_color": abgr(WHITE, 0xFF),
        })
    }

    fn item(&self, piece: &Piece) -> NewItem {
        let new = |kind, name: &str, settings: Value, spot, locked| NewItem {
            source: NewSource::New {
                kind,
                name: name.to_owned(),
                settings: settings.to_string(),
            },
            spot,
            locked,
        };
        let with = |mut settings: Value, more: Value| {
            if let (Some(all), Value::Object(more)) = (settings.as_object_mut(), more) {
                all.extend(more);
            }
            settings
        };
        let around = |(x, y, w, h): Area, by: f32| (x - by, y - by, w + 2.0 * by, h + 2.0 * by);
        let edged = |design, name, area, edge: Edge| {
            let (x, y, w, h) = around(area, edge.around);
            let settings = self.scenery(design, (w, h), edge);
            new(
                SourceKind::Scenery,
                name,
                settings,
                Spot::At(x, y, Held::TopLeft),
                true,
            )
        };
        match piece {
            Piece::Background => {
                let size = (self.canvas.0 as f32, self.canvas.1 as f32);
                let settings = self.scenery(self.theme().design, size, self.frame());
                let spot = Spot::At(0.0, 0.0, Held::TopLeft);
                new(SourceKind::Scenery, tr!("Background"), settings, spot, true)
            }
            Piece::Shown {
                name,
                area: (x, y, w, h),
                covers,
            } => NewItem {
                source: NewSource::There(name.clone()),
                spot: if *covers {
                    Spot::Covers(*x, *y, *w, *h)
                } else {
                    Spot::Inside(*x, *y, *w, *h)
                },
                locked: false,
            },
            Piece::Frame(area) => edged(Design::Frame, tr!("Frame"), *area, self.frame()),
            Piece::Panel(area) => edged(Design::Panel, tr!("Panel"), *area, self.panel()),
            Piece::Text {
                name,
                text,
                px,
                at: (x, y),
                held,
            } => {
                let settings = json!({
                    "text": text,
                    "font": {
                        "face": self.theme().font, "size": *px as u32, "style": "Bold", "flags": 1,
                    },
                    "color": abgr(WHITE, 0xFF),
                    "align": "center",
                    "outline": true,
                    "outline_size": (px / 24.0).round().max(1.0) as u32,
                    "outline_color": abgr(self.base, 0xFF),
                    "outline_opacity": 100,
                });
                new(
                    SourceKind::Text,
                    name,
                    settings,
                    Spot::At(*x, *y, *held),
                    false,
                )
            }
            Piece::Countdown { px, at: (x, y) } => {
                let own = json!({
                    "mode": "countdown",
                    "length": "5:00",
                    "auto_start": true,
                    "end_text": tr!("Here we go!"),
                });
                let settings = with(self.look(*px), own);
                let spot = Spot::At(*x, *y, Held::Center);
                new(SourceKind::Timer, tr!("Countdown"), settings, spot, false)
            }
            Piece::Follower {
                px,
                at: (x, y),
                width,
                centred,
            } => {
                let (align, held) = if *centred {
                    ("center", Held::Bottom)
                } else {
                    ("left", Held::Left)
                };
                let own = json!({ "shows": "follower", "width": *width as u32, "align": align });
                let settings = with(self.look(*px), own);
                let spot = Spot::At(*x, *y, held);
                new(
                    SourceKind::Label,
                    tr!("Latest follower"),
                    settings,
                    spot,
                    false,
                )
            }
            Piece::Chat {
                px,
                area: (x, y, w, h),
            } => {
                let settings = json!({
                    "width": *w as u32,
                    "height": *h as u32,
                    "font_size": *px as u32,
                    "text_color": abgr(WHITE, 0xFF),
                });
                let spot = Spot::At(*x, *y, Held::TopLeft);
                new(SourceKind::Chat, tr!("Chat"), settings, spot, false)
            }
            Piece::Credits {
                px,
                area: (x, y, w, h),
            } => {
                let own = json!({
                    // The title is there already.
                    "title": "",
                    "width": *w as u32,
                    "height": *h as u32,
                    "again": true,
                    "heading_color": abgr(lighter(self.second), 0xFF),
                });
                let settings = with(self.look(*px), own);
                let spot = Spot::At(*x, *y, Held::TopLeft);
                new(
                    SourceKind::Credits,
                    tr!("End Credits"),
                    settings,
                    spot,
                    false,
                )
            }
        }
    }
}

/// For text on the dark base: half way to white.
pub(crate) fn lighter(color: Rgb) -> Rgb {
    color.map(|c| c + (255 - c) / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANVASES: [(u32, u32); 5] = [
        (1920, 1080),
        (3840, 2160),
        (1280, 720),
        (1080, 1920),
        (3440, 1440),
    ];

    fn kit(theme: usize, canvas: (u32, u32)) -> Kit {
        Kit {
            camera: Some("Cam".into()),
            game: Some("Game".into()),
            ..Kit::new(theme, canvas)
        }
    }

    fn area(piece: &Piece) -> Option<Area> {
        match piece {
            Piece::Shown { area, .. }
            | Piece::Frame(area)
            | Piece::Panel(area)
            | Piece::Chat { area, .. }
            | Piece::Credits { area, .. } => Some(*area),
            _ => None,
        }
    }

    #[test]
    fn everything_is_on_the_canvas() {
        for canvas in CANVASES {
            let (width, height) = (canvas.0 as f32, canvas.1 as f32);
            for theme in 0..themes().len() {
                let kit = kit(theme, canvas);
                for part in Part::ALL {
                    for piece in kit.pieces(part) {
                        if let Some((x, y, w, h)) = area(&piece) {
                            assert!(w >= 100.0 && h >= 40.0, "{canvas:?} {part:?} {piece:?}");
                            assert!(
                                x >= 0.0 && y >= 0.0 && x + w <= width && y + h <= height,
                                "{canvas:?} {part:?} {piece:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_frame_hides_the_corners_of_the_picture() {
        for canvas in CANVASES {
            for theme in 0..themes().len() {
                let kit = kit(theme, canvas);
                let edge = kit.frame();
                // The picture's edge lies so far within the line's outside.
                let under = edge.line - (edge.line * 0.2).round();
                assert!(under > 0.0 && under <= edge.line);
                assert_eq!(edge.around, edge.glow + 1.0 + (edge.line - under));
                let own = kit.theme().cut;
                // How far a square corner is from the shape's, along x and y.
                let missing = edge.corner * if own { 0.5 } else { 1.0 - 0.5_f32.sqrt() };
                assert!(missing <= edge.line, "{theme} {edge:?}");
            }
        }
    }

    #[test]
    fn scenes_are_made_of_what_was_chosen() {
        let mut kit = kit(3, (1920, 1080));
        let new = kit.scenes(&[Part::Game, Part::Ending], true);
        assert!(new.show);
        assert_eq!(new.scenes[0].name, "Game with camera");
        assert_eq!(new.scenes[1].name, "The end");
        let game = &new.scenes[0].items;
        assert_eq!(game[0].source, NewSource::There("Game".into()));
        assert_eq!(game[0].spot, Spot::Inside(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(game[1].source, NewSource::There("Cam".into()));
        assert!(matches!(game[1].spot, Spot::Covers(..)));
        assert!(game[2].locked && !game[1].locked);

        (kit.camera, kit.game) = (None, None);
        let new = kit.scenes(&Part::ALL, false);
        assert_eq!(new.scenes.len(), 5);
        assert_eq!(new.scenes[1].name, "Game", "there is no camera");
        let there = (new.scenes.iter().flat_map(|s| &s.items))
            .any(|i| matches!(i.source, NewSource::There(_)));
        assert!(!there);
        for scene in &new.scenes {
            assert!(!scene.items.is_empty());
            for item in &scene.items {
                let NewSource::New { name, settings, .. } = &item.source else {
                    unreachable!();
                };
                // A source can't have a scene's name.
                assert!(new.scenes.iter().all(|s| s.name != *name));
                assert!(serde_json::from_str::<Value>(settings).unwrap().is_object());
            }
        }
    }

    #[test]
    fn colours_are_kept_as_obs_does() {
        assert_eq!(abgr([0x12, 0x34, 0x56], 0xFF), 0xFF56_3412);
        assert_eq!(lighter([0, 255, 101]), [127, 255, 178]);
    }
}
