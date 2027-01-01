//! The settings window (profiles, stream key, encoder, recording, video) and
//! the global hotkeys it configures (`docs/concept.md` §3.4, §5.5). Its
//! options are grouped into tabs, and a search finds them on any tab
//! ([`search`]).
//!
//! Profiles are files under `profiles\<name>`; the stream key goes to the
//! Windows Credential Manager. Saving sends the profile to the core, which
//! uses it for the next stream and recording.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::str::FromStr;
use std::sync::OnceLock;

use onyxcast_core::{
    AUDIO_DEFAULT, AUDIO_DISABLED, Accelerator, AlertSettings, AudioChannel, Command,
    DEFAULT_COLLECTION, DEFAULT_PROFILE, EncoderSettings, FileCodec, GoalKind, GoalSettings,
    HotkeyAction, ItemId, ListItem, MAX_STREAM_DELAY_SECS, ObsAudioDevice, ObsCollection,
    OverlayPosition, OwnServer, Profile, ProjectorTarget, RecordingFormat, RecordingSettings,
    SpeechSettings, SpeechText, SplitMode, StreamService, StreamSettings, StreamState, Tracks,
    VerticalSettings, VideoEncoder, check_collection_name, check_name, load_stream_key,
    load_stream_services, obs_audio_devices, obs_collections, services_file, store_stream_key,
    with_builtin_services,
};
use onyxcast_i18n::{tr, trn};
use onyxcast_services::Service;
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};

use crate::counter_source::Change;
use crate::docking::{place_near_main, show, toggle_mini};
use crate::properties::{Picker, Picks, pick};
use crate::timer_source::Timers;
use crate::{AudioDeviceRow, SettingsWindow, Shell, current_shell, defer, style_window};
use crate::{platforms, services};

mod destinations;
mod enhanced;
mod search;
pub(crate) mod servers;
mod themes;
use search::{Hit, Tab};
pub(crate) use themes::fonts_changed as theme_fonts_changed;

// --- Profiles ---------------------------------------------------------------------

/// Makes `name` the active profile: loads it, sends it to the core and
/// remembers the choice.
pub(crate) fn switch_profile(shell: &Shell, name: &str) {
    let (profile, problem) = shell.profiles.load(name);
    if let Some(problem) = &problem {
        shell.notice(problem);
    }
    apply_profile(shell, name, profile);
    crate::ingests::refresh_soon(shell);
    shell.settings.borrow_mut().profile = (name != DEFAULT_PROFILE).then(|| name.to_owned());
    shell.save_settings();
}

/// [`switch_profile`], and the window shows the new one.
pub(crate) fn choose_profile(shell: &Shell, name: &str) {
    switch_profile(shell, name);
    with_window(shell, |w| {
        fill(shell, w);
        say(w, &tr!("Profile “{0}” is active", name), false);
    });
}

pub(crate) fn apply_profile(shell: &Shell, name: &str, profile: Profile) {
    shell.commands.send(Command::ApplyProfile {
        name: name.to_owned(),
        profile: Box::new(profile.clone()),
    });
    *shell.profile_name.borrow_mut() = name.to_owned();
    *shell.profile.borrow_mut() = profile;
    shell.each_app(|app| app.set_profile_name(name.into()));
    crate::destinations::plan_changed(shell);
    // Its recordings can be in another folder.
    crate::highlights::changed(shell);
    // Covers adding and deleting profiles too: both switch.
    crate::plugins::profiles_changed(shell);
}

// --- Scene collections -----------------------------------------------------------

/// The core switched to the collection `name` (or deleted another one).
pub(crate) fn collection_changed(shell: &Shell, name: String) {
    let stored = (name != DEFAULT_COLLECTION).then(|| name.clone());
    if shell.settings.borrow().collection != stored {
        shell.settings.borrow_mut().collection = stored;
        shell.save_settings();
    }
    *shell.collection.borrow_mut() = name;
    with_window(shell, |w| fill_collections(shell, w));
    // The core switches away from a deleted collection first (one event)
    // and then deletes its file (another), so wait until the file is gone.
    let deleting = DELETING_COLLECTION.take();
    match deleting {
        Some(gone) if !shell.collections.exists(&gone) => with_window(shell, |w| {
            say(w, &tr!("Scene collection “{0}” deleted", gone), false);
        }),
        other => DELETING_COLLECTION.set(other),
    }
}

/// A notice from the core. The one about the collection this window asked
/// to delete ("deleted", or why it couldn't be) shows in the window's
/// status line too, so the line doesn't keep an older message that the
/// chips contradict.
pub(crate) fn core_notice(shell: &Shell, text: &str) {
    let deleting = DELETING_COLLECTION.take();
    match deleting {
        // The core's notices are in the UI language: „…“ quotes in German.
        Some(name)
            if text.contains(&format!("“{name}”"))
                || text.contains(&format!("„{name}“"))
                || text == tr!("The only scene collection can't be deleted") =>
        {
            let failed = shell.collections.exists(&name);
            with_window(shell, |w| say(w, text, failed));
        }
        other => DELETING_COLLECTION.set(other),
    }
}

thread_local! {
    /// The scene collection this window asked the core to delete, until
    /// the result is known.
    static DELETING_COLLECTION: Cell<Option<String>> = const { Cell::new(None) };
}

/// Whether a backup waits for the next start.
pub(crate) fn fill_backup(shell: &Shell) {
    with_window(shell, |w| w.set_backup_waits(crate::backup::waits().into()));
}

/// The place of `name` in a drop-down list of `names`, -1 for none.
fn index_in(names: &[String], name: &str) -> i32 {
    (names.iter())
        .position(|n| n == name)
        .map_or(-1, |i| i as i32)
}

fn fill_collections(shell: &Shell, w: &SettingsWindow) {
    let current = shell.collection.borrow().clone();
    let mut names = shell.collections.list();
    if !names.contains(&current) {
        names.push(current.clone());
    }
    w.set_collection_index(index_in(&names, &current));
    let names: Vec<slint::SharedString> = names.into_iter().map(Into::into).collect();
    w.set_collections(ModelRc::from(Rc::new(VecModel::from(names))));
    w.set_collection(current.as_str().into());
    let found = obs_collections();
    let labels: Vec<slint::SharedString> = found.iter().map(|c| c.name.as_str().into()).collect();
    w.set_obs_collections(ModelRc::from(Rc::new(VecModel::from(labels))));
    *shell.obs_collections.borrow_mut() = found;
}

fn add_collection(shell: &Shell, name: &str) {
    let result = new_collection(shell, name);
    with_window(shell, |w| match &result {
        Err(why) => say(w, why, true),
        Ok(()) => {
            w.set_new_collection_name("".into());
            say(
                w,
                &tr!("Collection “{0}” created with one scene", name),
                false,
            );
        }
    });
}

/// Makes a new scene collection and switches to it.
pub(crate) fn new_collection(shell: &Shell, name: &str) -> Result<(), String> {
    check_collection_name(name)?;
    if shell.collections.exists(name) || *shell.collection.borrow() == name {
        return Err(tr!("A collection called “{0}” already exists", name));
    }
    let command = Command::SwitchCollection(name.to_owned());
    shell.commands.send(command);
    Ok(())
}

fn import_obs(shell: &Shell, index: i32) {
    let Some(found) = usize::try_from(index)
        .ok()
        .and_then(|i| shell.obs_collections.borrow().get(i).cloned())
    else {
        return;
    };
    match import_collection(shell, &found) {
        Ok(message) => with_window(shell, |w| say(w, &message, false)),
        Err(why) => with_window(shell, |w| say(w, &why, true)),
    }
}

/// Imports an OBS collection with its audio devices and switches to it.
/// Returns what was done.
pub(crate) fn import_collection(shell: &Shell, found: &ObsCollection) -> Result<String, String> {
    let name = shell.collections.import_obs(&found.path)?;
    log::info!("imported OBS collection {} as {name}", found.path.display());
    let devices = import_obs_audio(shell, &obs_audio_devices(&found.path));
    let message = if devices == 0 {
        tr!("Imported “{0}” as “{1}”", found.name, name)
    } else {
        trn!(
            "Imported “{0}” as “{1}” with {n} audio device",
            "Imported “{0}” as “{1}” with {n} audio devices",
            devices,
            found.name,
            name
        )
    };
    with_window(shell, |w| fill_audio(shell, w));
    shell.commands.send(Command::SwitchCollection(name));
    Ok(message)
}

/// Takes over OBS's global audio devices from an imported collection: the
/// device and the channel's mute, fader and tracks, in the settings and at
/// once in the mixer. Channels OBS has off are left as they are. Returns
/// how many were taken over.
fn import_obs_audio(shell: &Shell, devices: &[ObsAudioDevice]) -> usize {
    for found in devices {
        let channel = found.channel;
        let changed = {
            let mut settings = shell.settings.borrow_mut();
            settings.audio.state.insert(channel, found.state);
            let changed = settings.audio.device(channel) != found.device;
            settings.audio.set_device(channel, &found.device);
            changed
        };
        log::info!("{} from OBS: {}", channel.label(), found.device);
        // The state first, so a channel being enabled starts with it.
        shell
            .commands
            .send(Command::SetAudioChannelState(channel, found.state));
        if changed {
            shell
                .commands
                .send(Command::SetAudioDevice(channel, found.device.clone()));
        }
    }
    if !devices.is_empty() {
        shell.save_settings();
    }
    devices.len()
}

// --- Stream service presets -------------------------------------------------------

/// The services from libobs' `services.json` and Onyxcast's own presets,
/// read the first time they are needed. Only the own presets if the file
/// is missing or broken.
pub(crate) fn stream_services() -> &'static [StreamService] {
    static SERVICES: OnceLock<Vec<StreamService>> = OnceLock::new();
    SERVICES.get_or_init(|| match load_stream_services(&services_file()) {
        Ok(services) => {
            log::info!("{} stream service presets", services.len());
            services
        }
        Err(why) => {
            log::warn!("only Onyxcast's own stream service presets: {why}");
            with_builtin_services(Vec::new())
        }
    })
}

