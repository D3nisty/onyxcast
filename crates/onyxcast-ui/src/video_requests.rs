//! Videos viewers ask for (`docs/concept.md` §5.52): the panel with what
//! was asked for, and one after the other in the stream. The sites' own
//! players play them, on a page of ours (`onyxcast_services::VideoPage`).
//!
//! What viewers ask for, and who they are, never goes to the log.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use onyxcast_core::{BotWho, ClipPlace, Command, VideoRequestSettings, command_name};
use onyxcast_i18n::{decimal, tr};
use onyxcast_services::{
    AboutVideo, Activity, ActivityKind, Service, SharedVideo, TwitchRequest, VideoNews, VideoPage,
    VideoRefusal, VideoSite,
};
use slint::{ModelRc, Timer, TimerMode, VecModel};

use crate::scene_switch::strings;

use crate::{App, Shell, VideoRow, channel_points, chat_bot, current_shell, defer};

/// The most that wait at once, and of one viewer.
const MOST: usize = 50;
const EACH: usize = 3;
/// How long the site may take to say what a video is called.
const ANSWERS: Duration = Duration::from_secs(4);
/// How long a video may take to begin.
const BEGINS: Duration = Duration::from_secs(25);
/// Between two reminders in the chat of how a command is used.
const HINTS: Duration = Duration::from_secs(10);
/// Between two videos.
const GAP: Duration = Duration::from_secs(1);
/// Clips are a minute at most. Twitch's player doesn't tell when one ends.
const LONGEST_CLIP: u32 = 60;
/// How long it takes a clip to begin, after its page is there.
const CLIP_BEGINS: Duration = Duration::from_secs(2);

/// A channel point redemption: the reward's id and its own.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Paid {
    reward: String,
    redemption: String,
}

/// Who asked for a video, and how.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Asked {
    /// Empty for the streamer and those without a name.
    from: String,
    paid: Option<Paid>,
    /// It is a song: another command, and it may be longer.
    music: bool,
    /// With a command: the chat bot says what comes of it.
    chat: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Request {
    number: u32,
    video: SharedVideo,
    asked: Asked,
    about: AboutVideo,
    /// The site was asked what it is called.
    asking: bool,
    /// The streamer has to say yes first.
    waits: bool,
}

/// Why a request isn't taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Full {
    List,
    Viewer,
    There,
}

impl Full {
    fn text(self) -> &'static str {
        match self {
            Self::List => tr!("too many videos wait already"),
            Self::Viewer => tr!("this viewer has three videos waiting"),
            Self::There => tr!("that video waits already"),
        }
    }
}

/// What was asked for, in the order it plays.
#[derive(Debug, Default)]
struct List {
    all: Vec<Request>,
    count: u32,
}

impl List {
    /// Takes a request and gives its number.
    fn add(&mut self, video: SharedVideo, asked: Asked, waits: bool) -> Result<u32, Full> {
        let from = &asked.from;
        if self.all.len() >= MOST {
            return Err(Full::List);
        }
        let same = |r: &&Request| r.video.site == video.site && r.video.id == video.id;
        if self.all.iter().any(|r| same(&r)) {
            return Err(Full::There);
        }
        if !from.is_empty() && self.all.iter().filter(|r| r.asked.from == *from).count() >= EACH {
            return Err(Full::Viewer);
        }
        self.count = self.count.wrapping_add(1);
        self.all.push(Request {
            number: self.count,
            video,
            asked,
            about: AboutVideo::default(),
            asking: true,
            waits,
        });
        Ok(self.count)
    }

    fn get(&mut self, number: u32) -> Option<&mut Request> {
        self.all.iter_mut().find(|r| r.number == number)
    }

    fn take(&mut self, number: u32) -> Option<Request> {
        let at = self.all.iter().position(|r| r.number == number)?;
        Some(self.all.remove(at))
    }

    /// What plays next: the first that may.
    fn next(&mut self) -> Option<Request> {
        let at = (self.all.iter()).position(|r| !r.waits && !r.asking)?;
        Some(self.all.remove(at))
    }

