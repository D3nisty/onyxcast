//! On-stream alerts and the goal bar (`docs/concept.md` §5.7): which
//! events become alerts, the queue that shows them one after another, and
//! the goal's progress. The core draws them with libobs sources.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::Duration;

use onyxcast_core::{AlertSettings, AlertView, Command, GoalKind, GoalSettings, GoalView};
use onyxcast_i18n::{tr, trn};
use onyxcast_services::{Activity, ActivityKind};
use slint::Timer;

use crate::{Shell, current_shell};

/// Alerts waiting beyond this are dropped (a raid of gift bombs).
const MAX_QUEUED: usize = 30;
/// A pause between two alerts.
const GAP: Duration = Duration::from_millis(600);
/// Longest title and message on stream, in characters.
const MAX_TITLE: usize = 80;
const MAX_MESSAGE: usize = 200;

#[derive(Default)]
pub(crate) struct Alerts {
    queue: RefCell<VecDeque<AlertView>>,
    /// An alert is on screen (or in the pause after one).
    busy: Cell<bool>,
    /// The alert on screen is a test one.
    testing: Cell<bool>,
    timer: Timer,
}

/// A follow, sub, cheer, raid or tip arrived. YouTube's and Kick's stay out
/// of the picture, alerts and goal bar alike: Twitch's simulcasting rules
/// (Terms of Service, section 11) forbid them on the Twitch stream.
pub(crate) fn activity(shell: &Shell, activity: &Activity) {
    if activity.service.is_foreign() {
        return;
    }
    count_towards_goal(shell, activity);
    let alert = {
        let settings = shell.settings.borrow();
        let alerts = &settings.alerts;
        (alerts.enabled && wanted(alerts, &activity.kind))
            .then(|| view(alerts, activity, alerts.sound_file()))
    };
    if let Some(alert) = alert {
        enqueue(shell, alert);
    }
}

/// Shows a sample alert with these settings (Settings → Test alert).
pub(crate) fn test(shell: &Shell, settings: &AlertSettings) {
    let sample = Activity {
        service: onyxcast_services::Service::Twitch,
        kind: ActivityKind::Follow,
        user: Some("Onyxcast".into()),
        message: tr!("This is a test alert").into(),
        channel: None,
        at: std::time::SystemTime::now(),
    };
    let alert = view(settings, &sample, settings.sound_file());
    // Testing again replaces the test on screen (its sound starts over);
    // a real alert on screen finishes first, then the test comes next.
    if shell.alerts.testing.get() {
        shell.alerts.timer.stop();
        show(shell, alert, true);
    } else if shell.alerts.busy.get() {
        shell.alerts.queue.borrow_mut().push_front(alert);
    } else {
        show(shell, alert, true);
    }
}

fn enqueue(shell: &Shell, alert: AlertView) {
    {
        let mut queue = shell.alerts.queue.borrow_mut();
        if queue.len() >= MAX_QUEUED {
            log::warn!("alert dropped: {MAX_QUEUED} are waiting");
            return;
        }
        queue.push_back(alert);
    }
    if !shell.alerts.busy.get() {
        show_next(shell);
    }
}

fn show_next(shell: &Shell) {
    let Some(alert) = shell.alerts.queue.borrow_mut().pop_front() else {
        shell.alerts.busy.set(false);
        shell.alerts.testing.set(false);
        return;
    };
    show(shell, alert, false);
}

/// Puts `alert` on screen for the set time, then shows the next.
fn show(shell: &Shell, alert: AlertView, test: bool) {
    shell.alerts.busy.set(true);
    shell.alerts.testing.set(test);
    let seconds = shell.settings.borrow().alerts.duration_secs.clamp(1, 60);
    shell.commands.send(Command::ShowAlert(Some(alert)));
    shell.alerts.timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_secs(u64::from(seconds)),
        || {
            let Some(shell) = current_shell() else {
                return;
            };
            shell.commands.send(Command::ShowAlert(None));
            shell.alerts.testing.set(false);
            shell
                .alerts
                .timer
                .start(slint::TimerMode::SingleShot, GAP, || {
                    if let Some(shell) = current_shell() {
                        show_next(&shell);
                    }
                });
        },
    );
}

