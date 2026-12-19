//! The settings window (profiles, stream key, encoder, recording, video) and
//! the global hotkeys it configures (`docs/concept.md` §3.4, §5.5).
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
    DEFAULT_COLLECTION, DEFAULT_PROFILE, EncoderSettings, GoalKind, GoalSettings, HotkeyAction,
    ListItem, MAX_STREAM_DELAY_SECS, ObsAudioDevice, OverlayPosition, Profile, RecordingFormat,
    RecordingSettings, SplitMode, StreamService, StreamSettings, StreamState, Tracks, VideoEncoder,
    check_collection_name, check_name, load_stream_key, load_stream_services, obs_audio_devices,
    obs_collections, services_file, store_stream_key,
};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};

use crate::docking::{place_near_main, show, toggle_mini};
use crate::services;
use crate::{AudioDeviceRow, SettingsWindow, Shell, current_shell, defer, style_window};

// --- Profiles ---------------------------------------------------------------------

/// Makes `name` the active profile: loads it, sends it to the core and
/// remembers the choice.
pub(crate) fn switch_profile(shell: &Shell, name: &str) {
    let (profile, problem) = shell.profiles.load(name);
    if let Some(problem) = &problem {
        shell.notice(problem);
    }
    apply_profile(shell, name, profile);
    shell.settings.borrow_mut().profile = (name != DEFAULT_PROFILE).then(|| name.to_owned());
    shell.save_settings();
}

fn apply_profile(shell: &Shell, name: &str, profile: Profile) {
    shell.commands.send(Command::ApplyProfile {
        name: name.to_owned(),
        profile: Box::new(profile.clone()),
    });
    *shell.profile_name.borrow_mut() = name.to_owned();
    *shell.profile.borrow_mut() = profile;
    shell.each_app(|app| app.set_profile_name(name.into()));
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
            say(w, &format!("Scene collection “{gone}” deleted"), false);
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
        Some(name) if text.contains(&format!("“{name}”")) || text.contains("can't be deleted") =>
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

fn fill_collections(shell: &Shell, w: &SettingsWindow) {
    let current = shell.collection.borrow().clone();
    let mut names = shell.collections.list();
    if !names.contains(&current) {
        names.push(current.clone());
    }
    let names: Vec<slint::SharedString> = names.into_iter().map(Into::into).collect();
    w.set_collections(ModelRc::from(Rc::new(VecModel::from(names))));
    w.set_collection(current.as_str().into());
    let found = obs_collections();
    let labels: Vec<slint::SharedString> = found.iter().map(|c| c.name.as_str().into()).collect();
    w.set_obs_collections(ModelRc::from(Rc::new(VecModel::from(labels))));
    *shell.obs_collections.borrow_mut() = found;
}

fn add_collection(shell: &Shell, name: &str) {
    let problem = if let Err(why) = check_collection_name(name) {
        Some(why)
    } else if shell.collections.exists(name) || *shell.collection.borrow() == name {
        Some(format!("A collection called “{name}” already exists"))
    } else {
        None
    };
    with_window(shell, |w| match &problem {
        Some(why) => say(w, why, true),
        None => {
            w.set_new_collection_name("".into());
            say(
                w,
                &format!("Collection “{name}” created with one scene"),
                false,
            );
        }
    });
    if problem.is_none() {
        shell
            .commands
            .send(Command::SwitchCollection(name.to_owned()));
    }
}

fn import_obs(shell: &Shell, index: i32) {
    let Some(found) = usize::try_from(index)
        .ok()
        .and_then(|i| shell.obs_collections.borrow().get(i).cloned())
    else {
        return;
    };
    match shell.collections.import_obs(&found.path) {
        Ok(name) => {
            log::info!("imported OBS collection {} as {name}", found.path.display());
            let devices = import_obs_audio(shell, &obs_audio_devices(&found.path));
            let also = match devices {
                0 => String::new(),
                1 => " with 1 audio device".into(),
                n => format!(" with {n} audio devices"),
            };
            with_window(shell, |w| {
                fill_audio(shell, w);
                say(
                    w,
                    &format!("Imported “{}” as “{name}”{also}", found.name),
                    false,
                );
            });
            shell.commands.send(Command::SwitchCollection(name));
        }
        Err(why) => with_window(shell, |w| say(w, &why, true)),
    }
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

/// The services from libobs' `services.json`, read the first time they are
/// needed. Empty if the file is missing or broken.
fn stream_services() -> &'static [StreamService] {
    static SERVICES: OnceLock<Vec<StreamService>> = OnceLock::new();
    SERVICES.get_or_init(|| match load_stream_services(&services_file()) {
        Ok(services) => {
            log::info!("{} stream service presets", services.len());
            services
        }
        Err(why) => {
            log::warn!("no stream service presets: {why}");
            Vec::new()
        }
    })
}

/// The service chosen in the form, if it isn't "Custom".
fn chosen_service(w: &SettingsWindow) -> Option<&'static StreamService> {
    let index = usize::try_from(w.get_service_index())
        .ok()?
        .checked_sub(1)?;
    stream_services().get(index)
}

