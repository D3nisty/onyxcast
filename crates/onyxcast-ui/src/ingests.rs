//! Which of Twitch's servers is nearest (`docs/concept.md` §5.28), shared by
//! the Stream settings and the setup wizard: measured on a thread of its
//! own, when the user asks for it or once after the start for a profile
//! that uses "Automatic (nearest)".

use std::cell::{Cell, RefCell};
use std::time::Duration;

use onyxcast_core::{
    ServiceServer, StreamService, StreamSettings, StreamState, TWITCH, is_twitch_ingest,
};
use onyxcast_i18n::tr;
use onyxcast_services::{Ingest, nearest_ingests};

use crate::settings_window::{apply_profile, servers, stream_services};
use crate::{Shell, current_shell};

/// How many further servers a profile keeps for when its own is gone.
const OTHERS: usize = 3;
/// After the start, once everything else has settled.
const AFTER_START: Duration = Duration::from_secs(10);
/// A server this little farther away than the nearest one stays: times
/// differ from one measurement to the next.
const CLOSE_ENOUGH_MS: u32 = 8;

thread_local! {
    /// The last measurement, nearest first.
    static MEASURED: RefCell<Vec<Ingest>> = const { RefCell::new(Vec::new()) };
    static RUNNING: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn is_measuring() -> bool {
    RUNNING.get()
}

fn twitch() -> Option<&'static StreamService> {
    stream_services().iter().find(|s| s.name == TWITCH)
}

