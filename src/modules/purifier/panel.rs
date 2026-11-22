//! The control panel: one message showing a purifier's state and the air,
//! with buttons.
//!
//! A button's callback data is `air:<purifier>:<command words>`, parsed with
//! the same grammar as `/air` (see [`super::command`]).

use chrono::DateTime;
use chrono_tz::Tz;
use teloxide::{
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
    utils::html::{bold, escape},
};

use super::{
    ID,
    driver::PurifierResult,
    model::{Capabilities, Display, Known, Preset, PurifierState, Timer},
    settings::PurifierSettings,
};
use crate::{devices::schedule::next_run, modules::settings::settings_button};

pub const CALLBACK_PREFIX: &str = "air:";
/// Stands for "no purifier" in callback data, for buttons such as the
/// schedules'.
pub const NO_PURIFIER: &str = "-";

/// The timers offered by the picker, in hours (those the model allows).
const TIMER_CHOICES: &[u8] = &[1, 2, 4, 8, 12];

/// Splits callback data into the purifier and the command words.
pub fn parse_callback(data: &str) -> Option<(&str, &str)> {
    data.strip_prefix(CALLBACK_PREFIX)?.split_once(':')
}

/// The panel's text for a purifier.
pub fn text(purifier: &str, state: &PurifierResult<PurifierState>) -> String {
    let name = bold(&escape(purifier));
    let state = match state {
        Ok(state) => state,
        Err(error) => return format!("⚠️ {name} — {}", escape(&error.to_string())),
    };

    let icon = if state.on { "🌬" } else { "⚫" };
    let mut lines = vec![format!("{icon} {name} — {}", escape(&state.summary()))];
    if let Some(air) = state.air() {
        let quality = state.air_quality().map_or("🌫", |quality| quality.emoji());
        lines.push(format!("{quality} {}", escape(&air)));
    }
    let filters: Vec<_> = state
        .filters
        .iter()
        .map(|filter| format!("{} {} %", filter.kind.name(), filter.percent_left()))
        .collect();
    if !filters.is_empty() {
        lines.push(format!("🧽 {}", escape(&filters.join(" · "))));
    }
    if let Some(settings) = state.settings_text() {
        lines.push(format!("⚙️ {}", escape(&settings)));
    }
    if let Some(errors) = state.errors_text() {
        lines.push(escape(&errors));
    }
    lines.join("\n")
}

fn button(purifier: &str, label: &str, words: &str) -> InlineKeyboardButton {
    InlineKeyboardButton::callback(label, format!("{CALLBACK_PREFIX}{purifier}:{words}"))
}

fn preset_label(preset: Preset) -> &'static str {
    match preset {
        Preset::Auto => "🅰️ Auto",
        Preset::Sleep => "😴 Sleep",
        Preset::Medium => "🌀 Medium",
        Preset::Turbo => "🚀 Turbo",
    }
}

/// The panel's buttons, for what the purifier can do.
pub fn keyboard(
    purifier: &str,
    state: &PurifierResult<PurifierState>,
    capabilities: Option<&Capabilities>,
) -> InlineKeyboardMarkup {
    let button = |label: &str, words: &str| button(purifier, label, words);
    let (Ok(state), Some(capabilities)) = (state, capabilities) else {
        return InlineKeyboardMarkup::new([[button("🔄 Retry", "status")]]);
    };

    let mut rows = vec![vec![
        if state.on {
            button("⏻ Turn off", "off")
        } else {
            button("⏻ Turn on", "on")
        },
        button("🔄", "status"),
    ]];

    // The current preset is marked; picking any turns the purifier on.
    rows.push(
        capabilities
            .presets
            .iter()
            .map(|preset| {
                let current = state.on && state.preset == Some(Known::Is(*preset));
                let label = if current {
                    format!("✅ {}", preset.name())
                } else {
                    preset_label(*preset).to_string()
                };
                button(&label, preset.name())
            })
            .collect(),
    );

    let mut settings = Vec::new();
    if capabilities.child_lock {
        settings.push(if state.child_lock == Some(true) {
            button("🔓 Unlock", "unlock")
        } else {
            button("🔒 Lock", "lock")
        });
    }
    if !capabilities.displays.is_empty() {
        settings.push(button("💡 Display ▸", "display"));
    }
    if capabilities.max_timer_hours > 0 {
        settings.push(button("⏲ Timer ▸", "timer"));
    }
    if !settings.is_empty() {
        rows.push(settings);
    }

    rows.push(
        [
            button("ℹ️ Info", "info"),
            button("📅 Schedules", "schedules"),
            button("🤖 Rules", "rules"),
        ]
        .into_iter()
        .chain(settings_button(ID))
        .collect(),
    );
    InlineKeyboardMarkup::new(rows)
}

