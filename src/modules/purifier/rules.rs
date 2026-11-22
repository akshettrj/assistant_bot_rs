//! Rules: `/air` actions run when the air calls for them, e.g. turbo while
//! the PM2.5 stays above 55 for 5 minutes, stored under
//! `[modules.purifier.rules.<name>]`.
//!
//! The [`Engine`] is pure: the watcher feeds it the states the purifier
//! reports, with the clock, and applies the rules it returns.
//! - A rule fires once when its condition has held for its `for`; it fires
//!   again only after the condition has been false for as long (so a boost/calm
//!   pair doesn't flap).
//! - A rule only applies in its `between` window, if it has one.
//! - A change of the power or the preset that no rule made (from the purifier's
//!   buttons, the app or `/air`) pauses the rules for the `manual_hold`.
//! - Rules don't turn on a purifier that's off, unless their action is `on`.

use std::{
    collections::HashMap,
    fmt,
    str::FromStr,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use super::{
    command::{self, Action},
    model::{Known, Preset, PurifierChange, PurifierState},
    settings::PurifierSettings,
};
use crate::scheduling::{DurationSpec, TimeOfDay};

/// How long after a rule's write its report isn't taken for a manual
/// change.
const EXPECT_WINDOW: Duration = Duration::from_secs(15);

const USAGE: &str = "use `rule add <name> [between <HH:MM> <HH:MM>] when <pm25|allergen> \
                     <above|below> <value> [for <duration>] <action>` or `rule <name> \
                     pause|resume|remove`";

/// What a rule watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reading {
    Pm25,
    Allergen,
}

impl Reading {
    fn of(self, state: &PurifierState) -> Option<u32> {
        match self {
            Self::Pm25 => state.pm25,
            Self::Allergen => state.allergen_index,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Pm25 => "pm25",
            Self::Allergen => "allergen",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        match word {
            "pm25" | "pm2.5" => Some(Self::Pm25),
            "allergen" | "allergens" | "iai" => Some(Self::Allergen),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Comparison {
    Above,
    Below,
}

/// `pm25 above 55`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Condition {
    pub reading: Reading,
    pub comparison: Comparison,
    pub value: u32,
}

impl Condition {
    /// Whether it holds for `state`; `None` when the reading isn't reported.
    pub fn holds(&self, state: &PurifierState) -> Option<bool> {
        let reading = self.reading.of(state)?;
        Some(match self.comparison {
            Comparison::Above => reading > self.value,
            Comparison::Below => reading < self.value,
        })
    }
}

impl FromStr for Condition {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let words: Vec<_> = text.split_whitespace().collect();
        let [reading, comparison, value] = words.as_slice() else {
            return Err(format!(
                "a condition is like `pm25 above 55` or `allergen below 3`, not `{text}`"
            ));
        };
        let reading = Reading::parse(&reading.to_ascii_lowercase())
            .ok_or_else(|| format!("rules watch `pm25` or `allergen`, not `{reading}`"))?;
        let comparison = match comparison.to_ascii_lowercase().as_str() {
            "above" | ">" => Comparison::Above,
            "below" | "<" => Comparison::Below,
            other => return Err(format!("use `above` or `below`, not `{other}`")),
        };
        let value = value
            .parse()
            .map_err(|_| format!("`{value}` is not a number"))?;
        Ok(Self {
            reading,
            comparison,
            value,
        })
    }
}

impl TryFrom<String> for Condition {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Condition> for String {
    fn from(condition: Condition) -> Self {
        condition.to_string()
    }
}

impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let comparison = match self.comparison {
            Comparison::Above => "above",
            Comparison::Below => "below",
        };
        write!(f, "{} {comparison} {}", self.reading.name(), self.value)
    }
}

/// `07:00-23:00`; may span midnight (`23:00-07:00`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Window {
    pub from: TimeOfDay,
    pub to: TimeOfDay,
}

