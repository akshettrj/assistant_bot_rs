//! Device-agnostic state and changes of an air purifier. The [`keymap`]
//! translates them to and from what a model reports.
//!
//! [`keymap`]: super::keymap

use std::{fmt, time::Duration};

/// A fan preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Preset {
    Auto,
    Sleep,
    Medium,
    Turbo,
}

impl Preset {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Sleep, Self::Medium, Self::Turbo];

    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Sleep => "sleep",
            Self::Medium => "medium",
            Self::Turbo => "turbo",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.name() == word)
    }
}

/// How fast the fan actually runs (in auto, it follows the air).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fan {
    Off,
    Low,
    Medium,
    Turbo,
}

impl Fan {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::Turbo => "turbo",
        }
    }
}

/// The display's light.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Display {
    Off,
    Dim,
    On,
    /// Follows the room's light.
    Auto,
}

impl Display {
    pub const ALL: [Self; 4] = [Self::Off, Self::Dim, Self::On, Self::Auto];

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Dim => "dim",
            Self::On => "on",
            Self::Auto => "auto",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|display| display.name() == word)
    }
}

/// The switch-off timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Timer {
    Off,
    /// Turns the purifier off after this many hours.
    Hours(u8),
}

impl fmt::Display for Timer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("off"),
            Self::Hours(hours) => write!(f, "{hours} h"),
        }
    }
}

/// A setting as reported: a value the module knows, or the device's raw one
/// (e.g. a preset from a newer firmware).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Known<T> {
    Is(T),
    Raw(i64),
}