    /// Those that wait for a yes first, then the others in their order.
    fn shown(&self) -> impl Iterator<Item = &Request> {
        let (waiting, ready): (Vec<_>, Vec<_>) = self.all.iter().partition(|r| r.waits);
        waiting.into_iter().chain(ready)
    }
}

/// The video in the stream.
struct Now {
    request: Request,
    /// The page's server; gone with it.
    _page: VideoPage,
    began: bool,
}

#[derive(Default)]
pub(crate) struct State {
    list: RefCell<List>,
    now: RefCell<Option<Now>>,
    /// Between two videos.
    pause: Cell<bool>,
    /// When the chat was last told how a command is used.
    hinted: Cell<Option<Instant>>,
    /// When the video ends, or has to have begun, or the next begins.
    timer: Timer,
    /// `App.videos`.
    rows: Rc<VecModel<VideoRow>>,
}

// --- Texts --------------------------------------------------------------------------

fn length(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn title(request: &Request) -> String {
    match request.about.title.as_str() {
        "" if request.asking => tr!("Looking it up…").into(),
        "" => match request.video.site {
            VideoSite::YouTube => tr!("YouTube video").into(),
            VideoSite::TwitchClip => tr!("Twitch clip").into(),
        },
        title => title.to_owned(),
    }
}

fn row(request: &Request) -> VideoRow {
    let music = request.asked.music.then(|| tr!("Music").to_owned());
    let from = Some(request.asked.from.clone()).filter(|from| !from.is_empty());
    let by = Some(&request.about.by).filter(|by| !by.is_empty()).cloned();
    let site = by.map_or_else(
        || request.video.site.name().to_owned(),
        |by| format!("{by} ({})", request.video.site.name()),
    );
    let detail: Vec<String> = [music, from, request.about.seconds.map(length), Some(site)]
        .into_iter()
        .flatten()
        .collect();
    VideoRow {
        number: request.number as i32,
        title: title(request).into(),
        detail: detail.join(" · ").into(),
        waits: request.waits,
    }
}

/// The line below the video in the stream.
fn line(request: &Request, names: bool) -> String {
    let who = if names {
        request.asked.from.as_str()
    } else {
        ""
    };
    match (who, request.about.title.as_str()) {
        ("", "") => String::new(),
        ("", title) => title.to_owned(),
        (who, "") => tr!("Picked by {0}", who),
        (who, title) => tr!("Picked by {0}: {1}", who, title),
    }
}

/// What is missing for viewers to ask, if anything.
fn problem(shell: &Shell) -> String {
    let all = shell.settings.borrow();
    let settings = &all.video_requests;
    if !settings.on {
        return String::new();
    }
    if settings.is_closed() {
        return tr!(
            "Nobody can ask yet: choose a command, a reward, bits or a tip in the options."
        )
        .into();
    }
    if settings.commands().next().is_some()
        && let Some(name) = chat_bot::clash(&all)
    {
        return tr!(
            "There are two commands called !{0}: one hides the other.",
            name
        );
    }
    if !settings.youtube && !settings.clips && !settings.music {
        return tr!("Neither YouTube nor Twitch clips are allowed.").into();
    }
    let reward = settings.reward.trim();
    match channel_points::asks_for_text(shell, reward) {
        _ if reward.is_empty() => String::new(),
        Some(None) => tr!("Your channel has no reward called “{0}”.", reward),
        Some(Some(false)) => tr!(
            "The reward “{0}” lets viewers type nothing, so they can't give a link. Change that in the Channel points window or on Twitch.",
            reward
        ),
        Some(Some(true)) | None => String::new(),
    }
}

// --- The panel ----------------------------------------------------------------------

fn show(shell: &Shell) {
    let state = &shell.video_requests;
    let rows: Vec<VideoRow> = state.list.borrow().shown().map(row).collect();
    state.rows.set_vec(rows);
    let now = state.now.borrow().as_ref().map(|now| row(&now.request));
    shell.each_app(|app| {
        app.set_video_plays(now.is_some());
        app.set_video_now(now.clone().unwrap_or_default());
    });
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show(shell);
    refresh_problem(shell);
}

/// The settings or the channel's rewards changed.
pub(crate) fn refresh_problem(shell: &Shell) {
    let problem = problem(shell);
    shell.each_app(|app| app.set_video_problem(problem.as_str().into()));
}

/// Tells the core how videos play.
pub(crate) fn start(shell: &Shell) {
    let look = shell.settings.borrow().video_requests.look.clone();
    shell.commands.send(Command::SetVideoLook(look));
}

fn fill(app: &App, settings: &VideoRequestSettings) {
    app.set_video_on(settings.on);
    app.set_video_approve(settings.approve);
    app.set_video_chat(settings.chat);
    app.set_video_music(settings.music);
    let who = BotWho::ALL.iter().position(|who| *who == settings.who);
    app.set_video_who(who.unwrap_or(0) as i32);
    app.set_video_who_names(strings(BotWho::ALL.map(BotWho::label)));
    app.set_video_youtube(settings.youtube);
    app.set_video_clips(settings.clips);
    app.set_video_names(settings.names);
    app.set_video_heard(settings.look.heard);
    app.set_video_volume(settings.look.volume.clamp(0.0, 1.0));
    let place = (ClipPlace::ALL.iter()).position(|p| *p == settings.look.place);
    app.set_video_place(place.unwrap_or(0) as i32);
    let longest = (VideoRequestSettings::LENGTHS.iter()).position(|l| *l == settings.longest());
    app.set_video_longest(longest.map_or(-1, |i| i as i32));
    let song = (VideoRequestSettings::LENGTHS.iter()).position(|l| *l == settings.longest_song());
    app.set_video_song(song.map_or(-1, |i| i as i32));
}

/// What the user types: only when a window opens, not while they type.
fn fill_texts(app: &App, settings: &VideoRequestSettings) {
    app.set_video_reward(settings.reward.as_str().into());
    app.set_video_command(format!("!{}", settings.command).into());
    app.set_video_music_command(format!("!{}", settings.music_command).into());
    let bits = Some(settings.bits).filter(|b| *b > 0);
    app.set_video_bits(bits.map(|b| b.to_string()).unwrap_or_default().into());
    let tips = Some(settings.tips).filter(|t| *t > 0.0);
    app.set_video_tips(
        tips.map(|t| decimal(t, if t.fract() == 0.0 { 0 } else { 2 }))
            .unwrap_or_default()
            .into(),
    );
}

/// What somebody typed as an amount; 0 for anything else.
fn amount(text: &str) -> f64 {
    let number: Option<f64> = text.trim().replace(',', ".").parse().ok();
    number.filter(|n| n.is_finite() && *n > 0.0).unwrap_or(0.0)
}

/// `done`: it is also saved, not only heard (a slider being dragged).
fn change(shell: &Shell, done: bool, change: impl FnOnce(&mut VideoRequestSettings)) {
    let (settings, look_changed) = {
        let mut all = shell.settings.borrow_mut();
        let before = all.video_requests.look.clone();
        change(&mut all.video_requests);
        let now = all.video_requests.clone();
        let changed = now.look != before;
        (now, changed)
    };
    if look_changed {
        shell
            .commands
            .send(Command::SetVideoLook(settings.look.clone()));
    }
    if done {
        shell.each_app(|app| fill(app, &settings));
        shell.save_settings();
        refresh_problem(shell);
    }
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    {
        let settings = shell.settings.borrow();
        fill(app, &settings.video_requests);
        fill_texts(app, &settings.video_requests);
    }
    app.set_videos(ModelRc::from(shell.video_requests.rows.clone()));
    app.set_video_problem(problem(shell).into());
    {
        let now = shell.video_requests.now.borrow();
        app.set_video_plays(now.is_some());
        app.set_video_now((now.as_ref()).map_or_else(VideoRow::default, |n| row(&n.request)));
    }
    app.on_video_ok(|number| defer(move |shell| agree(shell, number as u32)));
    app.on_video_play(|number| defer(move |shell| play_at_once(shell, number as u32)));
    app.on_video_drop(|number| defer(move |shell| refuse(shell, number as u32)));
    app.on_video_skip(|| defer(skip));
    app.on_video_watch(|number| defer(move |shell| watch(shell, number as u32)));
    app.on_video_add(|text| {
        current_shell().is_some_and(|shell| match SharedVideo::find(&text) {
            Some(video) => {
                defer(move |shell| offer(shell, video, Asked::default(), true));
                true
            }
            None => {
                shell.notice(tr!(
                    "That is no address of a YouTube video or a Twitch clip"
                ));
                false
            }
        })
    });
    app.on_set_video_flag(|key, on| {
        defer(move |shell| {
            change(shell, true, |s| match key.as_str() {
                "on" => s.on = on,
                "approve" => s.approve = on,
                "chat" => s.chat = on,
                "music" => s.music = on,
                "youtube" => s.youtube = on,
                "clips" => s.clips = on,
                "names" => s.names = on,
                "heard" => s.look.heard = on,
                _ => {}
            });
        });
    });
    app.on_set_video_text(|key, text| {
        defer(move |shell| {
            change(shell, true, |s| match key.as_str() {
                "reward" => s.reward = text.trim().to_owned(),
                "command" => s.command = command_name(&text).unwrap_or_default(),
                "music-command" => s.music_command = command_name(&text).unwrap_or_default(),
                "bits" => s.bits = text.trim().parse().unwrap_or(0),
                "tips" => s.tips = amount(&text),
                _ => {}
            });
        });
    });
    app.on_set_video_place(|i| {
        defer(move |shell| {
            let place = (usize::try_from(i).ok()).and_then(|i| ClipPlace::ALL.get(i).copied());
            change(shell, true, |s| s.look.place = place.unwrap_or_default());
        });
    });
    app.on_set_video_who(|i| {
        defer(move |shell| {
            let who = (usize::try_from(i).ok()).and_then(|i| BotWho::ALL.get(i).copied());
            change(shell, true, |s| s.who = who.unwrap_or_default());
        });
    });
    app.on_set_video_longest(|i, song| {
        defer(move |shell| {
            let longest = (usize::try_from(i).ok())
                .and_then(|i| VideoRequestSettings::LENGTHS.get(i).copied());
            if let Some(longest) = longest {
                change(shell, true, |s| {
                    *(if song {
                        &mut s.music_secs
                    } else {
                        &mut s.longest_secs
                    }) = longest;
                });
            }
        });
    });
    app.on_set_video_volume(|volume, done| {
        defer(move |shell| change(shell, done, |s| s.look.volume = volume));
    });
}

// --- What viewers ask for -------------------------------------------------------------

/// Something happened on the channel: maybe somebody asks for a video.
/// What viewers on YouTube and Kick do stays out of the picture (§5.7).
pub(crate) fn activity(shell: &Shell, activity: &Activity) {
    let settings = shell.settings.borrow().video_requests.clone();
    if !settings.on || matches!(activity.service, Service::YouTube | Service::Kick) {
        return;
    }
    let paid = match &activity.kind {
        ActivityKind::Redemption {
            id,
            reward_id,
            reward,
            ..
        } if settings.is_reward(reward) => Some(Paid {
            reward: reward_id.clone(),
            redemption: id.clone(),
        }),
        ActivityKind::Cheer { bits } if settings.takes_bits(*bits) => None,
        ActivityKind::Tip { value, .. } if settings.takes_tip(*value) => None,
        _ => return,
    };
    let video = SharedVideo::find(&activity.message).filter(|video| match video.site {
        VideoSite::YouTube => settings.youtube,
        VideoSite::TwitchClip => settings.clips,
    });
    match video {
        Some(video) => {
            let asked = Asked {
                from: activity.user.clone().unwrap_or_default(),
                paid,
                ..Asked::default()
            };
            offer(shell, video, asked, !settings.approve);
        }
        // A cheer without a link is only a cheer.
        None => {
            if let Some(paid) = paid {
                let why = tr!("there was no link to a video that is allowed");
                give_back(shell, &paid, why);
            }
        }
    }
}

/// Somebody used a command in the Twitch chat: maybe the one for videos or
/// for music.
pub(crate) fn asked(shell: &Shell, from: &str, who: BotWho, name: &str, rest: &str) {
    let settings = shell.settings.borrow().video_requests.clone();
    let Some((music, _)) = settings.commands().find(|(_, n)| *n == name) else {
        return;
    };
    if who < settings.who {
        return;
    }
    let (youtube, clips) = if music {
        (true, false)
    } else {
        (settings.youtube, settings.clips)
    };
    let video = SharedVideo::find(rest).filter(|video| match video.site {
        VideoSite::YouTube => youtube,
        VideoSite::TwitchClip => clips,
    });
    if let Some(video) = video {
        let asked = Asked {
            from: from.to_owned(),
            paid: None,
            music,
            chat: true,
        };
        return offer(shell, video, asked, !settings.approve);
    }
    let now = Instant::now();
    let hinted = &shell.video_requests.hinted;
    if (hinted.get()).is_some_and(|at| now.saturating_duration_since(at) < HINTS) {
        return;
    }
    let text = match (youtube, clips) {
        (true, true) => tr!(
            "@{0}: write the address of a YouTube video or a Twitch clip after !{1}.",
            from,
            name
        ),
        (true, false) => tr!(
            "@{0}: write the address of a YouTube video after !{1}.",
            from,
            name
        ),
        (false, true) => tr!(
            "@{0}: write the address of a Twitch clip after !{1}.",
            from,
            name
        ),
        (false, false) => return,
    };
    if chat_bot::answer(shell, text) {
        hinted.set(Some(now));
    }
}

/// The points of a request that isn't played go back, if Twitch lets us.
fn give_back(shell: &Shell, paid: &Paid, why: &str) {
    let back = channel_points::finish(shell, &paid.reward, &paid.redemption, false);
    if !why.is_empty() {
        let title = shell.settings.borrow().video_requests.reward.clone();
        shell.notice(&channel_points::refusal(&title, why, back));
    }
}

/// Puts a video on the list and asks its site what it is called.
fn offer(shell: &Shell, video: SharedVideo, asked: Asked, agreed: bool) {
    let state = &shell.video_requests;
    let playing = (state.now.borrow().as_ref()).is_some_and(|now| {
        now.request.video.site == video.site && now.request.video.id == video.id
    });
    let added = if playing {
        Err(Full::There)
    } else {
        (state.list.borrow_mut()).add(video.clone(), asked.clone(), !agreed)
    };
    let number = match added {
        Ok(number) => number,
        Err(why) => {
            match asked.paid {
                Some(paid) => give_back(shell, &paid, why.text()),
                None if asked.chat => {
                    chat_bot::answer(shell, refused(&asked.from, why.text()));
                }
                None if asked.from.is_empty() => {
                    shell.notice(&tr!("The video was not added: {0}", why.text()));
                }
                None => {}
            }
            return;
        }
    };
    show(shell);
    match video.site {
        VideoSite::YouTube => {
            let spawned = std::thread::Builder::new()
                .name("video title".into())
                .spawn(move || {
                    let about = video.about();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(shell) = current_shell() {
                            answered(&shell, number, about);
                        }
                    });
                });
            if let Err(err) = spawned {
                log::warn!("cannot ask for a video's title: {err}");
            }
        }
        VideoSite::TwitchClip => {
            (shell.services).with_twitch(|twitch| twitch.act(TwitchRequest::AboutClip(video.id)));
        }
    }
    // Without an answer it plays without a title.
    Timer::single_shot(ANSWERS, move || {
        if let Some(shell) = current_shell() {
            answered(&shell, number, Ok(None));
        }
    });
}

