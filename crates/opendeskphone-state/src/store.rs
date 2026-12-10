//! The store: current state, change subscriptions, events, the command
//! bus, heartbeats, and the log ring, behind one cheaply clonable handle.

use crate::command::{Bus, Command, CommandReceiver, Domain, Pending};
use crate::event::Event;
use crate::prelude::*;
use crate::sync::{Condvar, Mutex, RwLock};
use crate::types::*;
use crate::{Model, clock};
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicU32, Ordering};
use core::task::{Context, Poll, Waker};
use opendeskphone_logs::{Level, LogRing};
#[cfg(feature = "std")]
use std::time::{Duration, Instant};

type Callback = Arc<dyn Fn(Topic) + Send + Sync>;

struct Callbacks {
    next: u64,
    list: Vec<(u64, TopicSet, Callback)>,
}

struct Shared {
    state: RwLock<State>,
    subs: Mutex<Vec<Weak<SubShared>>>,
    callbacks: Mutex<Callbacks>,
    bus: Bus,
    log: LogRing,
    beats: Mutex<[u64; Subsystem::ALL.len()]>,
    next_call: AtomicU32,
    next_notice: Mutex<u64>,
}

/// Handle to the state store.  Clone it freely; all clones share one store.
///
/// # Reading
/// [`Store::get`] returns one topic (`store.get::<Calls>()`), and
/// [`Store::snapshot`] the whole state.  Both are `Arc` clones: cheap, and
/// immutable once taken.
///
/// # Writing
/// [`Store::update`] runs a closure on a topic and notifies subscribers
/// only if the value actually changed.  Each topic has one owning
/// subsystem (see the type docs); others send [`Command`]s instead of
/// writing.
///
/// # Watching
/// [`Store::subscribe`] gives a [`Subscription`] that can be waited on from
/// a thread ([`Subscription::wait`], with `std`) or awaited from any async
/// runtime ([`Subscription::changed`]).  Changes are coalesced per topic: a
/// wake says which topics changed, and the reader takes a fresh snapshot.
/// [`Store::on_change`] registers a callback instead.
#[derive(Clone)]
pub struct Store(Arc<Shared>);

impl Store {
    /// A new store for `model` with default state.
    pub fn new(model: Model) -> Store {
        Store(Arc::new(Shared {
            state: RwLock::new(State::new(model)),
            subs: Mutex::new(Vec::new()),
            callbacks: Mutex::new(Callbacks {
                next: 1,
                list: Vec::new(),
            }),
            bus: Bus::new(),
            log: LogRing::new(2000, 256 * 1024),
            beats: Mutex::new([0; Subsystem::ALL.len()]),
            next_call: AtomicU32::new(1),
            next_notice: Mutex::new(1),
        }))
    }

    /// The model this store was created for.
    pub fn model(&self) -> Model {
        self.0.state.read(|s| s.system.model)
    }

    // ------------------------------------------------------------ reads

    /// The whole state.
    pub fn snapshot(&self) -> State {
        self.0.state.read(State::clone)
    }

    /// One topic's state: `let calls = store.get::<Calls>();`
    pub fn get<T: TopicState>(&self) -> Arc<T> {
        self.0.state.read(|s| T::slot(s).clone())
    }

    /// Reads one topic through a closure, without cloning the `Arc`.
    pub fn read<T: TopicState, R>(&self, f: impl FnOnce(&T) -> R) -> R {
        self.0.state.read(|s| f(T::slot(s)))
    }

    // ----------------------------------------------------------- writes

