//! The stream's destinations in the panels (`docs/concept.md` §5.24): a
//! line each in Controls while streaming to several, their share of the
//! Stats panel and the status line, and before going live where the stream
//! goes and whether that needs a lot of upload.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use onyxcast_core::{
    Command, DestinationInfo, DestinationState, DestinationStats, OutputStats, Profile,
    StreamState, main_destination_name, upload_warning,
};
use onyxcast_i18n::tr;
use slint::VecModel;

use crate::live::{bitrate, dropped_label};
use crate::{DestinationStatus, Shell, StatLine};

/// The part of [`crate::live::Live`] about destinations.
#[derive(Default)]
pub(crate) struct Destinations {
    pub(crate) rows: Rc<VecModel<DestinationStatus>>,
    /// As the core last sent them; empty with only the main one.
    infos: RefCell<Vec<DestinationInfo>>,
    /// The running ones' counters by id.
    traffic: RefCell<HashMap<String, Traffic>>,
}

#[derive(Default)]
struct Traffic {
    /// The byte count at the last stats event, for the bitrate.
    last_bytes: Cell<Option<(u64, Instant)>>,
    kbps: Option<f64>,
    stats: Option<OutputStats>,
}

/// The core's list changed: one started, went live, dropped, ended.
pub(crate) fn changed(shell: &Shell, infos: Vec<DestinationInfo>) {
    let own = &shell.live.destinations;
    (own.traffic.borrow_mut()).retain(|id, _| infos.iter().any(|d| d.id == *id && runs(&d.state)));
    let before = own.infos.replace(infos);
    for d in &*own.infos.borrow() {
        let failed = |d: &DestinationInfo| matches!(d.state, DestinationState::Failed(_));
        if failed(d) && !before.iter().any(|b| b.id == d.id && failed(b)) {
            crate::game_overlay::destination_ended(shell, &d.name);
        }
    }
    show(own);
    crate::game_overlay::signs_changed(shell);
}

/// The names of those that lost their connection and try again.
pub(crate) fn reconnecting(shell: &Shell) -> Vec<String> {
    (shell.live.destinations.infos.borrow().iter())
        .filter(|d| d.state == DestinationState::Reconnecting)
        .map(|d| d.name.clone())
        .collect()
}

/// The core's counters, once a second. Returns the status line's text for
/// several destinations; `None` with only one.
pub(crate) fn stats_changed(shell: &Shell, stats: &[DestinationStats]) -> Option<String> {
    let own = &shell.live.destinations;
    let now = Instant::now();
    let mut traffic = own.traffic.borrow_mut();
    for d in stats {
        let entry = traffic.entry(d.id.clone()).or_default();
        entry.kbps = bitrate(&entry.last_bytes, d.stats.total_bytes, now);
        entry.stats = Some(d.stats);
    }
    let health = health(&own.infos.borrow(), &traffic);
    drop(traffic);
    show(own);
    health
}

/// The Stats panel's lines for them.
pub(crate) fn stat_lines(shell: &Shell, stats: &[DestinationStats]) -> Vec<StatLine> {
    let traffic = shell.live.destinations.traffic.borrow();
    (stats.iter())
        .flat_map(|d| {
            let kbps = traffic.get(&d.id).and_then(|t| t.kbps);
            crate::live::output_lines(&d.name, &d.stats, kbps, true)
        })
        .collect()
}

fn show(own: &Destinations) {
    let traffic = own.traffic.borrow();
    let rows = (own.infos.borrow().iter())
        .map(|info| row(info, traffic.get(&info.id)))
        .collect();
    crate::docking::set_rows(&own.rows, rows);
}

/// "End stream", clicked: with several destinations on air it asks whether
/// all should end or only one of them.
pub(crate) fn end_stream(shell: &Shell) {
    let live = matches!(*shell.live.stream.borrow(), StreamState::Live { .. });
    let running = can_end(&shell.live.destinations.infos.borrow());
    if !live || running.len() < 2 {
        shell.commands.send(Command::StopStreaming);
        return;
    }
    let choices: Vec<String> = (running.iter())
        .map(|(_, name)| tr!("End only {0}", name))
        .collect();
    crate::confirm::ask_which(
        shell,
        tr!("End Stream"),
        tr!("You are live on several platforms. End all of them, or only one? The others go on."),
        crate::confirm::Kind::Acts(tr!("End all")),
        &choices,
        move |shell, choice| {
            let one = choice.and_then(|i| running.into_iter().nth(i));
            shell.commands.send(match one {
                Some((id, _)) => Command::StopDestination(id),
                None => Command::StopStreaming,
            });
        },
    );
}

