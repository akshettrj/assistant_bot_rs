//! The `/air` grammar, shared by text commands and panel buttons (whose
//! callback data are the same words).

use super::{
    model::{Display, Preset, PurifierChange, Timer},
    rules::{self, RuleCommand},
    schedule::{self, ScheduleCommand},
    settings::PurifierSettings,
};

pub const USAGE: &str = "\
/air — control panel
/air on | off | toggle
/air auto | sleep | medium | turbo
/air lock | unlock
/air display on | dim | off (/air display to pick)
/air beep on | off
/air timer 2h | off (/air timer to pick)
/air status | info | raw | list | help
/air schedules — list, pause and run them
/air schedule add <name> <HH:MM> [daily|weekdays|mon,wed…] <action>
/air schedule <name> pause | resume | run | remove
/air rules — list and pause them
/air rule add <name> [between <HH:MM> <HH:MM>] when <pm25|allergen> <above|below> <n> [for 5m] \
                         <action>
/air rule <name> pause | resume | remove

Start with a purifier's name to pick one, e.g. /air bedroom turbo.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Panel,
    Status,
    /// Model, firmware, filters.
    Info,
    /// The reported keys, to map new models.
    Raw,
    List,
    Help,
    Toggle,
    Change(PurifierChange),
    /// The display's choices, on the panel.
    DisplayPicker,
    /// The timer's choices, on the panel.
    TimerPicker,
    Schedules,
    Schedule(ScheduleCommand),
    Rules,
    Rule(RuleCommand),
}

/// A parsed `/air` invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The purifier named in the command, if any.
    pub purifier: Option<String>,
    pub action: Action,
}

pub fn parse(args: &str, settings: &PurifierSettings) -> Result<Request, String> {
    let mut words = args.split_whitespace().peekable();
    let purifier = words
        .next_if(|word| settings.devices().contains_key(&word.to_ascii_lowercase()))
        .map(str::to_ascii_lowercase);
    let verb = words.next().map(str::to_ascii_lowercase);
    let rest: Vec<String> = words.map(str::to_ascii_lowercase).collect();
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();

    let change = |change: PurifierChange| Ok(Action::Change(change));
    let action = match (verb.as_deref(), rest.as_slice()) {
        (None | Some("panel"), []) => Ok(Action::Panel),
        (Some("status" | "state"), []) => Ok(Action::Status),
        (Some("info"), []) => Ok(Action::Info),
        (Some("raw"), []) => Ok(Action::Raw),
        (Some("list" | "purifiers"), []) => Ok(Action::List),
        (Some("help"), []) => Ok(Action::Help),
        (Some("schedules"), []) => Ok(Action::Schedules),
        (Some("schedule"), words) => {
            schedule::parse_command(words, purifier.as_deref(), settings).map(Action::Schedule)
        }
        (Some("rules"), []) => Ok(Action::Rules),
        (Some("rule"), words) => {
            rules::parse_command(words, purifier.as_deref(), settings).map(Action::Rule)
        }
        (Some("toggle"), []) => Ok(Action::Toggle),
        (Some("on"), []) => change(PurifierChange {
            on: Some(true),
            ..Default::default()
        }),
        (Some("off"), []) => change(PurifierChange {
            on: Some(false),
            ..Default::default()
        }),
        (Some("lock"), []) => change(PurifierChange {
            child_lock: Some(true),
            ..Default::default()
        }),
        (Some("unlock"), []) => change(PurifierChange {
            child_lock: Some(false),
            ..Default::default()
        }),
        (Some("display" | "light"), []) => Ok(Action::DisplayPicker),
        (Some("display" | "light"), [value]) => match Display::parse(value) {
            Some(display) => change(PurifierChange {
                display: Some(display),
                ..Default::default()
            }),
            None => Err(format!("the display can be on, dim or off, not `{value}`")),
        },
        (Some("display" | "light"), _) => Err("use `display on`, `dim` or `off`".into()),
        (Some("beep"), [value @ ("on" | "off")]) => change(PurifierChange {
            beep: Some(*value == "on"),
            ..Default::default()
        }),
        (Some("beep"), _) => Err("use `beep on` or `beep off`".into()),
        (Some("timer"), []) => Ok(Action::TimerPicker),
        (Some("timer"), hours) => parse_timer(&hours.concat()).map(|timer| {
            Action::Change(PurifierChange {
                timer: Some(timer),
                ..Default::default()
            })
        }),
        (Some(verb), []) if Preset::parse(verb).is_some() => change(PurifierChange {
            preset: Preset::parse(verb),
            ..Default::default()
        }),
        (Some(verb), [_, ..]) if takes_no_argument(verb) => {
            Err(format!("`{verb}` takes no argument"))
        }
        (Some(other), _) => Err(format!("unknown command `{other}`")),
        (None, _) => unreachable!("no verb means no words"),
    }?;

    Ok(Request { purifier, action })
}

