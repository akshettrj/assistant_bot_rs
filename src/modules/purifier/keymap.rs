//! Key maps: what a Philips model's reported keys mean, as plain data, and
//! the pure translation between them and the [`model`].
//!
//! Supporting another model is another [`KeyMap`] in [`KEY_MAPS`]; `air
//! watch` shows which key each of its buttons changes.
//!
//! [`model`]: super::model

use std::time::Duration;

use serde_json::Value;

use super::{
    model::{
        Capabilities, DeviceInfo, Display, Fan, Filter, FilterKind, Known, Preset, PurifierChange,
        PurifierState, Timer,
    },
    philips::Reported,
};

/// The known models' maps.
pub const KEY_MAPS: &[&KeyMap] = &[&AC0950];

/// Where Philips purifiers report their model (`AC0950/60`): newer firmware,
/// then older.
const MODEL_KEYS: &[&str] = &["D01S05", "modelid"];

/// The PureProtect Mini 900 series. Checked on an AC0950/60 (firmware
/// 0.3.3): power, the presets, the fan, the display and the timer; the
/// child lock, the beep and the display's `auto` come from the Home
/// Assistant integrations.
pub const AC0950: KeyMap = KeyMap {
    id: "ac0950",
    models: &["AC0950", "AC0951"],
    capabilities: Capabilities {
        presets: &Preset::ALL,
        displays: &[Display::On, Display::Dim, Display::Off],
        max_timer_hours: 12,
        child_lock: true,
        beep: true,
    },
    power: Toggle {
        key: "D03102",
        on: 1,
        off: 0,
    },
    preset: Choice {
        key: "D0310C",
        values: &[
            (Preset::Auto, 0),
            (Preset::Sleep, 17),
            (Preset::Medium, 19),
            (Preset::Turbo, 18),
        ],
    },
    // Set by the purifier from the preset (and the air, in auto).
    fan: Choice {
        key: "D0310D",
        values: &[
            (Fan::Off, 0),
            (Fan::Low, 1),
            (Fan::Medium, 2),
            (Fan::Turbo, 18),
        ],
    },
    child_lock: Toggle {
        key: "D03103",
        on: 1,
        off: 0,
    },
    beep: Toggle {
        key: "D03130",
        on: 100,
        off: 0,
    },
    // `D03104` mirrors it.
    display: Choice {
        key: "D03105",
        values: &[
            (Display::Off, 0),
            (Display::Dim, 115),
            (Display::On, 123),
            (Display::Auto, 101),
        ],
    },
    // 1 to 12 hours are 2 to 13.
    timer: TimerKeys {
        key: "D03110",
        minutes_left: "D03211",
        offset: 1,
    },
    pm25: "D03221",
    allergen_index: "D03120",
    errors: "D03240",
    filters: &[
        FilterKeys {
            kind: FilterKind::PreFilter,
            left: "D0520D",
            total: "D05207",
        },
        FilterKeys {
            kind: FilterKind::Main,
            left: "D0540E",
            total: "D05408",
        },
    ],
    name: "D01S03",
    model: "D01S05",
    firmware: "D01S12",
};

/// What one model's keys mean.
#[derive(Debug)]
pub struct KeyMap {
    /// As in the settings' `model`.
    pub id: &'static str,
    /// The model numbers it's for, without the region (`AC0950` of
    /// `AC0950/60`).
    pub models: &'static [&'static str],
    pub capabilities: Capabilities,
    power: Toggle,
    preset: Choice<Preset>,
    fan: Choice<Fan>,
    child_lock: Toggle,
    beep: Toggle,
    display: Choice<Display>,
    timer: TimerKeys,
    pm25: &'static str,
    allergen_index: &'static str,
    errors: &'static str,
    filters: &'static [FilterKeys],
    name: &'static str,
    model: &'static str,
    firmware: &'static str,
}

/// A two-state setting.
#[derive(Debug)]
struct Toggle {
    key: &'static str,
    on: i64,
    off: i64,
}

impl Toggle {
    fn decode(&self, reported: &Reported) -> Option<bool> {
        integer(reported, self.key).map(|raw| raw != self.off)
    }

    fn raw(&self, on: bool) -> i64 {
        if on { self.on } else { self.off }
    }
}

/// A setting with named values.
#[derive(Debug)]
struct Choice<T: 'static> {
    key: &'static str,
    values: &'static [(T, i64)],
}

impl<T: Copy + PartialEq> Choice<T> {
    fn decode(&self, reported: &Reported) -> Option<Known<T>> {
        let raw = integer(reported, self.key)?;
        Some(
            self.values
                .iter()
                .find(|(_, value)| *value == raw)
                .map_or(Known::Raw(raw), |(value, _)| Known::Is(*value)),
        )
    }

