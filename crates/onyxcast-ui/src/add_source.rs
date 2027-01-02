//! The Add Source dialog (`docs/concept.md` §5.2): every kind of source by
//! category, each with a showcase, a short explanation and how to set it
//! up. "Add" makes the source (it is selected); the dialog then shows its
//! settings and, for sources with a picture, a live view of it, which the
//! core renders into a native child window over the dialog's view area.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{Command, PreviewWindow, SourceKind};
use onyxcast_i18n::tr;
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};

use crate::docking::{Host, place_near_main};
use crate::{
    AddSourceWindow, MAC, SceneRow, Shell, SourceKindRow, current_shell, defer, init_window,
    native_handle,
};

/// How long "Add" waits for the new source before giving up.
const ADD_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct State {
    /// The native view, kept once made: the core may still render into it
    /// for a moment after a detach.
    view: RefCell<Option<PreviewWindow>>,
    attached: Cell<bool>,
    size: Cell<(i32, i32)>,
    /// "Add" was pressed; the next selection is the new source.
    pending: Cell<bool>,
    /// The source the dialog added (an item id).
    added: Cell<Option<u64>>,
    /// The kind of source "Add" made (or is making).
    kind: Cell<Option<SourceKind>>,
    /// The kinds matching the search.
    rows: Rc<VecModel<SourceKindRow>>,
    /// The scenes "Scene" offers.
    scenes: Rc<VecModel<SceneRow>>,
}

/// The headings of the dialog's list, in order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Category {
    Capture,
    Camera,
    Media,
    Audio,
    Stream,
    Scenes,
}

impl Category {
    fn name(self) -> &'static str {
        match self {
            Category::Capture => tr!("Screen and games"),
            Category::Camera => tr!("Camera and avatar"),
            Category::Media => tr!("Pictures, videos and text"),
            Category::Audio => tr!("Sound"),
            Category::Stream => tr!("Stream widgets and web"),
            Category::Scenes => tr!("Scenes and groups"),
        }
    }
}