thread_local! {
    /// The services the Service list shows after "Custom…", as indices
    /// into [`stream_services`]: the common platforms, or all of them
    /// with "Show all services" ([`StreamService::listed`]).
    static LISTED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// The service at row `row` of the Service list (0 is "Custom…").
fn listed_service(row: i32) -> Option<usize> {
    let row = usize::try_from(row).ok()?.checked_sub(1)?;
    LISTED.with_borrow(|listed| listed.get(row).copied())
}

/// The service chosen in the form, if it isn't "Custom".
fn chosen_service(w: &SettingsWindow) -> Option<&'static StreamService> {
    stream_services().get(listed_service(w.get_service_index())?)
}

/// Fills the service list (the common platforms, or all with `all`, and
/// `service` in any case) and selects `service` (custom if unknown).
fn fill_services(w: &SettingsWindow, service: Option<&str>, all: bool) {
    let services = stream_services();
    let listed = StreamService::listed(services, all, service);
    let names: Vec<slint::SharedString> = std::iter::once(tr!("Custom…").into())
        .chain(listed.iter().map(|&i| services[i].label().into()))
        .collect();
    w.set_services(ModelRc::from(Rc::new(VecModel::from(names))));
    w.set_all_services(all);
    let index = service.and_then(|name| services.iter().position(|s| s.name == name));
    LISTED.set(listed);
    select_service(w, index);
}

/// "Show all services" was switched: the list changes, the chosen
/// service stays.
fn show_all_services(shell: &Shell, all: bool) {
    if shell.settings.borrow().settings_window.all_services != all {
        shell.settings.borrow_mut().settings_window.all_services = all;
        shell.save_settings();
    }
    with_window(shell, |w| {
        let chosen = chosen_service(w).map(|s| s.name.clone());
        fill_services(w, chosen.as_deref(), all);
        destinations::refresh(shell, w);
    });
}

/// Shows the servers and the advice of service `index` of
/// [`stream_services`] (`None`: custom).
fn select_service(w: &SettingsWindow, index: Option<usize>) {
    let service = index.and_then(|i| stream_services().get(i));
    let row = index
        .filter(|_| service.is_some())
        .and_then(|i| LISTED.with_borrow(|listed| listed.iter().position(|&l| l == i)));
    w.set_service_index(row.map_or(0, |row| row as i32 + 1));
    servers::show(w, service);
    let own = service.and_then(|s| s.own_server);
    w.set_own_server(own.is_some());
    w.set_server_help(
        own.map_or_else(String::new, |own| {
            tr!("Server and stream key: {0}", own.where_to_find())
        })
        .into(),
    );
    let advice = service.map(|s| s.recommended).unwrap_or_default();
    w.set_service_hint(advice.hint().unwrap_or_default().into());
    let int = |n: Option<u32>| n.map_or(0, |n| n as i32);
    w.set_max_video_bitrate(int(advice.max_video_kbps));
    w.set_max_audio_bitrate(int(advice.max_audio_kbps));
    w.set_recommended_keyframe(int(advice.keyframe_secs));
}

/// The user picked an entry of the service list (0 is "Custom"). A
/// service's default server (its own, or one near the user's time zone,
/// [`StreamService::default_server`]) replaces a server that isn't one of
/// its own. A platform that gives each streamer their own server
/// ([`StreamService::own_server`]) gets a free Server field instead
/// ([`choose_own_server`]).
fn choose_service(w: &SettingsWindow, choice: i32) {
    select_service(w, listed_service(choice));
    let Some(service) = chosen_service(w) else {
        return;
    };
    if let Some(own) = service.own_server {
        return choose_own_server(w, service, own);
    }
    if w.get_server_index() < 0 && service.name == onyxcast_core::TWITCH {
        servers::choose_automatic(w, service);
    } else if w.get_server_index() < 0 {
        let server = service.default_server(onyxcast_core::utc_offset_minutes());
        choose_server(w, i32::try_from(server).unwrap_or(0));
        let name = &service.servers[server].name;
        say(
            w,
            &tr!(
                "Server set to {0} for {1}; change it above",
                name,
                service.label()
            ),
            false,
        );
    }
}

/// A platform with its own server per streamer was picked. A server typed
/// in for it (or under Custom) stays; an empty one, or one of another
/// preset's servers or suggestions, makes way for the platform's suggestion (Kick's
/// common ingest), or for an empty field to fill in.
fn choose_own_server(w: &SettingsWindow, service: &StreamService, own: OwnServer) {
    let current = w.get_server();
    if current.trim().is_empty() || is_preset_server(&current) {
        w.set_server(own.suggestion.unwrap_or_default().into());
    }
    let message = match own.suggestion {
        Some(suggestion) if w.get_server() == suggestion => tr!(
            "Server set to the usual address for {0}; check it against your dashboard",
            service.label()
        ),
        _ if w.get_server().trim().is_empty() => tr!(
            "{0} gives each streamer their own server: enter it above",
            service.label()
        ),
        _ => tr!(
            "Check that the server above is the one {0} shows you",
            service.label()
        ),
    };
    say(w, &message, false);
}

/// Whether `server` is a preset's server, or an own preset's suggestion
/// (Kick's when switching from Kick to TikTok).
fn is_preset_server(server: &str) -> bool {
    (stream_services().iter()).any(|s| {
        s.server_index(server).is_some()
            || s.own_server.and_then(|o| o.suggestion) == Some(server.trim())
    })
}

fn choose_server(w: &SettingsWindow, index: i32) {
    if let Some(service) = chosen_service(w) {
        servers::choose(w, service, index);
    }
}

/// Clamps the encoder fields to the chosen service's limits.
fn apply_recommended(w: &SettingsWindow) {
    let Some(service) = chosen_service(w) else {
        return;
    };
    let read = || -> Result<EncoderSettings, String> {
        Ok(EncoderSettings {
            video_bitrate_kbps: number(&w.get_video_bitrate(), tr!("Video bitrate"))?,
            audio_bitrate_kbps: number(&w.get_audio_bitrate(), tr!("Audio bitrate"))?,
            keyframe_secs: number(&w.get_keyframe(), tr!("Keyframe interval"))?,
            ..EncoderSettings::default()
        })
    };
    let mut encoder = match read() {
        Ok(encoder) => encoder,
        Err(why) => return say(w, &why, true),
    };
    service.recommended.apply(&mut encoder);
    w.set_video_bitrate(encoder.video_bitrate_kbps.to_string().into());
    w.set_audio_bitrate(encoder.audio_bitrate_kbps.to_string().into());
    w.set_keyframe(encoder.keyframe_secs.to_string().into());
    say(
        w,
        &tr!(
            "Applied the recommended settings for {0}; Save keeps them",
            service.label()
        ),
        false,
    );
}

// --- Audio devices ----------------------------------------------------------------

thread_local! {
    /// The devices last listed by the core: desktop audio's (outputs), then
    /// the mic/aux channels' (inputs).
    static AUDIO_DEVICES: RefCell<[Vec<ListItem>; 2]> = RefCell::default();
}

fn channel_slot(channel: AudioChannel) -> usize {
    usize::from(!channel.is_desktop())
}

/// A channel's device picker: [`output_choices`] with "Disabled" after
/// "Default".
fn device_choices(devices: &[ListItem], current: &str) -> (Vec<String>, Vec<String>, usize) {
    let disabled = ListItem {
        label: tr!("Disabled").into(),
        value: AUDIO_DISABLED.into(),
    };
    let devices: Vec<ListItem> = std::iter::once(disabled)
        .chain(devices.iter().cloned())
        .collect();
    output_choices(&devices, current)
}

/// A device picker's rows: "Default", the devices, and the saved device if
/// it is gone (unplugged, say). Labels, values and the row of `current`.
fn output_choices(devices: &[ListItem], current: &str) -> (Vec<String>, Vec<String>, usize) {
    let mut labels = vec![tr!("Default").to_owned()];
    let mut values = vec![AUDIO_DEFAULT.to_owned()];
    for device in devices {
        labels.push(device.label.clone());
        values.push(device.value.clone());
    }
    let index = values.iter().position(|v| v == current).unwrap_or_else(|| {
        labels.push(tr!("Unavailable device").into());
        values.push(current.to_owned());
        values.len() - 1
    });
    (labels, values, index)
}

/// Fills every channel's picker and the monitoring device's from the last
/// list and the settings.
fn fill_audio(shell: &Shell, w: &SettingsWindow) {
    let audio = shell.settings.borrow().audio.clone();
    let rows: Vec<AudioDeviceRow> = AUDIO_DEVICES.with_borrow(|lists| {
        (AudioChannel::ALL.into_iter())
            .map(|channel| {
                let (labels, _, index) =
                    device_choices(&lists[channel_slot(channel)], audio.device(channel));
                let labels: Vec<slint::SharedString> = labels.into_iter().map(Into::into).collect();
                AudioDeviceRow {
                    key: channel.key().into(),
                    label: channel.display_name().into(),
                    devices: ModelRc::from(Rc::new(VecModel::from(labels))),
                    index: i32::try_from(index).unwrap_or(0),
                }
            })
            .collect()
    });
    w.set_audio_devices(ModelRc::from(Rc::new(VecModel::from(rows))));
    let (labels, _, index) = monitoring_choices(&audio.monitoring_device);
    let labels: Vec<slint::SharedString> = labels.into_iter().map(Into::into).collect();
    w.set_monitoring_devices(ModelRc::from(Rc::new(VecModel::from(labels))));
    w.set_monitoring_device(i32::try_from(index).unwrap_or(0));
}

