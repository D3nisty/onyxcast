//! Settings → Stream: the further destinations (`docs/concept.md` §5.24).
//! The list is a draft until Save, as the rest of the form; only removing
//! a stored key acts at once, as for the main one.

use std::cell::RefCell;
use std::rc::Rc;

use onyxcast_core::{
    Destination, EncoderSettings, MAX_DESTINATIONS, Picture, Profile, StreamService,
    VerticalSettings, clean_destination_name, delete_other_destination_keys, load_destination_key,
    store_destination_key, unsuitable, upload_warning,
};
use onyxcast_i18n::tr;
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{Problems, chosen_service, is_preset_server, say, stream_services, with_window};
use crate::{DestinationRow, Destinations, SettingsWindow, Shell, current_shell, defer};

/// A destination as the form has it.
struct Draft {
    destination: Destination,
    /// A key typed in and not saved yet.
    key: String,
    key_stored: bool,
}

#[derive(Default)]
struct Drafts {
    list: Vec<Draft>,
    /// The row whose form is open.
    open: Option<usize>,
    /// What the open form's service list shows after "Custom…", as indices
    /// into [`stream_services`].
    services: Vec<usize>,
}

impl Drafts {
    fn open(&mut self) -> Option<&mut Draft> {
        self.list.get_mut(self.open?)
    }
}

thread_local! {
    static DRAFTS: RefCell<Drafts> = RefCell::default();
    /// Changed in place, so a field keeps the cursor while its row's label
    /// follows what is typed.
    static ROWS: Rc<VecModel<DestinationRow>> = Rc::default();
}

/// The preset a destination was picked from.
fn service(destination: &Destination) -> Option<&'static StreamService> {
    let name = destination.service.as_deref()?;
    stream_services().iter().find(|s| s.name == name)
}

pub(super) fn connect(window: &SettingsWindow) {
    let d = window.global::<Destinations>();
    d.set_rows(ModelRc::from(ROWS.with(Rc::clone)));
    d.on_add(|| defer(|shell| with_window(shell, |w| add(shell, w))));
    d.on_remove(|i| defer(move |shell| with_window(shell, |w| remove(shell, w, i))));
    d.on_show(|i| defer(move |shell| with_window(shell, |w| show(shell, w, i))));
    d.on_set_enabled(|i, on| {
        defer(move |shell| {
            with_window(shell, |w| {
                DRAFTS.with_borrow_mut(|drafts| {
                    if let Some(draft) = at(&mut drafts.list, i) {
                        draft.destination.enabled = on;
                    }
                });
                refresh_rows(w);
            });
        });
    });
    // At once, not deferred: the next event may already read the draft.
    d.on_edited(|| {
        if let Some(shell) = current_shell() {
            with_window(&shell, edited);
        }
    });
    d.on_choose_service(|row| {
        defer(move |shell| with_window(shell, |w| choose_service(shell, w, row)));
    });
    d.on_choose_server(|i| {
        defer(move |shell| with_window(shell, |w| choose_server(shell, w, i)));
    });
    d.on_choose_picture(|vertical| {
        defer(move |shell| {
            with_window(shell, |w| {
                DRAFTS.with_borrow_mut(|drafts| {
                    if let Some(draft) = drafts.open() {
                        draft.destination.picture = if vertical {
                            Picture::Vertical
                        } else {
                            Picture::Horizontal
                        };
                    }
                });
                refresh(shell, w);
            });
        });
    });
    d.on_clear_key(|| defer(|shell| with_window(shell, |w| clear_key(shell, w))));
}

fn at<T>(list: &mut [T], i: i32) -> Option<&mut T> {
    usize::try_from(i).ok().and_then(|i| list.get_mut(i))
}

/// The active profile's list, nothing open.
pub(super) fn fill(shell: &Shell, w: &SettingsWindow, profile_name: &str, profile: &Profile) {
    let list = (profile.destinations.iter())
        .map(|d| Draft {
            destination: d.clone(),
            key: String::new(),
            key_stored: matches!(load_destination_key(profile_name, &d.id), Ok(Some(_))),
        })
        .collect();
    DRAFTS.set(Drafts {
        list,
        ..Drafts::default()
    });
    refresh(shell, w);
}

/// Shows the drafts: the rows and the open form. Also after the language,
/// the main service or "Show all services" changed.
pub(super) fn refresh(shell: &Shell, w: &SettingsWindow) {
    let all = shell.settings.borrow().settings_window.all_services;
    let profile = form_profile(w);
    let d = w.global::<Destinations>();
    DRAFTS.with_borrow_mut(|drafts| show_form(&d, drafts, all, &profile));
    refresh_rows(w);
}