    fn raw(&self, value: T) -> Option<i64> {
        self.values
            .iter()
            .find(|(known, _)| *known == value)
            .map(|(_, raw)| *raw)
    }
}

#[derive(Debug)]
struct TimerKeys {
    key: &'static str,
    minutes_left: &'static str,
    /// Added to the hours: 0 is always off.
    offset: i64,
}

impl TimerKeys {
    fn decode(&self, raw: i64) -> Known<Timer> {
        if raw == 0 {
            return Known::Is(Timer::Off);
        }
        u8::try_from(raw - self.offset)
            .ok()
            .filter(|hours| *hours > 0)
            .map_or(Known::Raw(raw), |hours| Known::Is(Timer::Hours(hours)))
    }

    fn raw(&self, timer: Timer) -> i64 {
        match timer {
            Timer::Off => 0,
            Timer::Hours(hours) => i64::from(hours) + self.offset,
        }
    }
}

#[derive(Debug)]
struct FilterKeys {
    kind: FilterKind,
    left: &'static str,
    total: &'static str,
}

impl KeyMap {
    pub fn decode(&self, reported: &Reported) -> Result<PurifierState, String> {
        let on = self.power.decode(reported).ok_or_else(|| {
            format!(
                "the purifier didn't report its power (`{}`)",
                self.power.key
            )
        })?;
        let unsigned = |key: &str| integer(reported, key).and_then(|raw| u32::try_from(raw).ok());
        Ok(PurifierState {
            on,
            preset: self.preset.decode(reported),
            fan: self.fan.decode(reported),
            child_lock: self.child_lock.decode(reported),
            beep: self.beep.decode(reported),
            display: self.display.decode(reported),
            timer: integer(reported, self.timer.key).map(|raw| self.timer.decode(raw)),
            timer_left: unsigned(self.timer.minutes_left)
                .map(|minutes| Duration::from_secs(u64::from(minutes) * 60)),
            pm25: unsigned(self.pm25),
            allergen_index: unsigned(self.allergen_index),
            filters: self
                .filters
                .iter()
                .filter_map(|keys| {
                    Some(Filter {
                        kind: keys.kind,
                        hours_left: unsigned(keys.left)?,
                        hours_total: unsigned(keys.total)?,
                    })
                })
                .collect(),
            errors: integer(reported, self.errors).and_then(|raw| u64::try_from(raw).ok()),
            info: DeviceInfo {
                name: text(reported, self.name),
                model: text(reported, self.model),
                firmware: text(reported, self.firmware),
            },
        })
    }

    /// The keys to write for `change`, or why it can't be made.
    pub fn encode(&self, change: &PurifierChange) -> Result<Reported, String> {
        self.capabilities.check(change)?;
        let unsupported = |what: &str| format!("the {} key map can't set {what}", self.id);

        let mut desired = Reported::new();
        if let Some(on) = change.on.or(change.preset.map(|_| true)) {
            desired.insert(self.power.key.into(), self.power.raw(on).into());
        }
        if let Some(preset) = change.preset {
            let raw = self
                .preset
                .raw(preset)
                .ok_or_else(|| unsupported(preset.name()))?;
            desired.insert(self.preset.key.into(), raw.into());
        }
        if let Some(lock) = change.child_lock {
            desired.insert(self.child_lock.key.into(), self.child_lock.raw(lock).into());
        }
        if let Some(beep) = change.beep {
            desired.insert(self.beep.key.into(), self.beep.raw(beep).into());
        }
        if let Some(display) = change.display {
            let raw = self
                .display
                .raw(display)
                .ok_or_else(|| unsupported("the display"))?;
            desired.insert(self.display.key.into(), raw.into());
        }
        if let Some(timer) = change.timer {
            desired.insert(self.timer.key.into(), self.timer.raw(timer).into());
        }
        Ok(desired)
    }
}

/// The key map `id`.
pub fn named(id: &str) -> Option<&'static KeyMap> {
    KEY_MAPS.iter().copied().find(|map| map.id == id)
}

/// The ids of the known key maps, for messages.
pub fn ids() -> String {
    let ids: Vec<_> = KEY_MAPS.iter().map(|map| map.id).collect();
    ids.join(", ")
}

/// The key map of the model a purifier reports, if one is known.
pub fn for_reported(reported: &Reported) -> Option<&'static KeyMap> {
    let model = MODEL_KEYS.iter().find_map(|key| text(reported, key))?;
    let number = model.split('/').next().unwrap_or(&model).trim();
    KEY_MAPS.iter().copied().find(|map| {
        map.models
            .iter()
            .any(|known| known.eq_ignore_ascii_case(number))
    })
}