/// The monitoring device picker's rows: the outputs desktop audio lists.
fn monitoring_choices(current: &str) -> (Vec<String>, Vec<String>, usize) {
    let current = if current.is_empty() {
        AUDIO_DEFAULT
    } else {
        current
    };
    let outputs = channel_slot(AudioChannel::Desktop);
    AUDIO_DEVICES.with_borrow(|lists| output_choices(&lists[outputs], current))
}

/// Applies a picked monitoring device at once and remembers it.
fn choose_monitoring_device(shell: &Shell, row: usize) {
    let current = shell.settings.borrow().audio.monitoring_device.clone();
    let (_, values, _) = monitoring_choices(&current);
    let Some(device) = values.get(row).filter(|d| **d != current) else {
        return;
    };
    log::info!("monitoring device chosen: {device}");
    (shell.settings.borrow_mut().audio.monitoring_device).clone_from(device);
    shell.save_settings();
    (shell.commands).send(Command::SetMonitoringDevice(device.clone()));
    with_window(shell, |w| fill_audio(shell, w));
}

/// The core listed the devices.
pub(crate) fn audio_devices_listed(shell: &Shell, desktop: Vec<ListItem>, mic: Vec<ListItem>) {
    AUDIO_DEVICES.set([desktop, mic]);
    with_window(shell, |w| fill_audio(shell, w));
}

/// Applies a picked device at once and remembers it.
fn choose_audio_device(shell: &Shell, channel: AudioChannel, row: usize) {
    let current = shell.settings.borrow().audio.device(channel).to_owned();
    let (_, values, _) = device_rows(channel, &current);
    if let Some(device) = values.get(row) {
        set_audio_device(shell, channel, device);
    }
}

/// A channel's device picker from the last list: labels, values and the row
/// of `current`.
pub(crate) fn device_rows(
    channel: AudioChannel,
    current: &str,
) -> (Vec<String>, Vec<String>, usize) {
    AUDIO_DEVICES.with_borrow(|lists| device_choices(&lists[channel_slot(channel)], current))
}

/// Gives a channel another device at once and remembers it.
pub(crate) fn set_audio_device(shell: &Shell, channel: AudioChannel, device: &str) {
    if shell.settings.borrow().audio.device(channel) == device {
        return;
    }
    log::info!("{} device: {device}", channel.label());
    shell
        .settings
        .borrow_mut()
        .audio
        .set_device(channel, device);
    shell.save_settings();
    shell
        .commands
        .send(Command::SetAudioDevice(channel, device.to_owned()));
    with_window(shell, |w| fill_audio(shell, w));
}

// --- Window -----------------------------------------------------------------------

/// Where the settings open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scroll {
    /// The tab shown last, at its top.
    Top,
    /// The Audio tab's AUDIO section, with this channel's device row in
    /// view.
    Audio(AudioChannel),
    /// The Video tab's VERTICAL PICTURE section.
    Vertical,
    /// The Captions tab.
    Captions,
    /// The Hotkeys tab with just what shows and hides this source.
    ItemHotkey(ItemId),
    /// With just the hotkey of this sound of the soundboard.
    SoundHotkey(u32),
    /// With just the hotkey of this action.
    ActionHotkey(HotkeyAction),
    /// The General tab's NEW VERSIONS section.
    Updates,
    /// The Stream tab's BEFORE YOU GO LIVE section.
    Checklist,
}

/// The row of `channel`'s device picker in the AUDIO section.
pub(crate) fn audio_row(channel: AudioChannel) -> usize {
    (AudioChannel::ALL.iter())
        .position(|c| *c == channel)
        .unwrap_or(0)
}

fn scroll(window: &SettingsWindow, to: Scroll) {
    match to {
        Scroll::Top => {}
        Scroll::Audio(channel) => {
            window.invoke_scroll_to_audio(i32::try_from(audio_row(channel)).unwrap_or(0));
        }
        Scroll::Vertical => window.invoke_show_option(Tab::Video.index(), "vertical".into()),
        Scroll::Captions => window.invoke_show_option(Tab::Captions.index(), "captions".into()),
        Scroll::ItemHotkey(_) | Scroll::SoundHotkey(_) | Scroll::ActionHotkey(_) => {
            window.invoke_show_option(Tab::Hotkeys.index(), "hotkey".into());
        }
        Scroll::Updates => window.invoke_show_option(Tab::General.index(), "updates".into()),
        Scroll::Checklist => window.invoke_show_option(Tab::Stream.index(), "checklist".into()),
    }
}

/// Opens the settings at the tab shown last.
pub(crate) fn open(shell: &Shell) {
    open_at(shell, Scroll::Top);
}

/// Opens the settings scrolled to `to`.
pub(crate) fn open_at(shell: &Shell, to: Scroll) {
    if shell.settings_window.borrow().is_none() {
        let Some(window) = create(shell) else {
            return;
        };
        // Over the main window, the first time.
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (780.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (40.0 * scale) as i32)
        });
        *shell.settings_window.borrow_mut() = Some(window);
    }
    // Capturing a hotkey must not trigger the old one.
    crate::hotkeys::pause(shell);
    // Devices come and go: list them again each time.
    shell.commands.send(Command::ListAudioDevices);
    let slot = shell.settings_window.borrow();
    if let Some(window) = &*slot {
        // The Language row: a choice switches the language at once.
        crate::i18n::init_picker(window, true);
        fill(shell, window);
        crate::updates::opened(shell, window);
        crate::checklist::opened(shell, window);
        window.set_message("".into());
        // A fresh start: no search, every page at its top, the last tab.
        window.set_search("".into());
        window.set_result_labels(ModelRc::default());
        window.set_result_places(ModelRc::default());
        window.invoke_scroll_to_top();
        let tab = Tab::from_key(&shell.settings.borrow().settings_window.tab);
        window.set_tab(tab.index());
        match to {
            Scroll::ItemHotkey(item) => {
                crate::hotkeys::pick_item(shell, window, item);
            }
            Scroll::SoundHotkey(id) => crate::hotkeys::pick_sound(shell, window, id),
            Scroll::ActionHotkey(action) => crate::hotkeys::pick_action(shell, window, action),
            _ => {}
        }
        scroll(window, to);
        show(shell, window);
        crate::zoom::rescale_others_soon();
        // Once shown, the layout has the window's real size.
        scroll(window, to);
    }
    drop(slot);
    if to != Scroll::Top {
        // And again once the window has been laid out at that size.
        defer(move |shell| with_window(shell, |w| scroll(w, to)));
    }
}