/// What the dialog tells about a kind.
struct Guide {
    category: Category,
    description: &'static str,
    steps: [&'static str; 3],
    tip: &'static str,
}

fn guide(kind: SourceKind) -> Guide {
    use Category as C;
    use SourceKind as K;
    let (category, description, steps, tip) = match kind {
        K::Display => (
            C::Capture,
            tr!(
                "Shows everything on one monitor: every window, the desktop and the mouse. The easiest way to show what you do."
            ),
            [
                tr!("Add it, then choose the monitor under Display."),
                tr!("Turn off Capture Cursor if the mouse should not be seen."),
                tr!("Drag a corner in the preview to resize it."),
            ],
            tr!(
                "Showing a single app? Window Capture keeps your other windows, notifications and passwords private."
            ),
        ),
        K::Window => (
            C::Capture,
            tr!(
                "Shows one app window, even while other windows are on top of it. Good for browsers, editors, Discord or Steam."
            ),
            [
                tr!("Add it, then choose the window under Window."),
                if MAC {
                    tr!("Keep the app open; minimised windows show nothing.")
                } else {
                    tr!("Keep the app open. You can minimise it.")
                },
                if MAC {
                    tr!(
                        "If it stays black, allow Onyxcast to record the screen in System Settings."
                    )
                } else {
                    tr!("If it stays black, try another Capture Method.")
                },
            ],
            if MAC {
                tr!("Does it open more windows? Game Capture shows an app with all of them.")
            } else {
                tr!("For fullscreen games, Game Capture is faster and smoother.")
            },
        ),
        K::Game if MAC => (
            C::Capture,
            tr!(
                "Shows a game or another app with all its windows, and nothing else that is on the screen."
            ),
            [
                tr!("Start your game."),
                tr!("Add it, then choose the game under Application."),
                tr!("If it stays black, allow Onyxcast to record the screen in System Settings."),
            ],
            tr!("Application Audio Capture brings only its sound."),
        ),
        K::Game => (
            C::Capture,
            tr!(
                "Captures a game straight from its graphics, without the delay and stutter of a screen capture. Works with fullscreen games."
            ),
            [
                tr!("Add it and start your game."),
                tr!("Choose a Mode: any fullscreen application, or one specific window."),
                tr!("Switch to the game once, so the capture can hook in."),
            ],
            tr!(
                "Some anti-cheat systems block game capture; use Window or Display Capture for those games."
            ),
        ),
        K::Camera => (
            C::Camera,
            tr!("Your webcam, a capture card or a camera on USB, shown live on stream."),
            [
                tr!("Add it, then choose the device under Device."),
                tr!("Set the resolution if the picture looks blurry."),
                tr!("Place and size it in the preview, e.g. in a corner."),
            ],
            tr!("Right-click it and add a filter such as Chroma Key to remove a green screen."),
        ),
        K::Image => (
            C::Media,
            tr!(
                "A picture file: a logo, a frame around your camera, a background or a \u{201c}be right back\u{201d} screen. PNGs keep their transparency."
            ),
            [
                tr!("Add it, then click Browse and choose the file."),
                tr!("Drag it into place in the preview."),
                tr!("Animated GIFs play by themselves."),
            ],
            tr!("Right-click it and choose Filters to crop it or change its colours."),
        ),
        K::Media => (
            C::Media,
            tr!(
                "Plays a video or sound file: an intro, a clip, background music or a looping animation."
            ),
            [
                tr!("Add it, then choose the file under Local File."),
                tr!("Turn on Loop for backgrounds and animations."),
                tr!("Its sound shows up in the Mixer."),
            ],
            tr!("WebM videos with transparency work well as animated overlays."),
        ),
        K::Slideshow => (
            C::Media,
            tr!(
                "Pictures one after another: your photos, artwork or sponsors, with a transition of your choice."
            ),
            [
                tr!("Add it, then add pictures or a whole folder."),
                tr!("Set how long each one stays, and how they change."),
                tr!("Skip or pause with the buttons under your sources."),
            ],
            tr!(
                "Set the mode to manual, and a picture stays until you go on to the next one yourself."
            ),
        ),
        K::Playlist => (
            C::Media,
            tr!(
                "Plays videos and music one after another, as a loop or in random order. It needs no other program, not even VLC."
            ),
            [
                tr!("Add it, then add files or a whole folder."),
                tr!("Put them in order, or turn on the random order."),
                tr!("Skip, pause and stop with the buttons under your sources."),
            ],
            tr!(
                "Music for several scenes: put the playlist in a scene of its own and add that scene to the others. It plays on when you switch."
            ),
        ),
        K::Color => (
            C::Media,
            tr!(
                "A plain area of one colour: a background, a bar behind text or a dark layer over a game."
            ),
            [
                tr!("Add it, then pick the colour."),
                tr!("Set Width and Height, or drag its corners."),
                tr!("Move it down in Sources to put it behind other things."),
            ],
            tr!(
                "A colour with some transparency darkens what is behind it, so text on top is easier to read."
            ),
        ),
        K::Text => (
            C::Media,
            tr!(
                "A line of text on stream: a title, your social media name or \u{201c}back in five minutes\u{201d}."
            ),
            [
                tr!("Add it, then type the text."),
                tr!("Choose a font, size and colour."),
                tr!("Turn on Outline so it stays readable on any background."),
            ],
            tr!("Text can also come from a file that another app updates."),
        ),
        K::Browser => (
            C::Stream,
            tr!(
                "A web page on stream with a transparent background: alerts, goals, widgets from Streamlabs or StreamElements, and more."
            ),
            [
                tr!("Copy the widget's link from its website."),
                tr!("Add it and paste the link under URL."),
                tr!("Set Width and Height to what the widget asks for."),
            ],
            tr!("Choose Interact to click inside the page, e.g. to log in."),
        ),
        K::AudioInput => (
            C::Audio,
            tr!("A microphone or another recording device, as a channel of its own in the Mixer."),
            [
                tr!("Add it, then choose the device."),
                tr!("Speak and watch its meter in the Mixer."),
                tr!("Add filters such as Noise Suppression with right-click."),
            ],
            tr!("Your default microphone is already in the Mixer; add this only for a second one."),
        ),
        K::AudioOutput => (
            C::Audio,
            tr!(
                "Everything a playback device plays: e.g. the headset you hear the game and calls on."
            ),
            [
                tr!("Add it, then choose the device."),
                tr!("Check its level in the Mixer."),
                tr!("Mute it with a hotkey when you need to."),
            ],
            tr!(
                "Your default desktop sound is already in the Mixer; add this only for another device."
            ),
        ),
        K::AppAudio => (
            C::Audio,
            tr!(
                "The sound of only one app or game, without the rest: e.g. the game on stream, but not Discord or Spotify."
            ),
            [
                tr!("Start the app first."),
                tr!("Add it, then choose the app's window."),
                tr!("Mute the desktop sound if you only want this app."),
            ],
            if MAC {
                tr!("macOS asks once whether Onyxcast may record the screen; that includes sound.")
            } else {
                tr!("Needs Windows 10 version 2004 or newer.")
            },
        ),
        K::Chat => (
            C::Stream,
            tr!(
                "Your Twitch chat on stream, with emotes and badges, drawn by Onyxcast itself, without a browser."
            ),
            [
                tr!("Log in to Twitch in the settings, under Accounts & Alerts."),
                tr!("Add it and place it beside your game."),
                tr!("Choose the text size, colours and how long messages stay."),
            ],
            tr!("It uses much less memory and CPU than a browser chat widget."),
        ),
        K::NowPlaying => (
            C::Stream,
            tr!(
                "The song playing right now, with its cover: from Spotify, YouTube Music, Apple Music and other players."
            ),
            [
                tr!("Start your music player."),
                tr!(
                    "Add it. To show only one player, for example Spotify and not YouTube, choose it under \"Show music from\"."
                ),
                tr!("It hides itself when nothing is playing, if you want."),
            ],
            if MAC {
                tr!(
                    "On a Mac it works with Spotify and Music; macOS asks once whether Onyxcast may ask them."
                )
            } else {
                tr!("It reads what Windows shows in its media controls, so no login is needed.")
            },
        ),
        K::Captions => (
            C::Stream,
            tr!(
                "What you say as text on stream, for viewers without sound or who don't hear well. Your PC writes it down itself; your voice is sent nowhere."
            ),
            [
                tr!(
                    "In the settings, under Captions, download the speech model and turn captions on."
                ),
                tr!("Add it and place it where it covers nothing important."),
                tr!("Choose the font, size, colours and how long a line stays."),
            ],
            tr!("Nothing shows until you speak; changing a setting shows a sample for a moment."),
        ),
        K::PngTuber => (
            C::Camera,
            tr!("A picture of a character that moves its mouth when you talk, without a camera."),
            [
                tr!("Add it and choose a picture for quiet and one for talking."),
                tr!("Talk and watch it react."),
                tr!("Set the Mic's input sensitivity in the Mixer to change when it talks."),
            ],
            tr!("Add pictures with blinking eyes to make it feel more alive."),
        ),
        K::Timer => (
            C::Stream,
            tr!(
                "A countdown to the start of your stream or the end of a break, or a stopwatch, drawn by Onyxcast itself."
            ),
            [
                tr!("Add it, then choose what it shows: a length, a time of day or a stopwatch."),
                tr!(
                    "Start it with its button, with a hotkey, or whenever its scene goes on stream."
                ),
                tr!("Write a text above it, and one for the end."),
            ],
            tr!("The hotkeys for start, pause and reset are in the settings, under Hotkeys."),
        ),
        K::Label => (
            C::Stream,
            tr!(
                "Your latest follower, subscriber, tip, bits or raid as text on stream, or a list of the latest events."
            ),
            [
                tr!("Log in to Twitch in the settings, under Accounts & Alerts."),
                tr!("Add it and choose what it shows."),
                tr!("Write a text of your own if you like, with {name} and {amount}."),
            ],
            tr!(
                "The names are kept on this PC only. Add one label for each thing you want to show."
            ),
        ),
        K::Credits => (
            C::Stream,
            tr!(
                "The end of your stream like in the cinema: everyone who followed, subscribed, tipped or raided rolls by."
            ),
            [
                tr!("Add it to a scene of its own, for example \u{201c}Goodbye\u{201d}."),
                tr!("Choose who is named, and write a title and a last sentence."),
                tr!("Switch to the scene at the end; the credits start from the beginning."),
            ],
            tr!("Try it with \u{201c}Play with sample names\u{201d}, so you see how it will look."),
        ),
        K::Counter => (
            C::Stream,
            tr!(
                "How many games you won and lost, with draws and the win rate if you like, drawn by Onyxcast itself."
            ),
            [
                tr!("Add it and choose how it looks: with words, short or below one another."),
                tr!("After a game, press +1 in its properties, or a hotkey."),
                tr!("Let it start at 0 with every stream, or count on for as long as you like."),
            ],
            tr!(
                "The hotkeys for win, loss and reset are in the settings, under Hotkeys. All counters show the same numbers."
            ),
        ),
        K::LolHistory => (
            C::Stream,
            tr!("Your last League of Legends games as a list on stream."),
            [
                tr!("Add it and allow it to read your games; before that nothing is read."),
                tr!("Finished games appear by themselves, with your own numbers only."),
                tr!("If it says “Unknown”, set the result with a button in the properties."),
            ],
            crate::lol_source::RIOT_NOTICE,
        ),
        K::Train => (
            C::Stream,
            tr!(
                "Every sub adds a wagon, and a bar shows how long the train waits for the next one. If nobody comes, it is gone."
            ),
            [
                tr!(
                    "Add it where it may show up now and then; without a train there is nothing to see."
                ),
                tr!("Choose what makes it longer: subs, followers or every kind of support."),
                tr!("Choose how long it waits, and from which length on it shows."),
            ],
            tr!("Try it with “Show an example”, so you see how it will look."),
        ),
        K::Wheel => (
            C::Stream,
            tr!(
                "A wheel with fields of your own: challenges, prizes, the next game. Chance alone decides where it stops."
            ),
            [
                tr!("Add it and write its fields, one per line."),
                tr!("Spin it with the button in its properties or a hotkey."),
                tr!(
                    "Or let viewers spin it: with a channel point reward, gifted subs, bits or tips."
                ),
            ],
            tr!(
                "Each spin waits its turn, and until the wheel is on stream, so nobody's spin is lost."
            ),
        ),
        K::Jar => (
            C::Stream,
            tr!(
                "A glass jar that fills up during the stream: hearts for followers, stars for subs, gems for bits, coins for tips."
            ),
            [
                tr!("Add it, best at the edge of the picture."),
                tr!("Choose what falls in, and how big it is."),
                tr!("If you like, choose a picture of your own that falls in instead."),
            ],
            tr!(
                "Once it is full, things roll over the rim. Every new stream starts with an empty jar."
            ),
        ),
        K::Scenery => (
            C::Media,
            tr!(
                "A moving background for pauses and the start, or a glowing frame around your camera, painted by the graphics card."
            ),
            [
                tr!("Add it and choose what it shows, with colours of your own."),
                tr!("Put a background at the bottom of the list, a frame above your camera."),
                tr!("A panel makes text readable in front of a game."),
            ],
            tr!(
                "Whole scenes in one look: the palette below the scene list opens the overlay designs."
            ),
        ),
        K::Visualizer => (
            C::Audio,
            tr!(
                "Bars, waves or a ring that move with the sound: for music breaks, the start, or around your logo. Painted by the graphics card."
            ),
            [
                tr!("Add it and choose what it shows, with colours of your own."),
                tr!("Choose what it moves with: everything viewers hear, or only your music."),
                tr!("Drag it into place in the preview."),
            ],
            tr!("It follows how loud the sound is, so quiet music fills it too."),
        ),
        K::VTubeStudio => (
            C::Camera,
            if MAC {
                tr!(
                    "Your VTube Studio avatar with a transparent background, through Syphon: sharp and without a green screen."
                )
            } else {
                tr!(
                    "Your VTube Studio avatar with a transparent background, through Spout2: sharp and without a green screen."
                )
            },
            [
                if MAC {
                    tr!("In VTube Studio, turn on Syphon output in the settings.")
                } else {
                    tr!("In VTube Studio, turn on Spout2 output in the settings.")
                },
                tr!("Add it; it finds VTube Studio by itself."),
                tr!("Place your avatar in the preview."),
            ],
            if MAC {
                tr!("Other apps that send Syphon work too; choose them under Source.")
            } else {
                tr!("Other apps that send Spout2 work too; choose them under Sender.")
            },
        ),
    };
    Guide {
        category,
        description,
        steps,
        tip,
    }
}

/// The place of "Guest" after the kinds: not one of them, as adding it
/// opens the dialog that makes the link (`crate::guests`).
const GUEST: usize = SourceKind::ALL.len();
/// "Scene": another scene shown in this one, chosen in the dialog.
const SCENE: usize = GUEST + 1;
/// "Group": an empty one, to move sources into.
const GROUP: usize = GUEST + 2;

/// Every kind, "Guest", "Scene" and "Group", by category, as the dialog
/// lists them.
pub(crate) fn rows() -> Vec<SourceKindRow> {
    let mut rows: Vec<(Category, SourceKindRow)> = (SourceKind::ALL.into_iter().enumerate())
        .map(|(index, kind)| (guide(kind).category, row(index, kind)))
        .chain([
            (Category::Camera, guest_row()),
            (Category::Scenes, scene_row()),
            (Category::Scenes, group_row()),
        ])
        .collect();
    rows.sort_by_key(|(category, row)| (*category, row.index));
    rows.into_iter().map(|(_, row)| row).collect()
}

fn guest_row() -> SourceKindRow {
    let steps: Vec<SharedString> = [
        tr!("Add it, and copy the link it makes."),
        tr!("Send the link to your guest, who opens it and allows the camera."),
        tr!("Place the guest in the preview; the sound is in the Mixer."),
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    let category: SharedString = Category::Camera.name().into();
    SourceKindRow {
        index: GUEST as i32,
        id: "guest".into(),
        label: tr!("Guest").into(),
        hint: tr!("somebody joins by a link").into(),
        category: category.clone(),
        heading: category,
        description: tr!(
            "Somebody elsewhere, with their camera and microphone. They open a link in the browser and need no account. The free service VDO.Ninja connects you."
        )
        .into(),
        steps: ModelRc::new(VecModel::from(steps)),
        tip: tr!("Up to four guests can be invited at once, side by side in a new scene.").into(),
    }
}

fn scene_row() -> SourceKindRow {
    let category: SharedString = Category::Scenes.name().into();
    SourceKindRow {
        index: SCENE as i32,
        id: "scene".into(),
        label: tr!("Scene").into(),
        hint: tr!("another scene in this one").into(),
        category: category.clone(),
        heading: category,
        description: tr!(
            "Another of your scenes, with everything in it, as one source. What you change there changes here too."
        )
        .into(),
        steps: steps([
            tr!("Choose the scene above and add it."),
            tr!("Place and size it in the preview like any other source."),
            tr!("Switch to that scene whenever you want to change what is in it."),
        ]),
        tip: tr!(
            "Good for what every scene shares, for example your camera with its frame: build it once and add it to the others."
        )
        .into(),
    }
}

fn group_row() -> SourceKindRow {
    let category: SharedString = Category::Scenes.name().into();
    SourceKindRow {
        index: GROUP as i32,
        id: "group".into(),
        label: tr!("Group").into(),
        hint: tr!("several sources as one").into(),
        category: category.clone(),
        heading: category,
        description: tr!(
            "Holds several sources together: move, resize, show, hide, lock or filter them all at once."
        )
        .into(),
        steps: steps([
            tr!("Add it; it is empty at first."),
            tr!("Right-click a source in Sources and choose \"Move into group\"."),
            tr!("Click the arrow beside the group to see what is in it."),
        ]),
        tip: tr!(
            "Quicker with sources you already have: hold Ctrl and click them in Sources, then press Group."
        )
        .into(),
    }
}

fn steps(steps: [&str; 3]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(steps.map(SharedString::from).to_vec()))
}

fn row(index: usize, kind: SourceKind) -> SourceKindRow {
    let guide = guide(kind);
    let steps: Vec<SharedString> = guide.steps.iter().map(|&s| s.into()).collect();
    SourceKindRow {
        index: index as i32,
        id: kind.id().into(),
        label: kind.label().into(),
        hint: kind.hint().into(),
        category: guide.category.name().into(),
        heading: guide.category.name().into(),
        description: guide.description.into(),
        steps: ModelRc::new(VecModel::from(steps)),
        tip: guide.tip.into(),
    }
}

/// Whether a row matches the search `query` (already lower case).
fn matches(row: &SourceKindRow, query: &str) -> bool {
    query.is_empty()
        || [
            &row.label,
            &row.hint,
            &row.category,
            &row.description,
            &row.id,
        ]
        .iter()
        .any(|text| text.to_lowercase().contains(query))
}

/// How many kinds "Recently used" lists.
const RECENT: usize = 4;

/// The kinds added last, newest first, under the "Recently used" heading:
/// `recent` are `SourceKind::id`s from the settings.
fn recent_rows(recent: &[String]) -> Vec<SourceKindRow> {
    (recent.iter())
        .filter_map(|id| {
            let kind = SourceKind::from_id(id)?;
            let index = SourceKind::ALL.iter().position(|&k| k == kind)?;
            Some(SourceKindRow {
                heading: tr!("Recently used").into(),
                ..row(index, kind)
            })
        })
        .take(RECENT)
        .collect()
}

/// `recent` with `kind` added in front, each kind once, at most [`RECENT`].
fn remember(recent: &[String], kind: SourceKind) -> Vec<String> {
    std::iter::once(kind.id().to_owned())
        .chain(recent.iter().filter(|id| *id != kind.id()).cloned())
        .take(RECENT)
        .collect()
}

fn search(shell: &Shell, query: &str) {
    let query = query.trim().to_lowercase();
    // Without a search the recently used kinds come first, also listed
    // under their own category.
    let recent = if query.is_empty() {
        recent_rows(&shell.settings.borrow().recent_sources)
    } else {
        Vec::new()
    };
    let rows: Vec<SourceKindRow> = (recent.into_iter())
        .chain(rows().into_iter().filter(|r| matches(r, &query)))
        .collect();
    // The details follow the list: the first match once the shown kind is
    // filtered out, and nothing to add when nothing matches (QA run 24d).
    if let Some(window) = &*shell.add_source_window.borrow() {
        let current = window.get_current().index;
        if !rows.iter().any(|r| r.index == current) {
            window.set_current(rows.first().cloned().unwrap_or(SourceKindRow {
                index: -1,
                ..SourceKindRow::default()
            }));
        }
    }
    shell.add_source.rows.set_vec(rows);
}

/// Opens the Add Source dialog (or brings it up), choosing again.
pub(crate) fn open(shell: &Shell) {
    if shell.add_source_window.borrow().is_none() {
        let window = match AddSourceWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the add source window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_kinds(ModelRc::from(shell.add_source.rows.clone()));
        window.set_scenes(ModelRc::from(shell.add_source.scenes.clone()));
        window.on_search(|text| {
            if let Some(shell) = current_shell() {
                search(&shell, &text);
            }
        });
        window.on_add(|index| defer(move |shell| add(shell, index)));
        window.on_done(|| defer(close));
        window.on_cancel(|| defer(cancel));
        window.on_geometry_changed(|| defer(place));
        // Closing it keeps what was added, as "Done" does.
        window.window().on_close_requested(|| {
            defer(close);
            CloseRequestResponse::HideWindow
        });
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (860.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (60.0 * scale) as i32)
        });
        *shell.add_source_window.borrow_mut() = Some(window);
    }
    let state = &shell.add_source;
    state.pending.set(false);
    state.added.set(None);
    search(shell, "");
    scenes_changed(shell);
    if let Some(window) = &*shell.add_source_window.borrow() {
        window.set_query(SharedString::new());
        window.set_stage(0);
        window.set_show_detail(false);
        // The first kind listed: the one added last, if any.
        if let Some(first) = shell.add_source.rows.row_data(0) {
            window.set_current(first);
        }
        window.set_showing(!crate::window_places::stays_behind());
        crate::docking::show(shell, window);
    }
}