/// Twitch said what a clip is called (`None`: there is no such clip).
pub(crate) fn clip_found(shell: &Shell, id: &str, about: Option<AboutVideo>) {
    let number = (shell.video_requests.list.borrow().all.iter())
        .find(|r| r.asking && r.video.site == VideoSite::TwitchClip && r.video.id == id)
        .map(|r| r.number);
    if let Some(number) = number {
        answered(shell, number, about.map(Some).ok_or(VideoRefusal::Gone));
    }
}

fn answered(shell: &Shell, number: u32, about: Result<Option<AboutVideo>, VideoRefusal>) {
    let state = &shell.video_requests;
    {
        let mut list = state.list.borrow_mut();
        let Some(request) = list.get(number).filter(|r| r.asking) else {
            return;
        };
        match &about {
            Ok(about) => {
                request.asking = false;
                request.about = about.clone().unwrap_or_default();
            }
            Err(_) => request.asking = false,
        }
    }
    if let Err(why) = about {
        let request = state.list.borrow_mut().take(number);
        if let Some(request) = request {
            failed(shell, &request, why);
        }
    } else {
        say_added(shell, number);
    }
    show(shell);
    play_next(shell);
}

/// Tells who asked with a command that the video is on the list. Not before
/// its site knows it, or the chat would read two answers.
fn say_added(shell: &Shell, number: u32) {
    let text = {
        let list = shell.video_requests.list.borrow();
        let Some(at) = list.all.iter().position(|r| r.number == number) else {
            return;
        };
        let request = &list.all[at];
        let from = &request.asked.from;
        if !request.asked.chat {
            return;
        } else if request.waits {
            tr!("@{0}: added. It plays once it was allowed.", from)
        } else {
            tr!("@{0}: added, number {1} on the list.", from, at + 1)
        }
    };
    chat_bot::answer(shell, text);
}