fn create(shell: &Shell) -> Option<SettingsWindow> {
    let window = match SettingsWindow::new() {
        Ok(window) => window,
        Err(err) => {
            log::error!("cannot open settings: {err}");
            return None;
        }
    };
    style_window(&window, &shell.theme.borrow().tokens);
    crate::zoom::follow(&window);
    themes::connect(&window);
    destinations::connect(&window);
    servers::connect(&window);
    enhanced::connect(&window);
    window.set_version(env!("CARGO_PKG_VERSION").into());
    window.set_hotkeys(ModelRc::from(shell.hotkey_rows.clone()));
    crate::remote::connect(&window);
    crate::captions::connect(&window);
    crate::updates::connect(&window);
    crate::checklist::connect(&window);
    window.on_choose_profile(|name| defer(move |shell| choose_profile(shell, &name)));
    window.on_choose_collection(|name| {
        defer(move |shell| {
            if *shell.collection.borrow() != name.as_str() {
                shell
                    .commands
                    .send(Command::SwitchCollection(name.to_string()));
            }
        });
    });
    window.on_add_collection(|name| defer(move |shell| add_collection(shell, name.trim())));
    window.on_delete_collection(|| {
        defer(|shell| {
            let name = shell.collection.borrow().clone();
            with_window(shell, |w| {
                say(w, &tr!("Deleting scene collection “{0}”…", name), false);
            });
            DELETING_COLLECTION.set(Some(name.clone()));
            shell.commands.send(Command::DeleteCollection(name));
        });
    });
    window.on_open_wizard(|| defer(crate::wizard::open));
    window.on_import_obs(|index| defer(move |shell| import_obs(shell, index)));
    window.on_choose_audio_device(|channel, row| {
        let (Some(channel), Ok(row)) = (AudioChannel::from_key(&channel), usize::try_from(row))
        else {
            return;
        };
        defer(move |shell| choose_audio_device(shell, channel, row));
    });
    window.on_choose_monitoring_device(|row| {
        if let Ok(row) = usize::try_from(row) {
            defer(move |shell| choose_monitoring_device(shell, row));
        }
    });
    window.on_choose_meter_rate(|rate| {
        let Ok(rate) = rate.parse::<u32>() else {
            return;
        };
        defer(move |shell| {
            let rate = crate::live::nearest_rate(rate);
            if shell.settings.borrow().meter_rate != rate {
                shell.settings.borrow_mut().meter_rate = rate;
                shell.save_settings();
            }
            crate::live::set_meter_rate(shell, rate);
        });
    });
    // Accounts: the status lines come from the window's App global.
    crate::services::bind_app(shell, &window.global::<crate::App>());
    crate::tray::bind_app(shell, &window.global::<crate::App>());
    crate::loudness::bind_app(shell, &window.global::<crate::App>());
    window.on_apply_client_id(|id| {
        defer(move |shell| {
            let message = services::set_client_id(shell, &id);
            with_window(shell, |w| {
                w.set_twitch_client_id(services::client_id(shell).into());
                say(w, &message, false);
            });
        });
    });
    window.on_choose_auto_shoutout(|viewers| {
        if let Ok(viewers) = viewers.parse::<u32>() {
            defer(move |shell| crate::twitch_actions::set_auto_shoutout(shell, viewers));
        }
    });
    window.on_open_channel_points(|| defer(crate::channel_points::open));
    window.on_open_chat_bot(|| defer(crate::chat_bot::open));
    window.on_open_lol_auto(|| defer(crate::lol_auto::open));
    window.on_open_convert(|| defer(crate::convert::open));
    window.on_open_missing(|| defer(crate::missing::open));
    window.on_save_backup(|| defer(crate::backup::open_save));
    window.on_restore_backup(|| defer(crate::backup::open_restore));
    window.on_twitch_connect(|| defer(services::twitch_connect));
    window.on_twitch_disconnect(|| defer(services::twitch_disconnect));
    window.on_open_activation(|| defer(services::open_activation_page));
    window.on_apply_platform(|platform, id, secret| {
        defer(move |shell| {
            let Some(service) = platforms::named(&platform) else {
                return;
            };
            let (message, error) = platforms::set_client(shell, service, &id, &secret);
            with_window(shell, |w| {
                if !error {
                    fill_platforms(shell, w);
                }
                say(w, &message, error);
            });
        });
    });
    window.on_choose_kick_receive(|on| defer(move |shell| platforms::set_receive(shell, on)));
    window.on_set_tip_token(|service, token| {
        defer(move |shell| {
            services::set_tip_token(shell, &service, &token);
            with_window(shell, |w| {
                fill_accounts(shell, w);
                let message = if token.is_empty() {
                    tr!("Token removed")
                } else {
                    tr!("Token stored; connecting")
                };
                say(w, message, false);
            });
        });
    });
    window.on_browse(|| defer(browse));
    window.on_ui_scale_chosen(|| {
        defer(|shell| {
            let percent = (shell.settings_window.borrow().as_ref())
                .and_then(|w| u32::try_from(w.get_ui_scale()).ok());
            let Some(percent) = percent else {
                return;
            };
            let factor = {
                let mut settings = shell.settings.borrow_mut();
                settings.ui_scale = percent;
                settings.ui_scale_factor()
            };
            shell.save_settings();
            crate::zoom::set_user(factor);
        });
    });
    window.on_chat_text_size_chosen(|| {
        defer(|shell| {
            let size = (shell.settings_window.borrow().as_ref())
                .and_then(|w| u32::try_from(w.get_chat_text_size()).ok());
            let Some(size) = size else {
                return;
            };
            shell.settings.borrow_mut().chat_text_size = size;
            shell.save_settings();
            crate::apply_chat_text_size(shell);
        });
    });
    window.on_edit_alert(|index| defer(move |shell| crate::alert_window::open(shell, index)));
    window.on_test_alert(|| {
        defer(|shell| {
            with_window(shell, |w| {
                let mut alerts = shell.settings.borrow().alerts.clone();
                alerts.monitor_sound = w.get_alert_monitor();
                read_speech(shell, w, &mut alerts.speech, &mut Problems::default());
                crate::alerts::test(shell, &alerts, None, None);
                say(w, tr!("Test alert sent"), false);
            });
        });
    });
    window.on_choose_service(|index| {
        defer(move |shell| {
            with_window(shell, |w| {
                choose_service(w, index);
                destinations::refresh(shell, w);
            });
        });
    });
    window.on_choose_server(|index| {
        defer(move |shell| with_window(shell, |w| choose_server(w, index)));
    });
    window.on_apply_recommended(|| {
        defer(|shell| {
            with_window(shell, |w| {
                apply_recommended(w);
                destinations::refresh(shell, w);
            });
        });
    });
    window.on_add_profile(|name| defer(move |shell| add_profile(shell, name.trim())));
    window.on_delete_profile(|| defer(delete_profile));
    window.on_clear_key(|| {
        defer(|shell| {
            let name = shell.profile_name.borrow().clone();
            let result = store_stream_key(&name, "");
            with_window(shell, |w| match result {
                Ok(()) => {
                    w.set_key_stored(false);
                    say(w, tr!("Stream key removed"), false);
                }
                Err(err) => say(w, &tr!("Could not remove the key: {0}", err), true),
            });
        });
    });
    window.on_hotkey_captured(|index, key, ctrl, alt, shift, meta| {
        let Some(shell) = current_shell() else {
            return;
        };
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        match hotkey_from_key(&key, ctrl, alt, shift, meta) {
            Some(Ok(text)) => set_hotkey_row(&shell, index, &text, false),
            Some(Err(why)) => with_window(&shell, |w| say(w, &why, true)),
            // A lone modifier: wait for the key.
            None => {}
        }
    });
    window.on_hotkey_cleared(|index| {
        if let (Some(shell), Ok(index)) = (current_shell(), usize::try_from(index)) {
            set_hotkey_row(&shell, index, "", false);
        }
    });
    window.on_hotkey_fold_toggled(|index| {
        if let (Some(shell), Ok(index)) = (current_shell(), usize::try_from(index)) {
            with_window(&shell, |w| crate::hotkeys::toggle_fold(&shell, w, index));
        }
    });
    window.on_hotkey_filter_edited(|text| {
        if let Some(shell) = current_shell() {
            with_window(&shell, |w| crate::hotkeys::filter(&shell, w, &text));
        }
    });
    window.on_tab_chosen(|index| {
        let Some(tab) = Tab::from_index(index) else {
            return;
        };
        defer(move |shell| {
            remember_tab(shell, tab);
            // Their hints depend on the encoder settings of another tab.
            with_window(shell, |w| destinations::refresh(shell, w));
        });
    });
    window.on_search_edited(|text| {
        if let Some(shell) = current_shell() {
            // A new search drops the filter an earlier result set (QA F51).
            with_window(&shell, |w| crate::hotkeys::search_started(&shell, w));
            search_settings(&shell, &text);
        }
    });
    window.on_open_result(|index| {
        if let (Some(shell), Ok(index)) = (current_shell(), usize::try_from(index)) {
            open_result(&shell, index);
        }
    });
    window.on_all_services_toggled(|all| defer(move |shell| show_all_services(shell, all)));
    window.on_save(|| defer(save));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
    Some(window)
}

/// Lets the user pick the recordings' folder.
fn browse(shell: &Shell) {
    let Some((current, default)) = (shell.settings_window.borrow().as_ref())
        .map(|w| (w.get_rec_folder(), w.get_rec_folder_default()))
    else {
        return;
    };
    let current = std::path::PathBuf::from(current.trim());
    let start = if current.is_dir() {
        Some(current.as_path())
    } else {
        current.parent().filter(|p| p.is_dir())
    };
    let picker = Picker {
        title: tr!("Recording folder").to_owned(),
        folder: start.map_or_else(|| default.as_str().into(), std::path::Path::to_path_buf),
        filters: Vec::new(),
        what: Picks::Folder,
    };
    pick(picker, |shell, path| {
        with_window(shell, |w| {
            w.set_rec_folder(path.display().to_string().into())
        });
    });
}

/// Remembers the tab the user picked, for the next time.
fn remember_tab(shell: &Shell, tab: Tab) {
    if shell.settings.borrow().settings_window.tab != tab.key() {
        shell.settings.borrow_mut().settings_window.tab = tab.key().to_owned();
        shell.save_settings();
    }
}

thread_local! {
    /// What the result list shows, in its order.
    static HITS: RefCell<Vec<Hit>> = const { RefCell::new(Vec::new()) };
}

/// The search text changed: lists the matching options.
fn search_settings(shell: &Shell, text: &str) {
    let hotkeys: Vec<(String, String, String)> = (shell.hotkey_rows.iter())
        .map(|row| {
            let (label, title, group) = (row.label, row.title, row.group);
            (label.into(), title.into(), group.into())
        })
        .collect();
    let hits = search::search(text, &hotkeys);
    with_window(shell, |w| {
        let labels: Vec<slint::SharedString> =
            hits.iter().map(|h| h.label.as_str().into()).collect();
        let places: Vec<slint::SharedString> =
            hits.iter().map(|h| h.place.as_str().into()).collect();
        w.set_result_labels(ModelRc::from(Rc::new(VecModel::from(labels))));
        w.set_result_places(ModelRc::from(Rc::new(VecModel::from(places))));
    });
    HITS.set(hits);
}

/// A result was chosen: its tab opens at the option, highlighted. A hotkey
/// is shown alone in the hotkey list and highlighted there (QA N14).
fn open_result(shell: &Shell, index: usize) {
    let Some(hit) = HITS.with_borrow(|hits| hits.get(index).cloned()) else {
        return;
    };
    with_window(shell, |w| {
        w.set_search("".into());
        if let Some(row) = hit.hotkey {
            crate::hotkeys::pick(shell, w, row);
        }
        w.invoke_show_option(hit.tab.index(), hit.anchor.into());
    });
    HITS.set(Vec::new());
}

/// Shows the texts the window got from Rust in the current language,
/// after it changed (`Shell::set_language`): the service and device
/// lists, the hotkey list and the search results. Its own `@tr` texts
/// (tabs, labels) follow by themselves.
pub(crate) fn refresh_texts(shell: &Shell) {
    let search = shell.settings_window.borrow().as_ref().map(|w| {
        let chosen = chosen_service(w).map(|s| s.name.clone());
        fill_services(w, chosen.as_deref(), w.get_all_services());
        destinations::refresh(shell, w);
        fill_audio(shell, w);
        crate::remote::fill_status(shell, w);
        crate::hotkeys::refresh_texts(shell, w);
        w.get_search()
    });
    alert_looks_changed(shell);
    if let Some(text) = search.filter(|t| !t.is_empty()) {
        search_settings(shell, &text);
    }
}

pub(crate) fn with_window(shell: &Shell, f: impl FnOnce(&SettingsWindow)) {
    if let Some(window) = &*shell.settings_window.borrow() {
        f(window);
    }
}

/// A result or a problem in the window's status line.
pub(crate) fn say_in(shell: &Shell, text: &str, error: bool) {
    with_window(shell, |w| say(w, text, error));
}

fn say(window: &SettingsWindow, text: &str, error: bool) {
    window.set_message(text.into());
    window.set_message_error(error);
}