/// The scenes or the current one changed: which ones "Scene" offers. The
/// chosen one stays if it can.
pub(crate) fn scenes_changed(shell: &Shell) {
    let window = shell.add_source_window.borrow();
    let Some(window) = &*window else {
        return;
    };
    let scenes: Vec<SceneRow> = shell.scenes.iter().filter(|s| s.nestable).collect();
    let chosen = window.get_scene();
    if !scenes.iter().any(|s| s.id == chosen) {
        window.set_scene(scenes.first().map_or(-1, |s| s.id));
    }
    shell.add_source.scenes.set_vec(scenes);
}

fn add(shell: &Shell, index: i32) {
    if index == GUEST as i32 {
        close(shell);
        // Once this window is gone, so the question belongs to the main one.
        return defer(crate::guests::invite);
    }
    if index == GROUP as i32 {
        // Nothing to set up yet.
        close(shell);
        return shell.commands.send(Command::GroupSources(Vec::new()));
    }
    let (kind, command) = if index == SCENE as i32 {
        let scene = (shell.add_source_window.borrow().as_ref())
            .and_then(|w| u64::try_from(w.get_scene()).ok());
        let Some(scene) = scene else {
            return;
        };
        (None, Command::AddSceneSource(scene))
    } else {
        let Some(&kind) = SourceKind::ALL.get(usize::try_from(index).unwrap_or(usize::MAX)) else {
            return;
        };
        (Some(kind), Command::AddSource(kind))
    };
    let state = &shell.add_source;
    if state.pending.get() || state.added.get().is_some() {
        return;
    }
    state.pending.set(true);
    state.kind.set(kind);
    if let Some(window) = &*shell.add_source_window.borrow() {
        window.set_stage(1);
    }
    shell.commands.send(command);
    // No new source (it failed, with a notice): back to choosing.
    Timer::single_shot(ADD_TIMEOUT, || {
        if let Some(shell) = current_shell()
            && shell.add_source.pending.replace(false)
            && let Some(window) = &*shell.add_source_window.borrow()
        {
            window.set_stage(0);
        }
    });
}