/// Fills the service list and selects `service` (custom if unknown).
fn fill_services(w: &SettingsWindow, service: Option<&str>) {
    let services = stream_services();
    let names: Vec<slint::SharedString> = std::iter::once("Custom".into())
        .chain(services.iter().map(|s| s.name.as_str().into()))
        .collect();
    w.set_services(ModelRc::from(Rc::new(VecModel::from(names))));
    let index = service.and_then(|name| services.iter().position(|s| s.name == name));
    select_service(w, index);
}

/// Shows the servers and the advice of service `index` (`None`: custom).
fn select_service(w: &SettingsWindow, index: Option<usize>) {
    let service = index.and_then(|i| stream_services().get(i));
    let index = index.filter(|_| service.is_some());
    w.set_service_index(index.map_or(0, |i| i as i32 + 1));
    let servers: Vec<slint::SharedString> = service
        .map(|s| s.servers.iter().map(|v| v.name.as_str().into()).collect())
        .unwrap_or_default();
    w.set_service_servers(ModelRc::from(Rc::new(VecModel::from(servers))));
    let server = service.and_then(|s| s.server_index(&w.get_server()));
    w.set_server_index(server.map_or(-1, |i| i as i32));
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
/// its own.
fn choose_service(w: &SettingsWindow, choice: i32) {
    let index = usize::try_from(choice).ok().and_then(|i| i.checked_sub(1));
    select_service(w, index);
    if let Some(service) = chosen_service(w)
        && w.get_server_index() < 0
    {
        let server = service.default_server(onyxcast_core::utc_offset_minutes());
        choose_server(w, i32::try_from(server).unwrap_or(0));
        let name = &service.servers[server].name;
        say(
            w,
            &format!("Server set to {name} for {}; change it above", service.name),
            false,
        );
    }
}

fn choose_server(w: &SettingsWindow, index: i32) {
    let server = chosen_service(w)
        .zip(usize::try_from(index).ok())
        .and_then(|(service, i)| service.servers.get(i));
    if let Some(server) = server {
        w.set_server(server.url.as_str().into());
        w.set_server_index(index);
    }
}

/// Clamps the encoder fields to the chosen service's limits.
fn apply_recommended(w: &SettingsWindow) {
    let Some(service) = chosen_service(w) else {
        return;
    };
    let read = || -> Result<EncoderSettings, String> {
        Ok(EncoderSettings {
            video_bitrate_kbps: number(&w.get_video_bitrate(), "Video bitrate")?,
            audio_bitrate_kbps: number(&w.get_audio_bitrate(), "Audio bitrate")?,
            keyframe_secs: number(&w.get_keyframe(), "Keyframe interval")?,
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
        &format!(
            "Applied {}'s recommended settings; Save keeps them",
            service.name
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

/// A device picker's rows: "Default", "Disabled", the devices, and the
/// saved device if it is gone (unplugged, say). Labels, values and the row
/// of `current`.
fn device_choices(devices: &[ListItem], current: &str) -> (Vec<String>, Vec<String>, usize) {
    let mut labels = vec!["Default".to_owned(), "Disabled".to_owned()];
    let mut values = vec![AUDIO_DEFAULT.to_owned(), AUDIO_DISABLED.to_owned()];
    for device in devices {
        labels.push(device.label.clone());
        values.push(device.value.clone());
    }
    let index = values.iter().position(|v| v == current).unwrap_or_else(|| {
        labels.push("Unavailable device".into());
        values.push(current.to_owned());
        values.len() - 1
    });
    (labels, values, index)
}

/// Fills every channel's picker from the last list and the settings.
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
                    label: channel.label().into(),
                    devices: ModelRc::from(Rc::new(VecModel::from(labels))),
                    index: i32::try_from(index).unwrap_or(0),
                }
            })
            .collect()
    });
    w.set_audio_devices(ModelRc::from(Rc::new(VecModel::from(rows))));
}