fn close(shell: &Shell) {
    with_window(shell, |w| {
        let _ = w.hide();
        crate::remote::hide_password(w);
        // The next opening shows every hotkey (QA F51).
        crate::hotkeys::clear_filter(shell, w);
    });
    let errors = crate::hotkeys::register(shell);
    if !errors.is_empty() {
        shell.notice(&errors.join("; "));
    }
}

/// A service connected, disconnected or changed state.
pub(crate) fn accounts_changed(shell: &Shell) {
    with_window(shell, |w| {
        w.set_streamlabs_stored(services::has_tip_token(shell, "streamlabs"));
        w.set_streamelements_stored(services::has_tip_token(shell, "streamelements"));
    });
}

/// Token fields start empty; the stored ones only show as stored.
fn fill_accounts(shell: &Shell, w: &SettingsWindow) {
    fill_platforms(shell, w);
    w.set_kick_receive(shell.settings.borrow().kick.receive);
    w.set_twitch_client_id(services::client_id(shell).into());
    w.set_streamlabs_token("".into());
    w.set_streamelements_token("".into());
    w.set_streamlabs_stored(services::has_tip_token(shell, "streamlabs"));
    w.set_streamelements_stored(services::has_tip_token(shell, "streamelements"));
    let viewers = crate::twitch_actions::auto_shoutout(shell);
    w.set_auto_shoutout(viewers.to_string().into());
}

/// The YouTube and Kick apps; the secrets only show as stored.
fn fill_platforms(shell: &Shell, w: &SettingsWindow) {
    w.set_youtube_client_id(platforms::client_id(shell, Service::YouTube).into());
    w.set_youtube_client_secret("".into());
    w.set_kick_client_id(platforms::client_id(shell, Service::Kick).into());
    w.set_kick_client_secret("".into());
}

fn position_name(position: OverlayPosition) -> &'static str {
    match position {
        OverlayPosition::Top => "top",
        OverlayPosition::Center => "center",
        OverlayPosition::Bottom => "bottom",
    }
}

fn position_from(name: &str) -> OverlayPosition {
    match name {
        "top" => OverlayPosition::Top,
        "bottom" => OverlayPosition::Bottom,
        _ => OverlayPosition::Center,
    }
}

fn fill_overlay(shell: &Shell, w: &SettingsWindow) {
    let settings = shell.settings.borrow();
    let a = &settings.alerts;
    w.set_alerts_enabled(if a.enabled { "on" } else { "off" }.into());
    w.set_alert_shown_in(crate::selective::name(a.shown_in).into());
    w.set_alert_events(crate::alert_window::rows(a));
    w.set_alert_monitor(a.monitor_sound);
    let speech = &a.speech;
    w.set_speech_read(speech.read.key().into());
    let (voices, at) = crate::alerts::voices(shell, &speech.voice);
    w.set_speech_voices(ModelRc::from(Rc::new(VecModel::from(voices))));
    w.set_speech_voice(at as i32);
    w.set_speech_speed(speech.speed as i32);
    w.set_speech_volume((speech.volume * 100.0).round() as i32);
    w.set_speech_bits(speech.bits.to_string().into());
    w.set_speech_tips(speech.tips.to_string().into());

    let g = &settings.goal;
    w.set_goal_kind(
        match g.kind {
            GoalKind::Off => "off",
            GoalKind::Follows => "follows",
            GoalKind::Subs => "subs",
            GoalKind::Bits => "bits",
            GoalKind::Tips => "tips",
        }
        .into(),
    );
    w.set_goal_title(g.title.as_str().into());
    w.set_goal_target(g.target.to_string().into());
    w.set_goal_current(g.current.to_string().into());
    w.set_goal_position(position_name(g.position).into());
    w.set_goal_shown_in(crate::selective::name(g.shown_in).into());
}

/// Shows what the alerts' dialog changed; the switches stay as they are.
pub(crate) fn alert_looks_changed(shell: &Shell) {
    with_window(shell, |w| {
        let settings = shell.settings.borrow();
        crate::alert_window::refresh_rows(&settings.alerts, &w.get_alert_events());
    });
}

fn amount(text: &str, what: &str) -> Result<f64, String> {
    let text = text.trim().replace(',', ".");
    match text.parse::<f64>() {
        Ok(n) if n.is_finite() && n >= 0.0 => Ok(n),
        Ok(n) if n < 0.0 => Err(tr!("{0}: “{1}” can't be negative", what, text)),
        _ => Err(tr!("{0}: “{1}” is not a number", what, text)),
    }
}

/// Reads how alerts are read aloud.
fn read_speech(shell: &Shell, w: &SettingsWindow, speech: &mut SpeechSettings, bad: &mut Problems) {
    speech.read = SpeechText::from_key(&w.get_speech_read());
    if let Some(voice) = crate::alerts::voice_at(shell, w.get_speech_voice()) {
        speech.voice = voice;
    }
    speech.speed = w.get_speech_speed().max(0) as u32;
    speech.volume = w.get_speech_volume().clamp(0, 100) as f32 / 100.0;
    let bits = amount(&w.get_speech_bits(), tr!("Read aloud from so many bits"));
    speech.bits = bad.take(bits, f64::from(speech.bits)).ceil() as u32;
    let tips = amount(&w.get_speech_tips(), tr!("Read aloud from a tip of"));
    speech.tips = bad.take(tips, speech.tips);
}

/// Reads the alert and goal fields, noting each wrong one in `bad`. What
/// the page doesn't show stays as in `alerts`.
fn read_overlay(
    shell: &Shell,
    w: &SettingsWindow,
    mut alerts: AlertSettings,
    bad: &mut Problems,
) -> (AlertSettings, GoalSettings) {
    alerts.enabled = w.get_alerts_enabled() == "on";
    alerts.shown_in = crate::selective::from_name(&w.get_alert_shown_in()).unwrap_or_default();
    alerts.monitor_sound = w.get_alert_monitor();
    read_speech(shell, w, &mut alerts.speech, bad);
    crate::alert_window::read_rows(&w.get_alert_events(), &mut alerts);
    let kind = match w.get_goal_kind().as_str() {
        "follows" => GoalKind::Follows,
        "subs" => GoalKind::Subs,
        "bits" => GoalKind::Bits,
        "tips" => GoalKind::Tips,
        _ => GoalKind::Off,
    };
    let current = bad.take(amount(&w.get_goal_current(), tr!("Goal progress")), 0.0);
    let what = tr!("Goal target");
    let target = match amount(&w.get_goal_target(), what) {
        Ok(target) if kind != GoalKind::Off && target <= 0.0 => {
            bad.note(tr!("Goal target must be more than 0").into());
            target
        }
        result => bad.take(result, 0.0),
    };
    let goal = GoalSettings {
        kind,
        title: w.get_goal_title().trim().chars().take(80).collect(),
        target,
        current,
        position: position_from(&w.get_goal_position()),
        shown_in: crate::selective::from_name(&w.get_goal_shown_in()).unwrap_or_default(),
    };
    (alerts, goal)
}

/// Shows the active profile and settings anew, after another window changed
/// them.
pub(crate) fn reload(shell: &Shell) {
    with_window(shell, |w| fill(shell, w));
}

/// Fills the form from the active profile and settings.
fn fill(shell: &Shell, w: &SettingsWindow) {
    fill_collections(shell, w);
    w.set_backup_waits(crate::backup::waits().into());
    fill_accounts(shell, w);
    fill_overlay(shell, w);
    fill_audio(shell, w);
    crate::remote::fill(shell, w);
    crate::captions::fill(shell, w);
    w.set_ui_scale(shell.settings.borrow().ui_scale_percent() as i32);
    w.set_chat_text_size(shell.settings.borrow().chat_text_px().unwrap_or(0) as i32);
    themes::fill(shell, w);
    let rate = crate::live::nearest_rate(shell.settings.borrow().meter_rate);
    w.set_meter_rate(rate.to_string().into());
    let name = shell.profile_name.borrow().clone();
    let p = shell.profile.borrow();
    let profiles = shell.profiles.list();
    w.set_profile_index(index_in(&profiles, &name));
    let profiles: Vec<slint::SharedString> = profiles.into_iter().map(Into::into).collect();
    w.set_profiles(ModelRc::from(Rc::new(VecModel::from(profiles))));
    w.set_profile(name.as_str().into());
    w.set_new_profile_name("".into());

    w.set_server(p.stream.server.as_str().into());
    let all = shell.settings.borrow().settings_window.all_services;
    servers::fill(w, &p.stream);
    fill_services(w, p.stream.service.as_deref(), all);
    w.set_key("".into());
    w.set_key_stored(matches!(load_stream_key(&name), Ok(Some(_))));
    w.set_reconnect_retries(p.stream.reconnect_retries.to_string().into());
    w.set_reconnect_delay(p.stream.reconnect_delay_secs.to_string().into());
    fill_delay(w, &p.stream);
    enhanced::fill(shell, w, &p.stream.enhanced);
    w.set_encoder(
        match p.encoder.video {
            VideoEncoder::Auto => "auto",
            VideoEncoder::Nvenc => "nvenc",
            VideoEncoder::X264 => "x264",
        }
        .into(),
    );
    w.set_nvenc_available(shell.nvenc.get());
    w.set_video_bitrate(p.encoder.video_bitrate_kbps.to_string().into());
    w.set_audio_bitrate(p.encoder.audio_bitrate_kbps.to_string().into());
    w.set_keyframe(p.encoder.keyframe_secs.to_string().into());

    let folder = p.recording.folder.as_ref();
    w.set_rec_folder(
        folder
            .map_or(String::new(), |f| f.display().to_string())
            .into(),
    );
    w.set_rec_folder_default(shell.recordings_dir.display().to_string().into());
    w.set_rec_format(p.recording.format.extension().into());
    w.set_rec_codec(
        match p.recording.codec {
            FileCodec::H264 => "h264",
            FileCodec::Hevc => "hevc",
            FileCodec::Av1 => "av1",
        }
        .into(),
    );
    let (hevc, av1) = shell.file_codecs.get();
    w.set_hevc_available(hevc);
    w.set_av1_available(av1);
    w.set_rec_quality(p.recording.quality.to_string().into());
    w.set_rec_replay(p.recording.replay_secs.to_string().into());
    w.set_rec_split(split_name(p.recording.split).into());
    w.set_rec_split_minutes(p.recording.split_minutes.to_string().into());
    w.set_rec_split_mb(p.recording.split_mb.to_string().into());
    w.set_rec_tracks(p.recording.tracks.mask() as i32);
    w.set_stream_track(track_mask(p.stream.track));

    let v = &p.video;
    w.set_canvas(format!("{}x{}", v.base_width, v.base_height).into());
    w.set_output(format!("{}x{}", v.output_width, v.output_height).into());
    w.set_fps(v.fps.to_string().into());
    fill_vertical(w, &p.vertical);

    // After the encoder fields, which its hints read.
    destinations::fill(shell, w, &name, &p);
    crate::hotkeys::fill(shell, w);
}