fn wanted(settings: &AlertSettings, kind: &ActivityKind) -> bool {
    match kind {
        ActivityKind::Follow => settings.follows,
        ActivityKind::Subscription { .. } | ActivityKind::Resubscription { .. } => settings.subs,
        ActivityKind::GiftSubs { .. } => settings.gifts,
        ActivityKind::Cheer { .. } => settings.cheers,
        ActivityKind::Raid { .. } => settings.raids,
        ActivityKind::Tip { .. } => settings.tips,
        // Only on YouTube and Kick, which get no alerts.
        ActivityKind::Redemption { .. }
        | ActivityKind::SuperChat { .. }
        | ActivityKind::Membership { .. }
        | ActivityKind::MemberMilestone { .. }
        | ActivityKind::GiftMemberships { .. }
        | ActivityKind::Kicks { .. } => false,
    }
}

/// The alert for an event, with the sound file to play (see
/// [`AlertSettings::sound_file`]).
fn view(
    settings: &AlertSettings,
    activity: &Activity,
    sound: Option<std::path::PathBuf>,
) -> AlertView {
    let who = activity.user.as_deref().unwrap_or(tr!("Anonymous"));
    let title = match &activity.kind {
        ActivityKind::Follow => tr!("{0} followed!", who),
        ActivityKind::Subscription { .. } => tr!("{0} subscribed!", who),
        ActivityKind::Resubscription { months, .. } => trn!(
            "{0} resubscribed for {n} month!",
            "{0} resubscribed for {n} months!",
            *months,
            who
        ),
        ActivityKind::GiftSubs { count, .. } => {
            trn!("{0} gifted a sub!", "{0} gifted {n} subs!", *count, who)
        }
        ActivityKind::Cheer { bits } => {
            trn!("{0} cheered {n} bit!", "{0} cheered {n} bits!", *bits, who)
        }
        ActivityKind::Raid { viewers } => trn!(
            "{0} is raiding with {n} viewer!",
            "{0} is raiding with {n} viewers!",
            *viewers,
            who
        ),
        ActivityKind::Tip { amount, .. } => tr!("{0} tipped {1}!", who, amount),
        ActivityKind::SuperChat { .. }
        | ActivityKind::Membership { .. }
        | ActivityKind::MemberMilestone { .. }
        | ActivityKind::GiftMemberships { .. }
        | ActivityKind::Kicks { .. }
        | ActivityKind::Redemption { .. } => activity.summary(),
    };
    AlertView {
        title: clean(&title, MAX_TITLE),
        message: clean(&activity.message, MAX_MESSAGE),
        image: settings.image.clone().filter(|p| p.is_file()),
        sound,
        volume: settings.volume,
        monitor: settings.monitor_sound,
        position: settings.position,
    }
}

/// One line without control characters, at most `max` characters.
fn clean(text: &str, max: usize) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = line.trim();
    if line.chars().count() <= max {
        line.to_owned()
    } else {
        let mut cut: String = line.chars().take(max - 1).collect();
        cut.push('…');
        cut
    }
}

// --- Goal ---------------------------------------------------------------------

/// How much an event adds to a goal of this kind.
fn goal_amount(kind: GoalKind, activity: &ActivityKind) -> f64 {
    match (kind, activity) {
        (GoalKind::Follows, ActivityKind::Follow) => 1.0,
        (GoalKind::Subs, ActivityKind::Subscription { .. })
        | (GoalKind::Subs, ActivityKind::Resubscription { .. }) => 1.0,
        (GoalKind::Subs, ActivityKind::GiftSubs { count, .. }) => f64::from(*count),
        (GoalKind::Bits, ActivityKind::Cheer { bits }) => f64::from(*bits),
        (GoalKind::Tips, ActivityKind::Tip { value, .. }) => *value,
        _ => 0.0,
    }
}