impl<T: Copy> Known<T> {
    pub fn value(self) -> Option<T> {
        match self {
            Self::Is(value) => Some(value),
            Self::Raw(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilterKind {
    /// Washable; "hours left" until it should be cleaned.
    PreFilter,
    /// The HEPA (or combined) filter, to replace.
    Main,
}

impl FilterKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::PreFilter => "pre-filter",
            Self::Main => "main filter",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Filter {
    pub kind: FilterKind,
    pub hours_left: u32,
    pub hours_total: u32,
}

impl Filter {
    /// What is left, rounded, 0 to 100.
    pub fn percent_left(&self) -> u8 {
        if self.hours_total == 0 {
            return 0;
        }
        let percent = (f64::from(self.hours_left) * 100.0 / f64::from(self.hours_total)).round();
        percent.clamp(0.0, 100.0) as u8
    }
}

/// What the device says about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    /// The name given in the app.
    pub name: Option<String>,
    pub model: Option<String>,
    pub firmware: Option<String>,
}

/// A purifier's state. Settings a model doesn't report are `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PurifierState {
    pub on: bool,
    pub preset: Option<Known<Preset>>,
    pub fan: Option<Known<Fan>>,
    pub child_lock: Option<bool>,
    pub beep: Option<bool>,
    pub display: Option<Known<Display>>,
    pub timer: Option<Known<Timer>>,
    pub timer_left: Option<Duration>,
    /// µg/m³.
    pub pm25: Option<u32>,
    /// Philips' indoor allergen index, 1 (good) to 12.
    pub allergen_index: Option<u32>,
    pub filters: Vec<Filter>,
    /// The error bits; 0 when all is well.
    pub errors: Option<u64>,
    pub info: DeviceInfo,
}

impl PurifierState {
    /// A few lines of plain text, for the CLI and replies.
    pub fn describe(&self) -> String {
        [
            Some(self.summary()),
            self.air(),
            self.filters_text(),
            self.settings_text(),
            self.errors_text(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n")
    }

    /// Power, preset and fan: `on, auto (fan low)`.
    pub fn summary(&self) -> String {
        let mut summary = if self.on { "on" } else { "off" }.to_string();
        if self.on {
            if let Some(preset) = self.preset {
                summary.push_str(&format!(", {}", known(preset, Preset::name)));
            }
            if let Some(fan) = self.fan {
                summary.push_str(&format!(" (fan {})", known(fan, Fan::name)));
            }
        }
        summary
    }

    /// The readings: `PM2.5 57 µg/m³ · allergen index 3`.
    pub fn air(&self) -> Option<String> {
        let air: Vec<String> = [
            self.pm25.map(|pm25| format!("PM2.5 {pm25} µg/m³")),
            self.allergen_index
                .map(|index| format!("allergen index {index}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!air.is_empty()).then(|| air.join(" · "))
    }

    /// `pre-filter 93 % (668 of 720 h) · …`.
    pub fn filters_text(&self) -> Option<String> {
        let filters: Vec<_> = self
            .filters
            .iter()
            .map(|filter| {
                format!(
                    "{} {} % ({} of {} h)",
                    filter.kind.name(),
                    filter.percent_left(),
                    filter.hours_left,
                    filter.hours_total
                )
            })
            .collect();
        (!filters.is_empty()).then(|| filters.join(" · "))
    }

    /// Display, lock, beep and timer.
    pub fn settings_text(&self) -> Option<String> {
        let mut settings = Vec::new();
        if let Some(display) = self.display {
            settings.push(format!("display {}", known(display, Display::name)));
        }
        if let Some(lock) = self.child_lock {
            settings.push(if lock { "locked" } else { "unlocked" }.to_string());
        }
        if let Some(beep) = self.beep {
            settings.push(format!("beep {}", if beep { "on" } else { "off" }));
        }
        if let Some(timer) = self.timer {
            let mut text = match timer {
                Known::Is(timer) => format!("timer {timer}"),
                Known::Raw(raw) => format!("timer #{raw}"),
            };
            if let Some(left) = self.timer_left.filter(|left| !left.is_zero()) {
                text.push_str(&format!(" ({} min left)", left.as_secs() / 60));
            }
            settings.push(text);
        }
        (!settings.is_empty()).then(|| settings.join(" · "))
    }

    pub fn errors_text(&self) -> Option<String> {
        self.errors
            .filter(|errors| *errors != 0)
            .map(|errors| format!("⚠️ error code {errors:#x}"))
    }

    /// The air quality, from the PM2.5.
    pub fn air_quality(&self) -> Option<AirQuality> {
        self.pm25.map(AirQuality::from_pm25)
    }
}

/// Bands of PM2.5, in µg/m³ (the upper bounds of the US EPA's 24-hour
/// categories, rounded).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AirQuality {
    Good,
    Fair,
    Poor,
    Bad,
    VeryBad,
}

impl AirQuality {
    const UPPER_BOUNDS: [(u32, Self); 4] = [
        (12, Self::Good),
        (35, Self::Fair),
        (55, Self::Poor),
        (150, Self::Bad),
    ];

    pub fn from_pm25(pm25: u32) -> Self {
        Self::UPPER_BOUNDS
            .iter()
            .find(|(bound, _)| pm25 <= *bound)
            .map_or(Self::VeryBad, |(_, quality)| *quality)
    }

    pub fn emoji(self) -> &'static str {
        match self {
            Self::Good => "🟢",
            Self::Fair => "🟡",
            Self::Poor => "🟠",
            Self::Bad => "🔴",
            Self::VeryBad => "🟣",
        }
    }
}

/// A known value's name, or the raw value.
fn known<T: Copy>(value: Known<T>, name: fn(T) -> &'static str) -> String {
    match value {
        Known::Is(value) => name(value).to_string(),
        Known::Raw(raw) => format!("#{raw}"),
    }
}

/// What to change; unset fields stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PurifierChange {
    pub on: Option<bool>,
    /// Also turns the purifier on.
    pub preset: Option<Preset>,
    pub child_lock: Option<bool>,
    pub beep: Option<bool>,
    pub display: Option<Display>,
    pub timer: Option<Timer>,
}

impl PurifierChange {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether `state` shows the change made.
    pub fn is_reflected_in(&self, state: &PurifierState) -> bool {
        let on = self.on.or(self.preset.map(|_| true));
        on.is_none_or(|on| state.on == on)
            && self
                .preset
                .is_none_or(|preset| state.preset == Some(Known::Is(preset)))
            && self
                .child_lock
                .is_none_or(|lock| state.child_lock == Some(lock))
            && self.beep.is_none_or(|beep| state.beep == Some(beep))
            && self
                .display
                .is_none_or(|display| state.display == Some(Known::Is(display)))
            && self
                .timer
                .is_none_or(|timer| state.timer == Some(Known::Is(timer)))
    }
}

/// What a model can do, so that commands and panels only offer that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub presets: &'static [Preset],
    pub displays: &'static [Display],
    /// The longest timer, in hours; 0 if there's no timer.
    pub max_timer_hours: u8,
    pub child_lock: bool,
    pub beep: bool,
}

impl Capabilities {
    /// Why `change` can't be made, if it can't.
    pub fn check(&self, change: &PurifierChange) -> Result<(), String> {
        if let Some(preset) = change.preset
            && !self.presets.contains(&preset)
        {
            return Err(format!("this purifier has no {} preset", preset.name()));
        }
        if let Some(display) = change.display
            && !self.displays.contains(&display)
        {
            return Err(format!(
                "this purifier's display can't be {}",
                display.name()
            ));
        }
        match change.timer {
            Some(Timer::Hours(_)) if self.max_timer_hours == 0 => {
                return Err("this purifier has no timer".into());
            }
            Some(Timer::Hours(hours)) if hours == 0 || hours > self.max_timer_hours => {
                return Err(format!(
                    "the timer goes from 1 to {} hours",
                    self.max_timer_hours
                ));
            }
            _ => {}
        }
        if change.child_lock.is_some() && !self.child_lock {
            return Err("this purifier has no child lock".into());
        }
        if change.beep.is_some() && !self.beep {
            return Err("this purifier's beep can't be changed".into());
        }
        if change.on == Some(false) && change.preset.is_some() {
            return Err("a preset turns the purifier on".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Capabilities = Capabilities {
        presets: &Preset::ALL,
        displays: &[Display::Off, Display::On],
        max_timer_hours: 12,
        child_lock: true,
        beep: false,
    };

    #[test]
    fn names_parse_back() {
        for preset in Preset::ALL {
            assert_eq!(Preset::parse(preset.name()), Some(preset));
        }
        for display in Display::ALL {
            assert_eq!(Display::parse(display.name()), Some(display));
        }
        assert_eq!(Preset::parse("fast"), None);
    }

    #[test]
    fn filters_round_their_percentage() {
        let filter = |left, total| Filter {
            kind: FilterKind::Main,
            hours_left: left,
            hours_total: total,
        };
        assert_eq!(filter(4696, 4800).percent_left(), 98);
        assert_eq!(filter(668, 720).percent_left(), 93);
        assert_eq!(filter(900, 720).percent_left(), 100);
        assert_eq!(filter(1, 0).percent_left(), 0);
    }

    #[test]
    fn capabilities_reject_what_the_model_cant_do() {
        let change = |change: PurifierChange| ALL.check(&change);
        assert!(change(PurifierChange::default()).is_ok());
        assert!(
            change(PurifierChange {
                display: Some(Display::Dim),
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            change(PurifierChange {
                timer: Some(Timer::Hours(13)),
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            change(PurifierChange {
                beep: Some(true),
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            change(PurifierChange {
                on: Some(false),
                preset: Some(Preset::Turbo),
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            change(PurifierChange {
                timer: Some(Timer::Off),
                child_lock: Some(true),
                ..Default::default()
            })
            .is_ok()
        );
    }

    #[test]
    fn air_quality_follows_the_pm25() {
        assert_eq!(AirQuality::from_pm25(0), AirQuality::Good);
        assert_eq!(AirQuality::from_pm25(12), AirQuality::Good);
        assert_eq!(AirQuality::from_pm25(13), AirQuality::Fair);
        assert_eq!(AirQuality::from_pm25(57), AirQuality::Bad);
        assert_eq!(AirQuality::from_pm25(225), AirQuality::VeryBad);
    }

    #[test]
    fn changes_are_seen_in_the_state() {
        let state = PurifierState {
            on: true,
            preset: Some(Known::Is(Preset::Turbo)),
            display: Some(Known::Is(Display::Dim)),
            ..Default::default()
        };
        let preset = |preset| PurifierChange {
            preset: Some(preset),
            ..Default::default()
        };
        assert!(preset(Preset::Turbo).is_reflected_in(&state));
        assert!(!preset(Preset::Sleep).is_reflected_in(&state));
        assert!(
            !preset(Preset::Turbo).is_reflected_in(&PurifierState {
                on: false,
                ..state.clone()
            }),
            "a preset turns it on"
        );
        let lock = PurifierChange {
            child_lock: Some(true),
            ..Default::default()
        };
        assert!(!lock.is_reflected_in(&state), "not reported");
        assert!(PurifierChange::default().is_reflected_in(&state));
    }

    #[test]
    fn states_are_described() {
        let state = PurifierState {
            on: true,
            preset: Some(Known::Is(Preset::Auto)),
            fan: Some(Known::Is(Fan::Low)),
            child_lock: Some(false),
            display: Some(Known::Raw(7)),
            timer: Some(Known::Is(Timer::Hours(2))),
            timer_left: Some(Duration::from_secs(120 * 60)),
            pm25: Some(57),
            allergen_index: Some(3),
            filters: vec![Filter {
                kind: FilterKind::PreFilter,
                hours_left: 668,
                hours_total: 720,
            }],
            ..Default::default()
        };
        assert_eq!(
            state.describe(),
            "on, auto (fan low)\nPM2.5 57 µg/m³ · allergen index 3\npre-filter 93 % (668 of 720 \
             h)\ndisplay #7 · unlocked · timer 2 h (120 min left)"
        );
        let off = PurifierState {
            errors: Some(0x100),
            ..PurifierState::default()
        };
        assert_eq!(off.describe(), "off\n⚠️ error code 0x100");
    }
}