/// The stream track's row mask for the form (bit 0: track 1).
fn track_mask(track: usize) -> i32 {
    Tracks::FIRST.with(1, false).with(track, true).mask() as i32
}

/// The stream track the form's mask picks: its lowest track, or track 1.
fn stream_track(mask: i32) -> usize {
    let tracks = Tracks::from_mask(u32::try_from(mask).unwrap_or(0));
    tracks.numbers().first().copied().unwrap_or(1)
}

/// The problems found in the form, so Save can name them all at once
/// (`docs/concept.md` §5.5). A field that can't be read keeps a valid
/// stand-in, so it isn't named a second time as out of range.
#[derive(Debug, Default)]
struct Problems(Vec<String>);

impl Problems {
    fn note(&mut self, problem: String) {
        self.0.push(problem);
    }

    /// The value, or `fallback` with the problem noted.
    fn take<T>(&mut self, result: Result<T, String>, fallback: T) -> T {
        result.unwrap_or_else(|why| {
            self.note(why);
            fallback
        })
    }

    /// `text` as a whole number, or `fallback` with the problem noted.
    fn number(&mut self, text: &str, what: &str, fallback: u32) -> u32 {
        self.take(number(text, what), fallback)
    }

    /// Nothing wrong, or every problem, one per line.
    fn check(self) -> Result<(), String> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(self.0.join("\n"))
        }
    }
}

/// Reads the form into a profile, noting each wrong field in `bad` by the
/// name the form shows.
fn read_form(w: &SettingsWindow, bad: &mut Problems) -> Profile {
    let mut p = Profile::default();
    p.stream.server = w.get_server().trim().to_owned();
    p.stream.service = chosen_service(w).map(|s| s.name.clone());
    servers::read(w, &mut p.stream);
    if let Some(problem) = chosen_service(w).and_then(|s| s.server_problem(&p.stream.server)) {
        bad.note(problem);
    }
    // In the form's order.
    let s = &mut p.stream;
    s.reconnect_retries = bad.number(
        &w.get_reconnect_retries(),
        tr!("Reconnect tries"),
        s.reconnect_retries,
    );
    s.reconnect_delay_secs = bad.number(
        &w.get_reconnect_delay(),
        tr!("Reconnect delay"),
        s.reconnect_delay_secs,
    );
    read_delay(w, s, bad);
    s.enhanced = enhanced::read(w, bad);
    p.destinations = destinations::read(bad);
    let e = &mut p.encoder;
    e.video_bitrate_kbps = bad.number(
        &w.get_video_bitrate(),
        tr!("Stream bitrate (video)"),
        e.video_bitrate_kbps,
    );
    e.audio_bitrate_kbps = bad.number(
        &w.get_audio_bitrate(),
        tr!("Stream bitrate (audio)"),
        e.audio_bitrate_kbps,
    );
    e.keyframe_secs = bad.number(&w.get_keyframe(), tr!("Keyframe interval"), e.keyframe_secs);
    let r = &mut p.recording;
    r.quality = bad.number(&w.get_rec_quality(), tr!("Recording quality"), r.quality);
    r.replay_secs = bad.number(&w.get_rec_replay(), tr!("Replay buffer"), r.replay_secs);
    read_split(w, r, bad);
    let v = &mut p.video;
    (v.base_width, v.base_height) = bad.take(
        size(&w.get_canvas(), tr!("Canvas")),
        (v.base_width, v.base_height),
    );
    (v.output_width, v.output_height) = bad.take(
        size(&w.get_output(), tr!("Output (scaled)")),
        (v.output_width, v.output_height),
    );
    v.fps = bad.number(&w.get_fps(), tr!("FPS"), v.fps);
    p.vertical = read_vertical(w, bad);
    p.encoder.video = match w.get_encoder().as_str() {
        "nvenc" => VideoEncoder::Nvenc,
        "x264" => VideoEncoder::X264,
        _ => VideoEncoder::Auto,
    };
    let folder = w.get_rec_folder().trim().to_owned();
    p.recording.folder = (!folder.is_empty()).then(|| folder.into());
    p.recording.format = if w.get_rec_format() == "mp4" {
        RecordingFormat::Mp4
    } else {
        RecordingFormat::Mkv
    };
    p.recording.codec = match w.get_rec_codec().as_str() {
        "hevc" => FileCodec::Hevc,
        "av1" => FileCodec::Av1,
        _ => FileCodec::H264,
    };
    p.recording.tracks = Tracks::from_mask(u32::try_from(w.get_rec_tracks()).unwrap_or(0));
    p.stream.track = stream_track(w.get_stream_track());
    for problem in p.problems() {
        bad.note(problem);
    }
    p
}

/// The vertical picture's fields.
fn fill_vertical(w: &SettingsWindow, v: &VerticalSettings) {
    w.set_vertical_enabled(v.enabled);
    w.set_vertical_size(format!("{}x{}", v.width, v.height).into());
    w.set_vertical_encoder(vertical_encoder_name(v.encoder).into());
    w.set_vertical_bitrate(v.video_bitrate_kbps.to_string().into());
    w.set_vertical_record(v.record);
}

fn read_vertical(w: &SettingsWindow, bad: &mut Problems) -> VerticalSettings {
    let default = VerticalSettings::default();
    let (width, height) = bad.take(
        size(&w.get_vertical_size(), tr!("Vertical size")),
        (default.width, default.height),
    );
    VerticalSettings {
        enabled: w.get_vertical_enabled(),
        width,
        height,
        video_bitrate_kbps: bad.number(
            &w.get_vertical_bitrate(),
            tr!("Vertical bitrate"),
            default.video_bitrate_kbps,
        ),
        encoder: vertical_encoder(&w.get_vertical_encoder()),
        record: w.get_vertical_record(),
    }
}

/// The form's name for the vertical picture's encoder: "main" for the one
/// under Output.
fn vertical_encoder_name(encoder: Option<VideoEncoder>) -> &'static str {
    match encoder {
        None => "main",
        Some(VideoEncoder::Auto) => "auto",
        Some(VideoEncoder::Nvenc) => "nvenc",
        Some(VideoEncoder::X264) => "x264",
    }
}

fn vertical_encoder(name: &str) -> Option<VideoEncoder> {
    match name {
        "auto" => Some(VideoEncoder::Auto),
        "nvenc" => Some(VideoEncoder::Nvenc),
        "x264" => Some(VideoEncoder::X264),
        _ => None,
    }
}

/// The stream delay fields. Off shows the usual 20 s, ready to switch on.
fn fill_delay(w: &SettingsWindow, s: &StreamSettings) {
    let secs = s.delay();
    w.set_delay_enabled(secs > 0);
    w.set_delay_secs(if secs > 0 { secs } else { 20 }.to_string().into());
    w.set_delay_preserve(s.delay_preserve);
}

/// Reads the stream delay fields; switched off, the delay is 0.
fn read_delay(w: &SettingsWindow, s: &mut StreamSettings, bad: &mut Problems) {
    s.delay_preserve = w.get_delay_preserve();
    s.delay_secs = if w.get_delay_enabled() {
        bad.take(delay_secs(&w.get_delay_secs()), 0)
    } else {
        0
    };
}

/// The form's name for a split mode.
fn split_name(mode: SplitMode) -> &'static str {
    match mode {
        SplitMode::Off => "off",
        SplitMode::Time => "time",
        SplitMode::Size => "size",
    }
}

/// Reads the file splitting fields. Only the chosen mode's field must be a
/// number; the other keeps its value if it is one.
fn read_split(w: &SettingsWindow, r: &mut RecordingSettings, bad: &mut Problems) {
    r.split = match w.get_rec_split().as_str() {
        "time" => SplitMode::Time,
        "size" => SplitMode::Size,
        _ => SplitMode::Off,
    };
    let minutes = w.get_rec_split_minutes();
    let mb = w.get_rec_split_mb();
    r.split_minutes = match r.split {
        SplitMode::Time => bad.number(&minutes, tr!("File splitting by time"), r.split_minutes),
        _ => minutes.trim().parse().unwrap_or(r.split_minutes),
    };
    r.split_mb = match r.split {
        SplitMode::Size => bad.number(&mb, tr!("File splitting by size"), r.split_mb),
        _ => mb.trim().parse().unwrap_or(r.split_mb),
    };
}

/// A switched-on delay: 1 s up to [`MAX_STREAM_DELAY_SECS`].
fn delay_secs(text: &str) -> Result<u32, String> {
    let secs = number(text, tr!("Stream delay"))?;
    if (1..=MAX_STREAM_DELAY_SECS).contains(&secs) {
        Ok(secs)
    } else {
        Err(tr!("Stream delay must be 1–{0} s", MAX_STREAM_DELAY_SECS))
    }
}