/// What the chat bot says to somebody whose video isn't played.
fn refused(from: &str, why: &str) -> String {
    tr!("@{0}: that doesn't work: {1}", from, why)
}

/// A video can't be played: the points go back.
fn failed(shell: &Shell, request: &Request, why: VideoRefusal) {
    log::info!("a video viewers asked for can't be played ({why:?})");
    let asked = &request.asked;
    match &asked.paid {
        Some(paid) => give_back(shell, paid, why.text()),
        None if asked.chat && chat_bot::answer(shell, refused(&asked.from, why.text())) => {}
        None => shell.notice(&tr!(
            "“{0}” can't be played: {1}",
            title(request),
            why.text()
        )),
    }
}

// --- The buttons ----------------------------------------------------------------------

fn agree(shell: &Shell, number: u32) {
    if let Some(request) = shell.video_requests.list.borrow_mut().get(number) {
        request.waits = false;
    }
    show(shell);
    play_next(shell);
}

/// Plays it now; what plays ends.
fn play_at_once(shell: &Shell, number: u32) {
    {
        let mut list = shell.video_requests.list.borrow_mut();
        let Some(mut request) = list.take(number) else {
            return;
        };
        request.waits = false;
        request.asking = false;
        list.all.insert(0, request);
    }
    if shell.video_requests.now.borrow().is_some() {
        skip(shell);
    } else {
        show(shell);
        play_next(shell);
    }
}

