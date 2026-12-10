//! The configuration store's writer.

use opendeskphone_config::nvstore::Blocking;

/// File I/O on tokio's blocking pool.
#[derive(Clone, Copy)]
pub struct TokioBlocking;

impl Blocking for TokioBlocking {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        match tokio::task::spawn_blocking(f).await {
            Ok(r) => r,
            Err(e) => std::panic::resume_unwind(e.into_panic()),
        }
    }
}

static STORE: std::sync::OnceLock<super::SharedConfig> = std::sync::OnceLock::new();

/// Names the store [`flush`] writes.
pub fn register(store: &super::SharedConfig) {
    let _ = STORE.set(store.clone());
}

/// Writes the store's changed records now, before the main role ends.
pub fn flush() {
    let Some(store) = STORE.get() else { return };
    let store = store.lock().unwrap_or_else(|p| p.into_inner());
    if let Err(e) = store.flush() {
        log::warn!("config: cannot save before stopping: {e}");
    }
}