/// A whole number of 0 or more; the error names the field and says what
/// is wrong with the text.
fn number(text: &str, what: &str) -> Result<u32, String> {
    let text = text.trim();
    if let Ok(n) = text.parse() {
        return Ok(n);
    }
    Err(if text.is_empty() {
        tr!("{0}: enter a number", what)
    } else if text.parse::<i64>().is_ok_and(|n| n < 0) {
        tr!("{0}: “{1}” can't be negative", what, text)
    } else if text.parse::<i64>().is_ok() {
        tr!("{0}: “{1}” is too large", what, text)
    } else if text
        .replace(',', ".")
        .parse::<f64>()
        .is_ok_and(f64::is_finite)
    {
        tr!("{0}: “{1}” must be a whole number", what, text)
    } else {
        tr!("{0}: “{1}” is not a number", what, text)
    })
}

/// `"1920x1080"`, also with `×`, `*` or spaces.
fn size(text: &str, what: &str) -> Result<(u32, u32), String> {
    let cleaned = text.replace(['×', '*', 'X'], "x");
    cleaned
        .split_once('x')
        .and_then(|(w, h)| Some((w.trim().parse().ok()?, h.trim().parse().ok()?)))
        .ok_or_else(|| tr!("{0}: write the size like 1920x1080", what))
}

fn save(shell: &Shell) {
    let slot = shell.settings_window.borrow();
    let Some(w) = &*slot else {
        return;
    };
    let mut bad = Problems::default();
    let profile = read_form(w, &mut bad);
    let alerts = shell.settings.borrow().alerts.clone();
    let (alerts, goal) = read_overlay(shell, w, alerts, &mut bad);
    let port = bad.take(crate::remote::parse_port(&w.get_remote_port()), 0);
    if let Err(why) = bad.check() {
        return say(w, &why, true);
    }
    let name = shell.profile_name.borrow().clone();
    if let Err(err) = shell.profiles.save(&name, &profile) {
        return say(w, &tr!("Could not save the profile: {0}", err), true);
    }
    let key = w.get_key();
    if !key.is_empty() {
        if let Err(err) = store_stream_key(&name, &key) {
            return say(w, &tr!("Could not store the stream key: {0}", err), true);
        }
        w.set_key("".into());
        w.set_key_stored(true);
    }
    // Before the core hears of them: it may start one at once.
    let keys = destinations::store_keys(shell, w, &name);
    apply_profile(shell, &name, profile);

    // Hotkeys: saved now, registered when the window closes.
    {
        let mut settings = shell.settings.borrow_mut();
        crate::hotkeys::store(shell, w, &mut settings);
        settings.alerts = alerts;
        settings.goal = goal;
    }
    shell.save_settings();
    crate::alerts::update_goal(shell);
    crate::camera::hotkeys_changed(shell);
    crate::soundboard::show(shell);
    crate::giveaway::show(shell);
    crate::remote::set_port(shell, port);
    crate::captions::set_hidden(shell, &w.get_captions_hidden());
    let streaming = *shell.live.stream.borrow() != StreamState::Idle;
    let message = if streaming {
        tr!(
            "Saved profile “{0}”. Stream changes apply to the next stream.",
            name
        )
    } else {
        tr!("Saved profile “{0}”.", name)
    };
    match keys {
        Ok(()) => say(w, &message, false),
        Err(why) => say(w, &why, true),
    }
}

fn add_profile(shell: &Shell, name: &str) {
    let result = (|| {
        check_name(name)?;
        if shell.profiles.exists(name) {
            return Err(tr!("A profile “{0}” already exists", name));
        }
        let mut profile = shell.profile.borrow().clone();
        if let Some(w) = &*shell.settings_window.borrow() {
            let mut bad = Problems::default();
            profile = read_form(w, &mut bad);
            bad.check()?;
        }
        shell
            .profiles
            .save(name, &profile)
            .map_err(|e| tr!("Could not save the profile: {0}", e))
    })();
    match result {
        Ok(()) => {
            switch_profile(shell, name);
            with_window(shell, |w| {
                fill(shell, w);
                say(
                    w,
                    &tr!("Added profile “{0}” (set its stream key)", name),
                    false,
                );
            });
        }
        Err(why) => with_window(shell, |w| say(w, &why, true)),
    }
}

fn delete_profile(shell: &Shell) {
    let name = shell.profile_name.borrow().clone();
    match shell.profiles.delete(&name) {
        Ok(()) => {
            switch_profile(shell, DEFAULT_PROFILE);
            with_window(shell, |w| {
                fill(shell, w);
                say(w, &tr!("Deleted profile “{0}”", name), false);
            });
        }
        Err(err) => with_window(shell, |w| {
            say(w, &tr!("Could not delete: {0}", err), true);
        }),
    }
}

fn set_hotkey_row(shell: &Shell, index: usize, value: &str, invalid: bool) {
    if let Some(mut row) = shell.hotkey_rows.row_data(index) {
        row.value = value.into();
        row.invalid = invalid;
        shell.hotkey_rows.set_row_data(index, row);
    }
    with_window(shell, |w| say(w, "", false));
}

// --- Hotkeys ----------------------------------------------------------------------

/// The name of a key without a sign on it, from Slint's character for it.
pub(crate) fn special_key(c: char) -> Option<String> {
    Some(match c {
        '\u{F704}'..='\u{F71B}' => format!("F{}", c as u32 - 0xF704 + 1),
        '\u{F700}' => "Up".into(),
        '\u{F701}' => "Down".into(),
        '\u{F702}' => "Left".into(),
        '\u{F703}' => "Right".into(),
        '\u{F727}' => "Insert".into(),
        '\u{F729}' => "Home".into(),
        '\u{F72B}' => "End".into(),
        '\u{F72C}' => "PageUp".into(),
        '\u{F72D}' => "PageDown".into(),
        '\u{F72F}' => "ScrollLock".into(),
        '\u{F730}' => "Pause".into(),
        '\u{F731}' => "PrintScreen".into(),
        ' ' => "Space".into(),
        _ => return None,
    })
}

/// A key press in a hotkey field as an accelerator like `"Ctrl+Shift+F9"`.
/// `None` for a lone modifier; an error for keys that can't be hotkeys.
fn hotkey_from_key(
    key: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
) -> Option<Result<String, String>> {
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return Some(Err(tr!("That key can't be a hotkey").into()));
    };
    let name = match c {
        // Shift, Control, Alt, AltGr, CapsLock, right-hand variants, Meta.
        '\u{10}'..='\u{18}' => return None,
        c if c.is_ascii_alphanumeric() => c.to_ascii_uppercase().to_string(),
        c => match special_key(c) {
            Some(name) => name,
            None => {
                return Some(Err(tr!(
                    "Use letters, digits, F-keys or navigation keys for hotkeys"
                )
                .into()));
            }
        },
    };
    let solo_ok =
        name.starts_with('F') && name.len() > 1 || matches!(name.as_str(), "Pause" | "ScrollLock");
    if !(ctrl || alt || meta) && !solo_ok {
        return Some(Err(tr!(
            "Add Ctrl, Alt or Win: a plain key would be taken from your game"
        )
        .into()));
    }
    let mut text = String::new();
    for (on, part) in [
        (ctrl, "Ctrl+"),
        (alt, "Alt+"),
        (shift, "Shift+"),
        (meta, "Win+"),
    ] {
        if on {
            text.push_str(part);
        }
    }
    text.push_str(&name);
    Some(
        Accelerator::from_str(&text)
            .map(|a| a.to_string())
            .map_err(|e| tr!("Not a valid hotkey: {0}", e)),
    )
}

