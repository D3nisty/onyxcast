//! Which encoder writes the files (recordings, replays, separate sources)
//! when they are to be HEVC or AV1. Only the graphics card is asked: on the
//! processor either would take a game's share of it.

use crate::platform;
use crate::profile::FileCodec;

/// This PC's encoders for files beside H.264.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct FileEncoders {
    hevc: Option<&'static str>,
    av1: Option<&'static str>,
}

impl FileEncoders {
    pub(crate) fn among(types: &[String]) -> Self {
        let first =
            |ids: &[&'static str]| ids.iter().copied().find(|id| types.iter().any(|t| t == id));
        Self {
            hevc: first(platform::HEVC),
            av1: first(platform::AV1),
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
    #[cfg(target_os = "macos")]
    fn a_mac_has_hevc() {
        let mac = FileEncoders::among(&[platform::HEVC[0].to_owned(), "obs_x264".into()]);
        assert_eq!(mac.of(FileCodec::Hevc), Some(platform::HEVC[0]));
        assert_eq!(mac.of(FileCodec::Av1), None);
        assert_eq!(FileEncoders::among(&[]), FileEncoders::default());
    }

    #[test]
    #[cfg(windows)]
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