    /// Changes one topic.  Subscribers are notified after the closure
    /// returns, and only if the value differs from before.  The closure
    /// runs under the store's write lock: keep it short and do not call
    /// back into the store from inside it.
    pub fn update<T: TopicState, R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let (r, changed) = self.0.state.write(|g| {
            let slot = T::slot_mut(g);
            let old = slot.clone();
            let r = f(Arc::make_mut(slot));
            let changed = *old != **slot;
            if !changed {
                // Keep the old allocation so existing snapshots stay shared.
                *slot = old;
            }
            (r, changed)
        });
        if changed {
            self.notify(T::TOPIC);
        }
        r
    }

    /// Replaces one topic's state, notifying only if the value differs.
    pub fn set<T: TopicState>(&self, value: T) {
        let changed = self.0.state.write(|g| {
            let slot = T::slot_mut(g);
            let changed = **slot != value;
            if changed {
                *slot = Arc::new(value);
            }
            changed
        });
        if changed {
            self.notify(T::TOPIC);
        }
    }

    // ------------------------------------------------------ subscribing

    /// Subscribes to changes of the given topics (no events).
    ///
    /// To avoid missing a change, subscribe first and read the snapshot
    /// second.
    pub fn subscribe(&self, topics: impl Into<TopicSet>) -> Subscription {
        self.subscribe_with(topics, false)
    }

    /// Subscribes to changes of the given topics and to all [`Event`]s.
    pub fn subscribe_events(&self, topics: impl Into<TopicSet>) -> Subscription {
        self.subscribe_with(topics, true)
    }

    fn subscribe_with(&self, topics: impl Into<TopicSet>, events: bool) -> Subscription {
        let shared = Arc::new(SubShared {
            topics: topics.into(),
            events,
            inner: Mutex::new(SubInner {
                dirty: TopicSet::NONE,
                events: VecDeque::new(),
                lost_events: 0,
                waker: None,
            }),
            cv: Condvar::default(),
        });
        self.0.subs.lock(|s| s.push(Arc::downgrade(&shared)));
        Subscription {
            shared,
            store: self.clone(),
        }
    }

    /// Calls `f` on every change of the given topics, on the thread that
    /// made the change, after the store's lock is released.  `f` must be
    /// quick and must not block; it may read the store.  The callback is
    /// removed when the returned guard is dropped.
    pub fn on_change(
        &self,
        topics: impl Into<TopicSet>,
        f: impl Fn(Topic) + Send + Sync + 'static,
    ) -> CallbackGuard {
        let topics = topics.into();
        let id = self.0.callbacks.lock(|c| {
            let id = c.next;
            c.next += 1;
            c.list.push((id, topics, Arc::new(f)));
            id
        });
        CallbackGuard {
            store: Arc::downgrade(&self.0),
            id,
        }
    }

    /// The live subscriptions that `keep` selects, after dropping the dead.
    fn live_subs(&self, keep: impl Fn(&SubShared) -> bool) -> Vec<Arc<SubShared>> {
        self.0.subs.lock(|subs| {
            subs.retain(|w| w.strong_count() > 0);
            subs.iter()
                .filter_map(Weak::upgrade)
                .filter(|s| keep(s))
                .collect()
        })
    }

    fn notify(&self, topic: Topic) {
        for s in self.live_subs(|s| s.topics.contains(topic)) {
            s.wake(|g| g.dirty = g.dirty.with(topic));
        }
        let cbs: Vec<Callback> = self.0.callbacks.lock(|c| {
            c.list
                .iter()
                .filter(|(_, t, _)| t.contains(topic))
                .map(|(_, _, f)| f.clone())
                .collect()
        });
        for f in cbs {
            f(topic);
        }
    }

    /// Broadcasts a transient event to every event subscription.
    pub fn emit(&self, event: Event) {
        for s in self.live_subs(|s| s.events) {
            s.wake(|g| {
                if g.events.len() >= EVENT_CAPACITY {
                    g.events.pop_front();
                    g.lost_events += 1;
                }
                g.events.push_back(event.clone());
            });
        }
    }

    // --------------------------------------------------------- commands

    /// Registers the calling subsystem as the handler for a domain,
    /// replacing any earlier handler.
    pub fn handle(&self, domain: Domain) -> CommandReceiver {
        self.0.bus.register(domain)
    }

    /// True when a handler is registered for the domain.
    pub fn has_handler(&self, domain: Domain) -> bool {
        self.0.bus.has_handler(domain)
    }

    /// Sends a command and returns its pending result: call
    /// [`Pending::wait`] from a thread, or `.await` it from a task.
    pub fn send(&self, command: Command) -> Pending {
        self.0.bus.send(command, true)
    }

    /// Sends a command without waiting for the result.  Returns false when
    /// no handler is registered.
    pub fn post(&self, command: Command) -> bool {
        let domain = command.domain();
        if !self.0.bus.has_handler(domain) {
            return false;
        }
        drop(self.0.bus.send(command, false));
        true
    }

    // ----------------------------------------------------------- health

    /// Records that a subsystem's main loop is alive.  Cheap; call it
    /// every loop turn or at least every few seconds.
    pub fn heartbeat(&self, subsystem: Subsystem) {
        let now = clock::mono_ms();
        // +1 so that 0 means "never".
        self.0.beats.lock(|b| b[subsystem as usize] = now + 1);
    }

    /// When the subsystem last beat, as a monotonic stamp.
    pub fn last_heartbeat(&self, subsystem: Subsystem) -> Option<u64> {
        match self.0.beats.lock(|b| b[subsystem as usize]) {
            0 => None,
            v => Some(v - 1),
        }
    }

    /// Subsystems that have beaten at least once but not within
    /// `max_age_ms`.
    pub fn stale_subsystems(&self, max_age_ms: u64) -> Vec<Subsystem> {
        let now = clock::mono_ms();
        Subsystem::ALL
            .into_iter()
            .filter(|s| {
                self.last_heartbeat(*s)
                    .is_some_and(|t| now.saturating_sub(t) > max_age_ms)
            })
            .collect()
    }

    /// Sets a subsystem's declared status in [`Health`].
    pub fn set_health(&self, subsystem: Subsystem, status: HealthStatus) {
        self.update::<Health, _>(|h| {
            match h.subsystems.iter_mut().find(|e| e.subsystem == subsystem) {
                Some(e) => e.status = status,
                None => h.subsystems.push(SubsystemHealth { subsystem, status }),
            }
        });
    }

    // -------------------------------------------------------------- ids

    /// Allocates a call ID (unique within this boot).
    pub fn next_call_id(&self) -> CallId {
        CallId(self.0.next_call.fetch_add(1, Ordering::Relaxed))
    }

    /// Allocates a notice ID.
    pub fn next_notice_id(&self) -> u64 {
        self.0.next_notice.lock(|n| {
            let id = *n;
            *n += 1;
            id
        })
    }

    // -------------------------------------------------------------- log

    /// The log ring.
    pub fn log(&self) -> &LogRing {
        &self.0.log
    }

    /// Appends to the log ring and wakes [`Topic::Log`] subscribers.
    pub fn log_line(&self, level: Level, target: &str, message: String) {
        self.0
            .log
            .push(level, target, message, clock::mono_ms(), clock::unix_ms());
        self.notify(Topic::Log);
    }

    #[cfg(feature = "std")]
    fn log_record(&self, record: &log::Record<'_>) {
        self.0
            .log
            .record(record, clock::mono_ms(), clock::unix_ms());
        self.notify(Topic::Log);
    }

    /// Installs this store as the process-wide `log` backend.  `echo`
    /// also writes each line to standard error (the serial console).
    /// Fails if a logger is already installed.
    #[cfg(feature = "std")]
    pub fn install_logger(
        &self,
        max_level: log::LevelFilter,
        echo: bool,
    ) -> Result<(), log::SetLoggerError> {
        log::set_boxed_logger(Box::new(StoreLogger {
            store: self.clone(),
            echo,
        }))?;
        log::set_max_level(max_level);
        Ok(())
    }
}

