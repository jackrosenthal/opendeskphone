//! A watchdog whose WDI is fed by toggling a GPIO_CONF0 output.
//!
//! The timer interrupt feeds every 10 ms while the executor's idle loop
//! keeps passing ([`alive`]) or the executor has handed the CPU to the
//! [`crate::worker`].  When the loop has not passed for 8 s the
//! feed stops and the external supervisor resets the board.  A
//! [`Blocking`] guard suspends that rule for one bounded operation.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use core::cell::Cell;
use critical_section::Mutex;

#[cfg(feature = "rt")]
use crate::worker;
use crate::{regs, timer};

const STALL_MS: u32 = 8000;

static PIN: AtomicU8 = AtomicU8::new(0xFF);
static FEEDING: AtomicBool = AtomicBool::new(false);
static TIMER_FEEDS: AtomicBool = AtomicBool::new(false);
static LIVENESS: AtomicU32 = AtomicU32::new(0);
static BLOCKING: AtomicU32 = AtomicU32::new(0);

struct Seen {
    liveness: Cell<u32>,
    at_ms: Cell<u32>,
    blocking_until: Cell<u32>,
}

static SEEN: Mutex<Seen> = Mutex::new(Seen {
    liveness: Cell::new(0),
    at_ms: Cell::new(0),
    blocking_until: Cell::new(0),
});

/// Drives `gpio` (0-7) as WDI and feeds once.  From here on the caller
/// feeds with [`feed`] until [`crate::init`] starts the timer.
pub fn arm(gpio: u8) {
    PIN.store(gpio, Ordering::Relaxed);
    set_wdi_output(true);
    FEEDING.store(true, Ordering::Relaxed);
    feed();
}

/// One WDI pulse.
pub fn feed() {
    let pin = PIN.load(Ordering::Relaxed);
    if pin > 7 || !FEEDING.load(Ordering::Relaxed) {
        return;
    }
    critical_section::with(|_| {
        let v = regs::read(regs::GPIO_CONF0);
        regs::write(regs::GPIO_CONF0, v ^ 1 << (24 + pin));
        regs::write(regs::GPIO_CONF0, v);
    });
}

/// Feeds when the timer does not yet; blocking code that may run before
/// [`crate::init`] calls this in its loops.
pub fn feed_early() {
    if !TIMER_FEEDS.load(Ordering::Relaxed) {
        feed();
    }
}

/// Stops feeding for good, and drives WDI if [`release`] floated it; the
/// supervisor resets the board about 1.8 s later.
pub fn stop() {
    FEEDING.store(false, Ordering::Relaxed);
    set_wdi_output(true);
}

/// Feeds once more, then stops feeding and floats WDI, so that the
/// supervisor idles until the next [`arm`] or [`stop`].
pub fn release() {
    feed();
    FEEDING.store(false, Ordering::Relaxed);
    set_wdi_output(false);
}

fn set_wdi_output(on: bool) {
    let pin = PIN.load(Ordering::Relaxed);
    if pin > 7 {
        return;
    }
    let oe = 1 << (16 + pin);
    critical_section::with(|_| {
        regs::modify(regs::GPIO_CONF0, |v| if on { v | oe } else { v & !oe })
    });
}

/// Marks one pass of the idle loop.
pub fn alive() {
    LIVENESS.fetch_add(1, Ordering::Relaxed);
}

#[cfg(feature = "rt")]
pub(crate) fn tick(now_ms: u32) {
    TIMER_FEEDS.store(true, Ordering::Relaxed);
    if worker::running() {
        alive();
    }
    let fresh = critical_section::with(|cs| {
        let seen = SEEN.borrow(cs);
        let l = LIVENESS.load(Ordering::Relaxed);
        if l != seen.liveness.get() {
            seen.liveness.set(l);
            seen.at_ms.set(now_ms);
        }
        let blocking = BLOCKING.load(Ordering::Relaxed) != 0
            && (now_ms.wrapping_sub(seen.blocking_until.get()) as i32) < 0;
        blocking || now_ms.wrapping_sub(seen.at_ms.get()) < STALL_MS
    });
    if fresh {
        feed();
    }
}

/// Suspends the liveness rule until dropped or until `limit_ms` passes,
/// whichever is first.
pub struct Blocking(());

impl Blocking {
    pub fn new(limit_ms: u32) -> Self {
        critical_section::with(|cs| {
            let until = (timer::now_ms() as u32).wrapping_add(limit_ms);
            let seen = SEEN.borrow(cs);
            if BLOCKING.load(Ordering::Relaxed) == 0
                || (until.wrapping_sub(seen.blocking_until.get()) as i32) > 0
            {
                seen.blocking_until.set(until);
            }
            BLOCKING.fetch_add(1, Ordering::Relaxed);
        });
        Blocking(())
    }
}

impl Drop for Blocking {
    fn drop(&mut self) {
        alive();
        BLOCKING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Runs `f` under a [`Blocking`] guard.
pub fn blocking<R>(limit_ms: u32, f: impl FnOnce() -> R) -> R {
    let _guard = Blocking::new(limit_ms);
    f()
}
