//! The interface between the module and the purifiers.
//!
//! [`PurifierDriver`] is implemented per maker ([`PhilipsPurifier`] today),
//! so that supporting another kind of purifier does not touch the module.

use std::time::Duration;

use futures::{StreamExt, future::BoxFuture, stream::BoxStream};
use tokio::time::timeout;

use super::{
    keymap::{self, KeyMap},
    model::{Capabilities, PurifierChange, PurifierState},
    philips::{self, Connection, ConnectionError, Reported},
    settings::DeviceConfig,
};
use crate::devices::pool;

/// How long a write may take to show in the purifier's reports.
const APPLY_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PurifierError {
    #[error("couldn't reach the purifier: {0}")]
    Unreachable(String),

    #[error("the purifier refused: {0}")]
    Refused(String),

    #[error("{0}")]
    Unsupported(String),
}

pub type PurifierResult<T> = Result<T, PurifierError>;

impl From<ConnectionError> for PurifierError {
    fn from(error: ConnectionError) -> Self {
        match error {
            ConnectionError::Unreachable(error) => Self::Unreachable(error),
            ConnectionError::Refused(error) => Self::Refused(error),
        }
    }
}

/// What the module needs from a purifier.
pub trait PurifierDriver: Send + Sync + 'static {
    fn state(&self) -> BoxFuture<'_, PurifierResult<PurifierState>>;

    /// What the purifier can do.
    fn capabilities(&self) -> BoxFuture<'_, PurifierResult<Capabilities>>;

    /// Applies the change and returns the resulting state.
    fn apply(&self, change: PurifierChange) -> BoxFuture<'_, PurifierResult<PurifierState>>;

    /// The keys as reported, to map new models.
    fn raw(&self) -> BoxFuture<'_, PurifierResult<Reported>>;

    /// The states the purifier reports on its own (from its buttons, the
    /// app, or as the air changes). Ends when the driver is dropped.
    fn watch(&self) -> BoxStream<'static, PurifierState>;
}

/// Builds the driver of a configured purifier.
pub type DriverFactory = pool::Factory<DeviceConfig, dyn PurifierDriver>;

/// One driver per purifier, created on first use.
pub type DriverPool = pool::DriverPool<DeviceConfig, dyn PurifierDriver>;

/// A Philips purifier, over [`philips`]' local CoAP.
pub struct PhilipsPurifier {
    connection: Connection,
    /// The configured key map, else detected from each report.
    model: Option<String>,
}

impl PhilipsPurifier {
    pub fn new(config: &DeviceConfig) -> Self {
        Self::with_connection(philips::connect(&config.address), config.model.clone())
    }

    pub fn with_connection(connection: Connection, model: Option<String>) -> Self {
        Self { connection, model }
    }

    async fn report(&self) -> PurifierResult<(Reported, &'static KeyMap)> {
        let reported = self.connection.status().await?;
        let keymap = keymap::resolve(self.model.as_deref(), &reported)
            .map_err(PurifierError::Unsupported)?;
        Ok((reported, keymap))
    }
}

fn decode(keymap: &KeyMap, reported: &Reported) -> PurifierResult<PurifierState> {
    keymap.decode(reported).map_err(PurifierError::Unsupported)
}

