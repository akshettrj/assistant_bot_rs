//! What the modules that control devices on the LAN (lights, air purifiers)
//! share:
//! - [`pool`] — one driver per configured device;
//! - [`live`] — keeping posted control panels up to date;
//! - [`validate_name`] — the names of devices, presets and schedules.

pub mod live;
pub mod pool;

/// Telegram limits callback data to 64 bytes, which hold a device's name and
/// the name of a preset or schedule.
pub const MAX_NAME_LEN: usize = 20;

/// Checks the name of a device, preset, scene or schedule: it appears in
/// commands and in callback data.
pub fn validate_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not a valid name: use up to {MAX_NAME_LEN} lowercase letters, digits, \
             `-` or `_`"
        ))
    }
}
