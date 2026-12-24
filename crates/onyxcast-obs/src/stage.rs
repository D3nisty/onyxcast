//! Moving scene items in step with the picture: a function that libobs calls
//! before each frame, with the items it moves. On-stream alerts come and go
//! this way (`docs/concept.md` §5.7).

use std::ffi::c_void;

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::objects::{Scene, SceneItem, Source, Transform, vec2};
use crate::{Context, Data, Error};

/// Far enough outside any canvas.
const OUT_OF_SIGHT: f32 = -100_000.0;

/// An item a [`Stage`] moves.
pub struct Actor {
    item: SceneItem,
    source: Source,
    /// The filter that makes it see-through, if that is ever needed.
    opacity: Option<Source>,
}

// SAFETY: libobs counts references with atomics, and what the methods below
// call (a source's size and settings, an item's transform) it locks itself;
// its own frontends and plugins call them from any thread.
unsafe impl Send for Actor {}

impl Actor {
    /// `fades`: whether [`Actor::set_opacity`] will be used.
    pub fn new(ctx: &Context, item: &SceneItem, fades: bool) -> Option<Self> {
        let source = item.source()?;
        let opacity = fades.then(|| {
            let settings = Data::new().set_double("opacity", 0.0);
            let filter = ctx.create_private_source("color_filter_v2", "opacity", &settings);
            filter.map_err(|e| log::warn!("nothing can fade: {e}")).ok()
        });
        let opacity = opacity.flatten();
        if let Some(filter) = &opacity {
            // SAFETY: both sources are live; libobs takes its own reference.
            unsafe { sys::obs_source_filter_add(source.as_ptr(), filter.as_ptr()) };
        }
        Some(Self {
            item: item.new_ref(),
            source,
            opacity,
        })
    }

    /// Its source's size in pixels.
    pub fn size(&self) -> (u32, u32) {
        self.source.size()
    }

    pub fn place(&self, transform: &Transform) {
        self.item.set_transform(transform);
    }

    /// 0 to 1; at 1 the picture is just as without the filter.
    pub fn set_opacity(&self, opacity: f32) {
        let Some(filter) = &self.opacity else {
            return;
        };
        let opaque = opacity >= 1.0;
        if !opaque {
            filter.update(&Data::new().set_double("opacity", f64::from(opacity.max(0.0))));
        }
        if filter.is_enabled() == opaque {
            filter.set_enabled(!opaque);
        }
    }
}

impl Drop for Actor {
    fn drop(&mut self) {
        if let Some(filter) = &self.opacity {
            self.source.remove_filter(filter);
        }
    }
}

type Act = Box<dyn FnMut(&[Actor], f32) + Send>;

struct Play {
    actors: Vec<Actor>,
    act: Act,
}

/// Runs a function before each frame until it is dropped.
pub struct Stage {
    play: *mut Play,
    generation: u64,
}

impl Stage {
    /// `act` gets the actors and the seconds since the last frame. It runs
    /// on libobs' graphics thread, so it must be quick and never panic.
    ///
    /// libobs calls it before the sources' own ticks. A source changed or
    /// made just now has its new size only after the next tick, so sizes
    /// are right from the second call on.
    pub fn new(
        _: &Context,
        actors: Vec<Actor>,
        act: impl FnMut(&[Actor], f32) + Send + 'static,
    ) -> Self {
        let play = Box::into_raw(Box::new(Play {
            actors,
            act: Box::new(act),
        }));
        // SAFETY: libobs is running. `play` lives until Drop has taken the
        // callback away, and nothing else uses it until then.
        unsafe { sys::obs_add_tick_callback(Some(tick), play.cast()) };
        Self {
            play,
            generation: current_generation(),
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let play = self.play;
        release_if_alive(self.generation, "Stage", || {
            // SAFETY: added in `new`. libobs calls the callbacks with the
            // lock held that removing one takes, so none runs afterwards and
            // the box is ours again. The actors release what they hold after
            // the core's own lock is free, below.
            unsafe { sys::obs_remove_tick_callback(Some(tick), play.cast()) };
        });
        if current_generation() == self.generation {
            // SAFETY: as above; `play` came from `Box::into_raw`.
            drop(unsafe { Box::from_raw(play) });
        }
    }
}

unsafe extern "C" fn tick(play: *mut c_void, seconds: f32) {
    // SAFETY: `play` is the box from `Stage::new`, only used here while the
    // callback is registered; libobs runs one tick at a time.
    let play = unsafe { &mut *play.cast::<Play>() };
    (play.act)(&play.actors, seconds);
}

impl SceneItem {
    /// Another handle to the same item.
    fn new_ref(&self) -> SceneItem {
        // SAFETY: the item is live, and the new handle owns the reference
        // taken here.
        unsafe { sys::obs_sceneitem_addref(self.raw()) };
        SceneItem::from_owned(self.raw()).expect("the item is not null")
    }

    /// Puts the item where no picture shows it. Its source stays active.
    pub fn move_out_of_sight(&self) {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_set_pos(self.raw(), &vec2(OUT_OF_SIGHT, OUT_OF_SIGHT)) };
    }
}

impl Scene {
    /// Adds a source on top of the scene like [`Scene::add`], but where
    /// nothing shows it until it is placed, not even for one frame.
    pub fn add_out_of_sight(&self, source: &Source) -> Result<SceneItem, Error> {
        struct Job {
            source: *mut sys::obs_source_t,
            item: *mut sys::obs_sceneitem_t,
        }
        unsafe extern "C" fn add(job: *mut c_void, scene: *mut sys::obs_scene_t) {
            // SAFETY: `job` is the one below, alive for the call; scene and
            // source are live, and an item libobs gives us belongs to the
            // scene, which is locked. We take a reference for the handle.
            unsafe {
                let job = &mut *job.cast::<Job>();
                job.item = sys::obs_scene_add(scene, job.source);
                if !job.item.is_null() {
                    sys::obs_sceneitem_addref(job.item);
                    sys::obs_sceneitem_set_pos(job.item, &vec2(OUT_OF_SIGHT, OUT_OF_SIGHT));
                }
            }
        }
        let mut job = Job {
            source: source.as_ptr(),
            item: std::ptr::null_mut(),
        };
        // SAFETY: the scene is live. The graphics lock comes before the
        // scene's own, as libobs wants it; `add` runs during the call.
        unsafe {
            sys::obs_enter_graphics();
            sys::obs_scene_atomic_update(self.as_ptr(), Some(add), (&raw mut job).cast());
            sys::obs_leave_graphics();
        }
        SceneItem::from_owned(job.item).ok_or(Error::CreateFailed {
            kind: "scene item",
            id: String::new(),
        })
    }
}