/// An address without what doesn't matter.
fn plain(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// Measures the servers; [`done`] shows the result. With `for_profile` the
/// active profile moves to the nearest server, if it is on automatic.
pub(crate) fn measure(for_profile: bool) {
    if RUNNING.replace(true) {
        return;
    }
    let built_in: Vec<(String, String)> = (twitch().into_iter())
        .flat_map(|s| &s.servers)
        .map(|s| (s.name.clone(), s.url.clone()))
        .collect();
    let spawned = std::thread::Builder::new()
        .name("ingests".into())
        .spawn(move || {
            let result = nearest_ingests(built_in, is_twitch_ingest);
            let _ = slint::invoke_from_event_loop(move || {
                RUNNING.set(false);
                if let Some(shell) = current_shell() {
                    done(&shell, result, for_profile);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot measure the servers: {err}");
        RUNNING.set(false);
    }
}

fn done(shell: &Shell, result: Result<Vec<Ingest>, String>, for_profile: bool) {
    let problem = match result {
        Ok(list) => {
            if let Some(best) = list.first() {
                let ms = best.connect_ms.unwrap_or_default();
                log::info!(
                    "{} servers measured, nearest: {} ({ms} ms)",
                    list.len(),
                    best.name
                );
            }
            MEASURED.set(list);
            None
        }
        Err(why) => {
            log::info!("the servers could not be measured: {why}");
            Some(why)
        }
    };
    if for_profile && problem.is_none() {
        move_profile(shell);
    }
    servers::measured(shell, problem.as_deref());
    crate::wizard::servers_measured(shell, problem.as_deref());
}

/// Puts the active profile on the nearest server, if it is on automatic.
/// Never during a stream, which would only notice when it reconnects.
fn move_profile(shell: &Shell) {
    let mut profile = shell.profile.borrow().clone();
    if !is_automatic(&profile.stream) || *shell.live.stream.borrow() != StreamState::Idle {
        return;
    }
    use_nearest(&mut profile.stream);
    if profile == *shell.profile.borrow() {
        return;
    }
    let name = shell.profile_name.borrow().clone();
    if let Err(err) = shell.profiles.save(&name, &profile) {
        log::warn!("cannot save the nearest server: {err}");
    }
    apply_profile(shell, &name, profile);
}

pub(crate) fn is_automatic(stream: &StreamSettings) -> bool {
    stream.server_auto && stream.service.as_deref() == Some(TWITCH)
}

/// Measures soon, if the profile's server is chosen automatically.
pub(crate) fn refresh_soon(shell: &Shell) {
    if !is_automatic(&shell.profile.borrow().stream) {
        return;
    }
    slint::Timer::single_shot(AFTER_START, || {
        let wanted = current_shell().is_some_and(|shell| {
            is_automatic(&shell.profile.borrow().stream)
                && *shell.live.stream.borrow() == StreamState::Idle
        });
        if wanted && MEASURED.with_borrow(Vec::is_empty) {
            measure(true);
        }
    });
}

/// The measured server to use: the nearest, or `current` if that is hardly
/// farther away.
fn choose<'a>(list: &'a [Ingest], current: &str) -> Option<&'a Ingest> {
    let best = list.first().filter(|s| s.connect_ms.is_some())?;
    let current = plain(current);
    let keep = list.iter().find(|s| plain(&s.url) == current).filter(|s| {
        (s.connect_ms).is_some_and(|ms| ms <= best.connect_ms.unwrap_or(0) + CLOSE_ENOUGH_MS)
    });
    Some(keep.unwrap_or(best))
}

/// The next nearest servers besides `server`.
fn others(list: &[Ingest], server: &str) -> Vec<String> {
    let server = plain(server);
    (list.iter())
        .filter(|s| s.connect_ms.is_some() && plain(&s.url) != server)
        .take(OTHERS)
        .map(|s| s.url.clone())
        .collect()
}

/// Sets the nearest server and those to fall back to; without a measurement
/// everything stays.
pub(crate) fn use_nearest(stream: &mut StreamSettings) {
    MEASURED.with_borrow(|list| {
        if let Some(best) = choose(list, &stream.server) {
            stream.server.clone_from(&best.url);
            stream.other_servers = others(list, &best.url);
        }
    });
}

/// The servers to fall back to from one the user chose, if any are measured.
pub(crate) fn others_than(server: &str) -> Option<Vec<String>> {
    MEASURED.with_borrow(|list| (!list.is_empty()).then(|| others(list, server)))
}

/// A measured server's name.
pub(crate) fn name(server: &str) -> Option<String> {
    MEASURED.with_borrow(|list| {
        let server = plain(server);
        let found = list.iter().find(|s| plain(&s.url) == server)?;
        Some(found.name.clone())
    })
}

/// The nearest server's name and time, for display.
pub(crate) fn describe(server: &str) -> Option<String> {
    MEASURED.with_borrow(|list| {
        let server = plain(server);
        let found = list.iter().find(|s| plain(&s.url) == server)?;
        Some(label(&found.name, Some(found.connect_ms)))
    })
}

/// A server's row: its name and, once measured, how far away it is.
fn label(name: &str, connect_ms: Option<Option<u32>>) -> String {
    match connect_ms {
        None => name.to_owned(),
        Some(Some(ms)) => tr!("{0} · {1} ms", name, ms),
        Some(None) => tr!("{0} · not reachable", name),
    }
}

/// The servers a service's list shows, as labels and addresses. Twitch's
/// are sorted by distance once measured.
pub(crate) fn rows(service: &StreamService) -> Vec<ServiceServer> {
    if service.name != TWITCH {
        return service.servers.clone();
    }
    MEASURED.with_borrow(|list| with_times(list, &service.servers))
}

/// The measured servers, then those of the built-in list that Twitch's own
/// one lacks.
fn with_times(list: &[Ingest], built_in: &[ServiceServer]) -> Vec<ServiceServer> {
    let known: Vec<String> = list.iter().map(|s| plain(&s.url)).collect();
    let measured = list.iter().map(|s| ServiceServer {
        name: label(&s.name, Some(s.connect_ms)),
        url: s.url.clone(),
    });
    let rest = (built_in.iter()).filter(|s| !known.contains(&plain(&s.url)));
    measured.chain(rest.cloned()).collect()
}

/// The row of the server with `url`, if it is there.
pub(crate) fn row_of(rows: &[ServiceServer], url: &str) -> Option<usize> {
    let url = plain(url);
    rows.iter().position(|s| plain(&s.url) == url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ingest(name: &str, connect_ms: Option<u32>) -> Ingest {
        Ingest {
            name: name.into(),
            url: format!(
                "rtmp://{}.contribute.live-video.net/app",
                name.to_lowercase()
            ),
            connect_ms,
        }
    }

    fn measured() -> Vec<Ingest> {
        vec![
            ingest("Frankfurt", Some(12)),
            ingest("Amsterdam", Some(17)),
            ingest("Paris", Some(25)),
            ingest("London", Some(31)),
            ingest("Oslo", Some(40)),
            ingest("Sydney", None),
        ]
    }

    #[test]
    fn the_nearest_unless_the_current_one_is_as_good() {
        let list = measured();
        let pick = |current: &str| choose(&list, current).map(|s| s.name.as_str());
        assert_eq!(pick(""), Some("Frankfurt"));
        // With the slash services.json has.
        let amsterdam = "rtmp://amsterdam.contribute.live-video.net/app/";
        assert_eq!(pick(amsterdam), Some("Amsterdam"));
        assert_eq!(pick(&list[2].url), Some("Frankfurt"));
        assert_eq!(pick(&list[5].url), Some("Frankfurt"));
        assert_eq!(choose(&[ingest("Sydney", None)], ""), None);
        assert_eq!(choose(&[], ""), None);
    }

    #[test]
    fn falls_back_to_the_next_nearest() {
        let list = measured();
        let names = |server: &str| -> Vec<String> {
            let urls = others(&list, server);
            (list.iter().filter(|s| urls.contains(&s.url)))
                .map(|s| s.name.clone())
                .collect()
        };
        assert_eq!(names(&list[0].url), ["Amsterdam", "Paris", "London"]);
        assert_eq!(names(&list[1].url), ["Frankfurt", "Paris", "London"]);
        assert_eq!(names(&list[5].url), ["Frankfurt", "Amsterdam", "Paris"]);
    }

    #[test]
    fn lists_times_and_what_is_not_measured() {
        let built_in = [
            ServiceServer {
                name: "Europe (Frankfurt)".into(),
                url: "rtmp://frankfurt.contribute.live-video.net/app/".into(),
            },
            ServiceServer {
                name: "US West".into(),
                url: "rtmp://pdx.contribute.live-video.net/app/".into(),
            },
        ];
        let rows = with_times(&measured(), &built_in);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names[0], "Frankfurt · 12 ms");
        assert_eq!(names[5], "Sydney · not reachable");
        assert_eq!(names[6..], ["US West"]);
        assert_eq!(row_of(&rows, &built_in[0].url), Some(0));
        assert_eq!(row_of(&rows, "rtmp://elsewhere/app"), None);
        // Before a measurement: just the list.
        assert_eq!(with_times(&[], &built_in), built_in);
    }
}