impl Window {
    pub fn contains(&self, time: TimeOfDay) -> bool {
        if self.from <= self.to {
            self.from <= time && time < self.to
        } else {
            time >= self.from || time < self.to
        }
    }
}

impl TryFrom<String> for Window {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let (from, to) = text
            .split_once('-')
            .ok_or_else(|| format!("a window is like `07:00-23:00`, not `{text}`"))?;
        Ok(Self {
            from: from.trim().parse()?,
            to: to.trim().parse()?,
        })
    }
}

impl From<Window> for String {
    fn from(window: Window) -> Self {
        format!("{}-{}", window.from, window.to)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// `pm25 above 55`, `allergen below 3`.
    pub when: Condition,
    /// How long the condition must hold (e.g. `5m`); at once if unset.
    #[serde(rename = "for", default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<DurationSpec>,
    /// What to do, in `/air` words: `turbo`, `auto`, `off`, ...
    pub action: String,
    /// Only between these times (e.g. `07:00-23:00`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub between: Option<Window>,
    /// The purifier; the default one if unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purifier: Option<String>,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

impl Rule {
    /// The change to make.
    pub fn change(&self, settings: &PurifierSettings) -> Result<PurifierChange, String> {
        let request = command::parse(&self.action, settings)?;
        if request.purifier.is_some() {
            return Err(format!(
                "`{}`: set the purifier with `purifier`, not in the action",
                self.action
            ));
        }
        match request.action {
            Action::Change(change) => Ok(change),
            _ => Err(format!("`{}` isn't a change a rule can make", self.action)),
        }
    }

    /// The purifier this rule watches and controls.
    pub fn purifier<'a>(&'a self, settings: &'a PurifierSettings) -> Option<&'a str> {
        self.purifier.as_deref().or(settings.default_device())
    }

    pub fn validate(&self, settings: &PurifierSettings) -> Result<(), String> {
        self.change(settings)?;
        match self.purifier(settings) {
            Some(purifier) if settings.devices().contains_key(purifier) => Ok(()),
            Some(purifier) => Err(format!("purifier `{purifier}` is not configured")),
            None => Err("set `purifier`: there are several purifiers and no default".into()),
        }
    }

    fn hold(&self) -> Duration {
        self.hold.map_or(Duration::ZERO, |hold| hold.0)
    }

    /// E.g. `pm25 above 55 for 5m → turbo · 07:00-23:00`.
    pub fn describe(&self, settings: &PurifierSettings) -> String {
        let mut text = self.when.to_string();
        if let Some(hold) = self.hold {
            text.push_str(&format!(" for {hold}"));
        }
        text.push_str(&format!(" → {}", self.action));
        if let Some(window) = self.between {
            text.push_str(&format!(" · {}", String::from(window)));
        }
        if let Some(purifier) = self.purifier(settings)
            && settings.devices().len() > 1
        {
            text.push_str(&format!(" · {purifier}"));
        }
        text
    }

    /// What the engine needs to know about it.
    pub fn candidate<'a>(
        &self,
        name: &'a str,
        settings: &PurifierSettings,
    ) -> Option<Candidate<'a>> {
        let change = self.change(settings).ok()?;
        Some(Candidate {
            name,
            when: self.when,
            hold: self.hold(),
            between: self.between,
            turns_on: change.on == Some(true),
        })
    }
}

/// A `/air rule …` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleCommand {
    Add { name: String, rule: Rule },
    Enable { name: String, enabled: bool },
    Remove(String),
}

