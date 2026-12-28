//! The setup wizard (`docs/concept.md` §5.28): a few questions, a look at
//! the PC, an upload test and a summary. It keeps its answers to itself
//! until "Apply"; cancelling leaves everything as it was.
//!
//! It opens by itself once, on a fresh install, and never in front of a
//! fullscreen game: then it waits until the main window is brought forward.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, BANDWIDTH_TEST_KBPS, BandwidthTest, BandwidthTestState, Command,
    Facts, ObsCollection, PcInfo, Profile, Purpose, Recommendation, ServiceServer, StreamProtocol,
    StreamService, StreamSettings, TWITCH, foreground_window, is_foreground, is_twitch_ingest,
    load_stream_key, obs_audio_devices, obs_collections, recommend, store_stream_key,
};
use onyxcast_i18n::{decimal, tr, trn};
use slint::{
    CloseRequestResponse, ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel,
};

use crate::docking::{Host, place_near_main, show};
use crate::settings_window::{self, stream_services};
use crate::{Shell, WizardRow, WizardWindow, defer, ingests, init_window, native_handle};

/// The channels it asks for; the others stay as they are.
const MIC: AudioChannel = AudioChannel::Mic;
const DESKTOP: AudioChannel = AudioChannel::Desktop;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Page {
    #[default]
    Purpose,
    Service,
    Pc,
    Upload,
    Audio,
    Summary,
}

impl Page {
    /// Its name in ui/wizard.slint.
    fn key(self) -> &'static str {
        match self {
            Self::Purpose => "purpose",
            Self::Service => "service",
            Self::Pc => "pc",
            Self::Upload => "upload",
            Self::Audio => "audio",
            Self::Summary => "summary",
        }
    }

    /// The pages a purpose needs, in their order.
    fn all(purpose: Purpose) -> Vec<Self> {
        let mut pages = vec![Self::Purpose];
        if purpose.streams() {
            pages.push(Self::Service);
        }
        pages.push(Self::Pc);
        if purpose.streams() {
            pages.push(Self::Upload);
        }
        if purpose != Purpose::VirtualCamera {
            pages.push(Self::Audio);
        }
        pages.push(Self::Summary);
        pages
    }
}

/// The service picked on its page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Picked {
    #[default]
    Nothing,
    Custom,
    /// An index into [`stream_services`].
    Preset(usize),
}

impl Picked {
    fn service(self) -> Option<&'static StreamService> {
        match self {
            Self::Preset(i) => stream_services().get(i),
            _ => None,
        }
    }
}

/// What the user answered so far.
#[derive(Default)]
struct Answers {
    page: Page,
    purpose: Purpose,
    /// Pages left with "Skip".
    skipped: Vec<Page>,
    picked: Picked,
    /// The stream settings as they will be: the profile's with the server.
    stream: StreamSettings,
    /// The stream key typed in, until it is applied or dropped.
    key: String,
    upload: String,
    pc: Option<PcInfo>,
    imports: Vec<ObsCollection>,
    /// 0: none, else the import's place plus one.
    import: usize,
    /// The devices picked, if they were.
    mic: Option<String>,
    desktop: Option<String>,
}

/// The upload test, as far as this window knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Test {
    #[default]
    None,
    Running,
    /// Told to stop; over once the core says so. Until then no other test
    /// can start, so the core's last word on this one isn't taken for it.
    Stopping,
}

impl Answers {
    fn has_skipped(&self, page: Page) -> bool {
        self.skipped.contains(&page)
    }

    fn device(&self, channel: AudioChannel) -> Option<&String> {
        if channel == MIC {
            self.mic.as_ref()
        } else {
            self.desktop.as_ref()
        }
    }
}

/// The window and what it knows.
#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<WizardWindow>>,
    answers: RefCell<Answers>,
    /// Opened by itself on a fresh install: there are no scenes yet that
    /// the canvas would have to stay the same for.
    fresh: Cell<bool>,
    /// The rows of the lists on the service page.
    services: RefCell<Vec<Picked>>,
    servers: RefCell<Vec<ServiceServer>>,
    test: Cell<Test>,
    /// Waits for the right moment to open by itself.
    waiting: Timer,
}

// --- Opening ----------------------------------------------------------------------

/// Whether nobody has used Onyxcast here yet: neither settings nor a
/// profile nor a scene collection in its folder.
pub(crate) fn is_fresh(app_dir: &Path) -> bool {
    let empty = |name: &str| {
        std::fs::read_dir(app_dir.join(name)).map_or(true, |mut files| files.next().is_none())
    };
    !app_dir.join("settings.toml").exists() && empty("profiles") && empty("scenes")
}

/// Opens the wizard by itself if it still has to: once the engine runs,
/// and if the app started behind a fullscreen game (`background`), once the
/// user brings the main window forward.
pub(crate) fn start(shell: &Shell, background: bool) {
    if !shell.settings.borrow().wizard_pending {
        return;
    }
    // Remembered in case the app ends before it was seen.
    shell.save_settings();
    let tick = Duration::from_millis(300);
    shell
        .wizard
        .waiting
        .start(TimerMode::Repeated, tick, move || {
            let Some(shell) = crate::current_shell() else {
                return;
            };
            let seen = || native_handle(shell.main.window()).is_some_and(is_foreground);
            let game = foreground_window().is_some_and(|window| window.is_fullscreen_app());
            if !shell.engine_ready.get() || game || (background && !seen()) {
                return;
            }
            shell.wizard.waiting.stop();
            shell.settings.borrow_mut().wizard_pending = false;
            shell.save_settings();
            shell.wizard.fresh.set(true);
            open(&shell);
        });
}

