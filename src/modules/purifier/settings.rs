//! `[modules.purifier]`: the purifiers and their schedules.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{keymap, schedule::Schedule};
use crate::{
    devices::validate_name,
    settings::{
        keys::RuntimeSetting,
        kind::{Choices, Kind},
    },
};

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
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "RawPurifierSettings", into = "RawPurifierSettings")]
pub struct PurifierSettings {
    default: Option<String>,
    devices: BTreeMap<String, DeviceConfig>,
    schedules: BTreeMap<String, Schedule>,
}

impl PurifierSettings {
    pub fn devices(&self) -> &BTreeMap<String, DeviceConfig> {
        &self.devices
    }

    pub fn schedules(&self) -> &BTreeMap<String, Schedule> {
        &self.schedules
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

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct RawPurifierSettings {
    default: Option<String>,
    devices: BTreeMap<String, DeviceConfig>,
    schedules: BTreeMap<String, Schedule>,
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
        // Schedules are checked against the purifiers.
        let mut settings = Self {
            default: raw.default,
            devices: raw.devices,
            schedules: BTreeMap::new(),
        };
        for (name, schedule) in &raw.schedules {
            validate_name(name)?;
            schedule
                .validate(&settings)
                .map_err(|error| format!("schedule `{name}`: {error}"))?;
        }
        settings.schedules = raw.schedules;
        Ok(settings)
    }
}

impl From<PurifierSettings> for RawPurifierSettings {
    fn from(settings: PurifierSettings) -> Self {
        Self {
            default: settings.default,
            devices: settings.devices,
            schedules: settings.schedules,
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