/// Parses the words after `rule`:
/// - `add <name> [between <HH:MM> <HH:MM>] when <reading> <above|below> <value>
///   [for <duration>] <action…>`
/// - `<name> pause | resume | remove`
pub fn parse_command(
    words: &[&str],
    purifier: Option<&str>,
    settings: &PurifierSettings,
) -> Result<RuleCommand, String> {
    match words {
        ["add", name, rest @ ..] => {
            let name = name.to_ascii_lowercase();
            let (between, rest) = match rest {
                ["between", from, to, rest @ ..] => (
                    Some(Window {
                        from: from.parse()?,
                        to: to.parse()?,
                    }),
                    rest,
                ),
                rest => (None, rest),
            };
            let ["when", reading, comparison, value, rest @ ..] = rest else {
                return Err(USAGE.into());
            };
            let when: Condition = format!("{reading} {comparison} {value}").parse()?;
            let (hold, action) = match rest {
                ["for", duration, action @ ..] => {
                    (Some(DurationSpec::try_from(duration.to_string())?), action)
                }
                action => (None, action),
            };
            if action.is_empty() {
                return Err("the rule needs an action, e.g. `turbo` or `auto`".into());
            }
            let rule = Rule {
                when,
                hold,
                action: action.join(" "),
                between,
                purifier: purifier.map(str::to_string),
                enabled: true,
            };
            settings.validate_new_rule_name(&name)?;
            rule.validate(settings)?;
            Ok(RuleCommand::Add { name, rule })
        }
        [name, verb] => {
            let name = name.to_ascii_lowercase();
            if !settings.rules().contains_key(&name) {
                let known: Vec<_> = settings.rules().keys().map(String::as_str).collect();
                return Err(if known.is_empty() {
                    format!("there is no rule `{name}` (none are configured)")
                } else {
                    format!("there is no rule `{name}`; known: {}", known.join(", "))
                });
            }
            match verb.to_ascii_lowercase().as_str() {
                "pause" | "off" | "disable" => Ok(RuleCommand::Enable {
                    name,
                    enabled: false,
                }),
                "resume" | "on" | "enable" => Ok(RuleCommand::Enable {
                    name,
                    enabled: true,
                }),
                "remove" | "delete" => Ok(RuleCommand::Remove(name)),
                _ => Err(USAGE.into()),
            }
        }
        _ => Err(USAGE.into()),
    }
}

/// A rule, as the engine sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate<'a> {
    pub name: &'a str,
    pub when: Condition,
    pub hold: Duration,
    pub between: Option<Window>,
    /// Whether the rule turns the purifier on (else it leaves an off
    /// purifier off).
    pub turns_on: bool,
}

/// One rule's progress.
#[derive(Debug, Default)]
struct Tracker {
    /// Since when the condition holds.
    since: Option<Instant>,
    /// Fired, and not re-armed yet.
    fired: bool,
    /// Since when the condition is false, after firing.
    clear_since: Option<Instant>,
}

impl Tracker {
    /// Whether the rule fires now. One that may not fire (held back) keeps
    /// waiting, and fires once it may.
    fn update(&mut self, holds: bool, hold: Duration, may_fire: bool, now: Instant) -> bool {
        if holds {
            self.clear_since = None;
            let since = *self.since.get_or_insert(now);
            if !self.fired && may_fire && now.saturating_duration_since(since) >= hold {
                self.fired = true;
                return true;
            }
        } else {
            self.since = None;
            if self.fired {
                let clear_since = *self.clear_since.get_or_insert(now);
                if now.saturating_duration_since(clear_since) >= hold {
                    self.fired = false;
                    self.clear_since = None;
                }
            }
        }
        false
    }
}

/// What a manual change looks like: the power and the preset.
type Controls = (bool, Option<Known<Preset>>);

/// The rules of one purifier.
#[derive(Debug, Default)]
pub struct Engine {
    trackers: HashMap<String, Tracker>,
    last: Option<Controls>,
    /// Rules wait until then, after a manual change.
    manual_until: Option<Instant>,
    /// Changes until then are the rules' own.
    expected_until: Option<Instant>,
}

