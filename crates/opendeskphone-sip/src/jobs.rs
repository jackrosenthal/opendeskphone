//! The core's helper futures, and the events they post back to it.
//!
//! The jobs run inside [`Mail::run_jobs`], in the user agent's own task,
//! and are polled with that task's waker: embassy-time's timer queue, as
//! the executor integrates it, accepts only an executor's wakers.  Every
//! wake polls every job, which suits the few dozen the user agent runs.

use crate::core::{Ev, Timer};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::future::Future;
use core::pin::Pin;
use core::task::Poll;
use core::time::Duration;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;

/// A future the user agent runs for a transport.
pub type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Between the core and its jobs: events going in, jobs going out.
pub(crate) struct Mail {
    evs: Mutex<CriticalSectionRawMutex, RefCell<VecDeque<Ev>>>,
    jobs: Mutex<CriticalSectionRawMutex, RefCell<Vec<Job>>>,
    wake_core: Signal<CriticalSectionRawMutex, ()>,
    wake_jobs: Signal<CriticalSectionRawMutex, ()>,
}

impl Mail {
    pub fn new() -> Self {
        Mail {
            evs: Mutex::new(RefCell::new(VecDeque::new())),
            jobs: Mutex::new(RefCell::new(Vec::new())),
            wake_core: Signal::new(),
            wake_jobs: Signal::new(),
        }
    }

    pub fn post(&self, ev: Ev) {
        self.evs.lock(|q| q.borrow_mut().push_back(ev));
        self.wake_core.signal(());
    }

    pub fn pop(&self) -> Option<Ev> {
        self.evs.lock(|q| q.borrow_mut().pop_front())
    }

    /// Waits until something is posted.
    pub async fn posted(&self) {
        self.wake_core.wait().await
    }

    pub fn spawn(&self, job: impl Future<Output = ()> + Send + 'static) {
        self.jobs.lock(|j| j.borrow_mut().push(Box::pin(job)));
        self.wake_jobs.signal(());
    }

    /// Posts `t` after `d`.
    pub fn after(self: &alloc::sync::Arc<Self>, d: Duration, t: Timer) {
        let me = self.clone();
        self.spawn(async move {
            rsipstack::platform::sleep(d).await;
            me.post(Ev::Timer(t));
        });
    }

    /// Runs the jobs.
    pub async fn run_jobs(&self) -> ! {
        let mut live: Vec<Job> = Vec::new();
        core::future::poll_fn(|cx| {
            loop {
                let new = self.jobs.lock(|j| core::mem::take(&mut *j.borrow_mut()));
                live.extend(new);
                live.retain_mut(|f| f.as_mut().poll(cx).is_pending());
                // Jobs spawned while polling signal again.
                if core::pin::pin!(self.wake_jobs.wait()).poll(cx).is_pending() {
                    return Poll::Pending;
                }
            }
        })
        .await
    }
}

/// An unbounded queue with one consumer.
pub(crate) struct Queue<T> {
    items: Mutex<CriticalSectionRawMutex, RefCell<VecDeque<T>>>,
    ready: Signal<CriticalSectionRawMutex, ()>,
}

impl<T> Queue<T> {
    pub fn new() -> Self {
        Queue {
            items: Mutex::new(RefCell::new(VecDeque::new())),
            ready: Signal::new(),
        }
    }

    pub fn push(&self, item: T) {
        self.items.lock(|q| q.borrow_mut().push_back(item));
        self.ready.signal(());
    }

    pub async fn pop(&self) -> T {
        loop {
            if let Some(item) = self.items.lock(|q| q.borrow_mut().pop_front()) {
                return item;
            }
            self.ready.wait().await;
        }
    }
}
