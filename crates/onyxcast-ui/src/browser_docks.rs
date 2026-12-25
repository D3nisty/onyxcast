//! Browser docks (`docs/concept.md` §5.15): web pages as panels, e.g. a
//! chat popout or an activity feed. Each is a [`PanelId::Browser`] that
//! docks, tabs and floats like any panel. The core runs its page (a private
//! browser source) and renders it into a native view placed over the
//! panel's page area, in whichever window shows the panel; the mouse and
//! keyboard reach the area's TouchArea through the view and are passed on
//! as in the Interact window.
//!
//! The docks themselves (name and address) are kept in `settings.toml`;
//! addresses are never logged, since they may carry a token.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{BrowserDockSettings, BrowserPage, Command, NativeView, plural};
use onyxcast_i18n::{tr, trn};
use slint::{CloseRequestResponse, ComponentHandle, Model, Timer, VecModel};

use crate::dock::PanelId;
use crate::docking::{self, Host, place_near_main};
use crate::interact::{self, Pointer};
use crate::{
    App, BrowserDockData, BrowserDockWindow, Shell, current_shell, defer, init_window,
    native_handle,
};

/// The slots of the pages for other people's channels (§5.43): the two
/// players and Twitch's own chat. They are pages in a view as the docks have
/// them, but in panels of their own. No dock gets that far.
pub(crate) const PLAYER: usize = 1_000_000;
pub(crate) const SECOND: usize = PLAYER + 1;
pub(crate) const POINTS: usize = PLAYER + 2;
/// Their panels, and the core's names for them; docks' ids have no spaces.
const WATCHED: [(usize, PanelId, &str); 3] = [
    (PLAYER, PanelId::WatchPlayer, "twitch player"),
    (SECOND, PanelId::WatchPlayer, "second twitch player"),
    (POINTS, PanelId::WatchChat, "twitch chat"),
];

fn is_watched(slot: usize) -> bool {
    WATCHED.iter().any(|(s, ..)| *s == slot)
}

/// A rect in a window's client area, in physical pixels.
type PixelRect = (i32, i32, i32, i32);

/// A dock's page view.
struct View {
    view: NativeView,
    host: Host,
    size: (i32, i32),
    /// Whether the core renders it, as last sent.
    enabled: bool,
    /// The address it was last given.
    url: String,
}

#[derive(Default)]
pub(crate) struct BrowserDocks {
    /// `App.browser-docks`, by slot. A deleted dock's row stays (empty).
    pub(crate) rows: Rc<VecModel<BrowserDockData>>,
    views: RefCell<HashMap<usize, View>>,
    /// The page area each dock's panel last reported, and in which window.
    rects: RefCell<HashMap<usize, (Host, PixelRect)>>,
    /// Views of deleted docks, kept until the core has shut down: it may
    /// still render into them for a moment.
    retired: RefCell<Vec<NativeView>>,
    /// Attempts to find a window's native handle (it comes a moment after
    /// the window opens).
    retries: Cell<u32>,
    pointers: RefCell<HashMap<usize, Rc<Pointer>>>,
    pub(crate) window: RefCell<Option<BrowserDockWindow>>,
    /// The dock the dialog changes, or `None` for a new one.
    editing: Cell<Option<usize>>,
}

impl BrowserDocks {
    /// Registers the saved docks as panels and reads their addresses from
    /// the Credential Manager. Must run before any layout is loaded, so
    /// layouts find them. An address still in `settings.toml` (saved by an
    /// older version) moves to the Credential Manager; returns whether one
    /// did, so the settings are saved without it.
    pub(crate) fn load(saved: &mut [BrowserDockSettings]) -> (Self, bool) {
        let docks = Self::default();
        let mut moved = false;
        for dock in saved.iter_mut().filter(|d| !d.id.is_empty()) {
            if dock.url.is_empty() {
                dock.url = load_url(&dock.id);
            } else {
                moved |= store_url(&dock.id, &dock.url);
            }
            docks.set_row(PanelId::register_browser(&dock.id, &dock.title), dock);
        }
        (docks, moved)
    }

    fn set_row(&self, panel: PanelId, dock: &BrowserDockSettings) {
        let Some(slot) = panel.extra_slot() else {
            return;
        };
        while self.rows.row_count() <= slot {
            self.rows.push(BrowserDockData::default());
        }
        self.rows.set_row_data(
            slot,
            BrowserDockData {
                title: dock.title.as_str().into(),
                host: page_host(&dock.url).into(),
            },
        );
    }
}

