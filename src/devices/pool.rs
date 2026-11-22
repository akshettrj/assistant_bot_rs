//! One driver per configured device, rebuilt when its configuration changes.

use std::{collections::HashMap, sync::Arc};

use tokio::sync::Mutex;

/// Builds the driver of a device from its configuration.
pub type Factory<C, D> = Arc<dyn Fn(&C) -> Arc<D> + Send + Sync>;

/// A driver along with the configuration it was built from.
type CachedDriver<C, D> = (C, Arc<D>);

/// The drivers of a module's devices, by name, created on first use.
pub struct DriverPool<C, D: ?Sized> {
    factory: Factory<C, D>,
    drivers: Mutex<HashMap<String, CachedDriver<C, D>>>,
}

impl<C: Clone + PartialEq, D: ?Sized> DriverPool<C, D> {
    pub fn new(factory: Factory<C, D>) -> Self {
        Self {
            factory,
            drivers: Mutex::new(HashMap::new()),
        }
    }

    /// The driver of the device `name`, (re)built if its configuration
    /// changed since the last call (e.g. after `/config reload`).
    pub async fn get(&self, name: &str, config: &C) -> Arc<D> {
        let mut drivers = self.drivers.lock().await;
        match drivers.get(name) {
            Some((cached, driver)) if cached == config => Arc::clone(driver),
            _ => {
                tracing::debug!(device = name, "creating the device's driver");
                let driver = (self.factory)(config);
                drivers.insert(name.to_string(), (config.clone(), Arc::clone(&driver)));
                driver
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn drivers_are_reused_until_their_config_changes() {
        let built = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&built);
        let pool: DriverPool<String, str> = DriverPool::new(Arc::new(move |address: &String| {
            counter.fetch_add(1, Ordering::SeqCst);
            Arc::from(address.as_str())
        }));

        let first = pool.get("desk", &"10.0.0.1".to_string()).await;
        let again = pool.get("desk", &"10.0.0.1".to_string()).await;
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(built.load(Ordering::SeqCst), 1);

        pool.get("desk", &"10.0.0.2".to_string()).await;
        pool.get("lamp", &"10.0.0.2".to_string()).await;
        assert_eq!(built.load(Ordering::SeqCst), 3);
    }
}