/// The list of schedules, with their next run.
pub fn schedules_text(settings: &PurifierSettings, now: DateTime<Tz>) -> String {
    let mut text = format!(
        "📅 {} ({})",
        bold("Purifier schedules"),
        escape(now.timezone().name())
    );
    if settings.schedules().is_empty() {
        text.push_str(&escape(
            "\n\nNone yet. Add one with e.g.\n/air schedule add night 23:00 sleep\n/air schedule \
             add morning 07:30 weekdays auto",
        ));
        return text;
    }
    for (name, schedule) in settings.schedules() {
        text.push_str(&format!(
            "\n\n{} {} — {}\n{}",
            if schedule.enabled { "▶️" } else { "⏸" },
            bold(&escape(name)),
            escape(&schedule.describe(settings)),
            escape(&next_run(schedule, now)),
        ));
    }
    text
}

/// Pause/resume and run buttons for every schedule.
pub fn schedules_keyboard(settings: &PurifierSettings) -> InlineKeyboardMarkup {
    let button = |label: String, words: String| button(NO_PURIFIER, &label, &words);
    InlineKeyboardMarkup::new(settings.schedules().iter().map(|(name, schedule)| {
        vec![
            if schedule.enabled {
                button(format!("⏸ Pause {name}"), format!("schedule {name} pause"))
            } else {
                button(
                    format!("▶️ Resume {name}"),
                    format!("schedule {name} resume"),
                )
            },
            button(format!("⚡ Run {name}"), format!("schedule {name} run")),
        ]
    }))
}

/// The list of rules.
pub fn rules_text(settings: &PurifierSettings) -> String {
    let mut text = format!("🤖 {}", bold("Purifier rules"));
    if settings.rules().is_empty() {
        text.push_str(&escape(
            "\n\nNone yet. Add one with e.g.\n/air rule add boost when pm25 above 55 for 5m \
             turbo\n/air rule add calm when pm25 below 20 for 15m auto",
        ));
        return text;
    }
    for (name, rule) in settings.rules() {
        text.push_str(&format!(
            "\n\n{} {} — {}",
            if rule.enabled { "▶️" } else { "⏸" },
            bold(&escape(name)),
            escape(&rule.describe(settings)),
        ));
    }
    text.push_str(&escape(&format!(
        "\n\nA change made by hand pauses the rules for {}.",
        crate::scheduling::format_duration(settings.manual_hold())
    )));
    text
}

/// Pause/resume buttons for every rule.
pub fn rules_keyboard(settings: &PurifierSettings) -> InlineKeyboardMarkup {
    let button = |label: String, words: String| button(NO_PURIFIER, &label, &words);
    InlineKeyboardMarkup::new(settings.rules().iter().map(|(name, rule)| {
        vec![if rule.enabled {
            button(format!("⏸ Pause {name}"), format!("rule {name} pause"))
        } else {
            button(format!("▶️ Resume {name}"), format!("rule {name} resume"))
        }]
    }))
}

