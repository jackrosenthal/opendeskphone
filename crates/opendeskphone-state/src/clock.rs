//! Time helpers.  The phones have no RTC, so state records both a monotonic
//! stamp (always valid) and, where useful, wall time (valid once restored
//! or set by SNTP).

use core::cell::Cell;
use critical_section::Mutex;

type WallClock = fn() -> u64;

static WALL: Mutex<Cell<Option<WallClock>>> = Mutex::new(Cell::new(None));

/// Milliseconds since embassy-time's clock started (monotonic).
pub fn mono_ms() -> u64 {
    embassy_time::Instant::now().as_millis()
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
