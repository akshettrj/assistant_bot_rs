//! `[modules.deliveries]`: the providers' settings and the polling, alerting
//! and map knobs. See `docs/plans/deliveries.md`.
//!
//! The providers' app secrets (`auth_key`, `api_key`) and the map's tile
//! server are config-only (never editable from Telegram, never logged); the
//! polling durations and the map switch can change at runtime.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{
    config::Secret,
    scheduling::DurationSpec,
    settings::{
        YES_OR_NO,
        keys::RuntimeSetting,
        kind::{Choices, Kind},
    },
};

const POLL_MIN: Duration = Duration::from_secs(10);
const POLL_MAX: Duration = Duration::from_secs(2 * 60);
const MAX_TRACKING: Duration = Duration::from_secs(4 * 60 * 60);
const ARRIVING_WITHIN: Duration = Duration::from_secs(5 * 60);
const ETA_SLACK: Duration = Duration::from_secs(5 * 60);
const MAP_REFRESH: Duration = Duration::from_secs(30);
/// OpenStreetMap's tile server: free, no key, but its usage policy asks for
/// light use and an attribution (the card's caption carries it).
pub const OSM_TILES: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";

pub const RUNTIME_SETTINGS: &[RuntimeSetting] = &[
    RuntimeSetting::new(
        "poll_min",
        "The shortest gap between polls of one order, e.g. 10s",
    )
    .titled("Minimum poll gap")
    .kind(Kind::text(false)),
    RuntimeSetting::new(
        "poll_max",
        "The longest gap between polls of one order, e.g. 2m",
    )
    .titled("Maximum poll gap")
    .kind(Kind::text(false)),
    RuntimeSetting::new(
        "max_tracking",
        "Stop following an order that never finishes after this long, e.g. 4h",
    )
    .titled("Tracking limit")
    .kind(Kind::text(false)),
    RuntimeSetting::new(
        "arriving_within",
        "An order on its way counts as arriving when its ETA is under this, e.g. 5m",
    )
    .titled("Arriving window")
    .kind(Kind::text(false)),
    RuntimeSetting::new("eta_slack", "Ignore ETA changes smaller than this, e.g. 5m")
        .titled("ETA slack")
        .kind(Kind::text(false)),
    RuntimeSetting::new(
        "map",
        "Whether the order card shows a map of the store, the rider and home",
    )
    .titled("Map")
    .kind(Kind::one_of(Choices::fixed(YES_OR_NO), false, false)),
    RuntimeSetting::new(
        "map_refresh",
        "Redraw the card's map at most this often as the rider moves, e.g. 30s",
    )
    .titled("Map refresh")
    .kind(Kind::text(false)),
];

/// `[modules.deliveries.zomato]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ZomatoConfig {
    /// The app's API key (`X-Zomato-API-Key`). Best passed as
    /// `ASSISTANT_MODULES__DELIVERIES__ZOMATO__API_KEY`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<Secret<String>>,
    /// The app's client id (`X-Zomato-Client-Id`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The app version to report, e.g. `20.0.7`; the built-in default is used
    /// when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// The API base, for a proxy; defaults to Zomato's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_base: Option<String>,
}

/// `[modules.deliveries.blinkit]` and `[modules.deliveries.bistro]`: the two
/// apps share a codebase, so one config shape serves both. Both are fetched
/// through the web app with the session pasted at login, so nothing here is
/// required.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlinkitConfig {
    /// Overrides the session's `auth_key` header (the web app's constant),
    /// e.g. after the web app rotates it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_key: Option<Secret<String>>,
    /// The web app's base URL; defaults to the provider's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_base: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "RawDeliveriesSettings", into = "RawDeliveriesSettings")]
pub struct DeliveriesSettings {
    poll_min: DurationSpec,
    poll_max: DurationSpec,
    max_tracking: DurationSpec,
    arriving_within: DurationSpec,
    eta_slack: DurationSpec,
    map: bool,
    map_refresh: DurationSpec,
    map_tiles: String,
    zomato: ZomatoConfig,
    blinkit: BlinkitConfig,
    bistro: BlinkitConfig,
}

impl Default for DeliveriesSettings {
    fn default() -> Self {
        Self::try_from(RawDeliveriesSettings::default()).expect("the defaults are valid")
    }
}

impl DeliveriesSettings {
    pub fn poll_min(&self) -> Duration {
        self.poll_min.0
    }

    pub fn poll_max(&self) -> Duration {
        self.poll_max.0
    }

    pub fn max_tracking(&self) -> Duration {
        self.max_tracking.0
    }

    pub fn arriving_within(&self) -> Duration {
        self.arriving_within.0
    }

    /// [`Self::arriving_within`] in whole minutes, for comparing with ETAs.
    pub fn arriving_within_minutes(&self) -> u32 {
        u32::try_from(self.arriving_within.0.as_secs() / 60).unwrap_or(u32::MAX)
    }

    pub fn eta_slack(&self) -> Duration {
        self.eta_slack.0
    }

    /// Whether cards show a map.
    pub fn map(&self) -> bool {
        self.map
    }

    /// The shortest gap between two redraws of one card's map.
    pub fn map_refresh(&self) -> Duration {
        self.map_refresh.0
    }

    /// The map tile URL template, with `{z}`, `{x}` and `{y}`.
    pub fn map_tiles(&self) -> &str {
        &self.map_tiles
    }

