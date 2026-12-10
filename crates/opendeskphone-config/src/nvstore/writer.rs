use super::{ConfigStore, Kind, kind_name};
use alloc::format;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use dpma_proto::config::layers::Resolved;
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::blocking_mutex::raw::RawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};

/// Where the records live.  Each call replaces or removes one whole record,
/// so after a power cut a record reads as before or after the call.
#[allow(async_fn_in_trait)]
pub trait Backend {
    type Error: core::fmt::Debug;

    /// Every record of [`KINDS`](super::KINDS) that exists.
    async fn load_all(&mut self) -> Result<Vec<(Kind, Vec<u8>)>, Self::Error>;
    async fn store(&mut self, kind: Kind, bytes: &[u8]) -> Result<(), Self::Error>;
    /// Removing an absent record succeeds.
    async fn remove(&mut self, kind: Kind) -> Result<(), Self::Error>;
    /// Keeps an unreadable record's bytes out of the next load where the
    /// backend can; the default leaves them until the next store replaces
    /// them.
    async fn set_aside(&mut self, kind: Kind) -> Result<(), Self::Error> {
        let _ = kind;
        Ok(())
    }
}

/// A [`ConfigStore`] shared by the tasks of one executor and its
/// [`Writer`].
pub struct SharedStore<M: RawMutex> {
    store: BlockingMutex<M, RefCell<ConfigStore>>,
    dirty: Signal<M, ()>,
}

impl<M: RawMutex> SharedStore<M> {
    pub fn new(store: ConfigStore) -> Self {
        let dirty = Signal::new();
        if store.is_dirty() {
            dirty.signal(());
        }
        Self {
            store: BlockingMutex::new(RefCell::new(store)),
            dirty,
        }
    }

    /// Runs `f` on the store, and wakes the writer if a record changed.
    /// `f` must not call back into this store.
    pub fn lock<R>(&self, f: impl FnOnce(&mut ConfigStore) -> R) -> R {
        let (r, dirty) = self.with(|s| {
            let r = f(s);
            (r, s.is_dirty())
        });
        if dirty {
            self.dirty.signal(());
        }
        r
    }

    pub fn config(&self) -> Arc<Resolved> {
        self.with(|s| s.config())
    }

    fn with<R>(&self, f: impl FnOnce(&mut ConfigStore) -> R) -> R {
        self.store.lock(|s| f(&mut s.borrow_mut()))
    }
}

/// Changes coalesce for this long before a write: a run of volume key
/// presses is one write.
const SETTLE: Duration = Duration::from_secs(1);
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);

/// Writes a [`SharedStore`]'s dirty records to its backend.
pub struct Writer<'a, M: RawMutex, B: Backend> {
    store: &'a SharedStore<M>,
    backend: Mutex<M, B>,
}

impl<'a, M: RawMutex, B: Backend> Writer<'a, M, B> {
    pub fn new(store: &'a SharedStore<M>, backend: B) -> Self {
        Self {
            store,
            backend: Mutex::new(backend),
        }
    }

    pub fn into_backend(self) -> B {
        self.backend.into_inner()
    }

    /// Writes changes a second after they settle, oldest change first, and
    /// retries a failed write with back-off.  The platform runs this
    /// future for as long as the store is in use.
    pub async fn run(&self) -> ! {
        let mut retry: Option<Duration> = None;
        loop {
            match retry {
                Some(delay) => Timer::after(delay).await,
                None => {
                    self.store.dirty.wait().await;
                    Timer::after(SETTLE).await;
                }
            }
            retry = match self.flush().await {
                Ok(()) => None,
                Err(_) => Some(retry.map_or(RETRY_FIRST, |d| (d * 2).min(RETRY_MAX))),
            };
        }
    }

    /// Writes every dirty record now: before a reboot, and after a factory
    /// reset.
    pub async fn flush(&self) -> Result<(), B::Error> {
        let mut backend = self.backend.lock().await;
        let result = self.write_dirty(&mut backend).await;
        let failure = match &result {
            Ok(()) => None,
            Err((kind, e)) => {
                let failure = format!("Could not save the {} record: {e:?}", kind_name(*kind));
                log::warn!("{failure}");
                Some(failure)
            }
        };
        self.store.with(|s| s.write_failure = failure);
        result.map_err(|(_, e)| e)
    }

    async fn write_dirty(&self, backend: &mut B) -> Result<(), (Kind, B::Error)> {
        while let Some(kind) = self.store.with(|s| s.next_set_aside()) {
            backend.set_aside(kind).await.map_err(|e| (kind, e))?;
            self.store.with(|s| s.was_set_aside(kind));
        }
        while let Some((kind, generation, snapshot)) = self.store.with(|s| s.next_dirty()) {
            match snapshot {
                Some(s) => backend.store(kind, &s.encode()).await,
                None => backend.remove(kind).await,
            }
            .map_err(|e| (kind, e))?;
            self.store.with(|s| s.written(kind, generation));
        }
        Ok(())
    }
}
