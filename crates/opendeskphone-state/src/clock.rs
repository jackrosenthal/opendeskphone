//! Time helpers.  The phones have no RTC, so state records both a monotonic
//! stamp (always valid) and, where useful, wall time (valid once restored
//! or set by SNTP).

use core::cell::Cell;
use critical_section::Mutex;

type WallClock = fn() -> u64;

static WALL: Mutex<Cell<Option<WallClock>>> = Mutex::new(Cell::new(None));

/// Milliseconds since embassy-time's clock started (monotonic).
pub fn mono_ms() -> u64 {
    #[cfg(feature = "test-clock")]
    if let Some(ms) = test::FROZEN.get() {
        return ms;
    }
    embassy_time::Instant::now().as_millis()
}

/// A [`mono_ms`] that a test moves by hand, for times it checks exactly.
/// The clock is per thread, so tests that run side by side do not move
/// each other's.
#[cfg(feature = "test-clock")]
pub mod test {
    use std::cell::Cell;

    std::thread_local! {
        pub(super) static FROZEN: Cell<Option<u64>> = const { Cell::new(None) };
    }

    /// Stops [`mono_ms`](super::mono_ms) on this thread at its current
    /// reading; a stopped clock stays where it is.
    pub fn freeze() {
        if FROZEN.get().is_none() {
            FROZEN.set(Some(super::mono_ms()));
        }
    }

    /// Moves this thread's stopped clock on by `ms`.
    pub fn advance(ms: u64) {
        let now = FROZEN.get().expect("the clock is stopped");
        FROZEN.set(Some(now + ms));
    }
}

/// Makes `f` the source of [`unix_ms`].  Without one, [`unix_ms`] reads
/// the operating system's clock with `std`, and is 0 without it.
pub fn set_wall_clock(f: WallClock) {
    critical_section::with(|cs| WALL.borrow(cs).set(Some(f)));
}

/// Wall-clock milliseconds since the Unix epoch (0 if the clock is before it).
pub fn unix_ms() -> u64 {
    if let Some(f) = critical_section::with(|cs| WALL.borrow(cs).get()) {
        return f();
    }
    #[cfg(feature = "std")]
    return std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    #[cfg(not(feature = "std"))]
    0
}

/// Wall-clock seconds since the Unix epoch.
pub fn unix_secs() -> u64 {
    unix_ms() / 1000
}