fn refuse(shell: &Shell, number: u32) {
    let request = shell.video_requests.list.borrow_mut().take(number);
    if let Some(paid) = request.and_then(|r| r.asked.paid) {
        give_back(shell, &paid, "");
    }
    show(shell);
}

/// Opens a video on its site, to look at it before saying yes.
fn watch(shell: &Shell, number: u32) {
    let page = (shell.video_requests.list.borrow_mut().get(number)).map(|r| r.video.page());
    if let Some(page) = page
        && !crate::services::open_browser(&page)
    {
        shell.notice(tr!("Could not open the browser"));
    }
}

/// The button and the hotkey.
pub(crate) fn skip(shell: &Shell) {
    if shell.video_requests.now.borrow().is_some() {
        end(shell);
    }
}

// --- Playing ---------------------------------------------------------------------------

/// Calls `then` after `wait`, unless something else comes first.
fn after(shell: &Shell, wait: Duration, then: fn(&Shell)) {
    let state = &shell.video_requests;
    (state.timer).start(TimerMode::SingleShot, wait, move || {
        if let Some(shell) = current_shell() {
            then(&shell);
        }
    });
}

fn play_next(shell: &Shell) {
    let state = &shell.video_requests;
    if state.pause.get() || state.now.borrow().is_some() {
        return;
    }
    let Some(request) = state.list.borrow_mut().next() else {
        return;
    };
    let number = request.number;
    let line = line(&request, shell.settings.borrow().video_requests.names);
    let news = Arc::new(move |news| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(shell) = current_shell() {
                heard(&shell, number, news);
            }
        });
    });
    match VideoPage::open(&request.video, &line, news) {
        Ok(page) => {
            shell
                .commands
                .send(Command::ShowVideoPage(Some(page.address().to_owned())));
            *state.now.borrow_mut() = Some(Now {
                request,
                _page: page,
                began: false,
            });
            after(shell, BEGINS, |shell| broken(shell, VideoRefusal::Failed));
        }
        Err(err) => {
            log::warn!("no page for a video: {err}");
            failed(shell, &request, VideoRefusal::Failed);
        }
    }
    show(shell);
}

