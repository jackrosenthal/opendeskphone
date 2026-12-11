//! Local time for caller ID.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use opendeskphone_tz::Zone;

/// Month, day, hour, and minute at `unix` in `zone`, an Olson name or a
/// POSIX TZ rule; `None` when it names no zone known here.
pub fn local(unix: u64, zone: &str) -> Option<(u8, u8, u8, u8)> {
    let zone = Zone::parse(zone)?;
    let unix = i64::try_from(unix).ok()?;
    let local = unix + i64::from(zone.offset_at(unix));
    let t = TimeZone::UTC.to_datetime(Timestamp::from_second(local).ok()?);
    Some((
        t.month() as u8,
        t.day() as u8,
        t.hour() as u8,
        t.minute() as u8,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones() {
        // 2026-07-04 18:30 UTC.
        let t = 1_783_189_800;
        assert_eq!(local(t, "America/Denver"), Some((7, 4, 12, 30)));
        assert_eq!(local(t, "CET-1CEST,M3.5.0,M10.5.0/3"), Some((7, 4, 20, 30)));
        assert_eq!(local(t, "Mars/Olympus"), None);
    }
}