fn show_form(d: &Destinations<'_>, drafts: &mut Drafts, all: bool, profile: &Profile) {
    d.set_open(drafts.open.map_or(-1, |i| i as i32));
    let Some(draft) = drafts.open() else {
        return;
    };
    let destination = &draft.destination;
    let presets = stream_services();
    let chosen = service(destination);
    let listed = StreamService::listed(presets, all, destination.service.as_deref());
    let row = chosen.and_then(|c| listed.iter().position(|&i| presets[i].name == c.name));
    let names: Vec<slint::SharedString> = std::iter::once(tr!("Custom…").into())
        .chain(listed.iter().map(|&i| presets[i].label().into()))
        .collect();
    d.set_services(ModelRc::from(Rc::new(VecModel::from(names))));
    d.set_service_index(row.map_or(0, |row| row as i32 + 1));
    let servers: Vec<slint::SharedString> = chosen
        .map(|s| s.servers.iter().map(|v| v.name.as_str().into()).collect())
        .unwrap_or_default();
    d.set_servers(ModelRc::from(Rc::new(VecModel::from(servers))));
    let server = chosen.and_then(|s| s.server_index(&destination.server));
    d.set_server_index(server.map_or(-1, |i| i as i32));
    let own = chosen.and_then(|s| s.own_server);
    d.set_own_server(own.is_some());
    let help = own.map(|own| tr!("Server and stream key: {0}", own.where_to_find()));
    d.set_server_help(help.unwrap_or_default().into());
    d.set_vertical(destination.picture == Picture::Vertical);
    let encoder = profile.encoder_for(destination.picture);
    let warning = chosen.and_then(|s| unsuitable(s.label(), &s.recommended, &encoder));
    d.set_unsuitable(warning.unwrap_or_default().into());
    d.set_name(destination.name.as_str().into());
    let unnamed = Destination {
        name: String::new(),
        ..destination.clone()
    };
    d.set_default_name(unnamed.label().into());
    d.set_server(destination.server.as_str().into());
    d.set_key(draft.key.as_str().into());
    d.set_key_stored(draft.key_stored);
    drafts.services = listed;
}

/// The rows and what is said below them.
fn refresh_rows(w: &SettingsWindow) {
    let d = w.global::<Destinations>();
    let mut profile = form_profile(w);
    let (rows, on_twitch) = DRAFTS.with_borrow(|drafts| {
        profile.destinations = drafts.list.iter().map(|d| d.destination.clone()).collect();
        let on = || drafts.list.iter().filter(|d| d.destination.enabled);
        (
            drafts.list.iter().map(row).collect::<Vec<_>>(),
            on().any(|d| is_twitch(d.destination.service.as_deref(), &d.destination.server)),
        )
    });
    d.set_vertical_off(!profile.vertical.enabled);
    d.set_can_add(rows.len() < MAX_DESTINATIONS);
    ROWS.with(|model| crate::docking::set_rows(model, rows));
    d.set_upload(upload_warning(&profile).unwrap_or_default().into());
    let main = chosen_service(w).map(|s| s.name.as_str());
    d.set_twitch(on_twitch || is_twitch(main, &w.get_server()));
}

fn row(draft: &Draft) -> DestinationRow {
    let destination = &draft.destination;
    let label = destination.label();
    let service_name = match service(destination) {
        Some(service) => service.label(),
        None => tr!("Custom server"),
    };
    let missing = if destination.server.trim().is_empty() {
        tr!("No server yet")
    } else if destination.service.is_some() && draft.key.is_empty() && !draft.key_stored {
        tr!("No stream key yet")
    } else {
        ""
    };
    let mut about = Vec::new();
    if service_name != label {
        about.push(service_name);
    }
    if destination.picture == Picture::Vertical {
        about.push(tr!("Vertical picture"));
    }
    DestinationRow {
        label: label.into(),
        service: about.join(" · ").into(),
        enabled: destination.enabled,
        missing: missing.into(),
    }
}

fn is_twitch(service: Option<&str>, server: &str) -> bool {
    service == Some("Twitch") || server.to_ascii_lowercase().contains("twitch.tv")
}