impl PurifierDriver for PhilipsPurifier {
    fn state(&self) -> BoxFuture<'_, PurifierResult<PurifierState>> {
        Box::pin(async move {
            let (reported, keymap) = self.report().await?;
            decode(keymap, &reported)
        })
    }

    fn capabilities(&self) -> BoxFuture<'_, PurifierResult<Capabilities>> {
        Box::pin(async move { Ok(self.report().await?.1.capabilities) })
    }

    fn apply(&self, change: PurifierChange) -> BoxFuture<'_, PurifierResult<PurifierState>> {
        Box::pin(async move {
            let (reported, keymap) = self.report().await?;
            let desired = keymap.encode(&change).map_err(PurifierError::Unsupported)?;
            if desired.is_empty() {
                return decode(keymap, &reported);
            }

            // Subscribed first: the new state follows the write as a report.
            let mut reports = self.connection.watch();
            self.connection.write(desired).await?;
            let shown = timeout(APPLY_WAIT, async {
                while let Some(reported) = reports.next().await {
                    if let Ok(state) = keymap.decode(&reported)
                        && change.is_reflected_in(&state)
                    {
                        return Some(state);
                    }
                }
                None
            })
            .await;
            match shown {
                Ok(Some(state)) => Ok(state),
                // Written, but not reported (yet): show what it reports.
                _ => {
                    tracing::debug!(?change, "the purifier didn't report the change in time");
                    let reported = self.connection.status().await?;
                    decode(keymap, &reported)
                }
            }
        })
    }

    fn raw(&self) -> BoxFuture<'_, PurifierResult<Reported>> {
        Box::pin(async move { Ok(self.connection.status().await?) })
    }

    fn watch(&self) -> BoxStream<'static, PurifierState> {
        let model = self.model.clone();
        Box::pin(self.connection.watch().filter_map(move |reported| {
            let state = keymap::resolve(model.as_deref(), &reported)
                .and_then(|keymap| keymap.decode(&reported))
                .ok();
            async move { state }
        }))
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! An in-memory purifier, for the module's tests.

    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::modules::purifier::model::{Display, Fan, Known, Preset, Timer};

    pub struct FakeDriver {
        pub state: Mutex<PurifierResult<PurifierState>>,
        pub capabilities: Capabilities,
        pub changes: Mutex<Vec<PurifierChange>>,
        /// Pushes a state to the watchers, as if changed on the purifier.
        pub pushes: tokio::sync::broadcast::Sender<PurifierState>,
    }

    impl FakeDriver {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(Ok(PurifierState {
                    on: true,
                    preset: Some(Known::Is(Preset::Auto)),
                    fan: Some(Known::Is(Fan::Low)),
                    child_lock: Some(false),
                    beep: Some(true),
                    display: Some(Known::Is(Display::On)),
                    timer: Some(Known::Is(Timer::Off)),
                    pm25: Some(20),
                    allergen_index: Some(2),
                    ..Default::default()
                })),
                capabilities: keymap::AC0950.capabilities,
                changes: Mutex::new(Vec::new()),
                pushes: tokio::sync::broadcast::channel(16).0,
            })
        }

        pub fn unreachable() -> Arc<Self> {
            let driver = Self::new();
            *driver.state.lock().unwrap() = Err(PurifierError::Unreachable("timeout".into()));
            driver
        }

        pub fn current(&self) -> PurifierState {
            self.state.lock().unwrap().clone().unwrap()
        }

        /// Changes the purifier behind the bot's back.
        pub fn change_externally(&self, change: impl FnOnce(&mut PurifierState)) {
            let mut state = self.state.lock().unwrap();
            let state = state.as_mut().unwrap();
            change(state);
            let _ = self.pushes.send(state.clone());
        }
    }

    impl PurifierDriver for FakeDriver {
        fn state(&self) -> BoxFuture<'_, PurifierResult<PurifierState>> {
            Box::pin(async move { self.state.lock().unwrap().clone() })
        }

        fn capabilities(&self) -> BoxFuture<'_, PurifierResult<Capabilities>> {
            Box::pin(async move {
                self.state.lock().unwrap().clone()?;
                Ok(self.capabilities)
            })
        }

        fn apply(&self, change: PurifierChange) -> BoxFuture<'_, PurifierResult<PurifierState>> {
            Box::pin(async move {
                self.capabilities
                    .check(&change)
                    .map_err(PurifierError::Unsupported)?;
                self.changes.lock().unwrap().push(change.clone());
                let mut state = self.state.lock().unwrap();
                let current = state.as_mut().map_err(|error| error.clone())?;
                if let Some(on) = change.on.or(change.preset.map(|_| true)) {
                    current.on = on;
                }
                if let Some(preset) = change.preset {
                    current.preset = Some(Known::Is(preset));
                }
                if let Some(lock) = change.child_lock {
                    current.child_lock = Some(lock);
                }
                if let Some(beep) = change.beep {
                    current.beep = Some(beep);
                }
                if let Some(display) = change.display {
                    current.display = Some(Known::Is(display));
                }
                if let Some(timer) = change.timer {
                    current.timer = Some(Known::Is(timer));
                }
                Ok(current.clone())
            })
        }

        fn raw(&self) -> BoxFuture<'_, PurifierResult<Reported>> {
            Box::pin(async move {
                self.state.lock().unwrap().clone()?;
                Ok(serde_json::json!({"D03102": 1})
                    .as_object()
                    .unwrap()
                    .clone())
            })
        }

        fn watch(&self) -> BoxStream<'static, PurifierState> {
            let receiver = self.pushes.subscribe();
            Box::pin(futures::stream::unfold(
                receiver,
                |mut receiver| async move {
                    loop {
                        match receiver.recv().await {
                            Ok(state) => return Some((state, receiver)),
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                },
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::modules::purifier::{
        model::{Display, Known, Preset},
        philips::connection::{
            Timings,
            fake::{FakeDialer, FakePurifier},
        },
    };

    fn philips() -> (FakeDialer, PhilipsPurifier) {
        let dialer = FakeDialer::new(FakePurifier::default());
        let connection = Connection::open(dialer.clone(), Timings::default());
        // The fake reports no model: name its key map.
        let driver = PhilipsPurifier::with_connection(connection, Some("ac0950".into()));
        (dialer, driver)
    }

    #[tokio::test(start_paused = true)]
    async fn reads_the_state() {
        let (_, driver) = philips();
        let state = driver.state().await.unwrap();
        assert!(state.on);
        assert_eq!(state.preset, Some(Known::Is(Preset::Auto)));
        assert_eq!(state.pm25, Some(12));
        assert_eq!(
            driver.capabilities().await.unwrap(),
            keymap::AC0950.capabilities
        );
    }

    #[tokio::test(start_paused = true)]
    async fn applies_changes_and_returns_the_reported_state() {
        let (dialer, driver) = philips();
        let state = driver
            .apply(PurifierChange {
                preset: Some(Preset::Turbo),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(state.preset, Some(Known::Is(Preset::Turbo)));

        let written = dialer.purifier.log(|log| log.writes.clone());
        assert_eq!(written.len(), 1);
        assert_eq!(written[0]["D03102"], 1);
        assert_eq!(written[0]["D0310C"], 18);
    }

    #[tokio::test(start_paused = true)]
    async fn unsupported_changes_are_not_written() {
        let (dialer, driver) = philips();
        let result = driver
            .apply(PurifierChange {
                display: Some(Display::Auto),
                ..Default::default()
            })
            .await;
        assert!(matches!(result, Err(PurifierError::Unsupported(_))));
        assert!(dialer.purifier.log(|log| log.writes.is_empty()));
    }

    #[tokio::test(start_paused = true)]
    async fn watches_the_purifier() {
        let (dialer, driver) = philips();
        driver.state().await.unwrap();
        let mut states = driver.watch();
        dialer.press("D03102", json!(0));
        assert!(!states.next().await.unwrap().on);
    }

    #[tokio::test(start_paused = true)]
    async fn unknown_models_are_unsupported() {
        let dialer = FakeDialer::new(FakePurifier::default());
        let connection = Connection::open(dialer, Timings::default());
        let driver = PhilipsPurifier::with_connection(connection, None);
        let error = driver.state().await.unwrap_err();
        assert!(matches!(error, PurifierError::Unsupported(_)), "{error}");
    }
}