/// The core selected `item`: after "Add" that is the new source.
pub(crate) fn selection_changed(shell: &Shell, item: Option<u64>) {
    let state = &shell.add_source;
    let Some(item) = item.filter(|_| state.pending.get()) else {
        return;
    };
    state.pending.set(false);
    state.added.set(Some(item));
    if let Some(window) = &*shell.add_source_window.borrow() {
        window.set_stage(2);
        window.set_show_detail(true);
    }
    attach(shell, 0);
}

/// "Don't add" (or "Cancel" before adding): removes what was added.
fn cancel(shell: &Shell) {
    if let Some(item) = shell.add_source.added.take() {
        shell.commands.send(Command::RemoveSource(item));
    }
    close(shell);
}

fn close(shell: &Shell) {
    let state = &shell.add_source;
    state.pending.set(false);
    // A kept source (Done, or the window closed): its kind is listed under
    // "Recently used" next time. "Don't add" took `added` already.
    if let (Some(_), Some(kind)) = (state.added.take(), state.kind.take()) {
        let recent = remember(&shell.settings.borrow().recent_sources, kind);
        shell.settings.borrow_mut().recent_sources = recent;
        shell.save_settings();
    }
    state.kind.set(None);
    if let Some(view) = &*state.view.borrow() {
        view.set_visible(false);
    }
    if state.attached.replace(false) {
        shell.commands.send(Command::DetachSourceView);
    }
    if let Some(window) = &*shell.add_source_window.borrow() {
        window.set_stage(0);
        window.set_showing(false);
        let _ = window.hide();
    }
}