#[cfg(feature = "std")]
struct StoreLogger {
    store: Store,
    echo: bool,
}

#[cfg(feature = "std")]
impl log::Log for StoreLogger {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.echo {
            std::eprintln!(
                "{:5} {}: {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
        self.store.log_record(record);
    }
    fn flush(&self) {}
}

/// Removes an [`Store::on_change`] callback when dropped.  Call
/// [`CallbackGuard::forget`] to keep the callback for the store's life.
pub struct CallbackGuard {
    store: Weak<Shared>,
    id: u64,
}

impl CallbackGuard {
    /// Leaves the callback registered permanently.
    pub fn forget(mut self) {
        self.store = Weak::new();
    }
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        if let Some(s) = self.store.upgrade() {
            s.callbacks
                .lock(|c| c.list.retain(|(id, _, _)| *id != self.id));
        }
    }
}

const EVENT_CAPACITY: usize = 256;

struct SubShared {
    topics: TopicSet,
    events: bool,
    inner: Mutex<SubInner>,
    cv: Condvar,
}

impl SubShared {
    /// Changes the pending wake with `f` and wakes the waiter.
    fn wake(&self, f: impl FnOnce(&mut SubInner)) {
        let waker = self.inner.lock(|g| {
            f(g);
            g.waker.take()
        });
        self.cv.notify_all();
        if let Some(w) = waker {
            w.wake();
        }
    }
}

