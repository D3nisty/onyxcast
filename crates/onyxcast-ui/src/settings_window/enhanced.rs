//! Twitch Enhanced Broadcasting on the Stream page (`docs/concept.md`
//! §5.29). Turning it on for the first time asks whether Twitch may be told
//! what is in this PC; the answer counts for the whole app, not for one
//! profile, so a profile from elsewhere can't give it.

use onyxcast_core::{Command, EnhancedSettings};
use onyxcast_i18n::tr;

use super::{Problems, number, with_window};
use crate::confirm::{self, Kind};
use crate::{SettingsWindow, Shell, defer};

pub(super) fn connect(window: &SettingsWindow) {
    window.on_enhanced_toggled(|on| defer(move |shell| toggled(shell, on)));
}

fn toggled(shell: &Shell, on: bool) {
    if !on || shell.settings.borrow().twitch_pc_report {
        return;
    }
    // Off until the user has agreed.
    with_window(shell, |w| w.set_enhanced_enabled(false));
    confirm::ask(
        shell,
        tr!("Enhanced Broadcasting"),
        tr!(
            "So that Twitch can choose the qualities, it gets this each time you go live:\n\n\
             • your graphics cards with their memory and driver version, processor, memory\n\
             • your Windows version and its gaming settings (Game Bar, Game Mode, GPU scheduling)\n\
             • your video settings, the version of this app and your stream key\n\n\
             No names, files or programs. Turn the switch off to stop it."
        ),
        Kind::Acts(tr!("Agree")),
        agreed,
    );
}

fn agreed(shell: &Shell) {
    shell.settings.borrow_mut().twitch_pc_report = true;
    shell.save_settings();
    shell.commands.send(Command::AllowPcReport(true));
    with_window(shell, |w| w.set_enhanced_enabled(true));
}

/// Without the user's consent it shows as off, which it is.
pub(super) fn fill(shell: &Shell, w: &SettingsWindow, enhanced: &EnhancedSettings) {
    w.set_enhanced_enabled(enhanced.enabled && shell.settings.borrow().twitch_pc_report);
    w.set_enhanced_qualities(limit(enhanced.max_qualities).into());
    w.set_enhanced_kbps(limit(enhanced.max_kbps).into());
}

pub(super) fn read(w: &SettingsWindow, bad: &mut Problems) -> EnhancedSettings {
    let enabled = w.get_enhanced_enabled();
    let mut limit = |text: slint::SharedString, what: &str| {
        // The fields only show while it is on; then nobody can mend them.
        let value = parse(&text, what);
        if enabled {
            bad.take(value, 0)
        } else {
            value.unwrap_or(0)
        }
    };
    EnhancedSettings {
        enabled,
        max_qualities: limit(w.get_enhanced_qualities(), tr!("Most qualities")),
        max_kbps: limit(w.get_enhanced_kbps(), tr!("Bitrate of all qualities")),
    }
}

/// A limit as the form shows it: empty for none.
fn limit(value: u32) -> String {
    if value == 0 {
        String::new()
    } else {
        value.to_string()
    }
}

fn parse(text: &str, what: &str) -> Result<u32, String> {
    if text.trim().is_empty() {
        Ok(0)
    } else {
        number(text, what)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_means_no_limit() {
        assert_eq!(parse(" ", "x"), Ok(0));
        assert_eq!(parse("8000", "x"), Ok(8000));
        assert!(parse("many", "x").is_err());
        assert_eq!(limit(0), "");
        assert_eq!(parse(&limit(5), "x"), Ok(5));
    }
}