/// Makes the native view (once) and hands it to the core. The window may
/// get its native window a moment after it is shown, so this retries.
fn attach(shell: &Shell, attempt: u32) {
    let state = &shell.add_source;
    if state.attached.get() {
        place(shell);
        return;
    }
    let handle =
        (shell.add_source_window.borrow().as_ref()).and_then(|w| native_handle(w.window()));
    let Some(handle) = handle else {
        if attempt < 50 {
            Timer::single_shot(Duration::from_millis(20), move || {
                if let Some(shell) = current_shell() {
                    attach(&shell, attempt + 1);
                }
            });
        } else {
            log::error!("the add source window has no native handle");
        }
        return;
    };
    if state.view.borrow().is_none() {
        match PreviewWindow::new(handle, |_| {}) {
            Ok(view) => *state.view.borrow_mut() = Some(view),
            Err(err) => {
                log::warn!("cannot create the source view: {err}");
                return;
            }
        }
    }
    let Some(view) = state.view.borrow().as_ref().map(PreviewWindow::handle) else {
        return;
    };
    let (width, height) = area_size(shell);
    state.size.set((width, height));
    shell.commands.send(Command::AttachSourceView {
        window: view,
        width: width.max(1) as u32,
        height: height.max(1) as u32,
    });
    state.attached.set(true);
    place(shell);
}