/// The destinations that run and aren't ending yet: id and name.
fn can_end(infos: &[DestinationInfo]) -> Vec<(String, String)> {
    (infos.iter())
        .filter(|d| runs(&d.state) && d.state != DestinationState::Stopping)
        .map(|d| (d.id.clone(), d.name.clone()))
        .collect()
}

/// Whether its button stops it.
fn runs(state: &DestinationState) -> bool {
    !matches!(state, DestinationState::Off | DestinationState::Failed(_))
}

fn row(info: &DestinationInfo, traffic: Option<&Traffic>) -> DestinationStatus {
    let (state, detail) = match &info.state {
        DestinationState::Off => ("off", tr!("Off").to_owned()),
        DestinationState::Connecting => ("connecting", tr!("Connecting…").to_owned()),
        DestinationState::Live { .. } => ("live", tr!("Live").to_owned()),
        DestinationState::Reconnecting => ("reconnecting", tr!("Reconnecting…").to_owned()),
        DestinationState::Stopping => ("stopping", tr!("Stopping…").to_owned()),
        DestinationState::Failed(why) => ("failed", why.clone()),
    };
    let live = state == "live";
    let stats = traffic.and_then(|t| t.stats).filter(|_| live);
    let mut parts = vec![detail];
    if let Some(kbps) = traffic.and_then(|t| t.kbps).filter(|_| live) {
        parts.push(format!("{kbps:.0} kb/s"));
    }
    if let Some(s) = &stats {
        parts.push(dropped_label(s.dropped_frames, s.total_frames));
    }
    // In a narrow panel the line breaks between the parts, not in them.
    for part in &mut parts[1..] {
        *part = part.replace(' ', " ");
    }
    DestinationStatus {
        id: info.id.as_str().into(),
        name: info.name.as_str().into(),
        state: state.into(),
        detail: parts.join(" · ").into(),
        running: runs(&info.state),
        warn: matches!(state, "failed" | "reconnecting")
            || stats.is_some_and(|s| crate::live::drops_many(&s)),
    }
}

/// "2 of 3 live · 12024 kb/s · 0 dropped (0.0 %)": how many of those that
/// should run do, and what they send together.
fn health(infos: &[DestinationInfo], traffic: &HashMap<String, Traffic>) -> Option<String> {
    let wanted = infos
        .iter()
        .filter(|d| d.state != DestinationState::Off)
        .count();
    if wanted == 0 {
        return None;
    }
    let live: Vec<&Traffic> = infos
        .iter()
        .filter(|d| matches!(d.state, DestinationState::Live { .. }))
        .filter_map(|d| traffic.get(&d.id))
        .collect();
    let mut parts = vec![tr!("{0} of {1} live", live.len(), wanted)];
    let kbps: f64 = live.iter().filter_map(|t| t.kbps).sum();
    if kbps > 0.0 {
        parts.push(format!("{kbps:.0} kb/s"));
    }
    let sum =
        |f: fn(&OutputStats) -> u64| live.iter().filter_map(|t| t.stats.as_ref()).map(f).sum();
    parts.push(dropped_label(
        sum(|s| s.dropped_frames),
        sum(|s| s.total_frames),
    ));
    Some(parts.join(" · "))
}

// --- Before going live --------------------------------------------------------------

/// The active profile (or the language) changed: shows where "Go live"
/// sends to, if that is several places, and the upload warning.
pub(crate) fn plan_changed(shell: &Shell) {
    let (targets, warning) = plan(&shell.profile.borrow());
    let platform = platform(&shell.profile.borrow());
    shell.each_app(|app| {
        app.set_stream_platform(platform.as_str().into());
        app.set_stream_targets(targets.as_str().into());
        app.set_upload_warning(warning.as_str().into());
    });
}

/// The top bar's name for where the stream goes. Empty for Twitch alone and
/// without a server: the bar then shows the Twitch login's state.
fn platform(profile: &Profile) -> String {
    let stream = &profile.stream;
    let further = profile.stream_targets() - 1;
    let main = match stream.service.as_deref() {
        Some("Twitch") if further == 0 => return String::new(),
        Some(_) => main_destination_name(stream),
        None if stream.server.trim().is_empty() => return String::new(),
        None => tr!("Custom server").to_owned(),
    };
    if further == 0 {
        main
    } else {
        format!("{main} +{further}")
    }
}