/// A profile with the form's encoder and vertical settings as far as they
/// can be read: for hints only, Save names what is wrong with them.
fn form_profile(w: &SettingsWindow) -> Profile {
    let default = Profile::default();
    let read = |text: slint::SharedString, or: u32| text.trim().parse().unwrap_or(or);
    let (encoder, vertical) = (default.encoder, default.vertical);
    Profile {
        encoder: EncoderSettings {
            video_bitrate_kbps: read(w.get_video_bitrate(), encoder.video_bitrate_kbps),
            audio_bitrate_kbps: read(w.get_audio_bitrate(), encoder.audio_bitrate_kbps),
            keyframe_secs: read(w.get_keyframe(), encoder.keyframe_secs),
            ..encoder
        },
        vertical: VerticalSettings {
            enabled: w.get_vertical_enabled(),
            video_bitrate_kbps: read(w.get_vertical_bitrate(), vertical.video_bitrate_kbps),
            ..vertical
        },
        ..Profile::default()
    }
}

fn add(shell: &Shell, w: &SettingsWindow) {
    DRAFTS.with_borrow_mut(|drafts| {
        if drafts.list.len() < MAX_DESTINATIONS {
            drafts.list.push(Draft {
                destination: Destination::new(),
                key: String::new(),
                key_stored: false,
            });
            drafts.open = Some(drafts.list.len() - 1);
        }
    });
    refresh(shell, w);
    say(
        w,
        tr!("Choose the new destination's service and enter its key; Save keeps it"),
        false,
    );
}

fn remove(shell: &Shell, w: &SettingsWindow, i: i32) {
    let gone = DRAFTS.with_borrow_mut(|drafts| {
        let i = usize::try_from(i).ok().filter(|i| *i < drafts.list.len())?;
        let gone = drafts.list.remove(i);
        drafts.open = after_removing(drafts.open, i);
        Some(gone)
    });
    refresh(shell, w);
    if let Some(gone) = gone {
        let name = gone.destination.label();
        let text = tr!("“{0}” and its stream key are removed when you save", name);
        say(w, &text, false);
    }
}

/// Which row stays open once row `gone` is removed.
fn after_removing(open: Option<usize>, gone: usize) -> Option<usize> {
    match open? {
        i if i == gone => None,
        i if i > gone => Some(i - 1),
        i => Some(i),
    }
}

/// Opens a row's form, or closes it.
fn show(shell: &Shell, w: &SettingsWindow, i: i32) {
    DRAFTS.with_borrow_mut(|drafts| {
        let i = usize::try_from(i).ok().filter(|i| *i < drafts.list.len());
        drafts.open = if drafts.open == i { None } else { i };
    });
    refresh(shell, w);
}

/// Takes over what was typed in the open form.
fn edited(w: &SettingsWindow) {
    let d = w.global::<Destinations>();
    DRAFTS.with_borrow_mut(|drafts| {
        if let Some(draft) = drafts.open() {
            draft.destination.name = d.get_name().into();
            draft.destination.server = d.get_server().into();
            draft.key = d.get_key().into();
        }
    });
    refresh_rows(w);
}

fn choose_service(shell: &Shell, w: &SettingsWindow, row: i32) {
    DRAFTS.with_borrow_mut(|drafts| {
        let picked = usize::try_from(row)
            .ok()
            .and_then(|row| row.checked_sub(1))
            .and_then(|row| drafts.services.get(row))
            .and_then(|&i| stream_services().get(i));
        if let Some(draft) = drafts.open() {
            draft.destination.service = picked.map(|s| s.name.clone());
            if let Some(service) = picked {
                draft.destination.server = server_for(service, &draft.destination.server);
            }
        }
    });
    refresh(shell, w);
}

/// The server after `service` was picked: the one entered if it can be the
/// service's, else the service's default (the main one's rules,
/// [`super::choose_service`]).
fn server_for(service: &StreamService, current: &str) -> String {
    if let Some(own) = service.own_server {
        if current.trim().is_empty() || is_preset_server(current) {
            return own.suggestion.unwrap_or_default().to_owned();
        }
        return current.to_owned();
    }
    if service.server_index(current).is_some() {
        return current.to_owned();
    }
    let default = service.default_server(onyxcast_core::utc_offset_minutes());
    (service.servers.get(default)).map_or_else(String::new, |s| s.url.clone())
}

fn choose_server(shell: &Shell, w: &SettingsWindow, i: i32) {
    DRAFTS.with_borrow_mut(|drafts| {
        let Some(draft) = drafts.open() else {
            return;
        };
        let server = service(&draft.destination)
            .zip(usize::try_from(i).ok())
            .and_then(|(service, i)| service.servers.get(i));
        if let Some(server) = server {
            draft.destination.server.clone_from(&server.url);
        }
    });
    refresh(shell, w);
}

