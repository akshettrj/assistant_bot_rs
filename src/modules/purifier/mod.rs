//! Air purifiers (Philips Wi-Fi ones, such as the AC0950) over the LAN; see
//! `docs/plans/purifier.md`.
//!
//! Layers so far:
//! - [`model`] — device-agnostic state, changes and capabilities;
//! - [`keymap`] — what each model's keys mean;
//! - [`philips`] — the local encrypted CoAP protocol;
//! - [`settings`] — `[modules.purifier]`.
//!
//! The `/air` command comes next; for now the CLI's `air status` shows a
//! purifier's state, and `air raw` and `air watch` what it reports, to map
//! its keys.

pub mod keymap;
pub mod model;
pub mod philips;
pub mod settings;

use futures::StreamExt;
use teloxide::dptree;

use self::{
    philips::Reported,
    settings::{PurifierSettings, RUNTIME_SETTINGS},
};

/// Keys that change on nearly every report, hidden by `air watch`.
const NOISY_KEYS: &[&str] = &["Runtime", "free_memory", "rssi"];
use crate::{
    access::AccessPolicy,
    context::AppContext,
    modules::{Module, ModuleInfo, UpdateHandler},
    settings::{ModuleSettings, SnapshotExt},
};

pub const ID: &str = "purifier";

pub struct PurifierModule;

impl Module for PurifierModule {
    fn info(&self) -> ModuleInfo {
        ModuleInfo {
            id: ID,
            name: "Air purifiers",
            description: "Air purifiers: power, presets and the air quality",
            access: AccessPolicy::Restricted,
        }
    }

    fn settings(&self) -> Option<ModuleSettings> {
        Some(ModuleSettings::of::<PurifierSettings>(RUNTIME_SETTINGS))
    }

    fn handler(&self) -> UpdateHandler {
        // No commands yet: every update goes on to the next modules. (A
        // bare `entry()` can't follow the access gate in the chain.)
        dptree::filter(|| false)
    }
}

fn current_settings(ctx: &AppContext) -> PurifierSettings {
    ctx.settings
        .current()
        .module_settings::<PurifierSettings>(ID)
        .cloned()
        .unwrap_or_default()
}

/// The state of `purifier`, decoded (the `air status` CLI command).
pub async fn status_once(ctx: &AppContext, purifier: Option<&str>) -> Result<String, String> {
    let settings = current_settings(ctx);
    let (name, config) = settings.device(purifier)?;
    let reported = philips::connect(&config.address)
        .status()
        .await
        .map_err(|error| error.to_string())?;
    let keymap = keymap::resolve(config.model.as_deref(), &reported)?;
    let state = keymap.decode(&reported)?;

    let info = &state.info;
    let about: Vec<&str> = [info.model.as_deref(), info.firmware.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    Ok(format!(
        "{name} ({}, key map {}):\n{}",
        about.join(", firmware "),
        keymap.id,
        state.describe()
    ))
}

/// The keys `purifier` reports (the `air raw` CLI command), to map new
/// models and firmware.
pub async fn raw_once(ctx: &AppContext, purifier: Option<&str>) -> Result<String, String> {
    let settings = current_settings(ctx);
    let (_, config) = settings.device(purifier)?;
    let reported = philips::connect(&config.address)
        .status()
        .await
        .map_err(|error| error.to_string())?;
    serde_json::to_string_pretty(&reported).map_err(|error| error.to_string())
}

/// Prints what `purifier` reports until interrupted (the `air watch` CLI
/// command): the whole state, then each change (but the [`NOISY_KEYS`]), so
/// that pressing a button on the purifier shows its key.
pub async fn watch_once(ctx: &AppContext, purifier: Option<&str>) -> Result<(), String> {
    let settings = current_settings(ctx);
    let (name, config) = settings.device(purifier)?;
    let connection = philips::connect(&config.address);
    // Subscribed first, so nothing is missed between the two.
    let mut reports = connection.watch();
    let mut last = connection
        .status()
        .await
        .map_err(|error| error.to_string())?;
    println!(
        "{name}: {}",
        serde_json::to_string(&last).map_err(|error| error.to_string())?
    );

    while let Some(reported) = reports.next().await {
        for change in changes(&last, &reported) {
            println!("{name}: {change}");
        }
        last = reported;
    }
    Ok(())
}

/// The keys whose values differ, as `key: before → after`.
fn changes(before: &Reported, after: &Reported) -> Vec<String> {
    after
        .iter()
        .filter(|(key, value)| {
            !NOISY_KEYS.contains(&key.as_str()) && before.get(*key) != Some(value)
        })
        .map(|(key, value)| match before.get(key) {
            Some(old) => format!("{key}: {old} → {value}"),
            None => format!("{key}: {value}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn reported(value: serde_json::Value) -> Reported {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn changes_list_the_keys_that_moved() {
        let before = reported(json!({"D03102": 1, "D0310C": 0, "D03221": 12}));
        let after = reported(json!({"D03102": 1, "D0310C": 18, "D03221": 12, "D03103": 1}));
        assert_eq!(changes(&before, &after), ["D0310C: 0 → 18", "D03103: 1"]);
        assert!(changes(&after, &after).is_empty());

        let noisy = reported(json!({"Runtime": 1, "rssi": -50, "free_memory": 9}));
        let quieter = reported(json!({"Runtime": 2, "rssi": -55, "free_memory": 8}));
        assert!(changes(&noisy, &quieter).is_empty());
    }
}
