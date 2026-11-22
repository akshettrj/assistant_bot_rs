//! Folds bursts of work into their last: each request takes a ticket, and
//! only the latest ticket of a key, once its delay has passed, does the work.
//! The crop picker's previews use it, so that pressing → five times renders
//! one preview, not five (Telegram allows about one edit a second).

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};

#[derive(Debug, Default)]
pub struct Debounce {
    latest: Mutex<HashMap<i32, u64>>,
}

impl Debounce {
    /// A new ticket for `key`, which outdates the ones before.
    pub fn bump(&self, key: i32) -> u64 {
        let mut latest = self.lock();
        let ticket = latest.get(&key).map_or(1, |ticket| ticket + 1);
        latest.insert(key, ticket);
        ticket
    }

    /// Whether `ticket` is still the latest of `key`.
    pub fn is_latest(&self, key: i32, ticket: u64) -> bool {
        self.lock().get(&key) == Some(&ticket)
    }

    /// Forgets `key`, outdating its tickets.
    pub fn forget(&self, key: i32) {
        self.lock().remove(&key);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i32, u64>> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, atomic::AtomicUsize},
        time::Duration,
    };

    use super::*;

    #[test]
    fn only_the_latest_ticket_counts() {
        let debounce = Debounce::default();
        let first = debounce.bump(1);
        let second = debounce.bump(1);
        let other = debounce.bump(2);
        assert!(!debounce.is_latest(1, first));
        assert!(debounce.is_latest(1, second) && debounce.is_latest(2, other));
        debounce.forget(1);
        assert!(!debounce.is_latest(1, second));
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_does_the_work_once() {
        let debounce = Arc::new(Debounce::default());
        let done = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..5 {
            let ticket = debounce.bump(7);
            let (debounce, done) = (Arc::clone(&debounce), Arc::clone(&done));
            tasks.push(tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                if debounce.is_latest(7, ticket) {
                    done.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }));
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(done.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
