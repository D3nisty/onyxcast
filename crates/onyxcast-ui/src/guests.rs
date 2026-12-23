//! The Guests panel and its dialog (`docs/concept.md` §5.29): inviting
//! people by a link, changing how they come in, and removing them. The core
//! makes the links and has the sources; a link leaves this module only to
//! be copied or shown.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{Command, GuestInfo, GuestOptions, GuestQuality, GuestSound, MAX_NEW_GUESTS};
use onyxcast_i18n::tr;
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};

use crate::confirm::{self, Kind};
use crate::docking::{Host, place_near_main};
use crate::{App, GuestRow, GuestWindow, Shell, current_shell, defer, init_window};

/// How long "Invite" waits for the new guests before giving up.
const INVITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct State {
    guests: RefCell<Vec<GuestInfo>>,
    /// `App.guests`.
    rows: Rc<VecModel<GuestRow>>,
    pub(crate) window: RefCell<Option<GuestWindow>>,
    /// The guest the dialog changes, or `None` while it invites new ones.
    editing: RefCell<Option<String>>,
    names: Rc<VecModel<SharedString>>,
    /// The guests there were when "Invite" was pressed; the others are new.
    known: RefCell<Option<Vec<String>>>,
    /// Counts the invitations, so an old timeout leaves a new one alone.
    round: Cell<u32>,
}

fn row(guest: &GuestInfo) -> GuestRow {
    GuestRow {
        id: guest.id.as_str().into(),
        name: guest.name.as_str().into(),
        detail: detail(guest).into(),
        has_link: guest.link.is_some(),
    }
}

/// The line below a guest's name.
fn detail(guest: &GuestInfo) -> String {
    if guest.link.is_none() {
        tr!("No link on this PC: make a new one").into()
    } else {
        guest.scenes.join(", ")
    }
}

/// The core sent the collection's guests.
pub(crate) fn show(shell: &Shell, guests: Vec<GuestInfo>) {
    let state = &shell.guests;
    state
        .rows
        .set_vec(guests.iter().map(row).collect::<Vec<_>>());
    *state.guests.borrow_mut() = guests;

    let new: Vec<GuestRow> = match &*state.known.borrow() {
        Some(known) => new_rows(&state.guests.borrow(), known),
        None => Vec::new(),
    };
    if !new.is_empty() {
        state.known.take();
        if let Some(window) = &*state.window.borrow() {
            window.set_invited(ModelRc::new(VecModel::from(new)));
            window.set_stage(2);
        }
    }
    // The guest being changed is gone.
    let gone = (state.editing.borrow().as_ref())
        .is_some_and(|id| !state.guests.borrow().iter().any(|g| g.id == *id));
    if gone {
        close(shell);
    }
}

fn new_rows(guests: &[GuestInfo], known: &[String]) -> Vec<GuestRow> {
    (guests.iter())
        .filter(|g| !known.contains(&g.id))
        .map(row)
        .collect()
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    let guests = shell.guests.guests.borrow();
    (shell.guests.rows).set_vec(guests.iter().map(row).collect::<Vec<_>>());
}

/// A window's guest callbacks.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_guests(ModelRc::from(shell.guests.rows.clone()));
    app.on_guest_invite(|| defer(invite));
    app.on_guest_link(|id| {
        current_shell()
            .and_then(|shell| {
                let guests = shell.guests.guests.borrow();
                let link = guests.iter().find(|g| g.id == id.as_str())?.link.as_ref()?;
                Some(link.as_str().into())
            })
            .unwrap_or_default()
    });
    app.on_guest_copied(|| defer(|shell| shell.notice(tr!("Link copied"))));
    app.on_guest_edit(|id| defer(move |shell| edit(shell, &id)));
    app.on_guest_new_link(|id| defer(move |shell| ask_new_link(shell, &id)));
    app.on_guest_remove(|id| defer(move |shell| ask_remove(shell, &id)));
}

fn guest(shell: &Shell, id: &str) -> Option<GuestInfo> {
    (shell.guests.guests.borrow().iter())
        .find(|g| g.id == id)
        .cloned()
}

fn ask_new_link(shell: &Shell, id: &str) {
    let Some(guest) = guest(shell, id) else {
        return;
    };
    let new_link = move |shell: &Shell| {
        shell.commands.send(Command::NewGuestLink(guest.id));
        shell.notice(tr!("New link made: copy it and send it to the guest"));
    };
    if guest.link.is_none() {
        // Nothing that could stop working.
        return agreed(shell, new_link);
    }
    confirm::ask(
        shell,
        tr!("New link"),
        &tr!(
            "Make a new link for “{0}”? The old one stops working at once, and the guest has to open the new one.",
            guest.name
        ),
        Kind::Acts(tr!("New link")),
        new_link,
    );
}