/// Runs one of the app's hotkey actions (scenes and quick transitions are
/// run by [`crate::hotkeys`]).
pub(crate) fn run_hotkey(shell: &Shell, action: HotkeyAction) {
    log::info!("hotkey: {}", action.label());
    let app = shell.main.global::<crate::App>();
    match action {
        HotkeyAction::ToggleStream => match *shell.live.stream.borrow() {
            StreamState::Idle => shell.commands.send(Command::StartStreaming),
            StreamState::Stopping => {}
            _ => shell.commands.send(Command::StopStreaming),
        },
        HotkeyAction::ToggleRecording => {
            if app.get_recording_stopping() {
            } else if app.get_recording() {
                shell.commands.send(Command::StopRecording);
            } else {
                shell.commands.send(Command::StartRecording);
            }
        }
        HotkeyAction::ToggleRecordingPause => {
            match pause_hotkey(
                app.get_recording(),
                app.get_recording_stopping(),
                app.get_recording_paused(),
            ) {
                Ok(Some(paused)) => shell.commands.send(Command::SetRecordingPaused(paused)),
                Ok(None) => {}
                Err(why) => shell.notice(why),
            }
        }
        HotkeyAction::SplitRecording => {
            match split_hotkey(app.get_recording(), app.get_recording_paused()) {
                Ok(()) => shell.commands.send(Command::SplitRecording),
                Err(why) => shell.notice(why),
            }
        }
        HotkeyAction::ToggleReplayBuffer => match app.get_replay_state().as_str() {
            "idle" => shell.commands.send(Command::StartReplayBuffer),
            "stopping" => {}
            _ => shell.commands.send(Command::StopReplayBuffer),
        },
        HotkeyAction::SaveReplay => shell.commands.send(Command::SaveReplay),
        HotkeyAction::PlayReplay => crate::highlights::play_or_stop(shell),
        HotkeyAction::ToggleVirtualCamera => crate::toggle_virtual_camera(shell),
        HotkeyAction::ToggleMute(channel) => crate::hotkeys::toggle_mute(shell, channel),
        HotkeyAction::ToggleMiniMode => toggle_mini(shell),
        HotkeyAction::Transition => {
            if shell.settings.borrow().studio_mode {
                shell.commands.send(Command::StudioTransition);
            } else {
                shell.notice(tr!("Transition works in studio mode"));
            }
        }
        HotkeyAction::Screenshot => shell.commands.send(Command::Screenshot),
        HotkeyAction::TwitchMarker => crate::twitch_actions::marker(shell, ""),
        HotkeyAction::TwitchClip => crate::twitch_actions::clip(shell),
        HotkeyAction::TwitchShoutout => crate::twitch_actions::shoutout_last_raider(shell),
        HotkeyAction::ToggleSceneSwitcher => crate::hotkeys::toggle_switcher(shell),
        HotkeyAction::CameraAutofocus => crate::camera::hold_autofocus(shell),
        HotkeyAction::CameraRecord => crate::camera::record(shell),
        HotkeyAction::ToggleCaptions => crate::captions::toggle(shell),
        HotkeyAction::ProjectorProgram => {
            crate::projectors::toggle(shell, ProjectorTarget::Program);
        }
        HotkeyAction::ProjectorPreview => {
            crate::projectors::toggle(shell, ProjectorTarget::Preview);
        }
        HotkeyAction::ProjectorMultiview => {
            crate::projectors::toggle(shell, ProjectorTarget::Multiview);
        }
        HotkeyAction::CloseProjectors => crate::projectors::close_all(shell),
        HotkeyAction::SpinWheel => crate::widgets::spin(shell),
        HotkeyAction::SkipAlert => crate::alerts::skip(shell),
        HotkeyAction::SkipVideo => crate::video_requests::skip(shell),
        HotkeyAction::StopSounds => crate::soundboard::stop(shell),
        HotkeyAction::GameOverlay => crate::game_overlay::toggle(shell),
        HotkeyAction::ArrangeOverlay => crate::game_overlay::arrange_in_game(shell),
        HotkeyAction::Drawing => crate::drawing::toggle(shell),
        HotkeyAction::ClearDrawing => crate::drawing::clear(shell),
        HotkeyAction::TimerToggle => crate::widgets::timers(shell, Timers::toggle),
        HotkeyAction::TimerReset => crate::widgets::timers(shell, Timers::reset),
        HotkeyAction::CounterWin => crate::widgets::count(shell, Change::Win),
        HotkeyAction::CounterLoss => crate::widgets::count(shell, Change::Loss),
        HotkeyAction::CounterReset => crate::widgets::count(shell, Change::Reset),
    }
}

/// What the pause hotkey does: `Ok(Some(paused))` sets the pause,
/// `Ok(None)` does nothing (the recording is being saved), and `Err`
/// is the notice when there is nothing to pause.
fn pause_hotkey(
    recording: bool,
    stopping: bool,
    paused: bool,
) -> Result<Option<bool>, &'static str> {
    if !recording {
        Err(tr!("Not recording"))
    } else if stopping {
        Ok(None)
    } else {
        Ok(Some(!paused))
    }
}

/// Whether the split hotkey may ask the core to split. Not recording is
/// left to the core, which says "Start recording first"; while paused no
/// keyframe comes, so the split would never happen.
fn split_hotkey(recording: bool, paused: bool) -> Result<(), &'static str> {
    if recording && paused {
        Err(tr!("Resume the recording first, then split"))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_rows_follow_the_channels() {
        assert_eq!(audio_row(AudioChannel::Desktop), 0);
        assert_eq!(audio_row(AudioChannel::Desktop2), 1);
        assert_eq!(audio_row(AudioChannel::Mic), 2);
        assert_eq!(audio_row(AudioChannel::Mic4), 5);
    }

    #[test]
    fn audio_device_rows() {
        let headset = ListItem {
            label: "Headset".into(),
            value: "{0.0.1.00000000}.{h}".into(),
        };
        let devices = [headset.clone()];
        let (labels, values, index) = device_choices(&devices, AUDIO_DEFAULT);
        assert_eq!(labels, ["Default", "Disabled", "Headset"]);
        assert_eq!(values[2], headset.value);
        assert_eq!(index, 0);
        assert_eq!(device_choices(&devices, AUDIO_DISABLED).2, 1);
        assert_eq!(device_choices(&devices, &headset.value).2, 2);
        // A saved device that is gone keeps its row, so it stays chosen.
        let (labels, values, index) = device_choices(&[], &headset.value);
        assert_eq!(labels, ["Default", "Disabled", "Unavailable device"]);
        assert_eq!((values[index].as_str(), index), (headset.value.as_str(), 2));
        // The monitoring device can't be disabled; gone, it stays chosen too.
        let (labels, _, index) = output_choices(&devices, &headset.value);
        assert_eq!(
            (labels.as_slice(), index),
            (&["Default".to_owned(), "Headset".to_owned()][..], 1)
        );
        let (labels, values, index) = output_choices(&[], &headset.value);
        assert_eq!(labels, ["Default", "Unavailable device"]);
        assert_eq!((values[index].as_str(), index), (headset.value.as_str(), 1));
    }

    #[test]
    fn track_rows() {
        assert_eq!(track_mask(1), 1);
        assert_eq!(track_mask(4), 0b1000);
        assert_eq!(track_mask(9), 0);
        for track in 1..=6 {
            assert_eq!(stream_track(track_mask(track)), track);
        }
        // Nothing picked (or nonsense) streams track 1.
        assert_eq!(stream_track(0), 1);
        assert_eq!(stream_track(-1), 1);
    }

    #[test]
    fn vertical_encoder_names() {
        for encoder in [
            None,
            Some(VideoEncoder::Auto),
            Some(VideoEncoder::Nvenc),
            Some(VideoEncoder::X264),
        ] {
            assert_eq!(vertical_encoder(vertical_encoder_name(encoder)), encoder);
        }
        assert_eq!(vertical_encoder(""), None);
    }

    #[test]
    fn keys_to_hotkeys() {
        let ok = |key: &str, ctrl, alt, shift| hotkey_from_key(key, ctrl, alt, shift, false);
        assert_eq!(
            ok("\u{F70C}", true, false, true),
            Some(Ok("Ctrl+Shift+F9".into()))
        );
        assert_eq!(ok("r", false, true, false), Some(Ok("Alt+R".into())));
        assert_eq!(
            ok("\u{F72C}", true, false, false),
            Some(Ok("Ctrl+PageUp".into()))
        );
        // F-keys and Pause may stand alone; letters may not.
        assert_eq!(ok("\u{F70E}", false, false, false), Some(Ok("F11".into())));
        assert_eq!(
            ok("\u{F730}", false, false, false),
            Some(Ok("Pause".into()))
        );
        assert!(matches!(ok("a", false, false, true), Some(Err(_))));
        // A modifier alone waits for the key.
        assert_eq!(ok("\u{11}", true, false, false), None);
        assert!(matches!(ok("§", true, false, false), Some(Err(_))));
    }

    #[test]
    fn sizes_and_numbers() {
        assert_eq!(size("1920x1080", "C"), Ok((1920, 1080)));
        assert_eq!(size(" 1280 × 720 ", "C"), Ok((1280, 720)));
        assert_eq!(size("1280X720", "C"), Ok((1280, 720)));
        assert!(size("1280", "C").is_err());
        assert!(size("1280x7.5", "C").unwrap_err().contains("1920x1080"));
        assert!(number("6k", "Bitrate").unwrap_err().contains("Bitrate"));
    }

    #[test]
    fn number_problems_say_what_is_wrong() {
        let err = |text| number(text, "Stream bitrate (video)").unwrap_err();
        assert_eq!(number(" 6000 ", "X"), Ok(6000));
        assert_eq!(err("-5"), "Stream bitrate (video): “-5” can't be negative");
        assert_eq!(err("abc"), "Stream bitrate (video): “abc” is not a number");
        assert_eq!(
            err("2.5"),
            "Stream bitrate (video): “2.5” must be a whole number"
        );
        assert_eq!(err(" "), "Stream bitrate (video): enter a number");
        assert!(err("99999999999").contains("too large"));
    }

    #[test]
    fn problems_are_collected_not_stopped_at() {
        let mut bad = Problems::default();
        assert_eq!(bad.number("abc", "Reconnect tries", 25), 25);
        assert_eq!(bad.number("-5", "Stream bitrate (video)", 6000), 6000);
        assert_eq!(bad.number("7", "Keyframe interval", 2), 7);
        assert_eq!(bad.take(size("big", "Canvas"), (1920, 1080)), (1920, 1080));
        bad.note("Keyframe interval must be 1–10 s".into());
        let all = bad.check().unwrap_err();
        let lines: Vec<&str> = all.lines().collect();
        assert_eq!(lines.len(), 4, "{all}");
        assert!(lines[0].starts_with("Reconnect tries:"));
        assert!(lines[1].starts_with("Stream bitrate (video):"));
        assert!(lines[2].starts_with("Canvas:"));
        assert_eq!(Problems::default().check(), Ok(()));
    }

    #[test]
    fn pause_and_split_hotkeys() {
        assert_eq!(pause_hotkey(false, false, false), Err("Not recording"));
        assert_eq!(pause_hotkey(true, true, false), Ok(None));
        assert_eq!(pause_hotkey(true, false, false), Ok(Some(true)));
        assert_eq!(pause_hotkey(true, false, true), Ok(Some(false)));
        assert_eq!(split_hotkey(true, false), Ok(()));
        // The core answers "Start recording first" itself.
        assert_eq!(split_hotkey(false, false), Ok(()));
        assert!(split_hotkey(true, true).unwrap_err().contains("Resume"));
    }

    #[test]
    fn stream_delays() {
        assert_eq!(delay_secs(" 20 "), Ok(20));
        assert_eq!(delay_secs("1800"), Ok(1800));
        assert!(delay_secs("0").is_err());
        assert!(delay_secs("1801").is_err());
        assert!(delay_secs("x").unwrap_err().contains("Stream delay"));
    }
}
