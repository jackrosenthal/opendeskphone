//! Locks, and a small queue usable from both blocking threads and async
//! tasks, with no runtime dependency.  With `std` the locks are the
//! standard library's and blocking waits use condition variables; without
//! it the locks are critical sections and only the async forms exist.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
#[cfg(not(feature = "std"))]
use core::cell::RefCell;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll, Waker};
#[cfg(feature = "std")]
use std::time::{Duration, Instant};

pub(crate) struct Mutex<T> {
    #[cfg(feature = "std")]
    inner: std::sync::Mutex<T>,
    #[cfg(not(feature = "std"))]
    inner: critical_section::Mutex<RefCell<T>>,
}

impl<T> Mutex<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self {
            #[cfg(feature = "std")]
            inner: std::sync::Mutex::new(value),
            #[cfg(not(feature = "std"))]
            inner: critical_section::Mutex::new(RefCell::new(value)),
        }
    }

    pub(crate) fn lock<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        #[cfg(feature = "std")]
        return f(&mut self.inner.lock().unwrap());
        #[cfg(not(feature = "std"))]
        critical_section::with(|cs| f(&mut self.inner.borrow_ref_mut(cs)))
    }

    /// Calls `f` under the lock until it returns `Some`, waiting on `cv`
    /// between calls.  `None` once `deadline` passes.
    #[cfg(feature = "std")]
    pub(crate) fn wait<R>(
        &self,
        cv: &Condvar,
        deadline: Option<Instant>,
        mut f: impl FnMut(&mut T) -> Option<R>,
    ) -> Option<R> {
        let mut g = self.inner.lock().unwrap();
        loop {
            if let Some(r) = f(&mut g) {
                return Some(r);
            }
            g = match deadline {
                None => cv.0.wait(g).unwrap(),
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return None;
                    }
                    cv.0.wait_timeout(g, d - now).unwrap().0
                }
            };
        }
    }
}

pub(crate) struct RwLock<T> {
    #[cfg(feature = "std")]
    inner: std::sync::RwLock<T>,
    #[cfg(not(feature = "std"))]
    inner: critical_section::Mutex<RefCell<T>>,
}

impl<T> RwLock<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self {
            #[cfg(feature = "std")]
            inner: std::sync::RwLock::new(value),
            #[cfg(not(feature = "std"))]
            inner: critical_section::Mutex::new(RefCell::new(value)),
        }
    }

    pub(crate) fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        #[cfg(feature = "std")]
        return f(&self.inner.read().unwrap());
        #[cfg(not(feature = "std"))]
        critical_section::with(|cs| f(&self.inner.borrow_ref(cs)))
    }

    pub(crate) fn write<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        #[cfg(feature = "std")]
        return f(&mut self.inner.write().unwrap());
        #[cfg(not(feature = "std"))]
        critical_section::with(|cs| f(&mut self.inner.borrow_ref_mut(cs)))
    }
}

/// Wakes blocking waiters.  Without `std` nothing blocks, so it does nothing.
#[derive(Default)]
pub(crate) struct Condvar(#[cfg(feature = "std")] std::sync::Condvar);

impl Condvar {
    pub(crate) fn notify_all(&self) {
        #[cfg(feature = "std")]
        self.0.notify_all();
    }
}

/// A queue with one consumer, for threads and async tasks alike.
pub struct Queue<T> {
    inner: Mutex<Inner<T>>,
    cv: Condvar,
}

struct Inner<T> {
    items: VecDeque<T>,
    waker: Option<Waker>,
    closed: bool,
    cap: usize,
}

impl<T> Queue<T> {
    /// `cap` bounds the queue; when full the oldest item is discarded.
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                items: VecDeque::new(),
                waker: None,
                closed: false,
                cap: cap.max(1),
            }),
            cv: Condvar::default(),
        })
    }

    /// Pushes an item.  Returns it back if the queue is closed.
    pub fn push(&self, item: T) -> Result<(), T> {
        let waker = self.inner.lock(|g| {
            if g.closed {
                return Err(item);
            }
            if g.items.len() >= g.cap {
                g.items.pop_front();
            }
            g.items.push_back(item);
            Ok(g.waker.take())
        })?;
        self.cv.notify_all();
        if let Some(w) = waker {
            w.wake();
        }
        Ok(())
    }

    /// Ends the queue: the consumer gets what is left, then `None`.
    pub fn close(&self) {
        let waker = self.inner.lock(|g| {
            g.closed = true;
            g.waker.take()
        });
        self.cv.notify_all();
        if let Some(w) = waker {
            w.wake();
        }
    }

    pub fn is_closed(&self) -> bool {
        self.inner.lock(|g| g.closed)
    }

    pub fn try_pop(&self) -> Option<T> {
        self.inner.lock(|g| g.items.pop_front())
    }

    /// Blocks until an item arrives, the queue closes (`None`), or the
    /// timeout passes (`None`).
    #[cfg(feature = "std")]
    pub(crate) fn pop(&self, timeout: Option<Duration>) -> Option<T> {
        let deadline = timeout.map(|t| Instant::now() + t);
        self.inner
            .wait(&self.cv, deadline, |g| match g.items.pop_front() {
                Some(it) => Some(Some(it)),
                None if g.closed => Some(None),
                None => None,
            })
            .flatten()
    }

    /// The next item; `None` once closed and drained.
    pub async fn next(&self) -> Option<T> {
        Pop(self).await
    }

    /// Async form: `Ready(None)` once closed and drained.
    pub(crate) fn poll_pop(&self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        self.inner.lock(|g| {
            if let Some(it) = g.items.pop_front() {
                return Poll::Ready(Some(it));
            }
            if g.closed {
                return Poll::Ready(None);
            }
            g.waker = Some(cx.waker().clone());
            Poll::Pending
        })
    }
}

/// Future returned by async receives on a [`Queue`].
pub(crate) struct Pop<'a, T>(pub(crate) &'a Queue<T>);

impl<T> Future for Pop<'_, T> {
    type Output = Option<T>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.0.poll_pop(cx)
    }
}
