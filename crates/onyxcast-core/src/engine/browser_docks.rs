//! Browser docks (`docs/concept.md` §5.15): web pages shown in panels, such
//! as a chat popout or an activity feed. Each is a private browser source,
//! so it is in no scene and no output, rendered at its own size into the
//! panel's view, with the mouse and keyboard passed on as in the Interact
//! window.

use onyxcast_obs::{AsSource, Data, Display, KeyEvent, Modifiers, NativeWindow, Source};

use super::Engine;
use super::interact::send_mouse;
use crate::InteractMouse;

pub(super) struct BrowserDock {
    source: Source,
    /// Dropped before the source (field order).
    view: Option<Display>,
    size: (u32, u32),
    url: String,
    zoom: f64,
    enabled: bool,
}

/// The page's settings. The page fills the view; `zoom` scales it like the
/// UI (CSS pixels are logical pixels). Pages get no access to the app.
fn page_settings(url: &str, (width, height): (u32, u32), zoom: f64) -> Data {
    let url = if url.trim().is_empty() {
        "about:blank"
    } else {
        url.trim()
    };
    Data::new()
        .set_string("url", url)
        .set_bool("is_local_file", false)
        .set_int("width", i64::from(width))
        .set_int("height", i64::from(height))
        .set_string("css", &page_css(zoom))
        .set_bool("shutdown", false)
        .set_bool("restart_when_active", false)
        .set_bool("reroute_audio", false)
        .set_int("webpage_control_level", 0)
}

/// Only the zoom: unlike a browser source's default, the page keeps its
/// own background and scroll bars.
fn page_css(zoom: f64) -> String {
    let zoom = if zoom.is_finite() {
        zoom.clamp(0.25, 4.0)
    } else {
        1.0
    };
    format!("html {{ zoom: {zoom}; }}")
}

impl Engine<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn attach_browser_dock(
        &mut self,
        id: String,
        url: String,
        zoom: f64,
        window: NativeWindow,
        width: u32,
        height: u32,
    ) {
        let size = (width.max(1), height.max(1));
        let view = match (self.ctx).create_display(window, size.0, size.1, self.preview_background)
        {
            Ok(view) => view,
            Err(err) => {
                self.notice(format!("Browser dock unavailable: {err}"));
                return;
            }
        };
        view.set_source_own_size(true);
        if let Some(dock) = self.browser_docks.get_mut(&id) {
            // A new view for a page that runs already.
            dock.view = None;
            if dock.url != url || dock.zoom != zoom || dock.size != size {
                dock.source.update(&page_settings(&url, size, zoom));
                (dock.url, dock.zoom, dock.size) = (url, zoom, size);
            }
            view.set_source(Some(&dock.source as &dyn AsSource));
            view.set_enabled(dock.enabled);
            dock.view = Some(view);
            return;
        }
        let name = format!("Browser dock {id}");
        let source = match (self.ctx).create_private_source(
            "browser_source",
            &name,
            &page_settings(&url, size, zoom),
        ) {
            Ok(source) => source,
            Err(err) => {
                log::warn!("browser dock {id}: {err}");
                self.notice("Browser docks need the browser plugin (obs-browser)");
                return;
            }
        };
        view.set_source(Some(&source as &dyn AsSource));
        self.browser_docks.insert(
            id,
            BrowserDock {
                source,
                view: Some(view),
                size,
                url,
                zoom,
                enabled: true,
            },
        );
    }

    pub(super) fn resize_browser_dock(&mut self, id: &str, width: u32, height: u32) {
        let Some(dock) = self.browser_docks.get_mut(id) else {
            return;
        };
        let size = (width.max(1), height.max(1));
        if let Some(view) = &dock.view {
            view.resize(size.0, size.1);
        }
        if dock.size != size {
            dock.size = size;
            // Only the size changed: the page is resized, not reloaded.
            dock.source.update(
                &Data::new()
                    .set_int("width", i64::from(size.0))
                    .set_int("height", i64::from(size.1)),
            );
        }
    }

    pub(super) fn set_browser_dock_enabled(&mut self, id: &str, enabled: bool) {
        if let Some(dock) = self.browser_docks.get_mut(id) {
            dock.enabled = enabled;
            if let Some(view) = &dock.view {
                view.set_enabled(enabled);
            }
        }
    }

    pub(super) fn set_browser_dock_url(&mut self, id: &str, url: String, zoom: f64) {
        if let Some(dock) = self.browser_docks.get_mut(id) {
            dock.source.update(&page_settings(&url, dock.size, zoom));
            (dock.url, dock.zoom) = (url, zoom);
        }
    }

    /// Reloads the dock's page, skipping the cache (obs-browser's own
    /// "Refresh cache of current page" button).
    pub(super) fn reload_browser_dock(&self, id: &str) {
        if let Some(dock) = self.browser_docks.get(id) {
            dock.source.press_button("refreshnocache");
        }
    }

    pub(super) fn close_browser_dock(&mut self, id: &str) {
        if let Some(dock) = self.browser_docks.remove(id) {
            dock.source.send_focus(false);
        }
    }

    pub(super) fn browser_dock_mouse(
        &self,
        id: &str,
        action: InteractMouse,
        at: (i32, i32),
        modifiers: Modifiers,
    ) {
        if let Some(dock) = self.browser_docks.get(id) {
            send_mouse(&dock.source, dock.size, action, at, modifiers);
        }
    }

    pub(super) fn browser_dock_key(&self, id: &str, key: &KeyEvent, up: bool) {
        if let Some(dock) = self.browser_docks.get(id) {
            dock.source.send_key(key, up);
        }
    }

    pub(super) fn browser_dock_focus(&self, id: &str, focus: bool) {
        if let Some(dock) = self.browser_docks.get(id) {
            dock.source.send_focus(focus);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::page_css;

    #[test]
    fn zoom_is_kept_sane() {
        assert_eq!(page_css(1.5), "html { zoom: 1.5; }");
        assert_eq!(page_css(10.0), "html { zoom: 4; }");
        assert_eq!(page_css(f64::NAN), "html { zoom: 1; }");
    }
}
