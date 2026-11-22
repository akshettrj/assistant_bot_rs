//! Alerts: what's worth a message about a purifier, each sent once until it
//! clears — a filter running out, an error code, the purifier gone quiet.
//!
//! [`Alerts`] is pure: the watcher feeds it the states the purifier reports
//! (and how long it has been quiet), and sends what it returns.

use std::{collections::HashSet, time::Duration};

use super::model::{FilterKind, PurifierState};
use crate::scheduling::format_duration;

/// What's worth telling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Alert {
    FilterLow {
        kind: FilterKind,
        percent: u8,
    },
    Error(u64),
    Unreachable(Duration),
    /// It reports again, after an [`Alert::Unreachable`].
    Back,
}

impl Alert {
    pub fn text(&self, purifier: &str) -> String {
        match self {
            Self::FilterLow {
                kind: FilterKind::PreFilter,
                percent,
            } => format!("🧽 {purifier}: clean the pre-filter ({percent} % left)"),
            Self::FilterLow {
                kind: FilterKind::Main,
                percent,
            } => format!("🧽 {purifier}: the main filter is nearly worn out ({percent} % left)"),
            Self::Error(code) => format!("⚠️ {purifier} reports error code {code:#x}"),
            Self::Unreachable(silent) => format!(
                "📵 {purifier} hasn't reported for {}",
                format_duration(*silent)
            ),
            Self::Back => format!("✅ {purifier} reports again"),
        }
    }
}

/// An alert's identity, while it lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Raised {
    Filter(FilterKind),
    Error,
    Unreachable,
}

/// The alerts raised for one purifier.
#[derive(Debug, Default)]
pub struct Alerts {
    raised: HashSet<Raised>,
}

impl Alerts {
    /// The new alerts `state` raises; the ones that went away clear. Filters
    /// at or below `filter_percent` are low (0 turns that off).
    pub fn on_state(&mut self, state: &PurifierState, filter_percent: u8) -> Vec<Alert> {
        let mut alerts = Vec::new();
        if self.raised.remove(&Raised::Unreachable) {
            alerts.push(Alert::Back);
        }

        for filter in &state.filters {
            let percent = filter.percent_left();
            let low = filter_percent > 0 && percent <= filter_percent;
            if self.raise(Raised::Filter(filter.kind), low) {
                alerts.push(Alert::FilterLow {
                    kind: filter.kind,
                    percent,
                });
            }
        }

        let errors = state.errors.unwrap_or(0);
        if self.raise(Raised::Error, errors != 0) {
            alerts.push(Alert::Error(errors));
        }
        alerts
    }

    /// The alert for a purifier quiet for `silent`, if it's past `limit` and
    /// wasn't told yet.
    pub fn on_silence(&mut self, silent: Duration, limit: Duration) -> Option<Alert> {
        (silent >= limit && self.raise(Raised::Unreachable, true))
            .then_some(Alert::Unreachable(silent))
    }

    /// Records whether `alert` holds; true when it's new.
    fn raise(&mut self, alert: Raised, holds: bool) -> bool {
        if holds {
            self.raised.insert(alert)
        } else {
            self.raised.remove(&alert);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::purifier::model::Filter;

    const MINUTE: Duration = Duration::from_secs(60);

    fn state(main_left: u32, errors: u64) -> PurifierState {
        PurifierState {
            on: true,
            filters: vec![
                Filter {
                    kind: FilterKind::PreFilter,
                    hours_left: 668,
                    hours_total: 720,
                },
                Filter {
                    kind: FilterKind::Main,
                    hours_left: main_left,
                    hours_total: 4800,
                },
            ],
            errors: Some(errors),
            ..Default::default()
        }
    }

    #[test]
    fn alerts_are_sent_once_until_they_clear() {
        let mut alerts = Alerts::default();
        assert!(alerts.on_state(&state(4696, 0), 10).is_empty());
        assert_eq!(
            alerts.on_state(&state(400, 0), 10),
            [Alert::FilterLow {
                kind: FilterKind::Main,
                percent: 8
            }]
        );
        assert!(
            alerts.on_state(&state(300, 0), 10).is_empty(),
            "told already"
        );
        // A new filter clears it; a worn one later is new again.
        assert!(alerts.on_state(&state(4800, 0), 10).is_empty());
        assert_eq!(alerts.on_state(&state(100, 0), 10).len(), 1);
    }

    #[test]
    fn errors_are_reported() {
        let mut alerts = Alerts::default();
        assert_eq!(
            alerts.on_state(&state(4696, 0x100), 10),
            [Alert::Error(0x100)]
        );
        assert!(alerts.on_state(&state(4696, 0x100), 10).is_empty());
        assert!(alerts.on_state(&state(4696, 0), 10).is_empty());
        assert_eq!(alerts.on_state(&state(4696, 0x2), 10), [Alert::Error(0x2)]);
    }

    #[test]
    fn a_zero_threshold_turns_filter_alerts_off() {
        let mut alerts = Alerts::default();
        assert!(alerts.on_state(&state(0, 0), 0).is_empty());
    }

    #[test]
    fn silence_is_reported_once_and_its_end_too() {
        let mut alerts = Alerts::default();
        let limit = 30 * MINUTE;
        assert_eq!(alerts.on_silence(10 * MINUTE, limit), None);
        assert_eq!(
            alerts.on_silence(31 * MINUTE, limit),
            Some(Alert::Unreachable(31 * MINUTE))
        );
        assert_eq!(alerts.on_silence(60 * MINUTE, limit), None, "told already");
        assert_eq!(alerts.on_state(&state(4696, 0), 10), [Alert::Back]);
        assert!(alerts.on_state(&state(4696, 0), 10).is_empty());
    }

    #[test]
    fn alerts_read_well() {
        assert_eq!(
            Alert::FilterLow {
                kind: FilterKind::PreFilter,
                percent: 5
            }
            .text("bedroom"),
            "🧽 bedroom: clean the pre-filter (5 % left)"
        );
        assert_eq!(
            Alert::Unreachable(30 * MINUTE).text("bedroom"),
            "📵 bedroom hasn't reported for 30m"
        );
    }
}
