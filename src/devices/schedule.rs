//! Schedules of device actions, shared by the device modules: when they are
//! due, and the words of `schedule add …` and `schedule <name> pause | …`.
//!
//! Each module keeps its own schedule type (its action, its device, a
//! light's fade) and implements [`Scheduled`] for it.

use std::{collections::HashMap, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;

use crate::scheduling::{Recurrence, TimeOfDay, Weekdays};

/// How late a schedule may still run (e.g. after a restart).
pub const GRACE: TimeDelta = TimeDelta::minutes(2);

/// How often the schedulers look for due schedules.
pub const TICK: Duration = Duration::from_secs(15);

/// When a module's schedule runs.
pub trait Scheduled {
    fn recurrence(&self) -> Recurrence;

    fn is_enabled(&self) -> bool;
}

/// The schedules to run now: enabled, with an occurrence in the last
/// [`GRACE`] that hasn't run yet (per `fired`, which maps a schedule to its
/// last run occurrence).
pub fn due<'a, S: Scheduled + 'a>(
    schedules: impl IntoIterator<Item = (&'a String, &'a S)>,
    now: DateTime<Tz>,
    fired: &HashMap<String, DateTime<Utc>>,
) -> Vec<(&'a str, DateTime<Utc>)> {
    schedules
        .into_iter()
        .filter(|(_, schedule)| schedule.is_enabled())
        .filter_map(|(name, schedule)| {
            let occurrence = schedule.recurrence().previous(now)?.with_timezone(&Utc);
            let recent = now.with_timezone(&Utc) - occurrence <= GRACE;
            let new = fired.get(name).is_none_or(|last| *last < occurrence);
            (recent && new).then_some((name.as_str(), occurrence))
        })
        .collect()
}

/// The start of `add <name> <HH:MM> [days] <rest…>`; the module reads its
/// action (and options) from `rest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added<'a> {
    pub name: String,
    pub at: TimeOfDay,
    pub days: Weekdays,
    pub rest: Vec<&'a str>,
}

/// What can be done to an existing schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Manage {
    Enable { name: String, enabled: bool },
    Run(String),
    Remove(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Words<'a> {
    Add(Added<'a>),
    Manage(Manage),
}

/// Parses the words after `schedule`, given the names of the existing
/// schedules; `usage` is the error for anything else.
pub fn parse<'a>(words: &[&'a str], known: &[&str], usage: &str) -> Result<Words<'a>, String> {
    match words {
        ["add", name, at, rest @ ..] => {
            let at: TimeOfDay = at.parse()?;
            let (days, rest) = match rest.split_first() {
                Some((days, rest)) if days.parse::<Weekdays>().is_ok() => (days.parse()?, rest),
                _ => (Weekdays::DAILY, rest),
            };
            Ok(Words::Add(Added {
                name: name.to_ascii_lowercase(),
                at,
                days,
                rest: rest.to_vec(),
            }))
        }
        [name, verb] => {
            let name = name.to_ascii_lowercase();
            if !known.contains(&name.as_str()) {
                return Err(unknown(&name, known));
            }
            let manage = match verb.to_ascii_lowercase().as_str() {
                "pause" | "off" | "disable" => Manage::Enable {
                    name,
                    enabled: false,
                },
                "resume" | "on" | "enable" => Manage::Enable {
                    name,
                    enabled: true,
                },
                "run" | "now" => Manage::Run(name),
                "remove" | "delete" => Manage::Remove(name),
                _ => return Err(usage.into()),
            };
            Ok(Words::Manage(manage))
        }
        _ => Err(usage.into()),
    }
}

/// The error for a schedule that doesn't exist.
pub fn unknown(name: &str, known: &[&str]) -> String {
    if known.is_empty() {
        format!("there is no schedule `{name}` (none are configured)")
    } else {
        format!("there is no schedule `{name}`; known: {}", known.join(", "))
    }
}

/// When a schedule runs next: `next Mon 24 Nov 07:30`, `paused` or `never`.
pub fn next_run(schedule: &impl Scheduled, now: DateTime<Tz>) -> String {
    if !schedule.is_enabled() {
        return "paused".to_string();
    }
    schedule.recurrence().next(now).map_or_else(
        || "never".to_string(),
        |next| format!("next {}", next.format("%a %d %b %H:%M")),
    )
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    struct Every {
        at: &'static str,
        enabled: bool,
    }

    impl Scheduled for Every {
        fn recurrence(&self) -> Recurrence {
            Recurrence {
                at: self.at.parse().unwrap(),
                days: Weekdays::DAILY,
            }
        }

        fn is_enabled(&self) -> bool {
            self.enabled
        }
    }

    #[test]
    fn schedules_are_due_once_within_the_grace_period() {
        let schedules: HashMap<String, Every> = [
            (
                "wake".to_string(),
                Every {
                    at: "07:00",
                    enabled: true,
                },
            ),
            (
                "paused".to_string(),
                Every {
                    at: "07:00",
                    enabled: false,
                },
            ),
            (
                "later".to_string(),
                Every {
                    at: "08:00",
                    enabled: true,
                },
            ),
        ]
        .into();
        let at = |hour, minute| {
            chrono_tz::UTC
                .with_ymd_and_hms(2026, 11, 23, hour, minute, 0)
                .unwrap()
        };
        let mut fired = HashMap::new();

        let due_now = due(&schedules, at(7, 1), &fired);
        assert_eq!(
            due_now.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            ["wake"]
        );
        fired.insert("wake".to_string(), due_now[0].1);
        assert!(due(&schedules, at(7, 1), &fired).is_empty(), "ran already");
        assert!(
            due(
                &HashMap::from([(
                    "x".to_string(),
                    Every {
                        at: "07:00",
                        enabled: true
                    }
                )]),
                at(7, 3),
                &HashMap::new()
            )
            .is_empty(),
            "too late"
        );
    }

    #[test]
    fn parses_schedule_words() {
        let known = ["night"];
        assert_eq!(
            parse(
                &["add", "Wake", "07:30", "weekdays", "auto"],
                &known,
                "usage"
            ),
            Ok(Words::Add(Added {
                name: "wake".into(),
                at: "07:30".parse().unwrap(),
                days: "weekdays".parse().unwrap(),
                rest: vec!["auto"],
            }))
        );
        let Ok(Words::Add(added)) = parse(&["add", "x", "22:00", "sleep"], &known, "usage") else {
            panic!("an add");
        };
        assert_eq!(added.days, Weekdays::DAILY);
        assert_eq!(added.rest, ["sleep"]);

        assert_eq!(
            parse(&["night", "pause"], &known, "usage"),
            Ok(Words::Manage(Manage::Enable {
                name: "night".into(),
                enabled: false
            }))
        );
        assert_eq!(
            parse(&["night", "run"], &known, "usage"),
            Ok(Words::Manage(Manage::Run("night".into())))
        );
        assert!(
            parse(&["day", "run"], &known, "usage")
                .unwrap_err()
                .contains("known: night")
        );
        assert_eq!(
            parse(&["night", "fly"], &known, "usage"),
            Err("usage".into())
        );
        assert!(parse(&["add", "x", "25:00", "sleep"], &known, "usage").is_err());
    }
}