impl Engine {
    /// Fed each state the purifier reports; returns the rules to fire.
    pub fn on_state<'a>(
        &mut self,
        rules: &[Candidate<'a>],
        state: &PurifierState,
        now: Instant,
        time: TimeOfDay,
        manual_hold: Duration,
    ) -> Vec<&'a str> {
        let controls = (state.on, state.preset);
        if let Some(last) = self.last
            && last != controls
            && self.expected_until.is_none_or(|until| now >= until)
        {
            tracing::debug!(?manual_hold, "manual change: the rules wait");
            self.manual_until = Some(now + manual_hold);
        }
        self.last = Some(controls);
        let held_back = self.manual_until.is_some_and(|until| now < until);

        self.trackers
            .retain(|name, _| rules.iter().any(|rule| rule.name == name));
        let mut fire = Vec::new();
        for rule in rules {
            let in_window = rule.between.is_none_or(|window| window.contains(time));
            let holds = in_window && rule.when.holds(state).unwrap_or(false);
            let may_fire = !held_back && (state.on || rule.turns_on);
            let tracker = self.trackers.entry(rule.name.to_string()).or_default();
            if tracker.update(holds, rule.hold, may_fire, now) {
                fire.push(rule.name);
            }
        }
        if !fire.is_empty() {
            self.expected_until = Some(now + EXPECT_WINDOW);
        }
        fire
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    const HOUR: Duration = Duration::from_secs(60 * 60);
    const MINUTE: Duration = Duration::from_secs(60);

    fn settings(rules: serde_json::Value) -> Result<PurifierSettings, String> {
        serde_json::from_value(json!({
            "devices": {"bedroom": {"address": "a"}},
            "rules": rules,
        }))
        .map_err(|error| error.to_string())
    }

    fn state(pm25: u32) -> PurifierState {
        PurifierState {
            on: true,
            preset: Some(Known::Is(Preset::Auto)),
            pm25: Some(pm25),
            ..Default::default()
        }
    }