    /// Clamp a provider's requested poll interval to `[poll_min, poll_max]`.
    pub fn clamp_poll(&self, requested: Duration) -> Duration {
        requested.clamp(self.poll_min(), self.poll_max())
    }

    pub fn zomato(&self) -> &ZomatoConfig {
        &self.zomato
    }

    pub fn blinkit(&self) -> &BlinkitConfig {
        &self.blinkit
    }

    pub fn bistro(&self) -> &BlinkitConfig {
        &self.bistro
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct RawDeliveriesSettings {
    poll_min: DurationSpec,
    poll_max: DurationSpec,
    max_tracking: DurationSpec,
    arriving_within: DurationSpec,
    eta_slack: DurationSpec,
    map: bool,
    map_refresh: DurationSpec,
    map_tiles: String,
    zomato: ZomatoConfig,
    blinkit: BlinkitConfig,
    bistro: BlinkitConfig,
}

impl Default for RawDeliveriesSettings {
    fn default() -> Self {
        Self {
            poll_min: DurationSpec(POLL_MIN),
            poll_max: DurationSpec(POLL_MAX),
            max_tracking: DurationSpec(MAX_TRACKING),
            arriving_within: DurationSpec(ARRIVING_WITHIN),
            eta_slack: DurationSpec(ETA_SLACK),
            map: true,
            map_refresh: DurationSpec(MAP_REFRESH),
            map_tiles: OSM_TILES.to_string(),
            zomato: ZomatoConfig::default(),
            blinkit: BlinkitConfig::default(),
            bistro: BlinkitConfig::default(),
        }
    }
}

impl TryFrom<RawDeliveriesSettings> for DeliveriesSettings {
    type Error = String;

    fn try_from(raw: RawDeliveriesSettings) -> Result<Self, Self::Error> {
        if raw.poll_min.0 < Duration::from_secs(5) {
            return Err("`poll_min` is at least 5s".into());
        }
        if raw.poll_max.0 < raw.poll_min.0 {
            return Err("`poll_max` must be at least `poll_min`".into());
        }
        if raw.max_tracking.0 < Duration::from_secs(60) {
            return Err("`max_tracking` is at least a minute".into());
        }
        if raw.map_refresh.0 < Duration::from_secs(10) {
            return Err("`map_refresh` is at least 10s".into());
        }
        if !["{z}", "{x}", "{y}"]
            .iter()
            .all(|part| raw.map_tiles.contains(part))
        {
            return Err("`map_tiles` needs {z}, {x} and {y}".into());
        }
        Ok(Self {
            poll_min: raw.poll_min,
            poll_max: raw.poll_max,
            max_tracking: raw.max_tracking,
            arriving_within: raw.arriving_within,
            eta_slack: raw.eta_slack,
            map: raw.map,
            map_refresh: raw.map_refresh,
            map_tiles: raw.map_tiles,
            zomato: raw.zomato,
            blinkit: raw.blinkit,
            bistro: raw.bistro,
        })
    }
}

impl From<DeliveriesSettings> for RawDeliveriesSettings {
    fn from(settings: DeliveriesSettings) -> Self {
        Self {
            poll_min: settings.poll_min,
            poll_max: settings.poll_max,
            max_tracking: settings.max_tracking,
            arriving_within: settings.arriving_within,
            eta_slack: settings.eta_slack,
            map: settings.map,
            map_refresh: settings.map_refresh,
            map_tiles: settings.map_tiles,
            zomato: settings.zomato,
            blinkit: settings.blinkit,
            bistro: settings.bistro,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn settings(value: serde_json::Value) -> Result<DeliveriesSettings, String> {
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    #[test]
    fn defaults_are_valid() {
        let loaded = DeliveriesSettings::default();
        assert_eq!(loaded.poll_min(), POLL_MIN);
        assert_eq!(loaded.poll_max(), POLL_MAX);
        assert_eq!(loaded.arriving_within_minutes(), 5);
        assert!(loaded.map());
        assert_eq!(loaded.map_tiles(), OSM_TILES);
        assert!(loaded.zomato().api_key.is_none());
    }

    #[test]
    fn clamp_keeps_within_bounds() {
        let loaded = DeliveriesSettings::default();
        assert_eq!(loaded.clamp_poll(Duration::from_secs(1)), POLL_MIN);
        assert_eq!(loaded.clamp_poll(Duration::from_secs(9999)), POLL_MAX);
        assert_eq!(
            loaded.clamp_poll(Duration::from_secs(30)),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn provider_settings_load() {
        let loaded = settings(json!({
            "blinkit": {"auth_key": "secret-key", "web_base": "https://proxy.test"}
        }))
        .unwrap();
        assert_eq!(
            loaded.blinkit().auth_key.as_ref().unwrap().expose(),
            "secret-key"
        );
        assert_eq!(
            loaded.blinkit().web_base.as_deref(),
            Some("https://proxy.test")
        );
    }

    #[test]
    fn invalid_settings_are_rejected() {
        for (value, error) in [
            (json!({"poll_min": "1s"}), "at least 5s"),
            (
                json!({"poll_min": "2m", "poll_max": "10s"}),
                "at least `poll_min`",
            ),
            (json!({"map_refresh": "1s"}), "at least 10s"),
            (json!({"map_tiles": "https://tiles.test/x.png"}), "{z}"),
            (json!({"blinkit": {"unknown": 1}}), "unknown field"),
        ] {
            let message = settings(value).unwrap_err();
            assert!(message.contains(error), "{message}");
        }
    }
}