/// The configured key map, else the one detected from the report.
pub fn resolve(configured: Option<&str>, reported: &Reported) -> Result<&'static KeyMap, String> {
    match configured {
        Some(id) => named(id).ok_or_else(|| format!("unknown model `{id}` (known: {})", ids())),
        None => for_reported(reported).ok_or_else(|| {
            let model = MODEL_KEYS
                .iter()
                .find_map(|key| text(reported, key))
                .unwrap_or_else(|| "an unknown model".into());
            format!(
                "no key map for {model} yet (known: {}); `air watch` shows its keys",
                ids()
            )
        }),
    }
}

/// A number, also when sent as text.
fn integer(reported: &Reported, key: &str) -> Option<i64> {
    match reported.get(key)? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn text(reported: &Reported, key: &str) -> Option<String> {
    match reported.get(key)? {
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    /// An AC0950/60's report (its ids removed), in auto at PM2.5 57.
    const AC0950_REPORT: &str = r#"{
        "D01102": 0, "D01S03": "Room", "D01S04": "Unicorn", "D01S05": "AC0950/60",
        "D01107": 0, "D01108": 3, "D01109": 3, "D0110A": 0, "D0110B": 0, "D0110C": 18,
        "D0110F": 3, "D01S12": "0.3.3", "D01213": 0, "otacheck": false,
        "Runtime": 100372014, "rssi": -54, "wifilog": false, "blelog": -1,
        "free_memory": 99088, "WifiVersion": "AWS_Philips_AIR_Combo@86",
        "StatusType": "status", "ConnectType": "Online", "D03102": 1, "D03103": 0,
        "D03104": 123, "D03105": 123, "D0310A": 2, "D0310C": 0, "D0310D": 1,
        "D03110": 0, "D03211": 0, "D03120": 3, "D03221": 57, "D0312A": 1, "D0312B": 1,
        "D0312C": 4, "D03130": 100, "D03134": 1, "D03136": 0, "D03240": 0,
        "D0313B": 20, "D05207": 720, "D05408": 4800, "D0520D": 668, "D0540E": 4696
    }"#;

    fn ac0950_report() -> Reported {
        serde_json::from_str(AC0950_REPORT).unwrap()
    }

    fn reported(value: Value) -> Reported {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn decodes_an_ac0950() {
        let state = AC0950.decode(&ac0950_report()).unwrap();
        assert_eq!(
            state,
            PurifierState {
                on: true,
                preset: Some(Known::Is(Preset::Auto)),
                fan: Some(Known::Is(Fan::Low)),
                child_lock: Some(false),
                beep: Some(true),
                display: Some(Known::Is(Display::On)),
                timer: Some(Known::Is(Timer::Off)),
                timer_left: Some(Duration::ZERO),
                pm25: Some(57),
                allergen_index: Some(3),
                filters: vec![
                    Filter {
                        kind: FilterKind::PreFilter,
                        hours_left: 668,
                        hours_total: 720,
                    },
                    Filter {
                        kind: FilterKind::Main,
                        hours_left: 4696,
                        hours_total: 4800,
                    },
                ],
                errors: Some(0),
                info: DeviceInfo {
                    name: Some("Room".into()),
                    model: Some("AC0950/60".into()),
                    firmware: Some("0.3.3".into()),
                },
            }
        );
    }

    #[test]
    fn decodes_what_the_buttons_did() {
        // From `air watch` while pressing the AC0950/60's buttons.
        let mut report = ac0950_report();
        report.extend(reported(json!({
            "D0310C": 18, "D0310D": 18, "D03105": 115, "D03110": 3, "D03211": 120
        })));
        let state = AC0950.decode(&report).unwrap();
        assert_eq!(state.preset, Some(Known::Is(Preset::Turbo)));
        assert_eq!(state.fan, Some(Known::Is(Fan::Turbo)));
        assert_eq!(state.display, Some(Known::Is(Display::Dim)));
        assert_eq!(state.timer, Some(Known::Is(Timer::Hours(2))));
        assert_eq!(state.timer_left, Some(Duration::from_secs(2 * 60 * 60)));

        report.extend(reported(json!({"D03102": 0, "D0310D": 0, "D03105": 0})));
        let state = AC0950.decode(&report).unwrap();
        assert!(!state.on);
        assert_eq!(state.fan, Some(Known::Is(Fan::Off)));
        assert_eq!(state.display, Some(Known::Is(Display::Off)));
    }

    #[test]
    fn unknown_values_are_kept_raw() {
        let report = reported(json!({"D03102": 1, "D0310C": 42, "D03110": 40, "D03221": "12"}));
        let state = AC0950.decode(&report).unwrap();
        assert_eq!(state.preset, Some(Known::Raw(42)));
        assert_eq!(state.timer, Some(Known::Is(Timer::Hours(39))));
        assert_eq!(state.pm25, Some(12), "numbers sent as text");
        assert_eq!(state.fan, None, "not reported");
        assert_eq!(AC0950.timer.decode(1), Known::Raw(1));
        assert_eq!(AC0950.timer.decode(300), Known::Raw(300));
    }

    #[test]
    fn a_report_without_power_is_an_error() {
        assert!(AC0950.decode(&reported(json!({"D03221": 5}))).is_err());
    }

    #[test]
    fn encodes_changes() {
        let encode = |change: PurifierChange| AC0950.encode(&change).map(Value::Object);
        assert_eq!(
            encode(PurifierChange {
                preset: Some(Preset::Turbo),
                ..Default::default()
            }),
            Ok(json!({"D03102": 1, "D0310C": 18})),
            "a preset turns the purifier on"
        );
        assert_eq!(
            encode(PurifierChange {
                on: Some(false),
                ..Default::default()
            }),
            Ok(json!({"D03102": 0}))
        );
        assert_eq!(
            encode(PurifierChange {
                child_lock: Some(true),
                beep: Some(false),
                display: Some(Display::Dim),
                timer: Some(Timer::Hours(2)),
                ..Default::default()
            }),
            Ok(json!({"D03103": 1, "D03130": 0, "D03105": 115, "D03110": 3}))
        );
        assert!(
            encode(PurifierChange {
                display: Some(Display::Auto),
                ..Default::default()
            })
            .is_err(),
            "not offered until checked on a device"
        );
        assert_eq!(encode(PurifierChange::default()), Ok(json!({})));
    }

    #[test]
    fn models_are_detected() {
        assert_eq!(
            for_reported(&ac0950_report()).map(|map| map.id),
            Some("ac0950")
        );
        let ac0951 = reported(json!({"D01S05": "AC0951/13"}));
        assert_eq!(for_reported(&ac0951).map(|map| map.id), Some("ac0950"));
        let older = reported(json!({"modelid": "AC0950/10"}));
        assert_eq!(for_reported(&older).map(|map| map.id), Some("ac0950"));

        let other = reported(json!({"D01S05": "AC2889/10"}));
        assert!(for_reported(&other).is_none());
        let error = resolve(None, &other).unwrap_err();
        assert!(
            error.contains("AC2889/10") && error.contains("air watch"),
            "{error}"
        );

        assert_eq!(
            resolve(Some("ac0950"), &other).map(|map| map.id),
            Ok("ac0950")
        );
        assert!(resolve(Some("nope"), &ac0950_report()).is_err());
    }

    fn change() -> impl Strategy<Value = PurifierChange> {
        let caps = AC0950.capabilities;
        (
            prop::option::of(any::<bool>()),
            prop::option::of(prop::sample::select(caps.presets)),
            prop::option::of(any::<bool>()),
            prop::option::of(any::<bool>()),
            prop::option::of(prop::sample::select(caps.displays)),
            prop::option::of(prop_oneof![
                Just(Timer::Off),
                (1..=caps.max_timer_hours).prop_map(Timer::Hours),
            ]),
        )
            .prop_map(
                |(on, preset, child_lock, beep, display, timer)| PurifierChange {
                    // A preset turns it on.
                    on: if preset.is_some() { None } else { on },
                    preset,
                    child_lock,
                    beep,
                    display,
                    timer,
                },
            )
    }

    proptest! {
        /// What is written reads back as the change.
        #[test]
        fn changes_round_trip(change in change()) {
            let mut report = ac0950_report();
            report.extend(AC0950.encode(&change).unwrap());
            let state = AC0950.decode(&report).unwrap();

            if let Some(on) = change.on {
                prop_assert_eq!(state.on, on);
            }
            if let Some(preset) = change.preset {
                prop_assert!(state.on);
                prop_assert_eq!(state.preset, Some(Known::Is(preset)));
            }
            if let Some(lock) = change.child_lock {
                prop_assert_eq!(state.child_lock, Some(lock));
            }
            if let Some(beep) = change.beep {
                prop_assert_eq!(state.beep, Some(beep));
            }
            if let Some(display) = change.display {
                prop_assert_eq!(state.display, Some(Known::Is(display)));
            }
            if let Some(timer) = change.timer {
                prop_assert_eq!(state.timer, Some(Known::Is(timer)));
            }
        }
    }
}