fn ask_remove(shell: &Shell, id: &str) {
    let Some(guest) = guest(shell, id) else {
        return;
    };
    confirm::ask(
        shell,
        tr!("Remove guest"),
        &tr!(
            "Remove “{0}” from all scenes? The link stops working.",
            guest.name
        ),
        Kind::Deletes(tr!("Remove")),
        move |shell| shell.commands.send(Command::RemoveGuest(guest.id)),
    );
}

/// Runs `then` once the user knows that another service connects the
/// guests; asks the first time.
fn agreed(shell: &Shell, then: impl FnOnce(&Shell) + 'static) {
    if shell.settings.borrow().guests.accepted {
        return then(shell);
    }
    confirm::ask(
        shell,
        tr!("Guests through VDO.Ninja"),
        tr!(
            "VDO.Ninja, a free service that has nothing to do with Onyxcast, connects your guests with you.\n\nPicture and sound go encrypted from the guest's browser straight to this PC or, where that doesn't work, through a relay server of the service. The service sees your IP address and the guest's, and you two can see each other's.\n\nWhoever has a guest's link can watch that guest, so send it only to them. Tell your guests all this, and that they will be on stream. The service's own terms apply."
        ),
        Kind::Acts(tr!("I agree")),
        move |shell| {
            shell.settings.borrow_mut().guests.accepted = true;
            shell.save_settings();
            then(shell);
        },
    );
}

/// Opens the dialog for inviting guests, after asking the first time.
pub(crate) fn invite(shell: &Shell) {
    agreed(shell, |shell| {
        let options = shell.settings.borrow().guests.options;
        open(shell, None, options);
    });
}

fn edit(shell: &Shell, id: &str) {
    if let Some(guest) = guest(shell, id) {
        let options = guest.options;
        open(shell, Some(guest), options);
    }
}