    fn candidate<'a>(name: &'a str, when: &str, hold: Duration) -> Candidate<'a> {
        Candidate {
            name,
            when: when.parse().unwrap(),
            hold,
            between: None,
            turns_on: false,
        }
    }

    fn noon() -> TimeOfDay {
        TimeOfDay::new(12, 0).unwrap()
    }

    #[test]
    fn rules_load_and_describe_themselves() {
        let loaded = settings(json!({
            "boost": {"when": "pm25 above 55", "for": "5m", "action": "turbo", "between": "07:00-23:00"},
            "calm": {"when": "pm25 below 20", "action": "auto"},
        }))
        .unwrap();
        let boost = &loaded.rules()["boost"];
        assert_eq!(
            boost.describe(&loaded),
            "pm25 above 55 for 5m → turbo · 07:00-23:00"
        );
        assert_eq!(
            boost.change(&loaded),
            Ok(PurifierChange {
                preset: Some(Preset::Turbo),
                ..Default::default()
            })
        );
        assert_eq!(
            loaded.rules()["calm"].describe(&loaded),
            "pm25 below 20 → auto"
        );
    }

    #[test]
    fn invalid_rules_are_rejected() {
        for (rules, error) in [
            (
                json!({"x": {"when": "pm10 above 5", "action": "turbo"}}),
                "pm25",
            ),
            (
                json!({"x": {"when": "pm25 around 5", "action": "turbo"}}),
                "above",
            ),
            (
                json!({"x": {"when": "pm25 above 55", "action": "toggle"}}),
                "isn't a change",
            ),
            (
                json!({"x": {"when": "pm25 above 55", "action": "fly"}}),
                "unknown command",
            ),
            (
                json!({"x": {"when": "pm25 above 55", "action": "turbo", "between": "7-23"}}),
                "",
            ),
        ] {
            let message = settings(rules).unwrap_err();
            assert!(message.contains(error), "{message}");
        }
    }

    #[test]
    fn parses_rule_commands() {
        let loaded =
            settings(json!({"calm": {"when": "pm25 below 20", "action": "auto"}})).unwrap();
        let words = "add boost between 07:00 23:00 when pm25 above 55 for 5m turbo";
        let words: Vec<_> = words.split(' ').collect();
        assert_eq!(
            parse_command(&words, None, &loaded),
            Ok(RuleCommand::Add {
                name: "boost".into(),
                rule: Rule {
                    when: "pm25 above 55".parse().unwrap(),
                    hold: Some(DurationSpec(5 * MINUTE)),
                    action: "turbo".into(),
                    between: Some("07:00-23:00".to_string().try_into().unwrap()),
                    purifier: None,
                    enabled: true,
                },
            })
        );
        let words: Vec<_> = "add quick when allergen above 6 sleep".split(' ').collect();
        let Ok(RuleCommand::Add { rule, .. }) = parse_command(&words, None, &loaded) else {
            panic!("an add");
        };
        assert_eq!(rule.hold, None);
        assert_eq!(rule.when.reading, Reading::Allergen);

        assert_eq!(
            parse_command(&["calm", "pause"], None, &loaded),
            Ok(RuleCommand::Enable {
                name: "calm".into(),
                enabled: false
            })
        );
        assert!(parse_command(&["add", "x", "turbo"], None, &loaded).is_err());
        assert!(parse_command(&["add", "x", "when", "pm25", "above", "5"], None, &loaded).is_err());
        assert!(parse_command(&["nope", "pause"], None, &loaded).is_err());
    }

    #[test]
    fn windows_may_span_midnight() {
        let window: Window = "23:00-07:00".to_string().try_into().unwrap();
        assert!(window.contains(TimeOfDay::new(23, 30).unwrap()));
        assert!(window.contains(TimeOfDay::new(6, 59).unwrap()));
        assert!(!window.contains(TimeOfDay::new(7, 0).unwrap()));
        assert!(!window.contains(noon()));
    }

    #[test]
    fn a_rule_fires_once_its_condition_held_long_enough() {
        let start = Instant::now();
        let rules = [candidate("boost", "pm25 above 55", 5 * MINUTE)];
        let mut engine = Engine::default();
        let mut at = |minutes: u32, pm25| {
            engine.on_state(&rules, &state(pm25), start + minutes * MINUTE, noon(), HOUR)
        };
        assert!(at(0, 60).is_empty());
        assert!(at(4, 70).is_empty());
        assert_eq!(at(5, 65), ["boost"]);
        assert!(at(6, 80).is_empty(), "fired already");
        assert!(at(7, 40).is_empty());
        assert!(
            at(20, 60).is_empty(),
            "one clear report isn't 5 minutes clear"
        );
    }

    #[test]
    fn a_rule_rearms_after_its_condition_cleared() {
        let start = Instant::now();
        let rules = [candidate("boost", "pm25 above 55", 5 * MINUTE)];
        let mut engine = Engine::default();
        let mut at = |minutes: u32, pm25| {
            engine.on_state(&rules, &state(pm25), start + minutes * MINUTE, noon(), HOUR)
        };
        assert_eq!(at(0, 60).len(), 0);
        assert_eq!(at(5, 60), ["boost"]);
        assert!(at(6, 40).is_empty());
        assert!(at(8, 60).is_empty(), "cleared for 2 min only: still fired");
        assert!(at(9, 40).is_empty());
        assert!(at(14, 40).is_empty(), "cleared for 5 min: re-armed");
        assert!(at(15, 60).is_empty());
        assert_eq!(at(20, 60), ["boost"]);
    }

    #[test]
    fn manual_changes_pause_the_rules() {
        let start = Instant::now();
        let rules = [candidate("boost", "pm25 above 55", Duration::ZERO)];
        let mut engine = Engine::default();
        let sleep = PurifierState {
            preset: Some(Known::Is(Preset::Sleep)),
            ..state(60)
        };
        assert!(
            engine
                .on_state(&rules, &state(20), start, noon(), HOUR)
                .is_empty()
        );
        // The preset changed, and no rule did it.
        assert!(
            engine
                .on_state(&rules, &sleep, start + MINUTE, noon(), HOUR)
                .is_empty()
        );
        assert!(
            engine
                .on_state(&rules, &sleep, start + 30 * MINUTE, noon(), HOUR)
                .is_empty()
        );
        assert_eq!(
            engine.on_state(&rules, &sleep, start + 62 * MINUTE, noon(), HOUR),
            ["boost"],
            "once the hold is over"
        );
    }

    #[test]
    fn the_rules_own_changes_are_not_manual() {
        let start = Instant::now();
        let rules = [
            candidate("boost", "pm25 above 55", Duration::ZERO),
            candidate("calm", "pm25 below 20", Duration::ZERO),
        ];
        let mut engine = Engine::default();
        let turbo = PurifierState {
            preset: Some(Known::Is(Preset::Turbo)),
            ..state(60)
        };
        assert_eq!(
            engine.on_state(&rules, &state(60), start, noon(), HOUR),
            ["boost"]
        );
        // The purifier reports the rule's turbo.
        assert!(
            engine
                .on_state(&rules, &turbo, start + Duration::from_secs(2), noon(), HOUR)
                .is_empty()
        );
        let clean = PurifierState {
            pm25: Some(10),
            ..turbo
        };
        assert_eq!(
            engine.on_state(&rules, &clean, start + MINUTE, noon(), HOUR),
            ["calm"],
            "not held back"
        );
    }

    #[test]
    fn rules_leave_an_off_purifier_off() {
        let start = Instant::now();
        let off = PurifierState {
            on: false,
            ..state(60)
        };
        let boost = candidate("boost", "pm25 above 55", Duration::ZERO);
        let wake = Candidate {
            name: "wake",
            turns_on: true,
            ..boost
        };
        let mut engine = Engine::default();
        assert_eq!(
            engine.on_state(&[boost, wake], &off, start, noon(), HOUR),
            ["wake"]
        );
    }

    #[test]
    fn rules_only_apply_in_their_window() {
        let start = Instant::now();
        let rule = Candidate {
            between: Some("07:00-23:00".to_string().try_into().unwrap()),
            ..candidate("boost", "pm25 above 55", Duration::ZERO)
        };
        let mut engine = Engine::default();
        let night = TimeOfDay::new(23, 30).unwrap();
        assert!(
            engine
                .on_state(&[rule], &state(60), start, night, HOUR)
                .is_empty()
        );
        assert_eq!(
            engine.on_state(&[rule], &state(60), start + MINUTE, noon(), HOUR),
            ["boost"]
        );
    }

    proptest! {
        /// However the PM2.5 moves (one report a minute), a rule fires only
        /// once its condition held for its `for` (3 reports for 2 minutes),
        /// and again only after the condition was false for as long.
        #[test]
        fn rules_fire_once_per_crossing(readings in prop::collection::vec(0u32..120, 1..200)) {
            let start = Instant::now();
            let rules = [candidate("boost", "pm25 above 55", 2 * MINUTE)];
            let above: Vec<bool> = readings.iter().map(|pm25| *pm25 > 55).collect();
            let mut engine = Engine::default();
            let mut last_fired: Option<usize> = None;
            for (minute, pm25) in readings.iter().enumerate() {
                let now = start + minute as u32 * MINUTE;
                let fired = !engine
                    .on_state(&rules, &state(*pm25), now, noon(), Duration::ZERO)
                    .is_empty();
                if !fired {
                    continue;
                }
                prop_assert!(minute >= 2 && above[minute - 2..=minute].iter().all(|a| *a));
                if let Some(previous) = last_fired {
                    let cleared = above[previous + 1..minute]
                        .split(|above| *above)
                        .any(|clear| clear.len() >= 3);
                    prop_assert!(cleared, "fired again without clearing");
                }
                last_fired = Some(minute);
            }
        }
    }
}
