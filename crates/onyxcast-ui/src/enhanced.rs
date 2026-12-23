//! Twitch Enhanced Broadcasting (`docs/concept.md` §5.29) in the UI: asking
//! Twitch for the qualities, and showing the ones that go out.

use onyxcast_core::{CoreConfig, EnhancedService, Settings, StreamQuality};
use onyxcast_i18n::tr;

use crate::{Shell, StatLine};

/// Lets the core ask Twitch, if the user has agreed to that.
pub(crate) fn configure(config: &mut CoreConfig, settings: &Settings) {
    config.enhanced = Some(EnhancedService::new(onyxcast_services::ask_for_qualities));
    config.pc_report_allowed = settings.twitch_pc_report;
}

/// The core's list changed: with the stream's start and end, mostly.
pub(crate) fn changed(shell: &Shell, qualities: Vec<StreamQuality>) {
    let text = summary(&qualities);
    shell.each_app(|app| app.set_stream_qualities(text.as_str().into()));
    *shell.live.qualities.borrow_mut() = qualities;
}

/// The Stats panel's lines: what each quality is set to. The stream's
/// measured bitrate stands with the others.
pub(crate) fn stat_lines(shell: &Shell) -> Vec<StatLine> {
    (shell.live.qualities.borrow().iter())
        .map(|q| StatLine {
            label: tr!("Quality {0}", q.label()).as_str().into(),
            value: format!("{} kb/s", q.kbps).into(),
            warn: false,
        })
        .collect()
}

/// "1080p60 6000 · 720p60 3000 kb/s". A quality and its bitrate stay on one
/// line.
fn summary(qualities: &[StreamQuality]) -> String {
    if qualities.is_empty() {
        return String::new();
    }
    let each: Vec<String> = (qualities.iter())
        .map(|q| format!("{}\u{a0}{}", q.label(), q.kbps))
        .collect();
    format!("{}\u{a0}kb/s", each.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_qualities_in_one_line() {
        let quality = |height, kbps| StreamQuality {
            width: height * 16 / 9,
            height,
            fps: 60,
            kbps,
        };
        assert_eq!(summary(&[]), "");
        let text = summary(&[quality(1080, 6000), quality(720, 3000)]);
        assert_eq!(
            text.replace('\u{a0}', " "),
            "1080p60 6000 · 720p60 3000 kb/s"
        );
    }
}
