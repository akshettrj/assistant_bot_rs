//! `[modules.purifier]`: the purifiers, their schedules and rules, and the
//! alerts.

use std::{collections::BTreeMap, time::Duration};

use serde::{Deserialize, Serialize};

use super::{keymap, rules::Rule, schedule::Schedule};
use crate::{
    devices::validate_name,
    scheduling::DurationSpec,
    settings::{
        keys::RuntimeSetting,
        kind::{Choices, Kind},
    },
};

const MANUAL_HOLD: Duration = Duration::from_secs(60 * 60);
const FILTER_ALERT: u8 = 10;
const UNREACHABLE_ALERT: Duration = Duration::from_secs(30 * 60);

pub const RUNTIME_SETTINGS: &[RuntimeSetting] = &[
    RuntimeSetting::new(
        "default",
        "The purifier used when a command names none (optional with a single purifier)",
    )
    .titled("Default purifier")
    .kind(Kind::one_of(
        Choices::keys_of("modules.purifier.devices"),
        false,
        true,
    )),
    RuntimeSetting::per_entry(
        "schedules",
        "Named schedules; easiest to add with /air schedule add",
        &Kind::Json,
    ),
    RuntimeSetting::per_entry(
        "rules",
        "Named rules acting on the air; easiest to add with /air rule add",
        &Kind::Json,
    ),
    RuntimeSetting::new(
        "manual_hold",
        "How long a change made by hand (buttons, app, /air) pauses the rules, e.g. 1h",
    )
    .titled("Manual hold")
    .kind(Kind::text(false)),
    RuntimeSetting::new(
        "filter_alert",
        "Alert when a filter falls to this many percent (0: never)",
    )
    .titled("Filter alert")
    .kind(Kind::number(0, 50, "%", &[0, 5, 10, 20], false)),
    RuntimeSetting::new(
        "unreachable_alert",
        "Alert when a purifier hasn't reported for this long, e.g. 30m",
    )
    .titled("Unreachable alert")
    .kind(Kind::text(false)),
];

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "RawPurifierSettings", into = "RawPurifierSettings")]
pub struct PurifierSettings {
    default: Option<String>,
    devices: BTreeMap<String, DeviceConfig>,
    schedules: BTreeMap<String, Schedule>,
    rules: BTreeMap<String, Rule>,
    manual_hold: DurationSpec,
    filter_alert: u8,
    unreachable_alert: DurationSpec,
}

impl Default for PurifierSettings {
    fn default() -> Self {
        Self::try_from(RawPurifierSettings::default()).expect("the defaults are valid")
    }
}

impl PurifierSettings {
    pub fn devices(&self) -> &BTreeMap<String, DeviceConfig> {
        &self.devices
    }

    pub fn schedules(&self) -> &BTreeMap<String, Schedule> {
        &self.schedules
    }

    pub fn rules(&self) -> &BTreeMap<String, Rule> {
        &self.rules
    }

    /// How long a manual change pauses the rules.
    pub fn manual_hold(&self) -> Duration {
        self.manual_hold.0
    }

    /// The percentage at which a filter is low (0: never).
    pub fn filter_alert(&self) -> u8 {
        self.filter_alert
    }

    /// How long a purifier may be quiet before it's reported.
    pub fn unreachable_alert(&self) -> Duration {
        self.unreachable_alert.0
    }

    /// Checks a name for a new rule.
    pub fn validate_new_rule_name(&self, name: &str) -> Result<(), String> {
        validate_name(name)?;
        if self.rules.contains_key(name) {
            return Err(format!("there is already a rule `{name}`; remove it first"));
        }
        Ok(())
    }

    /// Checks a name for a new schedule.
    pub fn validate_new_schedule_name(&self, name: &str) -> Result<(), String> {
        validate_name(name)?;
        if self.schedules.contains_key(name) {
            return Err(format!(
                "there is already a schedule `{name}`; remove it first"
            ));
        }
        Ok(())
    }

    /// The purifier a command applies to when it names none.
    pub fn default_device(&self) -> Option<&str> {
        match (&self.default, self.devices.len()) {
            (Some(default), _) => Some(default),
            (None, 1) => self.devices.keys().next().map(String::as_str),
            (None, _) => None,
        }
    }

    /// The purifier `name`, or the default one.
    pub fn device<'a>(
        &'a self,
        name: Option<&'a str>,
    ) -> Result<(&'a str, &'a DeviceConfig), String> {
        name.or(self.default_device())
            .and_then(|name| self.devices.get_key_value(name))
            .map(|(name, config)| (name.as_str(), config))
            .ok_or_else(|| {
                if self.devices.is_empty() {
                    "no purifiers are configured; add them under [modules.purifier.devices]"
                        .to_string()
                } else {
                    let names: Vec<_> = self.devices.keys().map(String::as_str).collect();
                    format!("which purifier? {}", names.join(", "))
                }
            })
    }
}

