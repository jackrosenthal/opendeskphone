use core::cell::Cell;

use critical_section::Mutex;
use embassy_time::Instant;

/// Unix time and the `Instant` it was read at, both in microseconds.
static WALL: Mutex<Cell<Option<(u64, u64)>>> = Mutex::new(Cell::new(None));

/// Sets the wall clock; SNTP calls this, and a board with a real-time clock
/// may too.
pub fn set_unix_time(unix_micros: u64) {
    let now = Instant::now().as_micros();
    critical_section::with(|cs| WALL.borrow(cs).set(Some((unix_micros, now))));
}

/// Seconds since the Unix epoch, once the wall clock is set.
pub fn unix_time() -> Option<u64> {
    unix_micros().map(|us| us / 1_000_000)
}

/// Microseconds since the Unix epoch, once the wall clock is set.
pub fn unix_micros() -> Option<u64> {
    let (unix, at) = critical_section::with(|cs| WALL.borrow(cs).get())?;
    Some(unix + Instant::now().as_micros().saturating_sub(at))
}
