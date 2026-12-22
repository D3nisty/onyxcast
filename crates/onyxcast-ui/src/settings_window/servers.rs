//! The Server list of the Stream page. For Twitch it starts with "Automatic
//! (nearest)" and shows how far away each server is (`crate::ingests`).

use std::cell::RefCell;
use std::rc::Rc;

use onyxcast_core::{ServiceServer, StreamService, StreamSettings, TWITCH};
use onyxcast_i18n::tr;
use slint::{ModelRc, SharedString, VecModel};

use super::{chosen_service, say, with_window};
use crate::{SettingsWindow, Shell, defer, ingests};

thread_local! {
    /// The servers in the list, without "Automatic".
    static ROWS: RefCell<Vec<ServiceServer>> = const { RefCell::new(Vec::new()) };
    /// The profile's servers to fall back to, kept while its server is.
    static OTHERS: RefCell<(String, Vec<String>)> = RefCell::default();
}

pub(super) fn connect(window: &SettingsWindow) {
    window.on_measure_servers(|| {
        defer(|shell| {
            ingests::measure(false);
            with_window(shell, |w| {
                w.set_servers_measuring(true);
                say(w, tr!("Measuring the way to Twitch's servers…"), false);
            });
        });
    });
}

/// Before the service list is filled: how the profile has its server.
pub(super) fn fill(w: &SettingsWindow, stream: &StreamSettings) {
    w.set_server_auto(ingests::is_automatic(stream));
    OTHERS.set((stream.server.clone(), stream.other_servers.clone()));
}

/// Shows the servers of `service` and which one is chosen.
pub(super) fn show(w: &SettingsWindow, service: Option<&StreamService>) {
    let twitch = service.is_some_and(|s| s.name == TWITCH);
    if !twitch {
        w.set_server_auto(false);
    }
    let rows = service.map(ingests::rows).unwrap_or_default();
    let labels: Vec<SharedString> = (twitch
        .then(|| tr!("Automatic (nearest)").into())
        .into_iter())
    .chain(rows.iter().map(|r| r.name.as_str().into()))
    .collect();
    let server = w.get_server();
    let index = if w.get_server_auto() {
        0
    } else {
        ingests::row_of(&rows, &server).map_or(-1, |i| i as i32 + i32::from(twitch))
    };
    w.set_service_servers(ModelRc::from(Rc::new(VecModel::from(labels))));
    w.set_server_index(index);
    w.set_servers_measurable(twitch);
    w.set_servers_measuring(twitch && ingests::is_measuring());
    w.set_server_note(note(w.get_server_auto(), &server).into());
    ROWS.set(rows);
}

/// What stands below the list: the address, or what "Automatic" means now.
fn note(auto: bool, server: &str) -> String {
    match ingests::describe(server) {
        Some(nearest) if auto => tr!("Now: {0}", nearest),
        None if auto => tr!("Not measured yet; until then {0}", server),
        _ => server.to_owned(),
    }
}

/// The user picked a row of the list.
pub(super) fn choose(w: &SettingsWindow, service: &StreamService, index: i32) {
    let twitch = service.name == TWITCH;
    if twitch && index == 0 {
        return choose_automatic(w, service);
    }
    let row = usize::try_from(index - i32::from(twitch)).ok();
    let url = ROWS.with_borrow(|rows| Some(rows.get(row?)?.url.clone()));
    if let Some(url) = url {
        w.set_server_auto(false);
        w.set_server(url.as_str().into());
        show(w, Some(service));
    }
}

/// "Automatic (nearest)": the measured one, or one near the time zone until
/// the measurement it starts is through.
pub(super) fn choose_automatic(w: &SettingsWindow, service: &StreamService) {
    w.set_server_auto(true);
    let rows = ingests::rows(service);
    if ingests::row_of(&rows, &w.get_server()).is_none() {
        let near = service.default_server(onyxcast_core::utc_offset_minutes());
        if let Some(server) = service.servers.get(near) {
            w.set_server(server.url.as_str().into());
        }
    }
    let mut stream = StreamSettings {
        server: w.get_server().into(),
        ..StreamSettings::default()
    };
    ingests::use_nearest(&mut stream);
    w.set_server(stream.server.as_str().into());
    let measured = ingests::describe(&stream.server);
    if measured.is_none() {
        ingests::measure(false);
    }
    show(w, Some(service));
    match measured {
        Some(nearest) => say(w, &tr!("Nearest server: {0}", nearest), false),
        None => say(w, tr!("Measuring the way to Twitch's servers…"), false),
    }
}

/// A measurement ended, wherever it was asked for.
pub(crate) fn measured(shell: &Shell, problem: Option<&str>) {
    with_window(shell, |w| {
        let waiting = w.get_servers_measuring();
        let Some(service) = chosen_service(w).filter(|s| s.name == TWITCH) else {
            return w.set_servers_measuring(false);
        };
        if let Some(why) = problem {
            show(w, Some(service));
            if waiting {
                say(w, &tr!("Servers not measured: {0}", why), true);
            }
        } else if w.get_server_auto() {
            // Only says something if the user is waiting for it.
            let message = (w.get_message(), w.get_message_error());
            choose_automatic(w, service);
            if !waiting {
                say(w, &message.0, message.1);
            }
        } else {
            show(w, Some(service));
            if waiting {
                say(w, tr!("Servers measured; the nearest comes first"), false);
            }
        }
    });
}

/// Reads how the server is chosen into a profile that has the server.
pub(super) fn read(w: &SettingsWindow, stream: &mut StreamSettings) {
    stream.server_auto = w.get_server_auto();
    if stream.service.as_deref() == Some(TWITCH) {
        stream.other_servers = ingests::others_than(&stream.server).unwrap_or_else(|| {
            OTHERS.with_borrow(|(server, others)| {
                if *server == stream.server {
                    others.clone()
                } else {
                    Vec::new()
                }
            })
        });
    }
}
