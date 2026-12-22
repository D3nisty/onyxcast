//! A scene item's own transitions, run when it is shown and when it is
//! hidden (OBS's "Show Transition" and "Hide Transition"). libobs runs them
//! whenever the item's visibility changes and saves them with the scene.

use std::ffi::c_void;

use onyxcast_obs_sys as sys;

use crate::objects::{SceneItem, Source};

/// Which of a scene item's two transitions is meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemTurn {
    /// The item is being shown.
    Show,
    /// The item is being hidden.
    Hide,
}

impl ItemTurn {
    fn shows(self) -> bool {
        self == Self::Show
    }
}

struct Swap {
    item: *mut sys::obs_sceneitem_t,
    show: bool,
    new: *mut sys::obs_source_t,
}

/// Puts the transition of the [`Swap`] behind `data` in place.
unsafe extern "C" fn swap(data: *mut c_void, _scene: *mut sys::obs_scene_t) {
    // SAFETY: data is the Swap of `set_turn_transition`, which keeps the
    // item and the transitions alive during the call.
    unsafe {
        let swap = &*data.cast::<Swap>();
        sys::obs_sceneitem_set_transition(swap.item, swap.show, swap.new);
    }
}

impl SceneItem {
    /// The transition run at `turn`, if the item has one.
    pub fn turn_transition(&self, turn: ItemTurn) -> Option<Source> {
        // SAFETY: the item is live. Its transition is only replaced by
        // `set_turn_transition`, on this thread as handles stay on theirs,
        // so it can't go before the reference is taken (null gives null).
        Source::from_owned(unsafe {
            let raw = sys::obs_sceneitem_get_transition(self.raw(), turn.shows());
            sys::obs_source_get_ref(raw)
        })
    }

    /// Runs `transition` at `turn` from now on; `None`: the item appears or
    /// goes at once.
    pub fn set_turn_transition(&self, turn: ItemTurn, transition: Option<&Source>) {
        // Held until the end, so it isn't released with the scene locked.
        let old = self.turn_transition(turn);
        if let Some(old) = &old {
            // SAFETY: the transition is live. While it runs it is an active
            // child of the scene, which only its end undoes.
            unsafe {
                if sys::obs_transition_is_active(old.as_ptr()) {
                    sys::obs_transition_force_stop(old.as_ptr());
                }
            }
        }
        let mut data = Swap {
            item: self.raw(),
            show: turn.shows(),
            new: transition.map_or(std::ptr::null_mut(), Source::as_ptr),
        };
        // SAFETY: the item is live, so is its scene (or null, which libobs
        // ignores). `swap` is called before this returns, with the scene
        // locked: the graphics and audio threads look at an item's
        // transitions under that lock, so they never see one half replaced.
        unsafe {
            let scene = sys::obs_sceneitem_get_scene(self.raw());
            sys::obs_scene_atomic_update(scene, Some(swap), (&raw mut data).cast());
        }
    }

    /// Runs a copy of `transition`, with the same settings, at `turn` from
    /// now on.
    pub fn copy_turn_transition(&self, turn: ItemTurn, transition: &Source) {
        // SAFETY: the transition is live and keeps its name during the
        // call; the result is a new reference or null.
        let copy = Source::from_owned(unsafe {
            let name = sys::obs_source_get_name(transition.as_ptr());
            sys::obs_source_duplicate(transition.as_ptr(), name, true)
        });
        self.set_turn_transition(turn, copy.as_ref());
    }

    /// How long the transition at `turn` takes, in ms.
    pub fn turn_duration(&self, turn: ItemTurn) -> u32 {
        // SAFETY: the item is live.
        match unsafe { sys::obs_sceneitem_get_transition_duration(self.raw(), turn.shows()) } {
            // Never set; libobs takes this then.
            0 => 300,
            ms => ms,
        }
    }

    pub fn set_turn_duration(&self, turn: ItemTurn, ms: u32) {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_set_transition_duration(self.raw(), turn.shows(), ms) };
    }
}
