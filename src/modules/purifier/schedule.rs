//! Schedules: `/air` actions run at a time of day, stored under
//! `[modules.purifier.schedules.<name>]`. When they are due and the
//! `schedule …` words are shared with the lights ([`shared`]).

use serde::{Deserialize, Serialize};

use super::{
    command::{self, Action},
    settings::PurifierSettings,
};
use crate::{
    devices::schedule::{self as shared, Manage, Scheduled, Words},
    scheduling::{Recurrence, TimeOfDay, Weekdays},
};

const USAGE: &str = "use `schedule add <name> <HH:MM> [days] <action>` or `schedule <name> \
                     pause|resume|run|remove`";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// The time of day, `HH:MM`.
    pub at: TimeOfDay,
    /// daily (default), weekdays, weekends, mon,wed,fri or mon-fri.
    #[serde(default)]
    pub days: Weekdays,
    /// The purifier; the default one if unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purifier: Option<String>,
    /// What to do, in `/air` words: `sleep`, `off`, `timer 2h`, ...
    pub action: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

impl Scheduled for Schedule {
    fn recurrence(&self) -> Recurrence {
        Recurrence {
            at: self.at,
            days: self.days,
        }
    }

    fn is_enabled(&self) -> bool {
        self.enabled
    }
}

impl Schedule {
    /// The action to run: a change of the purifier (or a toggle).
    pub fn action(&self, settings: &PurifierSettings) -> Result<Action, String> {
        let request = command::parse(&self.action, settings)?;
        if request.purifier.is_some() {
            return Err(format!(
                "`{}`: set the purifier with `purifier`, not in the action",
                self.action
            ));
        }
        match request.action {
            action @ (Action::Change(_) | Action::Toggle) => Ok(action),
            _ => Err(format!("`{}` doesn't change a purifier", self.action)),
        }
    }

    /// The purifier this schedule controls.
    pub fn purifier<'a>(&'a self, settings: &'a PurifierSettings) -> Option<&'a str> {
        self.purifier.as_deref().or(settings.default_device())
    }

    pub fn validate(&self, settings: &PurifierSettings) -> Result<(), String> {
        self.action(settings)?;
        match self.purifier(settings) {
            Some(purifier) if settings.devices().contains_key(purifier) => Ok(()),
            Some(purifier) => Err(format!("purifier `{purifier}` is not configured")),
            None => Err("set `purifier`: there are several purifiers and no default".into()),
        }
    }

    /// E.g. `23:00 daily · bedroom · sleep`.
    pub fn describe(&self, settings: &PurifierSettings) -> String {
        let mut text = format!("{} {}", self.at, self.days);
        if let Some(purifier) = self.purifier(settings)
            && settings.devices().len() > 1
        {
            text.push_str(&format!(" · {purifier}"));
        }
        text.push_str(&format!(" · {}", self.action));
        text
    }
}

/// A `/air schedule …` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleCommand {
    Add { name: String, schedule: Schedule },
    Manage(Manage),
}

/// Parses the words after `schedule`:
/// - `add <name> <HH:MM> [days] <action…>`
/// - `<name> pause | resume | run | remove`
pub fn parse_command(
    words: &[&str],
    purifier: Option<&str>,
    settings: &PurifierSettings,
) -> Result<ScheduleCommand, String> {
    let known: Vec<_> = settings.schedules().keys().map(String::as_str).collect();
    match shared::parse(words, &known, USAGE)? {
        Words::Add(added) => {
            if added.rest.is_empty() {
                return Err("the schedule needs an action, e.g. `sleep` or `off`".into());
            }
            let schedule = Schedule {
                at: added.at,
                days: added.days,
                purifier: purifier.map(str::to_string),
                action: added.rest.join(" "),
                enabled: true,
            };
            settings.validate_new_schedule_name(&added.name)?;
            schedule.validate(settings)?;
            Ok(ScheduleCommand::Add {
                name: added.name,
                schedule,
            })
        }
        Words::Manage(manage) => Ok(ScheduleCommand::Manage(manage)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::modules::purifier::model::{Preset, PurifierChange, Timer};

    fn settings(schedules: serde_json::Value) -> Result<PurifierSettings, String> {
        serde_json::from_value(json!({
            "devices": {"bedroom": {"address": "a"}},
            "schedules": schedules,
        }))
        .map_err(|error| error.to_string())
    }

    #[test]
    fn valid_schedules_load() {
        let loaded = settings(json!({
            "night": {"at": "23:00", "action": "sleep"},
            "morning": {"at": "07:30", "days": "weekdays", "action": "auto", "enabled": false},
        }))
        .unwrap();
        let night = &loaded.schedules()["night"];
        assert_eq!(
            night.action(&loaded),
            Ok(Action::Change(PurifierChange {
                preset: Some(Preset::Sleep),
                ..Default::default()
            }))
        );
        assert_eq!(night.purifier(&loaded), Some("bedroom"));
        assert_eq!(night.describe(&loaded), "23:00 daily · sleep");
        assert!(!loaded.schedules()["morning"].enabled);
    }

    #[test]
    fn invalid_schedules_are_rejected() {
        for (schedules, error) in [
            (
                json!({"x": {"at": "23:00", "action": "fly"}}),
                "unknown command",
            ),
            (
                json!({"x": {"at": "23:00", "action": "status"}}),
                "doesn't change",
            ),
            (
                json!({"x": {"at": "23:00", "action": "bedroom off"}}),
                "set the purifier",
            ),
            (
                json!({"x": {"at": "23:00", "action": "off", "purifier": "attic"}}),
                "not configured",
            ),
            (json!({"x": {"at": "25:00", "action": "off"}}), ""),
        ] {
            let message = settings(schedules).unwrap_err();
            assert!(message.contains(error), "{message}");
        }
    }

    #[test]
    fn parses_schedule_commands() {
        let loaded = settings(json!({"night": {"at": "23:00", "action": "sleep"}})).unwrap();
        assert_eq!(
            parse_command(
                &["add", "nap", "14:00", "weekends", "timer", "2h"],
                None,
                &loaded
            ),
            Ok(ScheduleCommand::Add {
                name: "nap".into(),
                schedule: Schedule {
                    at: "14:00".parse().unwrap(),
                    days: "weekends".parse().unwrap(),
                    purifier: None,
                    action: "timer 2h".into(),
                    enabled: true,
                },
            })
        );
        assert_eq!(
            parse_command(&["night", "run"], None, &loaded),
            Ok(ScheduleCommand::Manage(Manage::Run("night".into())))
        );
        assert!(
            parse_command(&["add", "night", "22:00", "off"], None, &loaded)
                .unwrap_err()
                .contains("already")
        );
        assert!(parse_command(&["add", "x", "22:00"], None, &loaded).is_err());
        let timer = Schedule {
            at: "14:00".parse().unwrap(),
            days: Weekdays::DAILY,
            purifier: None,
            action: "timer 2h".into(),
            enabled: true,
        };
        assert_eq!(
            timer.action(&loaded),
            Ok(Action::Change(PurifierChange {
                timer: Some(Timer::Hours(2)),
                ..Default::default()
            }))
        );
    }
}
