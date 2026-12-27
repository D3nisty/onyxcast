//! A video viewers asked for, over the scenes (`docs/concept.md` §5.52): a
//! page of ours in a browser source of its own, in no scene of the user's.

use onyxcast_i18n::tr;
use onyxcast_obs::{Context, Data, Scene, SceneItem, Source};

use super::Engine;
use super::highlights::put_clip;
use super::second::SecondPicture;
use crate::ClipLook;

/// The output channel it plays on: over the scenes, under clips and alerts.
pub(super) const VIDEO_CHANNEL: u32 = 8;
/// The page's size. In a corner the picture is scaled down to it.
const SIZE: (i64, i64) = (1280, 720);

#[derive(Default)]
pub(super) struct Video {
    look: ClipLook,
    player: Option<Player>,
}

struct Player {
    _scene: Scene,
    source: Source,
    item: SceneItem,
}

impl Player {
    fn new(ctx: &Context, page: &str) -> Result<Self, String> {
        let settings = Data::new()
            .set_string("url", page)
            .set_bool("is_local_file", false)
            .set_int("width", SIZE.0)
            .set_int("height", SIZE.1)
            .set_string("css", "")
            .set_bool("shutdown", true)
            .set_bool("restart_when_active", false)
            // Its sound is ours, not Windows'.
            .set_bool("reroute_audio", true)
            .set_int("webpage_control_level", 0);
        let scene = (ctx.create_private_scene("Onyxcast video")).map_err(|e| e.to_string())?;
        let source = (ctx.create_private_source("browser_source", "video request", &settings))
            .map_err(|e| e.to_string())?;
        let item = scene.add(&source).map_err(|e| e.to_string())?;
        ctx.set_output_source(VIDEO_CHANNEL, Some(&scene));
        Ok(Self {
            _scene: scene,
            source,
            item,
        })
    }
}

impl Engine<'_> {
    /// [`crate::Command::ShowVideoPage`].
    pub(super) fn show_video_page(&mut self, page: Option<&str>) {
        self.end_video();
        let Some(page) = page else {
            return;
        };
        match Player::new(&self.ctx, page) {
            Ok(player) => {
                let second = (self.vertical.iter_mut()).chain(&mut self.selective.picture);
                for picture in second {
                    picture.show_video(&player.source, &self.video_request.look);
                }
                self.video_request.player = Some(player);
                self.place_video();
                log::info!("a video viewers asked for plays");
            }
            Err(err) => self.notice(tr!(
                "videos need the browser plugin (obs-browser): {0}",
                err
            )),
        }
    }

    pub(super) fn set_video_look(&mut self, look: ClipLook) {
        self.video_request.look = look;
        self.place_video();
    }

    /// The look or the canvas changed.
    pub(super) fn place_video(&self) {
        let Video { look, player } = &self.video_request;
        if let Some(player) = player {
            let canvas = (self.video.base_width, self.video.base_height);
            put_clip(&player.item, look, canvas);
            player.source.set_volume(look.loudness());
            player.source.set_monitoring(look.heard);
        }
        for picture in (self.vertical.iter()).chain(&self.selective.picture) {
            picture.place_video(look);
        }
    }

    /// Takes it away; also before libobs goes.
    pub(super) fn end_video(&mut self) {
        (self.vertical.iter_mut())
            .chain(&mut self.selective.picture)
            .for_each(SecondPicture::end_video);
        if let Some(player) = self.video_request.player.take() {
            self.ctx.set_output_source(VIDEO_CHANNEL, None);
            player.item.remove();
        }
    }
}
