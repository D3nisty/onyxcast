//! How many people watch on Twitch (`docs/concept.md` §5.36): asked for
//! while Onyxcast streams, shown beside the live state.

use std::cell::Cell;
use std::time::Duration;

use onyxcast_core::StreamState;
use onyxcast_i18n::{integer_in, language};
use onyxcast_services::{Connection, TwitchRequest};
use slint::{Timer, TimerMode};

use crate::{App, Shell, defer};

/// Twitch itself counts anew only about once a minute.
const EVERY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct State {
    timer: Timer,
    connected: Cell<bool>,
    viewers: Cell<Option<u32>>,
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_viewers_hidden(shell.settings.borrow().twitch.hide_viewers);
    app.set_viewers(label(shell.services.viewers.viewers.get()).into());
    app.on_set_viewers_hidden(|hidden| defer(move |shell| set_hidden(shell, hidden)));
}

fn set_hidden(shell: &Shell, hidden: bool) {
    shell.settings.borrow_mut().twitch.hide_viewers = hidden;
    shell.save_settings();
    shell.each_app(|app| app.set_viewers_hidden(hidden));
    crate::game_overlay::viewers_changed(shell);
}

/// How many watch, if that is known.
pub(crate) fn count(shell: &Shell) -> Option<u32> {
    shell.services.viewers.viewers.get()
}

/// The number as the user's language writes it; empty if it isn't known.
fn label(viewers: Option<u32>) -> String {
    viewers.map_or(String::new(), |n| integer_in(language(), n.into()))
}

fn show(shell: &Shell, viewers: Option<u32>) {
    if shell.services.viewers.viewers.replace(viewers) != viewers {
        let text = label(viewers);
        shell.each_app(|app| app.set_viewers(text.as_str().into()));
        crate::game_overlay::viewers_changed(shell);
    }
}

/// The stream or the Twitch connection changed: asks only while both are up.
pub(crate) fn update(shell: &Shell) {
    let live = matches!(*shell.live.stream.borrow(), StreamState::Live { .. });
    let state = &shell.services.viewers;
    let timer = &state.timer;
    if !(live && state.connected.get()) {
        timer.stop();
        show(shell, None);
    } else if !timer.running() {
        ask(shell);
        timer.start(TimerMode::Repeated, EVERY, || defer(ask));
    }
}

fn ask(shell: &Shell) {
    (shell.services).with_twitch(|t| t.act(TwitchRequest::Viewers));
}

pub(crate) fn connection_changed(shell: &Shell, connection: &Connection) {
    let connected = matches!(connection, Connection::Connected { .. });
    shell.services.viewers.connected.set(connected);
    update(shell);
}

/// Twitch's answer; `None` while the channel isn't live there, as when the
/// stream only goes elsewhere.
pub(crate) fn counted(shell: &Shell, viewers: Option<u32>) {
    // One may still come in after the stream's end.
    if shell.services.viewers.timer.running() {
        show(shell, viewers);
        crate::report_panel::counted(shell, viewers);
    }
}

/// The language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    let text = label(shell.services.viewers.viewers.get());
    shell.each_app(|app| app.set_viewers(text.as_str().into()));
}

pub(crate) fn stop(shell: &Shell) {
    shell.services.viewers.timer.stop();
}