fn takes_no_argument(verb: &str) -> bool {
    matches!(
        verb,
        "panel"
            | "status"
            | "state"
            | "info"
            | "raw"
            | "list"
            | "purifiers"
            | "help"
            | "schedules"
            | "rules"
            | "toggle"
            | "on"
            | "off"
            | "lock"
            | "unlock"
    ) || Preset::parse(verb).is_some()
}

/// `2h`, `2`, `2 hours`; `off` or `0` for none.
fn parse_timer(text: &str) -> Result<Timer, String> {
    if text == "off" {
        return Ok(Timer::Off);
    }
    let digits = ["hours", "hour", "hrs", "hr", "h"]
        .iter()
        .find_map(|unit| text.strip_suffix(unit))
        .unwrap_or(text);
    match digits.parse::<u8>() {
        Ok(0) => Ok(Timer::Off),
        Ok(hours) => Ok(Timer::Hours(hours)),
        Err(_) => Err(format!(
            "the timer takes hours (`timer 2h`) or `off`, not `{text}`"
        )),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn settings() -> PurifierSettings {
        serde_json::from_value(json!({
            "devices": {"bedroom": {"address": "a"}, "office": {"address": "b"}}
        }))
        .unwrap()
    }

    fn action(args: &str) -> Result<Action, String> {
        parse(args, &settings()).map(|request| request.action)
    }

    fn change(change: PurifierChange) -> Result<Action, String> {
        Ok(Action::Change(change))
    }

    #[test]
    fn parses_commands() {
        assert_eq!(action(""), Ok(Action::Panel));
        assert_eq!(action("status"), Ok(Action::Status));
        assert_eq!(action("INFO"), Ok(Action::Info));
        assert_eq!(action("toggle"), Ok(Action::Toggle));
        assert_eq!(
            action("off"),
            change(PurifierChange {
                on: Some(false),
                ..Default::default()
            })
        );
        assert_eq!(
            action("Turbo"),
            change(PurifierChange {
                preset: Some(Preset::Turbo),
                ..Default::default()
            })
        );
        assert_eq!(
            action("unlock"),
            change(PurifierChange {
                child_lock: Some(false),
                ..Default::default()
            })
        );
        assert_eq!(
            action("display dim"),
            change(PurifierChange {
                display: Some(Display::Dim),
                ..Default::default()
            })
        );
        assert_eq!(action("display"), Ok(Action::DisplayPicker));
        assert_eq!(
            action("beep off"),
            change(PurifierChange {
                beep: Some(false),
                ..Default::default()
            })
        );
        assert_eq!(action("timer"), Ok(Action::TimerPicker));
    }

    #[test]
    fn parses_timers() {
        for (text, timer) in [
            ("timer 2h", Timer::Hours(2)),
            ("timer 2", Timer::Hours(2)),
            ("timer 12 hours", Timer::Hours(12)),
            ("timer off", Timer::Off),
            ("timer 0", Timer::Off),
        ] {
            assert_eq!(
                action(text),
                change(PurifierChange {
                    timer: Some(timer),
                    ..Default::default()
                }),
                "{text}"
            );
        }
        assert!(action("timer soon").is_err());
    }

    #[test]
    fn names_a_purifier_first() {
        let request = parse("office sleep", &settings()).unwrap();
        assert_eq!(request.purifier.as_deref(), Some("office"));
        assert_eq!(parse("sleep", &settings()).unwrap().purifier, None);
    }

    #[test]
    fn rejects_bad_commands() {
        for (args, error) in [
            ("fly", "unknown command"),
            ("on now", "takes no argument"),
            ("turbo please", "takes no argument"),
            ("display rainbow", "on, dim or off"),
            ("beep", "beep on"),
        ] {
            let message = action(args).unwrap_err();
            assert!(message.contains(error), "{args}: {message}");
        }
    }

    #[test]
    fn usage_commands_parse() {
        for line in [
            "schedules",
            "rules",
            "on",
            "off",
            "toggle",
            "auto",
            "sleep",
            "medium",
            "turbo",
            "lock",
            "unlock",
            "display on",
            "display dim",
            "display off",
            "beep on",
            "beep off",
            "timer 2h",
            "timer off",
            "status",
            "info",
            "raw",
            "list",
            "help",
        ] {
            assert!(action(line).is_ok(), "{line}");
        }
    }
}