/// The page told something about video `number`.
fn heard(shell: &Shell, number: u32, news: VideoNews) {
    let (longest, longest_song) = {
        let settings = &shell.settings.borrow().video_requests;
        (settings.longest(), settings.longest_song())
    };
    let state = &shell.video_requests;
    let wait = {
        let mut now = state.now.borrow_mut();
        let Some(now) = (now.as_mut()).filter(|now| now.request.number == number) else {
            return;
        };
        match news {
            VideoNews::Plays(_) if now.began => return,
            VideoNews::Plays(seconds) => {
                now.began = true;
                let about = &mut now.request.about;
                about.seconds = about.seconds.or(seconds);
                let longest = if now.request.asked.music {
                    longest_song
                } else {
                    longest
                };
                Some(plays_for(&now.request, longest))
            }
            VideoNews::Ended | VideoNews::Failed(_) => None,
        }
    };
    match (wait, news) {
        (Some(wait), _) => {
            show(shell);
            after(shell, wait, end);
        }
        (None, VideoNews::Failed(why)) => broken(shell, why),
        (None, _) => end(shell),
    }
}

/// How long a video plays from now on: to its end, but not too long. If
/// YouTube's player tells of the end, that comes first.
fn plays_for(request: &Request, longest: u32) -> Duration {
    let (length, more) = match request.video.site {
        VideoSite::YouTube => (request.about.seconds, Duration::from_secs(5)),
        VideoSite::TwitchClip => (request.about.seconds.or(Some(LONGEST_CLIP)), CLIP_BEGINS),
    };
    let rest = length.map_or(u32::MAX, |l| l.saturating_sub(request.video.start));
    if rest < longest {
        Duration::from_secs(u64::from(rest)) + more
    } else {
        Duration::from_secs(u64::from(longest))
    }
}

