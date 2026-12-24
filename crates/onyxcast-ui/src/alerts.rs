//! On-stream alerts and the goal bar (`docs/concept.md` §5.7): which
//! events become alerts, the queue that shows them one after another, and
//! the goal's progress. The core draws them with libobs sources.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::time::Duration;

use onyxcast_core::{
    ALERT_FONT, AlertEvent, AlertSettings, AlertView, AlertWords, Command, GoalKind, GoalSettings,
    GoalView, clean_alert_text,
};
use onyxcast_i18n::tr;
use onyxcast_services::{Activity, ActivityKind};
use slint::Timer;

use crate::{Shell, current_shell};

/// Alerts waiting beyond this are dropped (a raid of gift bombs).
const MAX_QUEUED: usize = 30;
/// A pause between two alerts, in which the first one goes.
const GAP: Duration = Duration::from_millis(600);
/// Longest title of the goal, in characters.
const MAX_TITLE: usize = 80;

#[derive(Default)]
pub(crate) struct Alerts {
    queue: RefCell<VecDeque<AlertView>>,
    /// An alert is on screen (or in the pause after one).
    busy: Cell<bool>,
    /// The alert on screen is a test one.
    testing: Cell<bool>,
    timer: Timer,
    /// Files and fonts the user was told are gone.
    told: RefCell<HashSet<String>>,
    /// The fonts alerts can have, once they were needed.
    fonts: RefCell<Vec<String>>,
}

/// A follow, sub, cheer, raid or tip arrived. YouTube's and Kick's stay out
/// of the picture, alerts and goal bar alike: Twitch's simulcasting rules
/// (Terms of Service, section 11) forbid them on the Twitch stream.
pub(crate) fn activity(shell: &Shell, activity: &Activity) {
    if activity.service.is_foreign() {
        return;
    }
    count_towards_goal(shell, activity);
    let Some((event, words, amount)) = event_of(activity) else {
        return;
    };
    let alert = {
        let settings = shell.settings.borrow();
        let alerts = &settings.alerts;
        alerts.wants(event, amount).then(|| {
            let step = alerts.events.get(event).step_at(amount);
            view(shell, alerts, Some(event), step, &words)
        })
    };
    if let Some(alert) = alert {
        enqueue(shell, alert);
    }
}