fn plan(profile: &Profile) -> (String, String) {
    let on: Vec<&str> = (profile.destinations.iter())
        .filter(|d| d.enabled)
        .map(|d| d.label())
        .collect();
    if on.is_empty() {
        return (String::new(), String::new());
    }
    let main = main_destination_name(&profile.stream);
    let names = std::iter::once(&*main).chain(on).collect::<Vec<_>>();
    let warning = upload_warning(profile);
    (names.join(", "), warning.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use onyxcast_core::Destination;

    fn info(id: &str, state: DestinationState) -> DestinationInfo {
        DestinationInfo {
            id: id.into(),
            name: id.to_uppercase(),
            state,
        }
    }

    fn traffic(kbps: f64, dropped: u64, total: u64) -> Traffic {
        Traffic {
            last_bytes: Cell::default(),
            kbps: Some(kbps),
            stats: Some(OutputStats {
                dropped_frames: dropped,
                total_frames: total,
                ..OutputStats::default()
            }),
        }
    }

    fn live() -> DestinationState {
        DestinationState::Live {
            since: Instant::now(),
        }
    }

    #[test]
    fn only_what_runs_can_be_ended() {
        let infos = [
            info("main", live()),
            info("a", DestinationState::Off),
            info("b", DestinationState::Reconnecting),
            info("c", DestinationState::Failed("why".into())),
            info("d", DestinationState::Stopping),
        ];
        let ids: Vec<String> = can_end(&infos).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, ["main", "b"]);
    }

    #[test]
    fn the_top_bar_names_where_the_stream_goes() {
        let mut p = Profile::default();
        p.stream.service = None;
        p.stream.server = String::new();
        assert_eq!(platform(&p), "");
        p.stream.server = "rtmp://127.0.0.1/live".into();
        assert_eq!(platform(&p), "Custom server");
        p.stream.service = Some("Twitch".into());
        assert_eq!(platform(&p), "", "the login's state shows instead");
        p.destinations.push(Destination {
            enabled: true,
            ..Destination::default()
        });
        assert_eq!(platform(&p), "Twitch +1");
        p.destinations[0].enabled = false;
        p.stream.service = Some("YouTube - RTMPS".into());
        assert_eq!(platform(&p), "YouTube - RTMPS");
    }

    #[test]
    fn a_line_says_what_its_destination_does() {
        let good = row(&info("a", live()), Some(&traffic(6012.4, 0, 100)));
        assert_eq!(
            good.detail.replace(' ', " "),
            "Live · 6012 kb/s · 0 dropped (0.0 %)"
        );
        assert!(good.detail.contains("0.0 %"), "{}", good.detail);
        assert!(good.running && !good.warn);
        let bad = row(&info("a", live()), Some(&traffic(900.0, 20, 100)));
        assert!(bad.warn, "a fifth of its frames are dropped");
        let failed = row(
            &info("b", DestinationState::Failed("no such key".into())),
            None,
        );
        assert_eq!(failed.detail, "no such key");
        assert!(!failed.running && failed.warn);
        // Counters from before a dropout don't show while it reconnects.
        let back = row(
            &info("a", DestinationState::Reconnecting),
            Some(&traffic(6000.0, 0, 100)),
        );
        assert_eq!(back.detail, "Reconnecting…");
        assert!(back.running);
        assert!(!row(&info("c", DestinationState::Off), None).running);
    }

    #[test]
    fn the_status_line_sums_them_up() {
        let infos = [
            info("a", live()),
            info("b", live()),
            info("c", DestinationState::Failed("gone".into())),
            info("d", DestinationState::Off),
        ];
        let by_id = HashMap::from([
            ("a".to_owned(), traffic(6000.0, 1, 100)),
            ("b".to_owned(), traffic(6000.0, 0, 100)),
        ]);
        assert_eq!(
            health(&infos, &by_id).unwrap(),
            "2 of 3 live · 12000 kb/s · 1 dropped (0.5 %)"
        );
        assert_eq!(health(&[], &by_id), None);
    }

    #[test]
    fn the_plan_needs_several_destinations() {
        let mut profile = Profile::default();
        profile.stream.service = Some("Twitch".into());
        assert_eq!(plan(&profile), (String::new(), String::new()));
        profile.destinations = vec![Destination {
            name: "Kick".into(),
            enabled: false,
            ..Destination::new()
        }];
        assert_eq!(plan(&profile).0, "");
        profile.destinations[0].enabled = true;
        let (targets, warning) = plan(&profile);
        assert_eq!(targets, "Twitch, Kick");
        assert!(warning.contains("Mbit/s"), "{warning}");
        profile.encoder.video_bitrate_kbps = 2500;
        assert_eq!(plan(&profile).1, "");
    }
}