/// The core listed the devices.
pub(crate) fn audio_devices_listed(shell: &Shell, desktop: Vec<ListItem>, mic: Vec<ListItem>) {
    AUDIO_DEVICES.set([desktop, mic]);
    with_window(shell, |w| fill_audio(shell, w));
}

/// Applies a picked device at once and remembers it.
fn choose_audio_device(shell: &Shell, channel: AudioChannel, row: usize) {
    let current = shell.settings.borrow().audio.device(channel).to_owned();
    let (_, values, _) =
        AUDIO_DEVICES.with_borrow(|lists| device_choices(&lists[channel_slot(channel)], &current));
    let Some(device) = values.get(row).filter(|d| **d != current) else {
        return;
    };
    log::info!("{} device: {device}", channel.label());
    shell
        .settings
        .borrow_mut()
        .audio
        .set_device(channel, device);
    shell.save_settings();
    shell
        .commands
        .send(Command::SetAudioDevice(channel, device.clone()));
    with_window(shell, |w| fill_audio(shell, w));
}

// --- Window -----------------------------------------------------------------------

/// Where the settings open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scroll {
    Top,
    /// The AUDIO section, with this channel's device row in view.
    Audio(AudioChannel),
}

/// The row of `channel`'s device picker in the AUDIO section.
pub(crate) fn audio_row(channel: AudioChannel) -> usize {
    (AudioChannel::ALL.iter())
        .position(|c| *c == channel)
        .unwrap_or(0)
}

fn scroll(window: &SettingsWindow, to: Scroll) {
    match to {
        Scroll::Top => window.invoke_scroll_to_top(),
        Scroll::Audio(channel) => {
            window.invoke_scroll_to_audio(i32::try_from(audio_row(channel)).unwrap_or(0));
        }
    }
}