fn open(shell: &Shell, guest: Option<GuestInfo>, options: GuestOptions) {
    let state = &shell.guests;
    if state.window.borrow().is_none() {
        let window = match GuestWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the guest window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_names(ModelRc::from(state.names.clone()));
        window.on_choose_count(|count| {
            if let Some(shell) = current_shell() {
                resize(&shell.guests.names, count);
            }
        });
        window.on_name_edited(|i, text| {
            if let (Some(shell), Ok(i)) = (current_shell(), usize::try_from(i)) {
                shell.guests.names.set_row_data(i, text);
            }
        });
        window.on_ok(|| defer(ok));
        window.on_close_window(|| defer(close));
        window.window().on_close_requested(|| {
            defer(close);
            CloseRequestResponse::HideWindow
        });
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (440.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (80.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    state.known.take();
    // New rows, so what was typed the last time is gone.
    state.names.set_vec(Vec::new());
    resize(&state.names, i32::from(guest.is_none()));
    if let Some(window) = &*state.window.borrow() {
        window.set_editing(guest.is_some());
        window.set_guest_name(
            (guest.as_ref())
                .map(|g| g.name.as_str())
                .unwrap_or_default()
                .into(),
        );
        window.set_stage(0);
        window.set_new_scene(false);
        window.set_invited(ModelRc::default());
        window.set_quality(index_of(&GuestQuality::ALL, options.quality));
        window.set_sound(index_of(&GuestSound::ALL, options.sound));
        window.set_hide_ip(options.hide_ip);
        crate::docking::show(shell, window);
        window.invoke_focus_keys();
    }
    *state.editing.borrow_mut() = guest.map(|g| g.id);
}

/// As many name fields as there will be guests; what is typed stays.
fn resize(names: &VecModel<SharedString>, count: i32) {
    let count = usize::try_from(count).unwrap_or(0).min(MAX_NEW_GUESTS);
    while names.row_count() > count {
        names.remove(names.row_count() - 1);
    }
    while names.row_count() < count {
        names.push(SharedString::new());
    }
}

fn index_of<T: PartialEq>(all: &[T], value: T) -> i32 {
    all.iter().position(|v| *v == value).unwrap_or(0) as i32
}

fn at<T: Copy + Default>(all: &[T], index: i32) -> T {
    (usize::try_from(index).ok())
        .and_then(|i| all.get(i))
        .copied()
        .unwrap_or_default()
}

/// The names as typed; an empty one gets a name with its number.
fn names(typed: &[SharedString]) -> Vec<String> {
    (typed.iter().enumerate())
        .map(|(i, name)| match onyxcast_core::clean_guest_name(name) {
            name if !name.is_empty() => name,
            _ if typed.len() == 1 => tr!("Guest").into(),
            _ => tr!("Guest {0}", i + 1),
        })
        .collect()
}

fn ok(shell: &Shell) {
    let state = &shell.guests;
    let Some(window) = state.window.borrow().as_ref().map(|w| w.clone_strong()) else {
        return;
    };
    if window.get_stage() != 0 {
        return;
    }
    let options = GuestOptions {
        quality: at(&GuestQuality::ALL, window.get_quality()),
        sound: at(&GuestSound::ALL, window.get_sound()),
        hide_ip: window.get_hide_ip(),
    };
    let editing = state.editing.borrow().clone();
    if let Some(id) = editing {
        shell
            .commands
            .send(Command::SetGuestOptions { id, options });
        return close(shell);
    }
    shell.settings.borrow_mut().guests.options = options;
    shell.save_settings();
    let known = (state.guests.borrow().iter())
        .map(|g| g.id.clone())
        .collect();
    *state.known.borrow_mut() = Some(known);
    let typed: Vec<SharedString> = state.names.iter().collect();
    window.set_stage(1);
    shell.commands.send(Command::AddGuests {
        names: names(&typed),
        options,
        new_scene: window.get_new_scene(),
    });
    // No new guests (it failed, with a notice): back to the form.
    let round = state.round.get().wrapping_add(1);
    state.round.set(round);
    Timer::single_shot(INVITE_TIMEOUT, move || {
        if let Some(shell) = current_shell()
            && shell.guests.round.get() == round
            && shell.guests.known.take().is_some()
            && let Some(window) = &*shell.guests.window.borrow()
        {
            window.set_stage(0);
        }
    });
}

fn close(shell: &Shell) {
    let state = &shell.guests;
    state.known.take();
    state.editing.take();
    if let Some(window) = &*state.window.borrow() {
        // The links are not kept in a window nobody sees.
        window.set_stage(0);
        window.set_invited(ModelRc::default());
        let _ = window.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str, scenes: &[&str]) -> GuestInfo {
        GuestInfo {
            id: id.into(),
            name: format!("Guest {id}"),
            link: None,
            options: GuestOptions::default(),
            scenes: scenes.iter().map(|&s| s.into()).collect(),
        }
    }

    #[test]
    fn every_guest_has_a_name() {
        let fields = VecModel::default();
        resize(&fields, 1);
        assert_eq!(names(&fields.iter().collect::<Vec<_>>()), ["Guest"]);
        fields.set_row_data(0, "Ada".into());
        resize(&fields, 4);
        fields.set_row_data(1, "  ".into());
        fields.set_row_data(2, "Bob\n".into());
        let typed: Vec<_> = fields.iter().collect();
        assert_eq!(names(&typed), ["Ada", "Guest 2", "Bob", "Guest 4"]);
        resize(&fields, 99);
        assert_eq!(fields.row_count(), MAX_NEW_GUESTS);
        resize(&fields, 0);
        assert_eq!(fields.row_count(), 0);
    }

    #[test]
    fn the_dialogs_lists_follow_the_cores() {
        for (i, quality) in GuestQuality::ALL.into_iter().enumerate() {
            assert_eq!(index_of(&GuestQuality::ALL, quality), i as i32);
            assert_eq!(at(&GuestQuality::ALL, i as i32), quality);
        }
        assert_eq!(at(&GuestSound::ALL, 0), GuestSound::Mixer);
        assert_eq!(at(&GuestSound::ALL, 2), GuestSound::Off);
        assert_eq!(at(&GuestSound::ALL, -1), GuestSound::default());
    }

    #[test]
    fn only_new_guests_show_their_links() {
        let guests = [info("a", &["One"]), info("b", &["One", "Two"])];
        let new = new_rows(&guests, &["a".to_owned()]);
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].id, "b");
        assert!(new_rows(&guests, &["a".to_owned(), "b".to_owned()]).is_empty());
    }

    #[test]
    fn a_guest_without_a_link_says_so() {
        let row = row(&info("a", &["One"]));
        assert!(!row.has_link);
        assert!(row.detail.contains("new one"));
    }
}