/// What the main window may show of a dock's address (edit mode's
/// placeholder, screen readers): only its host, without user, password,
/// port, path, query or fragment, which can carry tokens (§5.15). An
/// address without a host shows only its kind ("data: page", "Local file").
/// Empty for no address.
fn page_host(url: &str) -> String {
    let url = url.trim();
    if url.is_empty() {
        return String::new();
    }
    let Some((scheme, rest)) = url
        .split_once(':')
        .filter(|_| onyxcast_core::has_scheme(url))
    else {
        // Not loadable as it is; at most the part before the first path.
        return host_of(url);
    };
    let scheme = scheme.to_ascii_lowercase();
    match rest.strip_prefix("//") {
        Some(rest) => match host_of(rest) {
            host if !host.is_empty() => host,
            _ if scheme == "file" => tr!("Local file").to_owned(),
            _ => tr!("{0}: page", scheme),
        },
        None => tr!("{0}: page", scheme),
    }
}

/// The host at the start of `authority` (what follows `scheme://`).
fn host_of(authority: &str) -> String {
    let authority = authority
        .split(['/', '?', '#', '\\'])
        .next()
        .unwrap_or_default();
    // Without "user:password@".
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    // Without the port; an IPv6 address keeps its brackets.
    let host = match host.strip_prefix('[') {
        Some(v6) => v6
            .split_once(']')
            .map_or(host, |(ip, _)| &host[..ip.len() + 2]),
        None => host.split(':').next().unwrap_or_default(),
    };
    host.to_ascii_lowercase()
}

/// Where a dock's address is kept in the Windows Credential Manager.
fn url_target(id: &str) -> String {
    format!("Onyxcast/browser-dock/{id}")
}

/// A dock's address, or empty if none is stored (or it can't be read).
fn load_url(id: &str) -> String {
    onyxcast_core::load_secret(&url_target(id))
        .unwrap_or_else(|err| {
            log::warn!("cannot read the address of browser dock {id}: {err}");
            None
        })
        .unwrap_or_default()
}

/// Stores a dock's address (an empty one deletes it); returns whether it
/// worked. Only the error is logged, never the address.
fn store_url(id: &str, url: &str) -> bool {
    match onyxcast_core::store_secret(&url_target(id), url) {
        Ok(()) => true,
        Err(err) => {
            log::warn!("cannot store the address of browser dock {id}: {err}");
            false
        }
    }
}

/// The saved dock behind a slot.
fn settings_of(shell: &Shell, slot: usize) -> Option<BrowserDockSettings> {
    let id = PanelId::from_browser_slot(slot)?.extra_id()?;
    (shell.settings.borrow().browser_docks.iter())
        .find(|d| d.id == id)
        .cloned()
}

/// The core's id of the page in a slot.
fn id_of(slot: usize) -> Option<String> {
    if let Some((.., id)) = WATCHED.iter().find(|(s, ..)| *s == slot) {
        return Some((*id).to_owned());
    }
    PanelId::from_browser_slot(slot)?.extra_id()
}

/// What the core shows in a slot; `None`: nothing (any more).
fn page_of(shell: &Shell, slot: usize) -> Option<BrowserPage> {
    if is_watched(slot) {
        let page = crate::watch::page(shell, slot)?;
        let zoom = zoom(shell, onyxcast_core::DEFAULT_DOCK_ZOOM);
        return Some(BrowserPage { zoom, ..page });
    }
    settings_of(shell, slot).map(|dock| page(shell, &dock))
}

/// The page's CSS zoom: the UI's scale in quarter steps (so at 100 % pages
/// are as big as the rest of the app), times the dock's own zoom.
fn zoom(shell: &Shell, percent: u32) -> f64 {
    let scale = f64::from(shell.main.window().scale_factor());
    page_zoom(scale, percent)
}

/// What the core shows for a dock.
fn page(shell: &Shell, dock: &BrowserDockSettings) -> BrowserPage {
    BrowserPage {
        url: dock.url.clone(),
        zoom: zoom(shell, dock.zoom),
        css: dock.css.clone(),
    }
}

fn page_zoom(scale: f64, percent: u32) -> f64 {
    let scale = ((scale * 4.0).round() / 4.0).max(0.25);
    let percent = percent.clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]);
    // Two decimals: a 110 % zoom at 150 % scale is 1.65.
    (scale * f64::from(percent)).round() / 100.0
}

/// A dock's zoom steps in percent, as in web browsers.
const ZOOM_STEPS: [u32; 15] = [
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300,
];

/// The next zoom step smaller (`by` < 0) or bigger (`by` > 0) than
/// `percent`, or 100 % for `by` = 0.
fn step_zoom(percent: u32, by: i32) -> u32 {
    match by.signum() {
        0 => onyxcast_core::DEFAULT_DOCK_ZOOM,
        -1 => (ZOOM_STEPS.iter().rev())
            .find(|&&s| s < percent)
            .copied()
            .unwrap_or(ZOOM_STEPS[0]),
        _ => (ZOOM_STEPS.iter())
            .find(|&&s| s > percent)
            .copied()
            .unwrap_or(ZOOM_STEPS[ZOOM_STEPS.len() - 1]),
    }
}