fn clear_key(shell: &Shell, w: &SettingsWindow) {
    let profile = shell.profile_name.borrow().clone();
    let result = DRAFTS.with_borrow_mut(|drafts| {
        let Some(draft) = drafts.open() else {
            return Ok(());
        };
        store_destination_key(&profile, &draft.destination.id, "")?;
        draft.key.clear();
        draft.key_stored = false;
        Ok(())
    });
    refresh(shell, w);
    match result {
        Ok(()) => say(w, tr!("Stream key removed"), false),
        Err(err) => {
            let err: std::io::Error = err;
            say(w, &tr!("Could not remove the key: {0}", err), true);
        }
    }
}

/// The list for the profile, noting servers that can't be the chosen
/// service's. Other problems are the profile's own check to find.
pub(super) fn read(bad: &mut Problems) -> Vec<Destination> {
    DRAFTS.with_borrow(|drafts| {
        (drafts.list.iter())
            .map(|draft| {
                let mut destination = draft.destination.clone();
                destination.name = clean_destination_name(&destination.name);
                destination.server = destination.server.trim().to_owned();
                let problem = service(&destination)
                    .filter(|_| !destination.server.is_empty())
                    .and_then(|s| s.server_problem(&destination.server));
                if let Some(problem) = problem {
                    bad.note(tr!("{0}: {1}", destination.label(), problem));
                }
                destination
            })
            .collect()
    })
}

/// Stores the keys typed in, and deletes those of destinations that are no
/// longer in the saved list.
pub(super) fn store_keys(shell: &Shell, w: &SettingsWindow, profile: &str) -> Result<(), String> {
    let result = DRAFTS.with_borrow_mut(|drafts| -> std::io::Result<()> {
        for draft in drafts.list.iter_mut().filter(|d| !d.key.is_empty()) {
            store_destination_key(profile, &draft.destination.id, &draft.key)?;
            draft.key.clear();
            draft.key_stored = true;
        }
        let kept: Vec<Destination> = drafts.list.iter().map(|d| d.destination.clone()).collect();
        delete_other_destination_keys(profile, &kept)
    });
    refresh(shell, w);
    result.map_err(|err| tr!("Could not store the destinations' stream keys: {0}", err))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(service: Option<&str>, server: &str) -> Draft {
        Draft {
            destination: Destination {
                service: service.map(str::to_owned),
                server: server.into(),
                ..Destination::new()
            },
            key: String::new(),
            key_stored: false,
        }
    }

    #[test]
    fn rows_say_what_is_missing() {
        let mut d = draft(None, "");
        assert_eq!(row(&d).missing, "No server yet");
        assert_eq!(
            (row(&d).label, row(&d).service),
            ("Custom server".into(), "".into())
        );
        // A server of one's own may need no key.
        d.destination.server = "rtmp://127.0.0.1/live".into();
        assert_eq!(row(&d).missing, "");
        d.destination.name = "Studio".into();
        assert_eq!(row(&d).service, "Custom server");
        d.destination.picture = Picture::Vertical;
        assert_eq!(row(&d).service, "Custom server · Vertical picture");
        // A platform always does; a typed one counts before it is saved.
        let mut d = draft(Some("Kick"), "rtmps://x/app");
        assert_eq!(row(&d).missing, "No stream key yet");
        d.key = "typed".into();
        assert_eq!(row(&d).missing, "");
    }

    #[test]
    fn the_open_form_follows_a_removal() {
        assert_eq!(after_removing(None, 0), None);
        assert_eq!(after_removing(Some(1), 1), None);
        assert_eq!(after_removing(Some(2), 1), Some(1));
        assert_eq!(after_removing(Some(0), 1), Some(0));
    }

    #[test]
    fn a_service_brings_its_server() {
        let own = (stream_services().iter())
            .find(|s| s.own_server.is_some_and(|o| o.suggestion.is_some()))
            .expect("Kick has a usual server");
        let suggestion = own.own_server.unwrap().suggestion.unwrap();
        assert_eq!(server_for(own, ""), suggestion);
        assert_eq!(server_for(own, "rtmps://mine/app"), "rtmps://mine/app");
        // One that must be looked up drops the other's suggestion.
        let other = (stream_services().iter())
            .find(|s| s.own_server.is_some_and(|o| o.suggestion.is_none()))
            .expect("TikTok has none");
        assert_eq!(server_for(other, suggestion), "");
    }

    #[test]
    fn twitch_is_found_by_service_or_server() {
        assert!(is_twitch(Some("Twitch"), ""));
        assert!(is_twitch(
            None,
            "rtmp://ingest.global-contribute.live-video.Twitch.tv/app"
        ));
        assert!(!is_twitch(Some("Kick"), "rtmps://x"));
    }
}