/// The display's choices, and a way back to the panel.
pub fn display_picker(
    purifier: &str,
    state: &PurifierState,
    capabilities: &Capabilities,
) -> InlineKeyboardMarkup {
    let choices = capabilities
        .displays
        .iter()
        .map(|display| {
            let label = match display {
                Display::Off => "⚫ Off",
                Display::Dim => "🔅 Dim",
                Display::On => "🔆 On",
                Display::Auto => "🌗 Auto",
            };
            let label = if state.display == Some(Known::Is(*display)) {
                format!("✅ {}", display.name())
            } else {
                label.to_string()
            };
            button(purifier, &label, &format!("display {}", display.name()))
        })
        .collect();
    InlineKeyboardMarkup::new([choices, vec![button(purifier, "⬅️ Back", "status")]])
}

/// The timer's choices, and a way back to the panel.
pub fn timer_picker(
    purifier: &str,
    state: &PurifierState,
    capabilities: &Capabilities,
) -> InlineKeyboardMarkup {
    let current = state.timer.and_then(Known::value);
    let choice = |timer: Timer, label: String| {
        let label = if current == Some(timer) {
            format!("✅ {label}")
        } else {
            label
        };
        let words = match timer {
            Timer::Off => "timer off".to_string(),
            Timer::Hours(hours) => format!("timer {hours}h"),
        };
        button(purifier, &label, &words)
    };
    let hours: Vec<_> = TIMER_CHOICES
        .iter()
        .filter(|hours| **hours <= capabilities.max_timer_hours)
        .map(|hours| choice(Timer::Hours(*hours), format!("{hours} h")))
        .collect();
    InlineKeyboardMarkup::new([
        hours,
        vec![
            choice(Timer::Off, "Off".into()),
            button(purifier, "⬅️ Back", "status"),
        ],
    ])
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use teloxide::types::InlineKeyboardButtonKind;

    use super::*;
    use crate::modules::purifier::{
        command,
        driver::PurifierError,
        keymap::AC0950,
        model::{Fan, Filter, FilterKind},
        settings::PurifierSettings,
    };

    fn state() -> PurifierState {
        PurifierState {
            on: true,
            preset: Some(Known::Is(Preset::Auto)),
            fan: Some(Known::Is(Fan::Low)),
            child_lock: Some(false),
            display: Some(Known::Is(Display::On)),
            timer: Some(Known::Is(Timer::Hours(2))),
            pm25: Some(57),
            allergen_index: Some(3),
            filters: vec![Filter {
                kind: FilterKind::Main,
                hours_left: 4696,
                hours_total: 4800,
            }],
            ..Default::default()
        }
    }

    /// The module's own callbacks (not the settings button's).
    fn callbacks(markup: &InlineKeyboardMarkup) -> Vec<String> {
        markup
            .inline_keyboard
            .iter()
            .flatten()
            .filter_map(|button| match &button.kind {
                InlineKeyboardButtonKind::CallbackData(data)
                    if data.starts_with(CALLBACK_PREFIX) =>
                {
                    Some(data.clone())
                }
                _ => None,
            })
            .collect()
    }

    fn labels(markup: &InlineKeyboardMarkup) -> Vec<String> {
        markup
            .inline_keyboard
            .iter()
            .flatten()
            .map(|button| button.text.clone())
            .collect()
    }

    #[test]
    fn every_button_is_a_valid_command() {
        let settings: PurifierSettings =
            serde_json::from_value(json!({"devices": {"bedroom": {"address": "a"}}})).unwrap();
        let caps = AC0950.capabilities;
        let state = state();
        for markup in [
            keyboard("bedroom", &Ok(state.clone()), Some(&caps)),
            display_picker("bedroom", &state, &caps),
            timer_picker("bedroom", &state, &caps),
        ] {
            for data in callbacks(&markup) {
                let (purifier, words) = parse_callback(&data).unwrap();
                assert_eq!(purifier, "bedroom");
                command::parse(&format!("{purifier} {words}"), &settings)
                    .unwrap_or_else(|error| panic!("{data}: {error}"));
                assert!(data.len() <= 64, "{data} is too long for Telegram");
            }
        }
    }

    #[test]
    fn schedule_and_rule_buttons_are_valid_commands() {
        let settings: PurifierSettings = serde_json::from_value(json!({
            "devices": {"bedroom": {"address": "a"}},
            "schedules": {
                "a-long-schedule-name": {"at": "23:00", "action": "sleep"},
                "morning": {"at": "07:30", "action": "auto", "enabled": false},
            },
            "rules": {
                "a-long-rule-name-xyz": {"when": "pm25 above 55", "action": "turbo"},
                "calm": {"when": "pm25 below 20", "action": "auto", "enabled": false},
            },
        }))
        .unwrap();
        let schedules = callbacks(&schedules_keyboard(&settings));
        let rules = callbacks(&rules_keyboard(&settings));
        assert_eq!((schedules.len(), rules.len()), (4, 2));
        for data in schedules.into_iter().chain(rules) {
            let (purifier, words) = parse_callback(&data).unwrap();
            assert_eq!(purifier, NO_PURIFIER);
            command::parse(words, &settings).unwrap_or_else(|error| panic!("{data}: {error}"));
            assert!(data.len() <= 64, "{data} is too long for Telegram");
        }
    }

    #[test]
    fn the_current_choices_are_marked() {
        let caps = AC0950.capabilities;
        let state = state();
        let panel = labels(&keyboard("bedroom", &Ok(state.clone()), Some(&caps)));
        assert!(panel.contains(&"✅ auto".to_string()), "{panel:?}");
        assert!(panel.contains(&"🔒 Lock".to_string()));
        assert!(panel.contains(&"⏻ Turn off".to_string()));

        let off = PurifierState {
            on: false,
            ..state.clone()
        };
        let panel = labels(&keyboard("bedroom", &Ok(off), Some(&caps)));
        assert!(
            !panel.iter().any(|label| label.starts_with('✅')),
            "{panel:?}"
        );

        assert!(labels(&display_picker("bedroom", &state, &caps)).contains(&"✅ on".to_string()));
        assert!(labels(&timer_picker("bedroom", &state, &caps)).contains(&"✅ 2 h".to_string()));
    }

    #[test]
    fn only_what_the_model_can_do_is_offered() {
        let caps = Capabilities {
            presets: &[Preset::Auto, Preset::Turbo],
            displays: &[],
            max_timer_hours: 4,
            child_lock: false,
            beep: false,
        };
        let state = state();
        let panel = callbacks(&keyboard("bedroom", &Ok(state.clone()), Some(&caps)));
        assert!(!panel.iter().any(|data| data.ends_with(":lock")));
        assert!(!panel.iter().any(|data| data.ends_with(":display")));
        assert!(!panel.iter().any(|data| data.ends_with(":sleep")));
        let timers = callbacks(&timer_picker("bedroom", &state, &caps));
        assert!(
            !timers.iter().any(|data| data.ends_with("8h")),
            "{timers:?}"
        );
    }

    #[test]
    fn unreachable_purifiers_only_offer_a_retry() {
        let error = Err(PurifierError::Unreachable("timeout".into()));
        assert_eq!(
            callbacks(&keyboard("bedroom", &error, None)),
            ["air:bedroom:status"]
        );
        assert!(text("bedroom", &error).starts_with("⚠️ <b>bedroom</b>"));
    }

    #[test]
    fn texts_show_the_state_and_the_air() {
        assert_eq!(
            text("bedroom", &Ok(state())),
            "🌬 <b>bedroom</b> — on, auto (fan low)\n🔴 PM2.5 57 µg/m³ · allergen index 3\n🧽 main \
             filter 98 %\n⚙️ display on · unlocked · timer 2 h"
        );
    }

    #[test]
    fn parses_callback_data() {
        assert_eq!(
            parse_callback("air:bedroom:display dim"),
            Some(("bedroom", "display dim"))
        );
        assert_eq!(parse_callback("light:bedroom:on"), None);
    }
}