struct SubInner {
    dirty: TopicSet,
    events: VecDeque<Event>,
    lost_events: u64,
    waker: Option<Waker>,
}

impl SubInner {
    fn take(&mut self) -> Option<Wake> {
        if self.dirty.is_empty() && self.events.is_empty() {
            return None;
        }
        Some(Wake {
            topics: core::mem::take(&mut self.dirty),
            events: self.events.drain(..).collect(),
            lost_events: core::mem::take(&mut self.lost_events),
        })
    }
}

/// What a [`Subscription`] delivers: the topics that changed since the
/// last wake (coalesced) and the events that arrived, in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wake {
    pub topics: TopicSet,
    pub events: Vec<Event>,
    /// Events discarded because the subscriber fell behind.
    pub lost_events: u64,
}

impl Wake {
    pub fn changed(&self, t: Topic) -> bool {
        self.topics.contains(t)
    }
}

/// A subscription to topic changes and (optionally) events.  Dropping it
/// unsubscribes.
pub struct Subscription {
    shared: Arc<SubShared>,
    store: Store,
}

impl Subscription {
    /// The store this subscription belongs to.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Marks every subscribed topic as changed, so the next wait returns
    /// at once.  Handy for "render the initial state through the same
    /// path as updates".
    pub fn mark_all(&self) {
        let topics = self.shared.topics;
        self.shared.wake(|g| g.dirty = g.dirty.union(topics));
    }

    /// Takes pending changes without waiting.
    pub fn try_take(&self) -> Option<Wake> {
        self.shared.inner.lock(SubInner::take)
    }

    /// Blocks until something changes.
    #[cfg(feature = "std")]
    pub fn wait(&self) -> Wake {
        self.wait_until(None).expect("no deadline")
    }

    /// Blocks until something changes or the timeout passes.
    #[cfg(feature = "std")]
    pub fn wait_timeout(&self, timeout: Duration) -> Option<Wake> {
        self.wait_until(Some(Instant::now() + timeout))
    }

    #[cfg(feature = "std")]
    fn wait_until(&self, deadline: Option<Instant>) -> Option<Wake> {
        self.shared
            .inner
            .wait(&self.shared.cv, deadline, SubInner::take)
    }

    /// Async: resolves when something changes.  Works on any runtime.
    /// Cancel-safe: nothing is lost if the future is dropped.
    pub fn changed(&self) -> Changed<'_> {
        Changed(self)
    }

    /// Poll form of [`Subscription::changed`], for implementing streams.
    pub fn poll_changed(&self, cx: &mut Context<'_>) -> Poll<Wake> {
        self.shared.inner.lock(|g| match g.take() {
            Some(w) => Poll::Ready(w),
            None => {
                g.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        })
    }
}

/// Future returned by [`Subscription::changed`].
pub struct Changed<'a>(&'a Subscription);

impl Future for Changed<'_> {
    type Output = Wake;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Wake> {
        self.0.poll_changed(cx)
    }
}