/// How to reach one purifier.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    /// The IP address or host name; a DHCP reservation keeps it stable.
    pub address: String,
    /// The key map (one of [`keymap::KEY_MAPS`]); detected from the model the
    /// purifier reports if unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct RawPurifierSettings {
    default: Option<String>,
    devices: BTreeMap<String, DeviceConfig>,
    schedules: BTreeMap<String, Schedule>,
    rules: BTreeMap<String, Rule>,
    manual_hold: DurationSpec,
    filter_alert: u8,
    unreachable_alert: DurationSpec,
}

impl Default for RawPurifierSettings {
    fn default() -> Self {
        Self {
            default: None,
            devices: BTreeMap::new(),
            schedules: BTreeMap::new(),
            rules: BTreeMap::new(),
            manual_hold: DurationSpec(MANUAL_HOLD),
            filter_alert: FILTER_ALERT,
            unreachable_alert: DurationSpec(UNREACHABLE_ALERT),
        }
    }
}

impl TryFrom<RawPurifierSettings> for PurifierSettings {
    type Error = String;

    fn try_from(raw: RawPurifierSettings) -> Result<Self, Self::Error> {
        for (name, device) in &raw.devices {
            validate_name(name)?;
            if device.address.trim().is_empty() {
                return Err(format!("purifier `{name}` needs an `address`"));
            }
            if let Some(model) = &device.model
                && keymap::named(model).is_none()
            {
                return Err(format!(
                    "purifier `{name}`: unknown model `{model}` (expected one of {})",
                    keymap::ids()
                ));
            }
        }
        if let Some(default) = &raw.default
            && !raw.devices.contains_key(default)
        {
            return Err(format!(
                "the default purifier `{default}` is not configured"
            ));
        }
        if raw.filter_alert > 100 {
            return Err("`filter_alert` is a percentage, 0 to 100".into());
        }
        if raw.unreachable_alert.0 < Duration::from_secs(60) {
            return Err("`unreachable_alert` is at least a minute".into());
        }

        // Schedules and rules are checked against the purifiers.
        let mut settings = Self {
            default: raw.default,
            devices: raw.devices,
            schedules: BTreeMap::new(),
            rules: BTreeMap::new(),
            manual_hold: raw.manual_hold,
            filter_alert: raw.filter_alert,
            unreachable_alert: raw.unreachable_alert,
        };
        for (name, schedule) in &raw.schedules {
            validate_name(name)?;
            schedule
                .validate(&settings)
                .map_err(|error| format!("schedule `{name}`: {error}"))?;
        }
        for (name, rule) in &raw.rules {
            validate_name(name)?;
            rule.validate(&settings)
                .map_err(|error| format!("rule `{name}`: {error}"))?;
        }
        settings.schedules = raw.schedules;
        settings.rules = raw.rules;
        Ok(settings)
    }
}

impl From<PurifierSettings> for RawPurifierSettings {
    fn from(settings: PurifierSettings) -> Self {
        Self {
            default: settings.default,
            devices: settings.devices,
            schedules: settings.schedules,
            rules: settings.rules,
            manual_hold: settings.manual_hold,
            filter_alert: settings.filter_alert,
            unreachable_alert: settings.unreachable_alert,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn settings(value: serde_json::Value) -> Result<PurifierSettings, String> {
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    #[test]
    fn valid_settings_load() {
        let loaded = settings(json!({
            "devices": {"bedroom": {"address": "192.168.1.60", "model": "ac0950"}}
        }))
        .unwrap();
        assert_eq!(loaded.default_device(), Some("bedroom"));
        assert_eq!(loaded.device(None).unwrap().1.address, "192.168.1.60");
    }

    #[test]
    fn invalid_settings_are_rejected() {
        for (value, error) in [
            (
                json!({"devices": {"Bed Room": {"address": "x"}}}),
                "not a valid name",
            ),
            (
                json!({"devices": {"bedroom": {"address": " "}}}),
                "needs an `address`",
            ),
            (
                json!({"devices": {"bedroom": {"address": "x", "model": "ac9999"}}}),
                "unknown model",
            ),
            (json!({"default": "attic"}), "not configured"),
            (
                json!({"devices": {"bedroom": {"address": "x", "port": 1}}}),
                "unknown field",
            ),
        ] {
            let message = settings(value).unwrap_err();
            assert!(message.contains(error), "{message}");
        }
    }

    #[test]
    fn devices_are_found_by_name_or_default() {
        let loaded = settings(json!({
            "devices": {"bedroom": {"address": "a"}, "office": {"address": "b"}}
        }))
        .unwrap();
        assert_eq!(loaded.device(Some("office")).unwrap().0, "office");
        assert_eq!(
            loaded.device(None).unwrap_err(),
            "which purifier? bedroom, office"
        );
        assert!(
            PurifierSettings::default()
                .device(None)
                .unwrap_err()
                .contains("no purifiers")
        );
    }
}
