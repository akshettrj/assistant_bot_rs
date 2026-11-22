//! What the modules that control devices on the LAN (lights, air purifiers)
//! share:
//! - [`pool`] — one driver per configured device;
//! - [`live`] — keeping posted control panels up to date;
//! - [`schedule`] — when schedules are due, and their grammar;
//! - [`validate_name`] — the names of devices, presets and schedules;
//! - [`TaskGuard`] — background work that ends with its owner.

pub mod live;
pub mod pool;
pub mod schedule;

use tokio::task::AbortHandle;

/// Aborts a task when dropped, so that nothing outlives the module's
/// background work (or the connection it serves).
pub struct TaskGuard(pub AbortHandle);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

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