/// The video is over, by itself or because somebody said so.
fn end(shell: &Shell) {
    if let Some(now) = take_away(shell)
        && let Some(paid) = &now.request.asked.paid
    {
        channel_points::finish(shell, &paid.reward, &paid.redemption, true);
    }
}

/// The video in the stream doesn't play.
fn broken(shell: &Shell, why: VideoRefusal) {
    if let Some(now) = take_away(shell) {
        failed(shell, &now.request, why);
    }
}

/// Clears the picture; the next video comes after a pause.
fn take_away(shell: &Shell) -> Option<Now> {
    let state = &shell.video_requests;
    let now = state.now.borrow_mut().take()?;
    shell.commands.send(Command::ShowVideoPage(None));
    state.pause.set(true);
    after(shell, GAP, |shell| {
        shell.video_requests.pause.set(false);
        play_next(shell);
    });
    show(shell);
    Some(now)
}

/// Onyxcast closes: the page's server ends.
pub(crate) fn shut_down(shell: &Shell) {
    let state = &shell.video_requests;
    state.timer.stop();
    state.now.take();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(id: &str) -> SharedVideo {
        SharedVideo::find(&format!("clips.twitch.tv/{id}")).unwrap()
    }

    fn by(from: &str) -> Asked {
        Asked {
            from: from.into(),
            ..Asked::default()
        }
    }

    fn numbers(list: &List) -> Vec<u32> {
        list.shown().map(|r| r.number).collect()
    }

    #[test]
    fn who_comes_next() {
        let mut list = List::default();
        let one = list.add(video("Clip-1"), by("Ada"), true).unwrap();
        let two = list.add(video("Clip-2"), by("Bob"), false).unwrap();
        let three = list.add(video("Clip-3"), by("Bob"), false).unwrap();
        assert_eq!(numbers(&list), [one, two, three]);
        // Nothing before its site answered, or without a yes.
        assert_eq!(list.next(), None);
        for number in [one, three] {
            list.get(number).unwrap().asking = false;
        }
        assert_eq!(list.next().unwrap().number, three);
        assert_eq!(list.next(), None);
        list.get(one).unwrap().waits = false;
        assert_eq!(list.next().unwrap().number, one);
        assert_eq!(numbers(&list), [two]);
        assert!(list.take(two).is_some() && list.take(two).is_none());
    }

    #[test]
    fn not_too_many() {
        let mut list = List::default();
        for i in 0..EACH {
            list.add(video(&format!("Clip-{i}")), by("Ada"), true)
                .unwrap();
        }
        let again = |list: &mut List, id: &str, from: &str| list.add(video(id), by(from), true);
        assert_eq!(again(&mut list, "Clip-1", "Bob"), Err(Full::There));
        assert_eq!(again(&mut list, "Clip-9", "Ada"), Err(Full::Viewer));
        // Those without a name don't count together.
        for i in EACH..MOST {
            again(&mut list, &format!("Clip-{}", i + 10), "").unwrap();
        }
        assert_eq!(again(&mut list, "Clip-9", "Bob"), Err(Full::List));
    }

    #[test]
    fn what_stands_there() {
        let mut list = List::default();
        let number = list.add(video("Clip-1"), by("Ada"), true).unwrap();
        let request = list.get(number).unwrap();
        assert_eq!(row(request).detail, "Ada · Twitch");
        request.asked.music = true;
        assert_eq!(row(request).detail, "Music · Ada · Twitch");
        request.asked.music = false;
        assert_eq!(line(request, true), "Picked by Ada");
        assert_eq!(line(request, false), "");
        request.asking = false;
        request.about = AboutVideo {
            title: "A {1} fox".into(),
            by: "Wild".into(),
            seconds: Some(65),
        };
        assert_eq!(row(request).title, "A {1} fox");
        assert_eq!(row(request).detail, "Ada · 1:05 · Wild (Twitch)");
        assert_eq!(line(request, true), "Picked by Ada: A {1} fox");
        assert_eq!(line(request, false), "A {1} fox");
    }

    #[test]
    fn amounts_people_type() {
        assert_eq!(amount(" 2,50 "), 2.5);
        assert_eq!(amount("3"), 3.0);
        for text in ["", "-1", "five", "NaN", "inf"] {
            assert_eq!(amount(text), 0.0, "{text}");
        }
    }

    #[test]
    fn how_long_it_plays() {
        let mut list = List::default();
        let mut request = {
            list.add(
                SharedVideo::find("youtu.be/dQw4w9WgXcQ?t=60").unwrap(),
                Asked::default(),
                false,
            )
            .unwrap();
            list.take(1).unwrap()
        };
        let secs = |request: &Request, longest| plays_for(request, longest).as_secs();
        assert_eq!(secs(&request, 180), 180, "its length isn't known");
        request.about.seconds = Some(212);
        assert_eq!(secs(&request, 180), 157, "its end tells itself");
        assert_eq!(secs(&request, 60), 60);
        request.video = video("Clip-1");
        request.about.seconds = None;
        assert_eq!(secs(&request, 180), 62);
        request.about.seconds = Some(20);
        assert_eq!(secs(&request, 180), 22);
    }
}