fn count_towards_goal(shell: &Shell, activity: &Activity) {
    let added = {
        let mut settings = shell.settings.borrow_mut();
        let amount = goal_amount(settings.goal.kind, &activity.kind);
        if amount > 0.0 {
            settings.goal.current += amount;
        }
        amount > 0.0
    };
    if added {
        shell.save_settings();
        update_goal(shell);
    }
}

/// Sends the goal bar as the settings describe it, and first who sees it
/// and the alerts.
pub(crate) fn update_goal(shell: &Shell) {
    let (seen, view) = {
        let settings = shell.settings.borrow();
        let seen = crate::selective::overlay(&settings.alerts, &settings.goal);
        (seen, goal_view(&settings.goal))
    };
    shell.commands.send(seen);
    shell.commands.send(Command::SetGoal(view));
}

pub(crate) fn goal_view(goal: &GoalSettings) -> Option<GoalView> {
    if goal.kind == GoalKind::Off || goal.target <= 0.0 {
        return None;
    }
    let number = |n: f64| {
        if goal.kind == GoalKind::Tips {
            format!("{n:.2}")
        } else {
            format!("{}", n.floor())
        }
    };
    let title = clean(&goal.title, MAX_TITLE);
    Some(GoalView {
        label: format!(
            "{title}: {} / {}",
            number(goal.current),
            number(goal.target)
        ),
        fraction: (goal.current / goal.target).clamp(0.0, 1.0) as f32,
        position: goal.position,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tip() -> ActivityKind {
        ActivityKind::Tip {
            amount: "€2.50".into(),
            value: 2.5,
            currency: "EUR".into(),
        }
    }

    #[test]
    fn goals_count_the_right_events() {
        assert_eq!(goal_amount(GoalKind::Follows, &ActivityKind::Follow), 1.0);
        assert_eq!(goal_amount(GoalKind::Subs, &ActivityKind::Follow), 0.0);
        let gift = ActivityKind::GiftSubs { tier: 1, count: 5 };
        assert_eq!(goal_amount(GoalKind::Subs, &gift), 5.0);
        assert_eq!(goal_amount(GoalKind::Tips, &tip()), 2.5);
        assert_eq!(goal_amount(GoalKind::Off, &tip()), 0.0);

        let goal = GoalSettings {
            kind: GoalKind::Tips,
            title: "Tip goal".into(),
            target: 50.0,
            current: 12.5,
            ..GoalSettings::default()
        };
        let view = goal_view(&goal).unwrap();
        assert_eq!(view.label, "Tip goal: 12.50 / 50.00");
        assert!((view.fraction - 0.25).abs() < 1e-6);
        assert!(goal_view(&GoalSettings::default()).is_none());
    }

    #[test]
    fn alert_texts() {
        let settings = AlertSettings::default();
        let activity = Activity {
            service: onyxcast_services::Service::Streamlabs,
            kind: tip(),
            user: Some("Ada".into()),
            message: "Great\nstream!".into(),
            channel: None,
            at: std::time::SystemTime::now(),
        };
        let alert = view(&settings, &activity, None);
        assert_eq!(alert.title, "Ada tipped €2.50!");
        assert_eq!(alert.message, "Great stream!");
        assert!(wanted(&settings, &activity.kind));
        assert_eq!(clean(&"x".repeat(300), 10).chars().count(), 10);

        // One of a thing takes the singular (QA F36).
        let title = |kind| {
            let activity = Activity {
                kind,
                ..activity.clone()
            };
            view(&settings, &activity, None).title
        };
        assert_eq!(title(ActivityKind::Cheer { bits: 1 }), "Ada cheered 1 bit!");
        assert_eq!(
            title(ActivityKind::Raid { viewers: 1 }),
            "Ada is raiding with 1 viewer!"
        );
        assert_eq!(
            title(ActivityKind::Resubscription { tier: 1, months: 2 }),
            "Ada resubscribed for 2 months!"
        );
    }
}