/// Opens the settings at the top.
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
            let own = (660.0 * scale) as i32;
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
        fill(shell, window);
        window.set_message("".into());
        scroll(window, to);
        show(shell, window);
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
    window.set_hotkeys(ModelRc::from(shell.hotkey_rows.clone()));
    window.on_choose_profile(|name| {
        defer(move |shell| {
            switch_profile(shell, &name);
            with_window(shell, |w| {
                fill(shell, w);
                say(w, &format!("Profile “{name}” is active"), false);
            });
        });
    });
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
                say(w, &format!("Deleting scene collection “{name}”…"), false);
            });
            DELETING_COLLECTION.set(Some(name.clone()));
            shell.commands.send(Command::DeleteCollection(name));
        });
    });
    window.on_import_obs(|index| defer(move |shell| import_obs(shell, index)));
    window.on_choose_audio_device(|channel, row| {
        let (Some(channel), Ok(row)) = (AudioChannel::from_key(&channel), usize::try_from(row))
        else {
            return;
        };
        defer(move |shell| choose_audio_device(shell, channel, row));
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
    window.on_apply_client_id(|id| {
        defer(move |shell| {
            let message = services::set_client_id(shell, &id);
            with_window(shell, |w| {
                w.set_twitch_client_id(services::client_id(shell).into());
                say(w, &message, false);
            });
        });
    });
    window.on_twitch_connect(|| defer(services::twitch_connect));
    window.on_twitch_disconnect(|| defer(services::twitch_disconnect));
    window.on_open_activation(|| defer(services::open_activation_page));
    window.on_set_tip_token(|service, token| {
        defer(move |shell| {
            services::set_tip_token(shell, &service, &token);
            with_window(shell, |w| {
                fill_accounts(shell, w);
                let what = if token.is_empty() {
                    "removed"
                } else {
                    "stored; connecting"
                };
                say(w, &format!("Token {what}"), false);
            });
        });
    });
    window.on_browse(|what| defer(move |shell| browse(shell, &what)));
    window.on_test_alert(|| {
        defer(|shell| {
            with_window(shell, |w| {
                let mut bad = Problems::default();
                let (alerts, _) = read_overlay(w, &mut bad);
                match bad.check() {
                    Ok(()) => {
                        crate::alerts::test(shell, &alerts);
                        say(w, "Test alert sent", false);
                    }
                    Err(why) => say(w, &why, true),
                }
            });
        });
    });
    window.on_choose_service(|index| {
        defer(move |shell| with_window(shell, |w| choose_service(w, index)));
    });
    window.on_choose_server(|index| {
        defer(move |shell| with_window(shell, |w| choose_server(w, index)));
    });
    window.on_apply_recommended(|| defer(|shell| with_window(shell, apply_recommended)));
    window.on_add_profile(|name| defer(move |shell| add_profile(shell, name.trim())));
    window.on_delete_profile(|| defer(delete_profile));
    window.on_clear_key(|| {
        defer(|shell| {
            let name = shell.profile_name.borrow().clone();
            let result = store_stream_key(&name, "");
            with_window(shell, |w| match result {
                Ok(()) => {
                    w.set_key_stored(false);
                    say(w, "Stream key removed", false);
                }
                Err(err) => say(w, &format!("Could not remove the key: {err}"), true),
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
    window.on_hotkey_filter_edited(|text| {
        if let Some(shell) = current_shell() {
            crate::hotkeys::filter(&shell, &text);
        }
    });
    window.on_save(|| defer(save));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
    Some(window)
}

/// Opens a file dialog for a path field ("alert-image", "alert-sound" or
/// "rec-folder") and puts the chosen path into it. The dialog runs on its
/// own thread so the windows keep drawing.
fn browse(shell: &Shell, what: &str) {
    let Some((current, default)) = (shell.settings_window.borrow().as_ref()).map(|w| match what {
        "alert-image" => (w.get_alert_image(), String::new()),
        "alert-sound" => (w.get_alert_sound(), String::new()),
        _ => (w.get_rec_folder(), w.get_rec_folder_default().to_string()),
    }) else {
        return;
    };
    let what = what.to_owned();
    let spawned = std::thread::Builder::new()
        .name("file-dialog".into())
        .spawn(move || {
            let current = std::path::PathBuf::from(current.trim());
            let start = if current.is_dir() {
                Some(current.as_path())
            } else {
                current.parent().filter(|p| p.is_dir())
            }
            .map(std::path::Path::to_path_buf)
            .or_else(|| Some(std::path::PathBuf::from(&default)).filter(|p| p.is_dir()));
            let mut dialog = rfd::FileDialog::new();
            if let Some(start) = start {
                dialog = dialog.set_directory(start);
            }
            let chosen = match what.as_str() {
                "alert-image" => dialog
                    .set_title("Alert image")
                    .add_filter("Images", &["png", "jpg", "jpeg", "gif", "bmp"])
                    .pick_file(),
                "alert-sound" => dialog
                    .set_title("Alert sound")
                    .add_filter("Sounds", &["mp3", "wav", "ogg", "flac", "m4a"])
                    .pick_file(),
                _ => dialog.set_title("Recording folder").pick_folder(),
            };
            let Some(path) = chosen else {
                return;
            };
            let path = path.display().to_string();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = crate::current_shell() {
                    with_window(&shell, |w| match what.as_str() {
                        "alert-image" => w.set_alert_image(path.into()),
                        "alert-sound" => w.set_alert_sound(path.into()),
                        _ => w.set_rec_folder(path.into()),
                    });
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot open the file dialog: {err}");
    }
}

fn with_window(shell: &Shell, f: impl FnOnce(&SettingsWindow)) {
    if let Some(window) = &*shell.settings_window.borrow() {
        f(window);
    }
}

fn say(window: &SettingsWindow, text: &str, error: bool) {
    window.set_message(text.into());
    window.set_message_error(error);
}

fn close(shell: &Shell) {
    with_window(shell, |w| {
        let _ = w.hide();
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
    w.set_twitch_client_id(services::client_id(shell).into());
    w.set_streamlabs_token("".into());
    w.set_streamelements_token("".into());
    w.set_streamlabs_stored(services::has_tip_token(shell, "streamlabs"));
    w.set_streamelements_stored(services::has_tip_token(shell, "streamelements"));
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
    w.set_alert_duration(a.duration_secs.to_string().into());
    w.set_alert_position(position_name(a.position).into());
    w.set_alert_follows(a.follows);
    w.set_alert_subs(a.subs);
    w.set_alert_gifts(a.gifts);
    w.set_alert_cheers(a.cheers);
    w.set_alert_raids(a.raids);
    w.set_alert_tips(a.tips);
    let path = |p: &Option<std::path::PathBuf>| {
        p.as_ref()
            .map_or_else(String::new, |p| p.display().to_string())
    };
    w.set_alert_image(path(&a.image).into());
    w.set_alert_sound(path(&a.sound).into());
    w.set_alert_volume(((a.volume * 100.0).round() as u32).to_string().into());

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
}

/// Reads the alert and goal fields, noting each wrong one in `bad`.
fn read_overlay(w: &SettingsWindow, bad: &mut Problems) -> (AlertSettings, GoalSettings) {
    let file =
        |text: slint::SharedString, what: &str| -> Result<Option<std::path::PathBuf>, String> {
            let text = text.trim().trim_matches('"');
            if text.is_empty() {
                return Ok(None);
            }
            let path = std::path::PathBuf::from(text);
            if path.is_file() {
                Ok(Some(path))
            } else {
                Err(format!("{what}: “{text}” is not a file"))
            }
        };
    let d = AlertSettings::default();
    let alerts = AlertSettings {
        enabled: w.get_alerts_enabled() == "on",
        duration_secs: bad.take(
            number(&w.get_alert_duration(), "Alert duration"),
            d.duration_secs,
        ),
        position: position_from(&w.get_alert_position()),
        image: bad.take(file(w.get_alert_image(), "Alert image"), None),
        sound: bad.take(file(w.get_alert_sound(), "Alert sound"), None),
        volume: bad
            .take(number(&w.get_alert_volume(), "Sound volume"), 75)
            .min(100) as f32
            / 100.0,
        follows: w.get_alert_follows(),
        subs: w.get_alert_subs(),
        gifts: w.get_alert_gifts(),
        cheers: w.get_alert_cheers(),
        raids: w.get_alert_raids(),
        tips: w.get_alert_tips(),
    };
    let amount = |text: slint::SharedString, what: &str| -> Result<f64, String> {
        let text = text.trim().replace(',', ".");
        match text.parse::<f64>() {
            Ok(n) if n.is_finite() && n >= 0.0 => Ok(n),
            Ok(n) if n < 0.0 => Err(format!("{what}: “{text}” can't be negative")),
            _ => Err(format!("{what}: “{text}” is not a number")),
        }
    };
    let kind = match w.get_goal_kind().as_str() {
        "follows" => GoalKind::Follows,
        "subs" => GoalKind::Subs,
        "bits" => GoalKind::Bits,
        "tips" => GoalKind::Tips,
        _ => GoalKind::Off,
    };
    let current = bad.take(amount(w.get_goal_current(), "Goal progress"), 0.0);
    let target = match amount(w.get_goal_target(), "Goal target") {
        Ok(target) if kind != GoalKind::Off && target <= 0.0 => {
            bad.note("Goal target must be more than 0".into());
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
    };
    (alerts, goal)
}

/// Fills the form from the active profile and settings.
fn fill(shell: &Shell, w: &SettingsWindow) {
    fill_collections(shell, w);
    fill_accounts(shell, w);
    fill_overlay(shell, w);
    fill_audio(shell, w);
    let rate = crate::live::nearest_rate(shell.settings.borrow().meter_rate);
    w.set_meter_rate(rate.to_string().into());
    let name = shell.profile_name.borrow().clone();
    let p = shell.profile.borrow();
    let profiles: Vec<slint::SharedString> =
        shell.profiles.list().into_iter().map(Into::into).collect();
    w.set_profiles(ModelRc::from(Rc::new(VecModel::from(profiles))));
    w.set_profile(name.as_str().into());
    w.set_new_profile_name("".into());

    w.set_server(p.stream.server.as_str().into());
    fill_services(w, p.stream.service.as_deref());
    w.set_key("".into());
    w.set_key_stored(matches!(load_stream_key(&name), Ok(Some(_))));
    w.set_reconnect_retries(p.stream.reconnect_retries.to_string().into());
    w.set_reconnect_delay(p.stream.reconnect_delay_secs.to_string().into());
    fill_delay(w, &p.stream);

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
    // In the form's order.
    let s = &mut p.stream;
    s.reconnect_retries = bad.number(
        &w.get_reconnect_retries(),
        "Reconnect tries",
        s.reconnect_retries,
    );
    s.reconnect_delay_secs = bad.number(
        &w.get_reconnect_delay(),
        "Reconnect delay",
        s.reconnect_delay_secs,
    );
    read_delay(w, s, bad);
    let e = &mut p.encoder;
    e.video_bitrate_kbps = bad.number(
        &w.get_video_bitrate(),
        "Stream bitrate (video)",
        e.video_bitrate_kbps,
    );
    e.audio_bitrate_kbps = bad.number(
        &w.get_audio_bitrate(),
        "Stream bitrate (audio)",
        e.audio_bitrate_kbps,
    );
    e.keyframe_secs = bad.number(&w.get_keyframe(), "Keyframe interval", e.keyframe_secs);
    let r = &mut p.recording;
    r.quality = bad.number(&w.get_rec_quality(), "Recording quality", r.quality);
    r.replay_secs = bad.number(&w.get_rec_replay(), "Replay buffer", r.replay_secs);
    read_split(w, r, bad);
    let v = &mut p.video;
    (v.base_width, v.base_height) = bad.take(
        size(&w.get_canvas(), "Canvas"),
        (v.base_width, v.base_height),
    );
    (v.output_width, v.output_height) = bad.take(
        size(&w.get_output(), "Output (scaled)"),
        (v.output_width, v.output_height),
    );
    v.fps = bad.number(&w.get_fps(), "FPS", v.fps);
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
    p.recording.tracks = Tracks::from_mask(u32::try_from(w.get_rec_tracks()).unwrap_or(0));
    p.stream.track = stream_track(w.get_stream_track());
    for problem in p.problems() {
        bad.note(problem);
    }
    p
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
        SplitMode::Time => bad.number(&minutes, "File splitting by time", r.split_minutes),
        _ => minutes.trim().parse().unwrap_or(r.split_minutes),
    };
    r.split_mb = match r.split {
        SplitMode::Size => bad.number(&mb, "File splitting by size", r.split_mb),
        _ => mb.trim().parse().unwrap_or(r.split_mb),
    };
}

/// A switched-on delay: 1 s up to [`MAX_STREAM_DELAY_SECS`].
fn delay_secs(text: &str) -> Result<u32, String> {
    let secs = number(text, "Stream delay")?;
    if (1..=MAX_STREAM_DELAY_SECS).contains(&secs) {
        Ok(secs)
    } else {
        Err(format!("Stream delay must be 1–{MAX_STREAM_DELAY_SECS} s"))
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
        format!("{what}: enter a number")
    } else if text.parse::<i64>().is_ok_and(|n| n < 0) {
        format!("{what}: “{text}” can't be negative")
    } else if text.parse::<i64>().is_ok() {
        format!("{what}: “{text}” is too large")
    } else if text
        .replace(',', ".")
        .parse::<f64>()
        .is_ok_and(f64::is_finite)
    {
        format!("{what}: “{text}” must be a whole number")
    } else {
        format!("{what}: “{text}” is not a number")
    })
}

/// `"1920x1080"`, also with `×`, `*` or spaces.
fn size(text: &str, what: &str) -> Result<(u32, u32), String> {
    let cleaned = text.replace(['×', '*', 'X'], "x");
    cleaned
        .split_once('x')
        .and_then(|(w, h)| Some((w.trim().parse().ok()?, h.trim().parse().ok()?)))
        .ok_or_else(|| format!("{what}: write the size like 1920x1080"))
}

fn save(shell: &Shell) {
    let slot = shell.settings_window.borrow();
    let Some(w) = &*slot else {
        return;
    };
    let mut bad = Problems::default();
    let profile = read_form(w, &mut bad);
    let (alerts, goal) = read_overlay(w, &mut bad);
    if let Err(why) = bad.check() {
        return say(w, &why, true);
    }
    let name = shell.profile_name.borrow().clone();
    if let Err(err) = shell.profiles.save(&name, &profile) {
        return say(w, &format!("Could not save the profile: {err}"), true);
    }
    let key = w.get_key();
    if !key.is_empty() {
        if let Err(err) = store_stream_key(&name, &key) {
            return say(w, &format!("Could not store the stream key: {err}"), true);
        }
        w.set_key("".into());
        w.set_key_stored(true);
    }
    apply_profile(shell, &name, profile);

    // Hotkeys: saved now, registered when the window closes.
    {
        let mut settings = shell.settings.borrow_mut();
        crate::hotkeys::store(shell, w, &mut settings.hotkeys);
        settings.alerts = alerts;
        settings.goal = goal;
    }
    shell.save_settings();
    crate::alerts::update_goal(shell);
    let streaming = *shell.live.stream.borrow() != StreamState::Idle;
    let note = if streaming {
        " Stream changes apply to the next stream."
    } else {
        ""
    };
    say(w, &format!("Saved profile “{name}”.{note}"), false);
}

fn add_profile(shell: &Shell, name: &str) {
    let result = (|| {
        check_name(name)?;
        if shell.profiles.exists(name) {
            return Err(format!("A profile “{name}” already exists"));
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
            .map_err(|e| format!("Could not save the profile: {e}"))
    })();
    match result {
        Ok(()) => {
            switch_profile(shell, name);
            with_window(shell, |w| {
                fill(shell, w);
                say(
                    w,
                    &format!("Added profile “{name}” (set its stream key)"),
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
                say(w, &format!("Deleted profile “{name}”"), false);
            });
        }
        Err(err) => with_window(shell, |w| say(w, &format!("Could not delete: {err}"), true)),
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
        return Some(Err("That key can't be a hotkey".into()));
    };
    let name = match c {
        // Shift, Control, Alt, AltGr, CapsLock, right-hand variants, Meta.
        '\u{10}'..='\u{18}' => return None,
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
        c if c.is_ascii_alphanumeric() => c.to_ascii_uppercase().to_string(),
        _ => {
            return Some(Err(
                "Use letters, digits, F-keys or navigation keys for hotkeys".into(),
            ));
        }
    };
    let solo_ok =
        name.starts_with('F') && name.len() > 1 || matches!(name.as_str(), "Pause" | "ScrollLock");
    if !(ctrl || alt || meta) && !solo_ok {
        return Some(Err(
            "Add Ctrl, Alt or Win: a plain key would be taken from your game".into(),
        ));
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
            .map_err(|e| format!("Not a valid hotkey: {e}")),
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
        HotkeyAction::ToggleVirtualCamera => crate::toggle_virtual_camera(shell),
        HotkeyAction::ToggleMute(channel) => crate::hotkeys::toggle_mute(shell, channel),
        HotkeyAction::ToggleMiniMode => toggle_mini(shell),
        HotkeyAction::Transition => {
            if shell.settings.borrow().studio_mode {
                shell.commands.send(Command::StudioTransition);
            } else {
                shell.notice("Transition works in studio mode");
            }
        }
        HotkeyAction::Screenshot => shell.commands.send(Command::Screenshot),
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
        Err("Not recording")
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
        Err("Resume the recording first, then split")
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
