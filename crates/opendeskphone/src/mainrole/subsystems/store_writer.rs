//! Writes to nvdata that the main role finishes before it ends.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use opendeskphone_config::nvstore::Blocking;

/// How long [`finish`] waits for saves in progress: well within the 5 s the
/// init role allows between asking the main role to stop and killing it.
const SAVE_WAIT: Duration = Duration::from_secs(3);

/// Saves begun and not yet ended.
struct InProgress {
    count: Mutex<usize>,
    ended: Condvar,
}

impl InProgress {
    const fn new() -> Self {
        Self {
            count: Mutex::new(0),
            ended: Condvar::new(),
        }
    }

    fn begin(&'static self) -> Save {
        *self.count.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Save(self)
    }

    /// Waits up to `limit` for every save to end.  Returns how many have
    /// not.
    fn wait(&self, limit: Duration) -> usize {
        let count = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        let (count, _) = self
            .ended
            .wait_timeout_while(count, limit, |n| *n > 0)
            .unwrap_or_else(PoisonError::into_inner);
        *count
    }
}

struct Save(&'static InProgress);

impl Drop for Save {
    fn drop(&mut self) {
        let mut count = self.0.count.lock().unwrap_or_else(PoisonError::into_inner);
        *count -= 1;
        if *count == 0 {
            self.0.ended.notify_all();
        }
    }
}

static IN_PROGRESS: InProgress = InProgress::new();

/// Runs `f`, a write to nvdata, on tokio's blocking pool.  [`finish`] waits
/// for it even if the caller is dropped.
pub async fn save<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    let save = IN_PROGRESS.begin();
    let job = tokio::task::spawn_blocking(move || {
        let _save = save;
        f()
    });
    match job.await {
        Ok(r) => r,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// The configuration store's file I/O, through [`save`].
#[derive(Clone, Copy)]
pub struct TokioBlocking;

impl Blocking for TokioBlocking {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        save(f).await
    }
}

static STORE: std::sync::OnceLock<super::SharedConfig> = std::sync::OnceLock::new();

/// Names the store [`finish`] writes.
pub fn register(store: &super::SharedConfig) {
    let _ = STORE.set(store.clone());
}

/// Waits for the saves in progress, then writes the store's changed records.
/// Called once the runtime's tasks have stopped, so that no save begins
/// after the wait and no write of the store's writer races the last one.
pub fn finish() {
    let left = IN_PROGRESS.wait(SAVE_WAIT);
    if left > 0 {
        log::warn!("{left} write(s) to nvdata still in progress after {SAVE_WAIT:?}");
    }
    let Some(store) = STORE.get() else { return };
    let store = store.lock().unwrap_or_else(PoisonError::into_inner);
    if let Err(e) = store.flush() {
        log::warn!("config: cannot save before stopping: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn waits_for_saves_in_progress_up_to_the_limit() {
        static SAVES: InProgress = InProgress::new();
        let save = SAVES.begin();
        let start = Instant::now();
        assert_eq!(SAVES.wait(Duration::from_millis(50)), 1);
        assert!(start.elapsed() >= Duration::from_millis(50));

        let ender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(save);
        });
        assert_eq!(SAVES.wait(Duration::from_secs(10)), 0);
        ender.join().unwrap();
    }
}