/// Shows a sample alert with these settings: the default look (`None`), or
/// an event's, at one of its steps.
pub(crate) fn test(
    shell: &Shell,
    settings: &AlertSettings,
    event: Option<AlertEvent>,
    step: Option<usize>,
) {
    let alert = view(shell, settings, event, step, &sample(settings, event, step));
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

/// Somebody who does what the event is about.
fn sample(settings: &AlertSettings, event: Option<AlertEvent>, step: Option<usize>) -> AlertWords {
    let own = event.map(|event| settings.events.get(event));
    let usual = match event {
        Some(AlertEvent::Resub) => 12.0,
        Some(AlertEvent::Gift | AlertEvent::Tip) => 5.0,
        Some(AlertEvent::Raid) => 25.0,
        Some(AlertEvent::Redemption) => 500.0,
        _ => 100.0,
    };
    let step = own.zip(step).and_then(|(own, i)| own.steps.get(i));
    let amount = step.map_or_else(
        || own.map_or(usual, |own| own.minimum.max(usual)),
        |step| step.from,
    );
    let has_message = event.is_none_or(|event| event.placeholders().contains(&"message"));
    AlertWords {
        name: "Onyxcast".into(),
        count: amount.ceil() as i64,
        amount: format!("€{amount:.2}"),
        reward: tr!("Drink some water").into(),
        message: if has_message {
            tr!("This is a test alert").into()
        } else {
            String::new()
        },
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
    let seconds = alert.look.duration_secs.clamp(1, 60);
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

/// Which alert an event can show, what its text says, and the amount that
/// counts for the steps.
fn event_of(activity: &Activity) -> Option<(AlertEvent, AlertWords, f64)> {
    let mut words = AlertWords {
        name: (activity.user.as_deref())
            .unwrap_or(tr!("Anonymous"))
            .to_owned(),
        message: activity.message.clone(),
        ..AlertWords::default()
    };
    let mut counted = |event, count: i64| {
        words.count = count;
        (event, count as f64)
    };
    let (event, amount) = match &activity.kind {
        ActivityKind::Follow => (AlertEvent::Follow, 0.0),
        ActivityKind::Subscription { .. } => (AlertEvent::Sub, 0.0),
        ActivityKind::Resubscription { months, .. } => {
            counted(AlertEvent::Resub, i64::from(*months))
        }
        ActivityKind::GiftSubs { count, .. } => counted(AlertEvent::Gift, i64::from(*count)),
        ActivityKind::Cheer { bits } => counted(AlertEvent::Cheer, i64::from(*bits)),
        ActivityKind::Raid { viewers } => counted(AlertEvent::Raid, i64::from(*viewers)),
        ActivityKind::Tip { amount, value, .. } => {
            words.amount.clone_from(amount);
            (AlertEvent::Tip, *value)
        }
        ActivityKind::Redemption { reward, cost, .. } => {
            words.reward.clone_from(reward);
            words.count = i64::from(*cost);
            (AlertEvent::Redemption, 0.0)
        }
        // Only on YouTube and Kick, which get no alerts.
        ActivityKind::SuperChat { .. }
        | ActivityKind::Membership { .. }
        | ActivityKind::MemberMilestone { .. }
        | ActivityKind::GiftMemberships { .. }
        | ActivityKind::Kicks { .. } => return None,
    };
    Some((event, words, amount))
}

/// The alert for an event; `None` for one in the default look, which says
/// the same as a follow. What it names but isn't there is replaced, which
/// the user hears of once.
fn view(
    shell: &Shell,
    settings: &AlertSettings,
    event: Option<AlertEvent>,
    step: Option<usize>,
    words: &AlertWords,
) -> AlertView {
    let found = settings.find(event, step);
    for path in &found.missing {
        let of_default = settings.find(None, None).missing.contains(path);
        tell_missing(shell, path, of_default);
    }
    let mut look = settings.look_of(event).clone();
    look.image = found.image;
    if !look.font.is_empty() && !has_font(shell, &look.font) {
        if shell.alerts.told.borrow_mut().insert(look.font.clone()) {
            shell.notice(&tr!(
                "The font “{0}” isn't on this PC, so the alerts use {1}",
                look.font,
                ALERT_FONT
            ));
        }
        look.font.clear();
    }
    let own = event.and_then(|event| settings.events.get(event).text.as_deref());
    let event = event.unwrap_or(AlertEvent::Follow);
    AlertView {
        title: event.title(own, words),
        message: event.message(own, words),
        sound: found.sound,
        monitor: settings.monitor_sound,
        look,
    }
}

fn tell_missing(shell: &Shell, path: &Path, of_default: bool) {
    let key = path.display().to_string();
    if !shell.alerts.told.borrow_mut().insert(key) {
        return;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    log::warn!("a file of the alerts is missing: {}", path.display());
    shell.notice(&if of_default {
        tr!("“{0}” is missing, so the alerts come without it", name)
    } else {
        tr!(
            "“{0}” is missing, so its alerts use the default look's instead",
            name
        )
    });
}

/// The fonts alerts can have, by name.
pub(crate) fn fonts(shell: &Shell) -> Vec<String> {
    let mut fonts = shell.alerts.fonts.borrow_mut();
    if fonts.is_empty() {
        *fonts = onyxcast_core::drawable_font_families();
    }
    fonts.clone()
}

/// Whether a font is on this PC; one installed just now counts.
fn has_font(shell: &Shell, name: &str) -> bool {
    let is_there = |fonts: &[String]| fonts.iter().any(|f| f.eq_ignore_ascii_case(name));
    if is_there(&fonts(shell)) {
        return true;
    }
    if shell.alerts.told.borrow().contains(name) {
        return false;
    }
    shell.alerts.fonts.borrow_mut().clear();
    is_there(&fonts(shell))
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
    let title = clean_alert_text(&goal.title, MAX_TITLE);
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
    fn events_become_alerts() {
        let of = |kind| {
            let activity = Activity {
                service: onyxcast_services::Service::Streamlabs,
                kind,
                user: Some("Ada".into()),
                message: "Great stream!".into(),
                channel: None,
                at: std::time::SystemTime::now(),
            };
            event_of(&activity)
        };
        let (event, words, amount) = of(tip()).unwrap();
        assert_eq!((event, amount), (AlertEvent::Tip, 2.5));
        assert_eq!(words.amount, "€2.50");
        assert_eq!((&*words.name, &*words.message), ("Ada", "Great stream!"));

        let (event, words, amount) = of(ActivityKind::Raid { viewers: 40 }).unwrap();
        assert_eq!((event, words.count, amount), (AlertEvent::Raid, 40, 40.0));
        let resub = ActivityKind::Resubscription { tier: 1, months: 7 };
        assert_eq!(of(resub).unwrap().2, 7.0);
        let redemption = ActivityKind::Redemption {
            id: "1".into(),
            reward_id: "2".into(),
            reward: "Hydrate".into(),
            cost: 300,
        };
        let (event, words, _) = of(redemption).unwrap();
        assert_eq!((event, words.count), (AlertEvent::Redemption, 300));
        assert_eq!(words.reward, "Hydrate");
        // Off until the user wants it.
        let settings = AlertSettings::default();
        assert!(!settings.wants(event, 0.0));
        assert!(of(ActivityKind::Kicks { amount: 5 }).is_none());
    }

    #[test]
    fn samples_fit_the_form() {
        let mut settings = AlertSettings::default();
        let cheer = Some(AlertEvent::Cheer);
        assert_eq!(sample(&settings, cheer, None).count, 100);
        settings.events.cheer.minimum = 200.0;
        settings.events.cheer.steps.push(onyxcast_core::AlertStep {
            from: 1000.0,
            ..Default::default()
        });
        assert_eq!(sample(&settings, cheer, None).count, 200);
        assert_eq!(sample(&settings, cheer, Some(0)).count, 1000);
        let tip = sample(&settings, Some(AlertEvent::Tip), None);
        assert_eq!(tip.amount, "€5.00");
        // The default look's is what it always was.
        let usual = sample(&settings, None, None);
        assert_eq!(usual.message, "This is a test alert");
        assert_eq!(
            sample(&settings, Some(AlertEvent::Follow), None).message,
            ""
        );
    }
}