/// Shows `percent` in the dialog.
fn show_zoom(window: &BrowserDockWindow, percent: u32) {
    window.set_zoom_percent(i32::try_from(percent).unwrap_or(100));
    window.set_zoom_min(percent <= ZOOM_STEPS[0]);
    window.set_zoom_max(percent >= ZOOM_STEPS[ZOOM_STEPS.len() - 1]);
}

/// An address as typed, made loadable: "https://" is added only when there
/// is no scheme (`example.com/x`, `localhost:8080`); `data:`, `about:`,
/// `file:` and the like stay as they are.
fn normalize_url(url: &str) -> String {
    let url = url.trim();
    if url.is_empty() || onyxcast_core::has_scheme(url) {
        url.to_owned()
    } else if is_this_pc(url) {
        // Local servers (overlay tools) rarely have a certificate.
        format!("http://{url}")
    } else {
        format!("https://{url}")
    }
}

/// Whether an address without a scheme points at this PC.
fn is_this_pc(url: &str) -> bool {
    let host = url.split([':', '/', '?', '#']).next().unwrap_or_default();
    url.starts_with("[::1]") || host.eq_ignore_ascii_case("localhost") || host.starts_with("127.")
}

/// Whether an OBS dock id can be ours too (a credential and panel key
/// part): OBS' UUIDs are hex digits and dashes.
fn plain_id(uuid: &str) -> bool {
    !uuid.is_empty() && (uuid.chars()).all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// A new dock id, unique among `taken`: a random (version 4) UUID written
/// as OBS writes its browser docks' uuids, 32 lowercase hex digits without
/// braces or dashes, since an export hands our id to OBS as its uuid.
/// Docks made by older versions keep their short ids.
fn new_id(taken: &[BrowserDockSettings]) -> String {
    loop {
        let id = random_uuid();
        if !taken.iter().any(|d| d.id == id) {
            return id;
        }
    }
}

/// 128 random bits as a version 4 UUID in OBS' form (see [`new_id`]).
/// The bits come from std's randomly keyed hasher, fed the time and a
/// counter, so no two calls give the same id.
fn random_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let half = |part: u8| {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u8(part);
        hasher.write_u64(call);
        hasher.write_u128(nanos);
        hasher.finish()
    };
    let mut bits = (u128::from(half(0)) << 64) | u128::from(half(1));
    // Version 4 (random) and the RFC 4122 variant, as any UUID generator.
    bits = (bits & !(0xF << 76)) | (0x4 << 76);
    bits = (bits & !(0x3 << 62)) | (0x2 << 62);
    format!("{bits:032x}")
}

