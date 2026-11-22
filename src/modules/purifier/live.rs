//! When a pushed state is worth editing the posted panels for: the purifier
//! reports about once a second while the air changes, and Telegram allows
//! about one edit per second per message.
//!
//! A change of the controls (power, preset, fan, lock, display, timer,
//! errors) or of the air quality's band shows at once; the readings alone
//! at most every [`READINGS_EVERY`].

use std::time::{Duration, Instant};

use super::model::{AirQuality, Display, Fan, Known, Preset, PurifierState, Timer};

pub const READINGS_EVERY: Duration = Duration::from_secs(2 * 60);

/// What the panel shows besides the readings.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Controls {
    on: bool,
    preset: Option<Known<Preset>>,
    fan: Option<Known<Fan>>,
    child_lock: Option<bool>,
    beep: Option<bool>,
    display: Option<Known<Display>>,
    timer: Option<Known<Timer>>,
    errors: Option<u64>,
    quality: Option<AirQuality>,
}

impl Controls {
    fn of(state: &PurifierState) -> Self {
        Self {
            on: state.on,
            preset: state.preset,
            fan: state.fan,
            child_lock: state.child_lock,
            beep: state.beep,
            display: state.display,
            timer: state.timer,
            errors: state.errors,
            quality: state.air_quality(),
        }
    }
}

/// The last state shown, per purifier.
#[derive(Debug, Default)]
pub struct Throttle {
    shown: Option<(Controls, Instant)>,
}

impl Throttle {
    /// Whether to show `state` now (and if so, remembers it as shown).
    pub fn should_show(&mut self, state: &PurifierState, now: Instant) -> bool {
        let controls = Controls::of(state);
        let due = match &self.shown {
            None => true,
            Some((shown, at)) => {
                *shown != controls || now.saturating_duration_since(*at) >= READINGS_EVERY
            }
        };
        if due {
            self.shown = Some((controls, now));
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(pm25: u32) -> PurifierState {
        PurifierState {
            on: true,
            preset: Some(Known::Is(Preset::Auto)),
            pm25: Some(pm25),
            ..Default::default()
        }
    }

    #[test]
    fn readings_alone_show_every_two_minutes() {
        let start = Instant::now();
        let mut throttle = Throttle::default();
        assert!(throttle.should_show(&state(20), start), "the first state");
        assert!(!throttle.should_show(&state(21), start + Duration::from_secs(1)));
        assert!(!throttle.should_show(&state(22), start + Duration::from_secs(119)));
        assert!(throttle.should_show(&state(23), start + READINGS_EVERY));
        assert!(!throttle.should_show(&state(24), start + READINGS_EVERY));
    }

    #[test]
    fn controls_and_bands_show_at_once() {
        let start = Instant::now();
        let soon = start + Duration::from_secs(1);
        let mut throttle = Throttle::default();
        throttle.should_show(&state(20), start);

        let turbo = PurifierState {
            preset: Some(Known::Is(Preset::Turbo)),
            ..state(20)
        };
        assert!(throttle.should_show(&turbo, soon), "a new preset");
        assert!(!throttle.should_show(&turbo, soon));

        let mut throttle = Throttle::default();
        throttle.should_show(&state(35), start);
        assert!(throttle.should_show(&state(36), soon), "fair to poor");
    }
}
