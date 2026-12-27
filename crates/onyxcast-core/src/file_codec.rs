//! Which encoder writes the files (recordings, replays, separate sources)
//! when they are to be HEVC or AV1. Only the graphics card is asked: on the
//! processor either would take a game's share of it.

use onyxcast_obs::Data;

use crate::profile::FileCodec;

/// libobs' encoders for a codec, the first one there is used: NVIDIA, AMD,
/// Intel. A plugin only offers what the card in this PC can do.
const HEVC: [&str; 3] = ["obs_nvenc_hevc_tex", "h265_texture_amf", "obs_qsv11_hevc"];
const AV1: [&str; 3] = ["obs_nvenc_av1_tex", "av1_texture_amf", "obs_qsv11_av1"];

/// This PC's encoders for files beside H.264.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct FileEncoders {
    hevc: Option<&'static str>,
    av1: Option<&'static str>,
}

impl FileEncoders {
    pub(crate) fn among(types: &[String]) -> Self {
        let first =
            |ids: [&'static str; 3]| ids.into_iter().find(|id| types.iter().any(|t| t == id));
        Self {
            hevc: first(HEVC),
            av1: first(AV1),
        }
    }

    /// The encoder for `codec`; `None` for H.264, which the profile's own
    /// encoder does, and for what this PC can't do.
    pub(crate) fn of(self, codec: FileCodec) -> Option<&'static str> {
        match codec {
            FileCodec::H264 => None,
            FileCodec::Hevc => self.hevc,
            FileCodec::Av1 => self.av1,
        }
    }
}

/// Constant quality for one of the encoders above.
pub(crate) fn settings(encoder: &str, quality: i64) -> Data {
    let settings = Data::new()
        .set_string("rate_control", "CQP")
        .set_int("cqp", quality);
    if encoder.contains("nvenc") {
        settings.set_string("preset", "p5")
    } else if encoder.contains("amf") {
        settings.set_string("preset", "quality")
    } else {
        // Intel's older versions have one for each kind of frame.
        settings
            .set_int("qpi", quality)
            .set_int("qpp", quality)
            .set_int("qpb", quality)
    }
}

/// What the user knows it as.
pub(crate) fn label(codec: FileCodec) -> &'static str {
    match codec {
        FileCodec::H264 => "H.264",
        FileCodec::Hevc => "HEVC",
        FileCodec::Av1 => "AV1",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_in_the_pc_is_used() {
        let among = |ids: &[&str]| {
            let types: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
            FileEncoders::among(&types)
        };
        let none = among(&["obs_x264", "ffmpeg_svt_av1", "obs_nvenc_h264_tex"]);
        assert_eq!(none, FileEncoders::default());
        assert_eq!(none.of(FileCodec::Hevc), None);

        // An NVIDIA card beside the processor's own graphics.
        let both = among(&["obs_qsv11_hevc", "obs_qsv11_av1", "obs_nvenc_hevc_tex"]);
        assert_eq!(both.of(FileCodec::Hevc), Some("obs_nvenc_hevc_tex"));
        assert_eq!(both.of(FileCodec::Av1), Some("obs_qsv11_av1"));
        assert_eq!(both.of(FileCodec::H264), None);
        let amd = among(&["h265_texture_amf", "av1_texture_amf"]);
        assert_eq!(amd.of(FileCodec::Hevc), Some("h265_texture_amf"));
        assert_eq!(amd.of(FileCodec::Av1), Some("av1_texture_amf"));
    }
}