/// Whether `id` has the form of OBS' dock uuids that [`new_id`] makes.
#[cfg(test)]
fn is_obs_uuid(id: &str) -> bool {
    id.len() == 32 && id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

// --- Views ------------------------------------------------------------------------

/// Puts every dock's view where its panel is, makes the page the first
/// time a dock is seen, and renders only what can be seen.
pub(crate) fn update(shell: &Shell) {
    let docks = &shell.browser_docks;
    let Ok(mut views) = docks.views.try_borrow_mut() else {
        defer(update);
        return;
    };
    for (slot, ..) in WATCHED {
        update_watched(shell, &mut views, slot);
    }
    let mut waiting = false;
    let docked = (PanelId::all().into_iter()).filter_map(|panel| match panel {
        PanelId::Browser(_) => Some((panel, panel.extra_slot()?)),
        _ => None,
    });
    let watched = WATCHED.iter().map(|&(slot, panel, _)| (panel, slot));
    for (panel, slot) in watched.chain(docked) {
        let host = if crate::watch::is_full(shell, slot) {
            Some(Host::Full)
        } else {
            docking::native_view_host(shell, panel)
        };
        let rect = host.and_then(|host| {
            let (at, rect) = docks.rects.borrow().get(&slot).copied()?;
            (at == host && rect.2 > 0 && rect.3 > 0).then_some((host, rect))
        });
        let Some((host, (x, y, width, height))) = rect else {
            if let Some(view) = views.get_mut(&slot) {
                hide(shell, slot, view);
            }
            continue;
        };
        let Some(handle) = docking::host_handle(shell, host) else {
            waiting = true;
            continue;
        };
        if let std::collections::hash_map::Entry::Vacant(entry) = views.entry(slot) {
            let (Some(id), Some(page)) = (id_of(slot), page_of(shell, slot)) else {
                continue;
            };
            let view = match NativeView::new(handle) {
                Ok(view) => view,
                Err(err) => {
                    log::error!("cannot create a browser dock view: {err}");
                    continue;
                }
            };
            let url = page.url.clone();
            shell.commands.send(Command::AttachBrowserDock {
                page,
                id,
                window: view.handle(),
                width: width as u32,
                height: height as u32,
            });
            entry.insert(View {
                view,
                host,
                size: (width, height),
                enabled: true,
                url,
            });
        }
        let Some(view) = views.get_mut(&slot) else {
            continue;
        };
        if view.host != host {
            match view.view.set_parent(handle) {
                Ok(()) => view.host = host,
                Err(err) => {
                    log::error!("cannot move a browser dock: {err}");
                    continue;
                }
            }
        }
        view.view.set_rect(x, y, width, height);
        if view.size != (width, height) {
            view.size = (width, height);
            send_to(shell, slot, |id| Command::ResizeBrowserDock {
                id,
                width: width as u32,
                height: height as u32,
            });
        }
        view.view.set_visible(true);
        set_enabled(shell, slot, view, !onyxcast_core::is_minimized(handle));
    }
    drop(views);
    if waiting && docks.retries.replace(docks.retries.get() + 1) < 50 {
        Timer::single_shot(Duration::from_millis(20), || {
            if let Some(shell) = current_shell() {
                update(&shell);
            }
        });
    } else if !waiting {
        docks.retries.set(0);
    }
}

/// A player's page changes with the channel, and ends (its sound too) when
/// nothing plays or its panel is closed. Hidden behind a tab it plays on.
fn update_watched(shell: &Shell, views: &mut HashMap<usize, View>, slot: usize) {
    let Some(view) = views.get_mut(&slot) else {
        return;
    };
    match page_of(shell, slot) {
        Some(page) if page.url == view.url => {}
        Some(page) => {
            view.url.clone_from(&page.url);
            send_to(shell, slot, |id| Command::SetBrowserDockPage { id, page });
        }
        None => {
            send_to(shell, slot, Command::CloseBrowserDock);
            if let Some(view) = views.remove(&slot) {
                view.view.set_visible(false);
                shell.browser_docks.retired.borrow_mut().push(view.view);
            }
        }
    }
}

fn hide(shell: &Shell, slot: usize, view: &mut View) {
    view.view.set_visible(false);
    set_enabled(shell, slot, view, false);
}

fn set_enabled(shell: &Shell, slot: usize, view: &mut View, enabled: bool) {
    if view.enabled != enabled {
        view.enabled = enabled;
        send_to(shell, slot, |id| Command::SetBrowserDockEnabled {
            id,
            enabled,
        });
    }
}

/// Sends a command about the page in `slot`, if it exists.
fn send_to(shell: &Shell, slot: usize, command: impl FnOnce(String) -> Command) {
    if let Some(id) = id_of(slot) {
        shell.commands.send(command(id));
    }
}

pub(crate) fn reload(shell: &Shell, slot: usize) {
    send_to(shell, slot, Command::ReloadBrowserDock);
}

/// The size of a slot's page area now, in physical pixels, and its zoom.
pub(crate) fn page_area(shell: &Shell, slot: usize) -> Option<((i32, i32), f64)> {
    let (_, (_, _, width, height)) = shell.browser_docks.rects.borrow().get(&slot).copied()?;
    let zoom = zoom(shell, onyxcast_core::DEFAULT_DOCK_ZOOM);
    Some(((width, height), zoom))
}

/// Moves the views out of a window that is about to close, into the main
/// window (hidden), so they outlive it.
pub(crate) fn move_home(shell: &Shell, host: Host) {
    let Some(main) = native_handle(shell.main.window()) else {
        return;
    };
    let docks = &shell.browser_docks;
    for (&slot, view) in docks.views.borrow_mut().iter_mut() {
        if view.host == host {
            hide(shell, slot, view);
            match view.view.set_parent(main) {
                Ok(()) => view.host = Host::Main,
                Err(err) => log::error!("cannot move a browser dock back: {err}"),
            }
        }
    }
}

/// Destroys the views; the core must have shut down.
pub(crate) fn drop_views(shell: &Shell) {
    let docks = &shell.browser_docks;
    docks.views.borrow_mut().clear();
    docks.retired.borrow_mut().clear();
}

// --- Input ------------------------------------------------------------------------

fn pointer(shell: &Shell, slot: usize) -> Rc<Pointer> {
    (shell.browser_docks.pointers.borrow_mut())
        .entry(slot)
        .or_default()
        .clone()
}

/// A window's browser dock callbacks.
pub(crate) fn bind_app(shell: &Shell, app: &App, host: Host) {
    app.set_browser_docks(slint::ModelRc::from(shell.browser_docks.rows.clone()));
    app.on_browser_geometry(move |slot, x, y, width, height| {
        if let (Some(shell), Ok(slot)) = (current_shell(), usize::try_from(slot)) {
            (shell.browser_docks.rects.borrow_mut()).insert(slot, (host, (x, y, width, height)));
            update(&shell);
        }
    });
    app.on_browser_mouse(|slot, kind, name, x, y, shift, control, alt| {
        let (Some(shell), Ok(slot)) = (current_shell(), usize::try_from(slot)) else {
            return;
        };
        let event = pointer(&shell, slot).event(&kind, &name, x, y, shift, control, alt);
        if let Some((action, modifiers)) = event {
            if is_watched(slot) && crate::watch::takes_mouse(&shell, slot, &action, (x, y)) {
                return;
            }
            send_to(&shell, slot, |id| Command::BrowserDockMouse {
                id,
                action,
                x,
                y,
                modifiers,
            });
        }
    });
    app.on_browser_wheel(|slot, x, y, dx, dy, shift, control, alt| {
        let (Some(shell), Ok(slot)) = (current_shell(), usize::try_from(slot)) else {
            return;
        };
        let (action, modifiers) = interact::wheel(dx, dy, shift, control, alt);
        send_to(&shell, slot, |id| Command::BrowserDockMouse {
            id,
            action,
            x,
            y,
            modifiers,
        });
    });
    app.on_browser_key(|slot, text, down, shift, control, alt| {
        let (Some(shell), Ok(slot)) = (current_shell(), usize::try_from(slot)) else {
            return;
        };
        let plain = !(shift || control || alt);
        if is_watched(slot) && plain && crate::watch::takes_key(&shell, slot, &text, down) {
            return;
        }
        let key = interact::key(&text, down, shift, control, alt);
        send_to(&shell, slot, |id| Command::BrowserDockKey {
            id,
            key,
            up: !down,
        });
    });
    app.on_browser_focus(|slot, focus| {
        if let (Some(shell), Ok(slot)) = (current_shell(), usize::try_from(slot)) {
            send_to(&shell, slot, |id| Command::BrowserDockFocus { id, focus });
        }
    });
    app.on_reload_browser_dock(|slot| {
        if let (Some(shell), Ok(slot)) = (current_shell(), usize::try_from(slot)) {
            reload(&shell, slot);
        }
    });
    app.on_edit_browser_dock(|slot| defer(move |shell| open(shell, usize::try_from(slot).ok())));
    app.on_delete_browser_dock(|slot| {
        if let Ok(slot) = usize::try_from(slot) {
            defer(move |shell| ask_delete(shell, slot));
        }
    });
    app.on_import_obs_docks(|| defer(import_obs));
    app.on_export_obs_docks(|| defer(export_obs));
}

// --- The dialog -------------------------------------------------------------------

/// Opens the Browser Dock dialog for the dock in `slot`, or for a new one.
pub(crate) fn open(shell: &Shell, slot: Option<usize>) {
    let docks = &shell.browser_docks;
    let existing = slot.and_then(|slot| settings_of(shell, slot));
    if slot.is_some() && existing.is_none() {
        return;
    }
    if docks.window.borrow().is_none() {
        let window = match BrowserDockWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the browser dock window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.on_ok(|| defer(save));
        window.on_delete(|| defer(delete));
        window.on_zoom_step(|by| {
            if let Some(shell) = current_shell()
                && let Some(window) = &*shell.browser_docks.window.borrow()
            {
                let now = u32::try_from(window.get_zoom_percent()).unwrap_or(100);
                show_zoom(window, step_zoom(now, by));
            }
        });
        window.on_close_window(|| defer(close));
        window.window().on_close_requested(|| {
            defer(close);
            CloseRequestResponse::HideWindow
        });
        place_near_main(shell, window.window(), |(x, y, _, _), scale| {
            (x + (120.0 * scale) as i32, y + (120.0 * scale) as i32)
        });
        *docks.window.borrow_mut() = Some(window);
    }
    docks.editing.set(slot);
    if let Some(window) = &*docks.window.borrow() {
        let dock = existing.unwrap_or_default();
        window.set_existing(slot.is_some());
        window.set_dock_title(dock.title.as_str().into());
        window.set_dock_url(dock.url.as_str().into());
        window.set_dock_css(dock.css.as_str().into());
        show_zoom(window, dock.zoom);
        window.set_problem("".into());
        docking::show(shell, window);
        window.invoke_focus_name();
    }
}

fn close(shell: &Shell) {
    if let Some(window) = &*shell.browser_docks.window.borrow() {
        let _ = window.hide();
    }
}

/// OK: adds the dock (and opens its panel) or changes it.
fn save(shell: &Shell) {
    let docks = &shell.browser_docks;
    let (title, url, percent, css) = {
        let window = docks.window.borrow();
        let Some(window) = window.as_ref() else {
            return;
        };
        let title = window.get_dock_title().trim().to_owned();
        if title.is_empty() {
            window.set_problem(tr!("Give the dock a name.").into());
            return;
        }
        let percent = u32::try_from(window.get_zoom_percent()).unwrap_or(100);
        let css = window.get_dock_css().trim().to_owned();
        (title, normalize_url(&window.get_dock_url()), percent, css)
    };
    let slot = docks.editing.get();
    let existing = slot.and_then(|slot| settings_of(shell, slot));
    let id = existing.as_ref().map_or_else(
        || new_id(&shell.settings.borrow().browser_docks),
        |d| d.id.clone(),
    );
    // The address goes to the Credential Manager, never into the settings.
    if !store_url(&id, &url) {
        if let Some(window) = &*docks.window.borrow() {
            window.set_problem(
                tr!("Could not store the address in the Windows Credential Manager.").into(),
            );
        }
        return;
    }
    let dock = match existing {
        Some(mut dock) => {
            // A new address, zoom or CSS loads the page again.
            let reload = dock.url != url || dock.zoom != percent || dock.css != css;
            dock.title = title;
            dock.url = url;
            dock.zoom = percent;
            dock.css = css;
            if reload {
                shell.commands.send(Command::SetBrowserDockPage {
                    id: dock.id.clone(),
                    page: page(shell, &dock),
                });
            }
            let mut settings = shell.settings.borrow_mut();
            if let Some(saved) = settings.browser_docks.iter_mut().find(|d| d.id == dock.id) {
                *saved = dock.clone();
            }
            dock
        }
        None => {
            let dock = BrowserDockSettings {
                id,
                title,
                url,
                zoom: percent,
                css,
            };
            shell.settings.borrow_mut().browser_docks.push(dock.clone());
            dock
        }
    };
    shell.save_settings();
    let panel = PanelId::register_browser(&dock.id, &dock.title);
    docks.set_row(panel, &dock);
    log::info!("browser dock {} saved", dock.id);
    close(shell);
    if slot.is_none() {
        docking::show_panel(shell, panel);
    } else {
        docking::change(shell, |_| {});
    }
}

/// Adds OBS Studio's custom browser docks that aren't here yet (same OBS
/// id, or same name and address). They land in the panel library, ready to
/// be dragged onto the layout; their addresses go to the Credential
/// Manager like any dock's.
fn import_obs(shell: &Shell) {
    let found = onyxcast_core::obs_browser_docks();
    if found.is_empty() {
        shell.notice(tr!(
            "No custom browser docks found in OBS Studio on this PC."
        ));
        return;
    }
    let (mut added, mut failed) = (0, 0);
    for obs in found {
        let url = normalize_url(&obs.url);
        let id = {
            let settings = shell.settings.borrow();
            let docks = &settings.browser_docks;
            let known = docks.iter().any(|d| {
                (!obs.uuid.is_empty() && d.id == obs.uuid) || (d.title == obs.title && d.url == url)
            });
            if known {
                continue;
            }
            // OBS' id is kept when it is a plain one, so a second import
            // finds the dock and an export knows OBS has it.
            if plain_id(&obs.uuid) {
                obs.uuid.clone()
            } else {
                new_id(docks)
            }
        };
        if !store_url(&id, &url) {
            failed += 1;
            continue;
        }
        let dock = BrowserDockSettings {
            id,
            title: obs.title,
            url,
            ..BrowserDockSettings::default()
        };
        shell.settings.borrow_mut().browser_docks.push(dock.clone());
        let panel = PanelId::register_browser(&dock.id, &dock.title);
        shell.browser_docks.set_row(panel, &dock);
        added += 1;
    }
    if added > 0 {
        shell.save_settings();
        // The library lists them now.
        docking::change(shell, |_| {});
    }
    log::info!(
        "imported {} from OBS ({failed} failed)",
        plural(added, "browser dock")
    );
    let mut text = match added {
        0 => tr!("OBS Studio's browser docks are all here already.").to_owned(),
        n => trn!(
            "Imported {n} browser dock from OBS; it's in the panel library.",
            "Imported {n} browser docks from OBS; they're in the panel library.",
            n
        ),
    };
    if failed > 0 {
        text.push(' ');
        text.push_str(&trn!(
            "{n} couldn't be stored in the Windows Credential Manager.",
            "{n} couldn't be stored in the Windows Credential Manager.",
            failed
        ));
    }
    shell.notice(&text);
}

/// Adds our browser docks to OBS Studio's custom browser docks, with our
/// ids as OBS' uuids so an import back finds them. Docks without an
/// address are left out.
fn export_obs(shell: &Shell) {
    let docks: Vec<onyxcast_core::ObsBrowserDock> = (shell.settings.borrow().browser_docks)
        .iter()
        .filter_map(|d| {
            let url = load_url(&d.id);
            (!url.is_empty()).then(|| onyxcast_core::ObsBrowserDock {
                uuid: d.id.clone(),
                title: d.title.clone(),
                url,
            })
        })
        .collect();
    if docks.is_empty() {
        shell.notice(tr!("There are no browser docks with an address to export."));
        return;
    }
    let report = match onyxcast_core::export_obs_browser_docks(&docks) {
        Ok(report) => report,
        Err(err) => {
            log::warn!("cannot export browser docks to OBS: {err}");
            shell.notice(&err);
            return;
        }
    };
    log::info!(
        "exported {} to OBS ({} already there)",
        plural(report.added, "browser dock"),
        report.skipped
    );
    shell.notice(&export_text(report));
}

/// The notice after an export to OBS.
fn export_text(report: onyxcast_core::ExportReport) -> String {
    match (report.added, report.skipped) {
        (0, _) => tr!("OBS Studio has these browser docks already.").to_owned(),
        (added, 0) => trn!(
            "Exported {n} dock to OBS.",
            "Exported {n} docks to OBS.",
            added
        ),
        (added, skipped) => trn!(
            "Exported {n} dock to OBS ({0} already there).",
            "Exported {n} docks to OBS ({0} already there).",
            added,
            skipped
        ),
    }
}

/// Delete in the dialog: asks first, as the library row's menu does.
fn delete(shell: &Shell) {
    if let Some(slot) = shell.browser_docks.editing.get() {
        ask_delete(shell, slot);
    }
}

/// The question before a dock is deleted.
fn delete_question(title: &str) -> String {
    tr!(
        "Delete browser dock “{0}”? Its address is removed too.",
        title
    )
}

/// Asks before deleting the dock in `slot` (OBS-style, Delete or Cancel),
/// then deletes it if it is still the same dock.
pub(crate) fn ask_delete(shell: &Shell, slot: usize) {
    let Some(dock) = settings_of(shell, slot) else {
        return;
    };
    let id = dock.id.clone();
    crate::confirm::ask(
        shell,
        tr!("Delete Browser Dock"),
        &delete_question(&dock.title),
        crate::confirm::Kind::Deletes(tr!("Delete")),
        move |shell| {
            if settings_of(shell, slot).is_some_and(|d| d.id == id) {
                delete_slot(shell, slot);
            }
        },
    );
}

/// Deletes the dock in `slot` (the dialog's Delete, or the library row's
/// menu, once confirmed): takes it out of the layouts, the library and the
/// settings, removes its address and closes its page.
fn delete_slot(shell: &Shell, slot: usize) {
    let docks = &shell.browser_docks;
    if settings_of(shell, slot).is_none() {
        return;
    }
    let Some(panel) = PanelId::from_browser_slot(slot) else {
        return;
    };
    let Some(id) = panel.extra_id() else {
        return;
    };
    if docks.editing.get() == Some(slot) {
        docks.editing.set(None);
        close(shell);
    }
    if let Some(view) = docks.views.borrow_mut().remove(&slot) {
        view.view.set_visible(false);
        docks.retired.borrow_mut().push(view.view);
    }
    docks.rects.borrow_mut().remove(&slot);
    docks.pointers.borrow_mut().remove(&slot);
    shell.commands.send(Command::CloseBrowserDock(id.clone()));
    if let Err(err) = onyxcast_core::delete_secret(&url_target(&id)) {
        log::warn!("cannot delete the address of browser dock {id}: {err}");
    }
    {
        let mut settings = shell.settings.borrow_mut();
        settings.browser_docks.retain(|d| d.id != id);
        let key = panel.key();
        for category in &mut settings.library {
            category.panels.retain(|p| *p != key);
        }
    }
    shell.save_settings();
    docking::change(shell, |l| {
        l.close(panel);
        panel.unregister_browser();
        l.normalize();
    });
    docks.rows.set_row_data(slot, BrowserDockData::default());
    log::info!("browser dock {id} deleted");
}

#[cfg(test)]
mod tests {
    use onyxcast_core::BrowserDockSettings;

    use super::{
        delete_question, export_text, is_obs_uuid, new_id, normalize_url, page_host, page_zoom,
        plain_id, step_zoom,
    };

    /// New ids look like OBS' dock uuids (QA F36): 32 lowercase hex
    /// digits, a version 4 UUID, no braces or dashes. Older short ids
    /// still pass as plain ids.
    #[test]
    fn new_ids_are_obs_uuids() {
        for _ in 0..100 {
            let id = new_id(&[]);
            assert!(is_obs_uuid(&id), "{id}");
            assert_eq!(&id[12..13], "4", "version: {id}");
            assert!(
                matches!(&id[16..17], "8" | "9" | "a" | "b"),
                "variant: {id}"
            );
            assert!(plain_id(&id));
        }
        assert!(!is_obs_uuid("1a28ea61a4f"));
        assert!(!is_obs_uuid("6f1c2a3e-1111-2222-3333-444455556666"));
        assert!(plain_id("1a28ea61a4f"));
    }

    #[test]
    fn only_the_host_is_shown() {
        assert_eq!(page_host(""), "");
        assert_eq!(
            page_host("https://streamlabs.com/alert-box/v3/SECRETTOKEN?x=1#y"),
            "streamlabs.com"
        );
        assert_eq!(
            page_host("https://user:pass@Dashboard.Example.com:8443/?token=abc"),
            "dashboard.example.com"
        );
        assert_eq!(page_host("http://localhost:8080/overlay"), "localhost");
        assert_eq!(page_host("http://[::1]:59650/chat?key=k"), "[::1]");
        assert_eq!(page_host("data:text/html,<h1>secret</h1>"), "data: page");
        assert_eq!(page_host("about:blank"), "about: page");
        assert_eq!(page_host("file:///C:/overlays/a.html"), "Local file");
        assert_eq!(page_host("twitch.tv/popout/x/chat"), "twitch.tv");
        for url in [
            "https://a.example/alert?token=SECRETTOKEN",
            "data:text/html,SECRETTOKEN",
            "https://SECRETTOKEN@a.example/",
        ] {
            assert!(!page_host(url).contains("secrettoken"), "{url}");
        }
    }

    #[test]
    fn export_notices() {
        let text = |added, skipped| export_text(onyxcast_core::ExportReport { added, skipped });
        assert_eq!(text(2, 1), "Exported 2 docks to OBS (1 already there).");
        assert_eq!(text(1, 0), "Exported 1 dock to OBS.");
        assert_eq!(text(0, 3), "OBS Studio has these browser docks already.");
    }

    /// The question before a delete names the dock, never its address.
    #[test]
    fn delete_asks_first() {
        assert_eq!(
            delete_question("Chat"),
            "Delete browser dock “Chat”? Its address is removed too."
        );
    }

    #[test]
    fn addresses_get_a_scheme() {
        assert_eq!(
            normalize_url(" twitch.tv/popout "),
            "https://twitch.tv/popout"
        );
        assert_eq!(
            normalize_url("http://localhost:8080"),
            "http://localhost:8080"
        );
        assert_eq!(normalize_url("about:blank"), "about:blank");
        assert_eq!(normalize_url(""), "");
        // Addresses with a scheme stay as they are.
        for url in [
            "data:text/html,<h1>QA dock</h1>",
            "file:C:/overlay.html",
            "file:///C:/overlay.html",
            "view-source:https://x.example",
        ] {
            assert_eq!(normalize_url(url), url);
        }
        // Hosts with a port get one; local servers plain http.
        assert_eq!(
            normalize_url("localhost:8080/overlay"),
            "http://localhost:8080/overlay"
        );
        assert_eq!(normalize_url("127.0.0.1:4455"), "http://127.0.0.1:4455");
        assert_eq!(normalize_url("localhost"), "http://localhost");
        assert_eq!(
            normalize_url("localhostel.example/x"),
            "https://localhostel.example/x"
        );
        assert_eq!(
            normalize_url("example.com:8443/x"),
            "https://example.com:8443/x"
        );
    }

    #[test]
    fn obs_ids_kept_when_plain() {
        assert!(plain_id("6f1c2a3e-1111-2222-3333-444455556666"));
        assert!(plain_id("1a28eba80e9"));
        assert!(!plain_id(""));
        assert!(!plain_id("{6f1c}"));
        assert!(!plain_id("a/b"));
    }

    #[test]
    fn zoom_steps_like_a_browser() {
        assert_eq!(step_zoom(100, 1), 110);
        assert_eq!(step_zoom(100, -1), 90);
        assert_eq!(step_zoom(25, -1), 25);
        assert_eq!(step_zoom(300, 1), 300);
        // A value between steps goes to the next one.
        assert_eq!(step_zoom(95, 1), 100);
        assert_eq!(step_zoom(95, -1), 90);
        assert_eq!(step_zoom(250, 0), 100);
    }

    #[test]
    fn page_zoom_follows_the_app_scale() {
        assert_eq!(page_zoom(1.0, 100), 1.0);
        assert_eq!(page_zoom(1.5, 110), 1.65);
        // The scale in quarter steps; the zoom kept to its range.
        assert_eq!(page_zoom(1.3, 100), 1.25);
        assert_eq!(page_zoom(1.0, 1000), 3.0);
    }
    #[test]
    fn ids_are_unique() {
        let first = new_id(&[]);
        let taken = [BrowserDockSettings {
            id: first.clone(),
            ..BrowserDockSettings::default()
        }];
        let second = new_id(&taken);
        assert_ne!(first, second);
    }
}