/// Opens the wizard from its first page, or brings the open one forward.
pub(crate) fn open(shell: &Shell) {
    let state = &shell.wizard;
    if state.window.borrow().is_none() {
        let window = match WizardWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the setup wizard: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        crate::zoom::follow(&window);
        connect(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (560.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (60.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    let visible = (state.window.borrow().as_ref()).is_some_and(|w| w.window().is_visible());
    if !visible {
        begin(shell);
    }
    if let Some(window) = &*state.window.borrow() {
        show(shell, window);
        crate::zoom::rescale_others_soon();
        window.invoke_page_shown();
    }
}

/// A new run: the answers start from the settings as they are.
fn begin(shell: &Shell) {
    let stream = shell.profile.borrow().stream.clone();
    let picked = match &stream.service {
        Some(name) => (stream_services().iter())
            .position(|s| s.name == *name)
            .map_or(Picked::Custom, Picked::Preset),
        None if stream.server.is_empty() => Picked::Nothing,
        None => Picked::Custom,
    };
    let answers = Answers {
        picked,
        stream,
        imports: obs_collections(),
        ..Answers::default()
    };
    *shell.wizard.answers.borrow_mut() = answers;
    // Listed, not opened.
    shell.commands.send(Command::ListAudioDevices);
    shell.commands.send(Command::CheckPc);
    with_window(shell, |w| {
        w.set_key("".into());
        w.set_upload("".into());
        w.set_test_text("".into());
        w.set_test_progress(0.0);
        w.set_all_services(false);
    });
    say(shell, "", false);
    refresh(shell);
}

fn with_window(shell: &Shell, f: impl FnOnce(&WizardWindow)) {
    if let Some(window) = &*shell.wizard.window.borrow() {
        f(window);
    }
}

fn is_open(shell: &Shell) -> bool {
    (shell.wizard.window.borrow().as_ref()).is_some_and(|w| w.window().is_visible())
}

fn say(shell: &Shell, text: &str, error: bool) {
    with_window(shell, |w| {
        w.set_message(text.into());
        w.set_message_error(error);
    });
}

fn close(shell: &Shell) {
    stop_test(shell);
    with_window(shell, |w| {
        // The key doesn't stay in a hidden window.
        w.set_key("".into());
        let _ = w.hide();
    });
    *shell.wizard.answers.borrow_mut() = Answers::default();
    shell.wizard.fresh.set(false);
}

fn connect(window: &WizardWindow) {
    window.on_choose_purpose(|i| {
        defer(move |shell| {
            answers(shell, |a| {
                a.purpose = match i {
                    1 => Purpose::Record,
                    2 => Purpose::Both,
                    3 => Purpose::VirtualCamera,
                    _ => Purpose::Stream,
                };
            });
        });
    });
    window.on_choose_obs(|i| {
        defer(move |shell| answers(shell, |a| a.import = usize::try_from(i).unwrap_or(0)));
    });
    window.on_choose_service(|i| defer(move |shell| choose_service(shell, i)));
    window.on_all_services_toggled(|| {
        defer(|shell| {
            read_fields(shell);
            refresh(shell);
        });
    });
    window.on_choose_server(|i| defer(move |shell| choose_server(shell, i)));
    window.on_measure_servers(|| {
        defer(|shell| {
            ingests::measure(false);
            say(shell, tr!("Measuring the way to Twitch's servers…"), false);
            refresh(shell);
        });
    });
    window.on_start_test(|| defer(start_test));
    window.on_stop_test(|| defer(stop_test));
    window.on_choose_mic(|i| defer(move |shell| choose_device(shell, MIC, i)));
    window.on_choose_desktop(|i| defer(move |shell| choose_device(shell, DESKTOP, i)));
    window.on_next(|| defer(|shell| leave(shell, false)));
    window.on_skip(|| defer(|shell| leave(shell, true)));
    window.on_back(|| defer(back));
    window.on_cancel(|| defer(close));
    window.on_apply(|| defer(apply));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
}

/// Changes the answers and shows them.
fn answers(shell: &Shell, change: impl FnOnce(&mut Answers)) {
    change(&mut shell.wizard.answers.borrow_mut());
    refresh(shell);
}

// --- Going through the pages ------------------------------------------------------

/// Takes over what was typed on the page.
fn read_fields(shell: &Shell) {
    let mut a = shell.wizard.answers.borrow_mut();
    with_window(shell, |w| {
        a.key = w.get_key().trim().to_owned();
        a.upload = w.get_upload().trim().to_owned();
        if own_server(a.picked) {
            a.stream.server = w.get_server_url().trim().to_owned();
        }
    });
}

fn leave(shell: &Shell, skip: bool) {
    read_fields(shell);
    let page = shell.wizard.answers.borrow().page;
    if !skip && let Err(why) = check(shell, page) {
        return say(shell, &why, true);
    }
    if page == Page::Upload {
        stop_test(shell);
    }
    let next = {
        let mut a = shell.wizard.answers.borrow_mut();
        a.skipped.retain(|p| *p != page);
        if skip {
            a.skipped.push(page);
        }
        let pages = Page::all(a.purpose);
        let at = pages.iter().position(|p| *p == page).unwrap_or(0);
        pages.get(at + 1).copied()
    };
    if let Some(next) = next {
        go(shell, next);
    }
}

fn back(shell: &Shell) {
    read_fields(shell);
    stop_test(shell);
    let before = {
        let a = shell.wizard.answers.borrow();
        let pages = Page::all(a.purpose);
        let at = pages.iter().position(|p| *p == a.page).unwrap_or(0);
        pages[at.saturating_sub(1)]
    };
    go(shell, before);
}

fn go(shell: &Shell, page: Page) {
    shell.wizard.answers.borrow_mut().page = page;
    say(shell, "", false);
    refresh(shell);
    with_window(shell, |w| w.invoke_page_shown());
}

/// What is wrong with the answers on `page`, if anything.
fn check(shell: &Shell, page: Page) -> Result<(), String> {
    let a = shell.wizard.answers.borrow();
    match page {
        Page::Service => {
            let service = a.picked.service();
            if a.picked == Picked::Nothing {
                return Err(tr!("Choose a service, or skip this page").into());
            }
            if a.stream.server.is_empty() {
                return Err(match service.and_then(|s| s.server_problem("")) {
                    Some(why) => why,
                    None => tr!("Enter the server's address, or skip this page").into(),
                });
            }
            if let Some(why) = service.and_then(|s| s.server_problem(&a.stream.server)) {
                return Err(why);
            }
            StreamProtocol::from_url(&a.stream.server)?;
            if service.is_some() && key_plan(shell, &a) == KeyPlan::Missing {
                return Err(tr!("Enter your stream key, or skip this page").into());
            }
            Ok(())
        }
        Page::Upload => upload_kbps(&a.upload).map(|_| ()),
        _ => Ok(()),
    }
}

/// The upload typed in, in kbit/s; `None` for an empty field.
fn upload_kbps(text: &str) -> Result<Option<u32>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.replace(',', ".").parse::<f64>() {
        Ok(mbit) if (0.1..=100_000.0).contains(&mbit) => Ok(Some((mbit * 1000.0) as u32)),
        _ => Err(tr!(
            "“{0}” is not an upload rate; write a number like 20 or 7.5",
            text
        )),
    }
}

// --- The stream -------------------------------------------------------------------

/// Whether the picked service needs its server typed in.
fn own_server(picked: Picked) -> bool {
    match picked {
        Picked::Nothing => false,
        Picked::Custom => true,
        Picked::Preset(_) => picked.service().is_some_and(|s| s.own_server.is_some()),
    }
}

fn choose_service(shell: &Shell, row: i32) {
    read_fields(shell);
    let picked = usize::try_from(row)
        .ok()
        .and_then(|row| shell.wizard.services.borrow().get(row).copied());
    let Some(picked) = picked else {
        return;
    };
    let current = shell.profile.borrow().stream.clone();
    answers(shell, |a| {
        if a.picked == picked {
            return;
        }
        a.picked = picked;
        let service = picked.service();
        let name = service.map(|s| s.name.clone());
        if name == current.service {
            // Back to what the profile has.
            a.stream = current;
            return;
        }
        a.stream.service = name;
        a.stream.server_auto = false;
        a.stream.other_servers.clear();
        a.stream.server = match service {
            Some(service) => match service.own_server {
                Some(own) => own.suggestion.unwrap_or_default().to_owned(),
                None => {
                    let near = service.default_server(onyxcast_core::utc_offset_minutes());
                    service
                        .servers
                        .get(near)
                        .map_or_else(String::new, |s| s.url.clone())
                }
            },
            None => String::new(),
        };
        if service.is_some_and(|s| s.name == TWITCH) {
            use_automatic(&mut a.stream);
        }
    });
    with_window(shell, |w| w.set_key("".into()));
    say(shell, "", false);
}

/// "Automatic (nearest)", measured now if it isn't yet.
fn use_automatic(stream: &mut StreamSettings) {
    stream.server_auto = true;
    ingests::use_nearest(stream);
    if ingests::describe(&stream.server).is_none() {
        ingests::measure(false);
    }
}

fn choose_server(shell: &Shell, row: i32) {
    let rows = shell.wizard.servers.borrow().clone();
    answers(shell, |a| {
        let twitch = a.stream.service.as_deref() == Some(TWITCH);
        if twitch && row == 0 {
            return use_automatic(&mut a.stream);
        }
        let row = usize::try_from(row - i32::from(twitch)).ok();
        if let Some(server) = row.and_then(|row| rows.get(row)) {
            a.stream.server.clone_from(&server.url);
            a.stream.server_auto = false;
            if twitch {
                a.stream.other_servers = ingests::others_than(&server.url).unwrap_or_default();
            }
        }
    });
}

/// A measurement of Twitch's servers ended.
pub(crate) fn servers_measured(shell: &Shell, problem: Option<&str>) {
    if !is_open(shell) {
        return;
    }
    read_fields(shell);
    answers(shell, |a| {
        if ingests::is_automatic(&a.stream) {
            ingests::use_nearest(&mut a.stream);
        }
    });
    let on_page = shell.wizard.answers.borrow().page == Page::Service;
    match problem {
        Some(why) if on_page => say(shell, &tr!("Servers not measured: {0}", why), true),
        None if on_page => say(shell, "", false),
        _ => {}
    }
}

/// What happens to the stream key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyPlan {
    /// The stored one is for this service.
    Keep,
    Set,
    /// The stored one is for another server, which must not get it.
    Remove,
    /// There is none.
    Missing,
}

/// `same`: the stream still goes to the service and server of the profile.
fn plan_key(typed: &str, stored: bool, same: bool) -> KeyPlan {
    match (typed.is_empty(), stored) {
        (false, _) => KeyPlan::Set,
        (true, true) if same => KeyPlan::Keep,
        (true, true) => KeyPlan::Remove,
        (true, false) => KeyPlan::Missing,
    }
}

/// Whether two stream settings take the same key: the same service, or for
/// a server of the user's own the same address.
fn same_key(old: &StreamSettings, new: &StreamSettings) -> bool {
    old.service == new.service && (old.service.is_some() || old.server == new.server)
}

fn is_key_stored(shell: &Shell) -> bool {
    matches!(load_stream_key(&shell.profile_name.borrow()), Ok(Some(_)))
}

fn key_plan(shell: &Shell, a: &Answers) -> KeyPlan {
    let same = same_key(&shell.profile.borrow().stream, &a.stream);
    // A preset's old key isn't removed here: `check` asks for the new one.
    match plan_key(&a.key, is_key_stored(shell), same) {
        KeyPlan::Remove if a.picked.service().is_some() => KeyPlan::Missing,
        plan => plan,
    }
}

/// The stream as it will be: the profile's if the service page was skipped.
fn planned_stream(shell: &Shell, a: &Answers) -> StreamSettings {
    if a.has_skipped(Page::Service) || !a.purpose.streams() {
        shell.profile.borrow().stream.clone()
    } else {
        a.stream.clone()
    }
}

// --- The upload test ----------------------------------------------------------------

/// The test for the planned stream, or why there can't be one.
fn plan_test(shell: &Shell, a: &Answers) -> Result<BandwidthTest, String> {
    let stream = planned_stream(shell, a);
    let skipped = a.has_skipped(Page::Service);
    let key = if a.key.is_empty() || skipped {
        let same = same_key(&shell.profile.borrow().stream, &stream);
        (same
            .then(|| load_stream_key(&shell.profile_name.borrow()).ok().flatten())
            .flatten())
        .unwrap_or_default()
    } else {
        a.key.clone()
    };
    let servers: Vec<ServiceServer> = std::iter::once(&stream.server)
        .chain(
            stream
                .server_auto
                .then_some(&stream.other_servers)
                .into_iter()
                .flatten(),
        )
        .filter(|url| **url == stream.server || is_twitch_ingest(url))
        .map(|url| ServiceServer {
            name: server_name(&stream, url),
            url: url.clone(),
        })
        .collect();
    BandwidthTest::new(stream.service.as_deref(), &key, &servers).map_err(|e| e.to_string())
}

/// A server's name in its service's list, or "your server": the address of
/// one's own may hold a password.
fn server_name(stream: &StreamSettings, url: &str) -> String {
    let service = (stream.service.as_ref())
        .and_then(|name| stream_services().iter().find(|s| s.name == *name));
    let row = ingests::name(url)
        .or_else(|| service.and_then(|s| Some(s.servers[s.server_index(url)?].name.clone())));
    row.unwrap_or_else(|| tr!("your own server").into())
}

fn start_test(shell: &Shell) {
    if shell.wizard.test.get() != Test::None {
        return;
    }
    read_fields(shell);
    let test = plan_test(shell, &shell.wizard.answers.borrow());
    match test {
        Ok(test) => {
            shell.wizard.test.set(Test::Running);
            say(shell, "", false);
            with_window(shell, |w| {
                w.set_test_progress(0.0);
                w.set_test_text(tr!("Connecting…").into());
            });
            shell
                .commands
                .send(Command::StartBandwidthTest(Box::new(test)));
            refresh(shell);
        }
        Err(why) => say(shell, &why, true),
    }
}

fn stop_test(shell: &Shell) {
    if shell.wizard.test.get() == Test::Running {
        shell.wizard.test.set(Test::Stopping);
        shell.commands.send(Command::CancelBandwidthTest);
        with_window(shell, |w| w.set_test_text(tr!("Stopping…").into()));
    }
}

/// "4.2" for 4200 kbit/s, with the language's comma.
fn mbit(kbps: u32) -> String {
    let mbit = f64::from(kbps) / 1000.0;
    let whole = kbps % 1000 < 50;
    decimal(mbit, usize::from(!whole))
}

/// The core said how the test is getting on.
pub(crate) fn test_changed(shell: &Shell, state: BandwidthTestState) {
    use BandwidthTestState as S;
    let over = !matches!(state, S::Connecting { .. } | S::Running { .. });
    if shell.wizard.test.get() != Test::Running {
        // It was told to stop: how far it got no longer matters.
        if over {
            shell.wizard.test.set(Test::None);
            with_window(shell, |w| {
                w.set_testing(false);
                w.set_test_text("".into());
            });
        }
        return;
    }
    let (progress, text) = match state {
        S::Connecting { server } => (0.0, tr!("Connecting to {0}…", server)),
        S::Running {
            server,
            progress,
            kbps: 0,
        } => (progress, tr!("Sending to {0}…", server)),
        S::Running {
            server,
            progress,
            kbps,
        } => (
            progress,
            tr!("Sending to {0}: {1} Mbit/s", server, mbit(kbps)),
        ),
        S::Done { server, kbps } => {
            with_window(shell, |w| w.set_upload(mbit(kbps).into()));
            let text = if kbps >= BANDWIDTH_TEST_KBPS {
                tr!(
                    "At least {0} Mbit/s to {1}: more than enough.",
                    mbit(kbps),
                    server
                )
            } else {
                tr!("{0} Mbit/s to {1}.", mbit(kbps), server)
            };
            (1.0, text)
        }
        S::Failed(why) => {
            say(shell, &why, true);
            (0.0, String::new())
        }
        S::Cancelled => (0.0, tr!("The test was stopped.").into()),
    };
    if over {
        shell.wizard.test.set(Test::None);
    }
    with_window(shell, |w| {
        w.set_testing(!over);
        w.set_test_progress(progress);
        w.set_test_text(text.into());
    });
}

// --- PC and devices ---------------------------------------------------------------

/// The core looked at the PC.
pub(crate) fn pc_checked(shell: &Shell, pc: PcInfo) {
    if is_open(shell) {
        read_fields(shell);
        answers(shell, |a| a.pc = Some(pc));
    }
}

/// The core listed the devices.
pub(crate) fn devices_listed(shell: &Shell) {
    if is_open(shell) {
        read_fields(shell);
        refresh(shell);
    }
}

fn device_now(shell: &Shell, channel: AudioChannel) -> String {
    shell.settings.borrow().audio.device(channel).to_owned()
}

/// The device a channel will have: the one picked, or the import's, or the
/// one it has.
fn device_then(shell: &Shell, a: &Answers, channel: AudioChannel) -> String {
    let picked = (!a.has_skipped(Page::Audio) || a.page == Page::Audio)
        .then(|| a.device(channel).cloned())
        .flatten();
    let imported = || {
        let import = a.imports.get(a.import.checked_sub(1)?)?;
        (obs_audio_devices(&import.path).into_iter())
            .find(|d| d.channel == channel)
            .map(|d| d.device)
    };
    picked
        .or_else(imported)
        .unwrap_or_else(|| device_now(shell, channel))
}

fn choose_device(shell: &Shell, channel: AudioChannel, row: i32) {
    let shown = device_then(shell, &shell.wizard.answers.borrow(), channel);
    let (_, values, _) = settings_window::device_rows(channel, &shown);
    let device = usize::try_from(row)
        .ok()
        .and_then(|row| values.get(row).cloned());
    answers(shell, |a| {
        if channel == MIC {
            a.mic = device;
        } else {
            a.desktop = device;
        }
    });
}

fn device_name(channel: AudioChannel, device: &str) -> String {
    let (labels, _, index) = settings_window::device_rows(channel, device);
    labels.get(index).cloned().unwrap_or_default()
}

fn row(label: &str, value: String, note: &str) -> WizardRow {
    WizardRow {
        label: label.into(),
        value: value.into(),
        before: SharedString::default(),
        note: note.into(),
    }
}

fn pc_rows(pc: &PcInfo) -> Vec<WizardRow> {
    let unknown = || tr!("not known").to_owned();
    let or_unknown = |text: String| if text.is_empty() { unknown() } else { text };
    let encoder = match (pc.nvenc, pc.hevc, pc.av1) {
        (true, ..) if crate::MAC => {
            tr!(
                "Encodes video in the chip's own part for it, so apps and games keep their speed. Onyxcast uses H.264, which every platform takes."
            )
        }
        (false, ..) if crate::MAC => tr!("The processor encodes the video."),
        (true, true, true) => {
            tr!(
                "Encodes video with NVENC, so games keep their speed. It can also do HEVC and AV1; Onyxcast uses H.264, which every platform takes."
            )
        }
        (true, true, false) => {
            tr!(
                "Encodes video with NVENC, so games keep their speed. It can also do HEVC; Onyxcast uses H.264, which every platform takes."
            )
        }
        (true, ..) => tr!("Encodes video with NVENC, so games keep their speed."),
        (false, ..) => tr!("No NVENC here, so the processor encodes the video."),
    };
    let monitor = pc.monitor.map_or_else(unknown, |(w, h, hz)| match hz {
        Some(hz) => tr!("{0}×{1} at {2} Hz", w, h, hz),
        None => format!("{w}×{h}"),
    });
    let space = pc
        .free_disk
        .map_or_else(unknown, |free| tr!("{0} GB free", free / 1_000_000_000));
    vec![
        row(
            tr!("Graphics card"),
            or_unknown(pc.graphics.join(", ")),
            encoder,
        ),
        row(
            tr!("Processor"),
            or_unknown(pc.cpu.clone()),
            &trn!("{n} thread", "{n} threads", pc.cpu_threads),
        ),
        row(tr!("Main monitor"), monitor, ""),
        row(tr!("Recording drive"), space, ""),
    ]
}

// --- The summary --------------------------------------------------------------------

/// Everything "Apply" will do.
struct Plan {
    profile: Profile,
    advice: Recommendation,
    key: KeyPlan,
    /// Only the channels whose device changes.
    devices: Vec<(AudioChannel, String)>,
    import: Option<ObsCollection>,
}

fn plan(shell: &Shell, a: &Answers) -> Plan {
    let mut profile = shell.profile.borrow().clone();
    let streams = a.purpose.streams();
    let service_changes = streams && !a.has_skipped(Page::Service);
    profile.stream = planned_stream(shell, a);
    let service = (profile.stream.service.as_ref())
        .and_then(|name| stream_services().iter().find(|s| s.name == *name));
    let upload = if a.has_skipped(Page::Upload) {
        None
    } else {
        upload_kbps(&a.upload).ok().flatten()
    };
    let video = profile.video;
    let advice = recommend(&Facts {
        purpose: a.purpose,
        upload_kbps: upload,
        destinations: destinations(&profile),
        pc: a.pc.clone().unwrap_or_default(),
        recommended: service.map(|s| s.recommended).unwrap_or_default(),
        limits: service.map(|s| s.limits.clone()).unwrap_or_default(),
        canvas: (!shell.wizard.fresh.get()).then_some((video.base_width, video.base_height)),
    });
    advice.apply(&mut profile);
    let audio = a.purpose != Purpose::VirtualCamera && !a.has_skipped(Page::Audio);
    let import = (a.import.checked_sub(1)).and_then(|i| a.imports.get(i).cloned());
    let devices = [MIC, DESKTOP]
        .into_iter()
        .filter(|_| audio)
        .filter_map(|channel| Some((channel, a.device(channel)?.clone())))
        // An import may bring other devices, which the picked ones replace.
        .filter(|(channel, device)| import.is_some() || *device != device_now(shell, *channel))
        .collect();
    Plan {
        profile,
        advice,
        key: if service_changes {
            key_plan(shell, a)
        } else {
            KeyPlan::Keep
        },
        devices,
        import,
    }
}

/// How many destinations share the upload.
fn destinations(profile: &Profile) -> u32 {
    1 + profile.destinations.iter().filter(|d| d.enabled).count() as u32
}

/// The service, and for display its server.
fn describe_stream(stream: &StreamSettings) -> (String, String) {
    let service = match &stream.service {
        Some(name) => (stream_services().iter().find(|s| s.name == *name))
            .map_or(name.clone(), |s| s.label().to_owned()),
        None if stream.server.is_empty() => tr!("none").into(),
        None => tr!("Custom").into(),
    };
    let server = if stream.server.is_empty() {
        tr!("none").into()
    } else if ingests::is_automatic(stream) {
        tr!("Automatic (nearest)").into()
    } else {
        server_name(stream, &stream.server)
    };
    (service, server)
}

/// The summary's two lists: what changes and what stays.
fn summary(shell: &Shell, a: &Answers, plan: &Plan) -> (Vec<WizardRow>, Vec<WizardRow>) {
    let now = shell.profile.borrow();
    let nvenc = plan.advice.nvenc;
    let (mut changes, mut same) = (Vec::new(), Vec::new());
    let mut add = |label: &str, before: String, after: String, note: &str| {
        let mut line = row(label, after, note);
        if line.value == before {
            same.push(line);
        } else {
            line.before = before.into();
            changes.push(line);
        }
    };
    if let Some(import) = &plan.import {
        add(
            tr!("Scenes"),
            shell.collection.borrow().clone(),
            tr!("a copy of “{0}” from OBS Studio", import.name),
            tr!("Your present scenes stay as another collection."),
        );
    }
    if a.purpose.streams() {
        let (old, new) = (
            describe_stream(&now.stream),
            describe_stream(&plan.profile.stream),
        );
        add(tr!("Service"), old.0, new.0, "");
        let changed = now.stream.server != plan.profile.stream.server;
        let note = match ingests::describe(&plan.profile.stream.server) {
            Some(nearest) if plan.profile.stream.server_auto => tr!("Now: {0}", nearest),
            _ if changed && new.1 == old.1 => tr!("Another address than before.").into(),
            _ => String::new(),
        };
        add(tr!("Server"), old.1, new.1, &note);
        let stored = if is_key_stored(shell) {
            tr!("stored")
        } else {
            tr!("none")
        };
        let (key, note) = match plan.key {
            KeyPlan::Set => (
                tr!("the new one"),
                tr!("Kept in the system's password store."),
            ),
            KeyPlan::Remove => (
                tr!("removed"),
                tr!("The stored one belongs to another server."),
            ),
            KeyPlan::Keep | KeyPlan::Missing => (stored, ""),
        };
        add(tr!("Stream key"), stored.into(), key.into(), note);
    }
    for choice in &plan.advice.choices {
        add(
            choice.setting.label(),
            choice.setting.value(&now, nvenc),
            choice.setting.value(&plan.profile, nvenc),
            &choice.why,
        );
    }
    if a.purpose != Purpose::VirtualCamera {
        for (channel, label) in [(MIC, tr!("Microphone")), (DESKTOP, tr!("Desktop audio"))] {
            let before = device_now(shell, channel);
            let after = device_then(shell, a, channel);
            let note = if after == AUDIO_DISABLED {
                tr!("Turned off: nothing is recorded from it.")
            } else {
                ""
            };
            add(
                label,
                device_name(channel, &before),
                device_name(channel, &after),
                note,
            );
        }
    }
    (changes, same)
}

/// Carries out the plan. The first thing that fails ends it, said in the
/// window; the profile isn't changed without its key.
fn apply(shell: &Shell) {
    let (plan, key) = {
        let a = shell.wizard.answers.borrow();
        (plan(shell, &a), a.key.clone())
    };
    let name = shell.profile_name.borrow().clone();
    if let Err(why) = plan.profile.validate() {
        return say(shell, &why, true);
    }
    let old_key = match plan.key {
        KeyPlan::Set | KeyPlan::Remove => {
            let old = load_stream_key(&name).ok().flatten();
            let new = if plan.key == KeyPlan::Set { &key } else { "" };
            if let Err(err) = store_stream_key(&name, new) {
                return say(
                    shell,
                    &tr!("Could not store the stream key: {0}", err),
                    true,
                );
            }
            Some(old)
        }
        KeyPlan::Keep | KeyPlan::Missing => None,
    };
    if let Err(err) = shell.profiles.save(&name, &plan.profile) {
        if let Some(old) = old_key {
            let _ = store_stream_key(&name, old.as_deref().unwrap_or_default());
        }
        return say(shell, &tr!("Could not save the profile: {0}", err), true);
    }
    log::info!("setup wizard: applying to profile `{name}`");
    settings_window::apply_profile(shell, &name, plan.profile);
    let imported = plan
        .import
        .map(|import| settings_window::import_collection(shell, &import));
    for (channel, device) in &plan.devices {
        settings_window::set_audio_device(shell, *channel, device);
    }
    settings_window::reload(shell);
    if let Some(Err(why)) = imported {
        // The rest is applied; only the import can be tried again.
        shell.wizard.answers.borrow_mut().import = 0;
        refresh(shell);
        let why = tr!(
            "Settings applied, but the scenes were not imported: {0}",
            why
        );
        return say(shell, &why, true);
    }
    close(shell);
    shell.notice(tr!("Set up. You can change everything in the settings."));
}

// --- Showing it all -----------------------------------------------------------------

/// Texts that Rust gives the window, in the new language.
pub(crate) fn refresh_texts(shell: &Shell) {
    if is_open(shell) {
        read_fields(shell);
        refresh(shell);
    }
}

fn model(texts: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    let texts: Vec<SharedString> = texts.into_iter().map(Into::into).collect();
    ModelRc::from(Rc::new(VecModel::from(texts)))
}

fn int(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(0)
}

/// Fills the window from the answers.
fn refresh(shell: &Shell) {
    let a = shell.wizard.answers.borrow();
    with_window(shell, |w| {
        let pages = Page::all(a.purpose);
        w.set_page(a.page.key().into());
        w.set_step(int(pages.iter().position(|p| *p == a.page).unwrap_or(0)) + 1);
        w.set_steps(int(pages.len()));
        w.set_purpose(match a.purpose {
            Purpose::Stream => 0,
            Purpose::Record => 1,
            Purpose::Both => 2,
            Purpose::VirtualCamera => 3,
        });
        let none = (!a.imports.is_empty()).then(|| tr!("Don't import").to_owned());
        w.set_obs_collections(model(
            none.into_iter()
                .chain(a.imports.iter().map(|c| c.name.clone())),
        ));
        w.set_obs_collection(int(a.import));
        fill_service(shell, w, &a);

        w.set_pc_known(a.pc.is_some());
        let rows = a.pc.as_ref().map(pc_rows).unwrap_or_default();
        w.set_pc_rows(ModelRc::from(Rc::new(VecModel::from(rows))));

        let stream = planned_stream(shell, &a);
        let testable = stream.service.as_deref() == Some(TWITCH);
        w.set_testable(testable);
        if !testable {
            let why = plan_test(shell, &a).err().unwrap_or_default();
            w.set_no_test_reason(why.into());
        }
        w.set_testing(shell.wizard.test.get() != Test::None);
        let shared = destinations(&shell.profile.borrow());
        w.set_upload_note(
            if shared > 1 {
                tr!(
                    "This profile streams to {0} destinations, which share it.",
                    shared
                )
            } else {
                String::new()
            }
            .into(),
        );

        for channel in [MIC, DESKTOP] {
            let device = device_then(shell, &a, channel);
            let (labels, _, index) = settings_window::device_rows(channel, &device);
            if channel == MIC {
                w.set_mics(model(labels));
                w.set_mic(int(index));
            } else {
                w.set_desktops(model(labels));
                w.set_desktop(int(index));
            }
        }

        if a.page == Page::Summary {
            let (changes, same) = summary(shell, &a, &plan(shell, &a));
            w.set_changes(ModelRc::from(Rc::new(VecModel::from(changes))));
            w.set_same(ModelRc::from(Rc::new(VecModel::from(same))));
        }
    });
}

fn fill_service(shell: &Shell, w: &WizardWindow, a: &Answers) {
    let services = stream_services();
    let service = a.picked.service();
    let current = service.map(|s| s.name.as_str());
    // "Custom…" last: whoever needs the wizard rarely needs it.
    let listed: Vec<Picked> = StreamService::listed(services, w.get_all_services(), current)
        .into_iter()
        .map(Picked::Preset)
        .chain([Picked::Custom])
        .collect();
    w.set_services(model(listed.iter().map(|p| {
        p.service()
            .map_or_else(|| tr!("Custom…").into(), |s| s.label().to_owned())
    })));
    w.set_service((listed.iter().position(|p| *p == a.picked)).map_or(-1, int));
    *shell.wizard.services.borrow_mut() = listed;

    let twitch = current == Some(TWITCH);
    let rows = service.map(ingests::rows).unwrap_or_default();
    let automatic = twitch.then(|| tr!("Automatic (nearest)").to_owned());
    w.set_servers(model(
        automatic
            .into_iter()
            .chain(rows.iter().map(|r| r.name.clone())),
    ));
    w.set_server(if a.stream.server_auto && twitch {
        0
    } else {
        ingests::row_of(&rows, &a.stream.server).map_or(-1, |i| int(i) + i32::from(twitch))
    });
    *shell.wizard.servers.borrow_mut() = rows;
    w.set_free_server(own_server(a.picked));
    if w.get_server_url() != a.stream.server.as_str() {
        w.set_server_url(a.stream.server.as_str().into());
    }
    w.set_measurable(twitch);
    w.set_measuring(twitch && ingests::is_measuring());
    let nearest = (ingests::describe(&a.stream.server)).filter(|_| twitch && a.stream.server_auto);
    let help = match service.and_then(|s| s.own_server) {
        Some(own) => tr!("Server and stream key: {0}", own.where_to_find()),
        None => nearest.map_or_else(String::new, |nearest| tr!("Now: {0}", nearest)),
    };
    w.set_server_help(help.into());
    w.set_twitch(twitch);
    let same = same_key(&shell.profile.borrow().stream, &a.stream);
    w.set_key_stored(same && is_key_stored(shell));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_folder_is_fresh() {
        let dir = std::env::temp_dir().join(format!("onyxcast-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Not there yet, or only with what every start makes.
        assert!(is_fresh(&dir));
        for made in ["logs", "profiles", "scenes"] {
            std::fs::create_dir_all(dir.join(made)).unwrap();
        }
        assert!(is_fresh(&dir));
        for used in ["settings.toml", "scenes/Default.json", "profiles/Default"] {
            let path = dir.join(used);
            std::fs::write(&path, "").unwrap();
            assert!(!is_fresh(&dir), "{used}");
            std::fs::remove_file(&path).unwrap();
        }
        assert!(is_fresh(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_purpose_has_its_pages() {
        use Page as P;
        assert_eq!(
            Page::all(Purpose::Stream),
            [
                P::Purpose,
                P::Service,
                P::Pc,
                P::Upload,
                P::Audio,
                P::Summary
            ]
        );
        assert_eq!(Page::all(Purpose::Both), Page::all(Purpose::Stream));
        assert_eq!(
            Page::all(Purpose::Record),
            [P::Purpose, P::Pc, P::Audio, P::Summary]
        );
        assert_eq!(
            Page::all(Purpose::VirtualCamera),
            [P::Purpose, P::Pc, P::Summary]
        );
    }

    #[test]
    fn reads_the_upload() {
        assert_eq!(upload_kbps(" "), Ok(None));
        assert_eq!(upload_kbps("20"), Ok(Some(20_000)));
        assert_eq!(upload_kbps("7,5"), Ok(Some(7500)));
        for bad in ["fast", "-3", "0", "NaN", "inf", "20 Mbit"] {
            assert!(upload_kbps(bad).is_err(), "{bad}");
        }
        assert_eq!(mbit(10_000), "10");
        assert_eq!(mbit(4260), "4.3");
    }

    #[test]
    fn a_key_only_goes_where_it_belongs() {
        assert_eq!(plan_key("new", true, true), KeyPlan::Set);
        assert_eq!(plan_key("new", false, false), KeyPlan::Set);
        assert_eq!(plan_key("", true, true), KeyPlan::Keep);
        assert_eq!(plan_key("", true, false), KeyPlan::Remove);
        assert_eq!(plan_key("", false, true), KeyPlan::Missing);

        let at = |service: Option<&str>, server: &str| StreamSettings {
            service: service.map(Into::into),
            server: server.into(),
            ..StreamSettings::default()
        };
        // Any of a service's servers takes the key, another service doesn't.
        assert!(same_key(
            &at(Some("Twitch"), "rtmp://a"),
            &at(Some("Twitch"), "rtmp://b")
        ));
        assert!(!same_key(
            &at(Some("Twitch"), "rtmp://a"),
            &at(Some("Kick"), "rtmp://a")
        ));
        assert!(same_key(&at(None, "rtmp://a"), &at(None, "rtmp://a")));
        assert!(!same_key(&at(None, "rtmp://a"), &at(None, "rtmp://b")));
        assert!(!same_key(
            &at(None, "rtmp://a"),
            &at(Some("Twitch"), "rtmp://a")
        ));
    }

    #[test]
    fn the_pc_check_reads_well() {
        let rows = pc_rows(&PcInfo {
            graphics: vec!["NVIDIA GeForce RTX 5080".into()],
            nvenc: true,
            hevc: true,
            av1: true,
            cpu: "AMD Ryzen 7".into(),
            cpu_threads: 16,
            monitor: Some((2560, 1440, Some(165))),
            free_disk: Some(129_700_000_000),
        });
        let values: Vec<&str> = rows.iter().map(|r| r.value.as_str()).collect();
        assert_eq!(
            values,
            [
                "NVIDIA GeForce RTX 5080",
                "AMD Ryzen 7",
                "2560×1440 at 165 Hz",
                "129 GB free"
            ]
        );
        assert!(crate::MAC || rows[0].note.contains("AV1"));
        assert_eq!(rows[1].note, "16 threads");
        let rows = pc_rows(&PcInfo::default());
        assert!(rows.iter().all(|r| r.value == "not known"));
        assert!(rows[0].note.contains("processor"));
    }
}