fn area_size(shell: &Shell) -> (i32, i32) {
    (shell.add_source_window.borrow().as_ref())
        .map_or((1, 1), |w| (w.get_px_width(), w.get_px_height()))
}

/// Puts the native view over the dialog's view area, shown while it is.
fn place(shell: &Shell) {
    let state = &shell.add_source;
    let Some(window) = &*shell.add_source_window.borrow() else {
        return;
    };
    let Some(view) = &*state.view.borrow() else {
        return;
    };
    let (x, y, width, height) = (
        window.get_px_x(),
        window.get_px_y(),
        window.get_px_width(),
        window.get_px_height(),
    );
    let shown = state.attached.get() && window.get_view_shown() && width > 0 && height > 0;
    view.set_rect(x, y, width, height);
    view.set_visible(shown);
    if state.attached.get() && shown && state.size.replace((width, height)) != (width, height) {
        shell.commands.send(Command::ResizeSourceView {
            width: width.max(1) as u32,
            height: height.max(1) as u32,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_is_listed_once_by_category() {
        let rows = rows();
        // And "Guest", "Scene" and "Group".
        assert_eq!(rows.len(), SourceKind::ALL.len() + 3);
        let mut seen: Vec<i32> = rows.iter().map(|r| r.index).collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..=GROUP as i32).collect::<Vec<_>>());
        // Each category's kinds come together.
        let mut headings: Vec<SharedString> = rows.iter().map(|r| r.category.clone()).collect();
        headings.dedup();
        assert_eq!(headings.len(), 6);
    }

    #[test]
    fn recently_used_kinds_come_first_once_each() {
        let recent = remember(&[], SourceKind::Text);
        let recent = remember(&recent, SourceKind::Image);
        let recent = remember(&recent, SourceKind::Text);
        assert_eq!(recent, ["text", "image"]);
        let mut many = Vec::new();
        for kind in SourceKind::ALL {
            many = remember(&many, kind);
        }
        assert_eq!(many.len(), RECENT);
        assert_eq!(many[0], SourceKind::ALL[SourceKind::ALL.len() - 1].id());
        // Unknown ids (an older or newer version) are skipped.
        let rows = recent_rows(&["gone".into(), "chat".into()]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "chat");
        assert_ne!(rows[0].heading, rows[0].category);
    }

    #[test]
    fn search_looks_at_names_and_descriptions() {
        let rows = rows();
        let found = |q: &str| -> Vec<SharedString> {
            (rows.iter().filter(|r| matches(r, q)))
                .map(|r| r.id.clone())
                .collect()
        };
        assert_eq!(found("").len(), rows.len());
        assert!(found("webcam").contains(&"camera".into()));
        assert!(found("spotify").contains(&"now_playing".into()));
        assert!(found("vdo.ninja").contains(&"guest".into()));
        assert!(found("group").contains(&"group".into()));
        assert!(found("another scene").contains(&"scene".into()));
        assert!(found("zzz").is_empty());
    }
}
