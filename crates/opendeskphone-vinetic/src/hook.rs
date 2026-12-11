//! Hook state from the chip's hook edges: a debounce for off-hook, and the
//! on-hook breaks that tell dial pulses, a hook flash, and a hang-up apart.

use embassy_time::{Duration, Instant};

const DEBOUNCE: Duration = Duration::from_millis(20);
// Each break is classed by its length alone, and any make shorter than
// the interdigit gap continues the digit, so the decoder takes dials far
// off the nominal 10 pps at 58-68 % break (ITU-T U.2: 10 pps +-10 %; CEPT
// T/CS 49-02: break limits 58-68 %), as switches did: 7 pps at 80 % break
// is a 114 ms break, and 20 pps at 50 % is 25 ms breaks and makes.  CEPT
// T/CS 49-02 takes no break under 25 ms as a pulse; 20 ms leaves room for
// faster dials, above the chip's own hook filter.  Bell System
// step-by-step offices leave at least 600 ms between digits.  The
// timed-break recall of ETSI ES 201 729 (90-120 ms) reads as the digit 1.
const PULSE_MIN: Duration = Duration::from_millis(20);
const PULSE_MAX: Duration = Duration::from_millis(120);
/// A break this long is a hang-up; between a pulse and this, a hook flash.
const FLASH_MAX: Duration = Duration::from_millis(800);
/// A make this long ends a digit or a flash: longer than the makes of a 6
/// pps dial at 50 % break (83 ms), and well under the 600 ms between
/// digits.  A handset that lands on the hookswitch bounces it off-hook for
/// less, so a flash needs the make too, or a hang-up would read as one.
const INTERDIGIT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HookEvent {
    OffHook,
    OnHook,
    Flash,
    /// A dialed digit, 0 to 9.
    Digit(u8),
}

#[derive(Debug)]
pub struct Hook {
    /// The state last reported.
    off: bool,
    raw: bool,
    since: Instant,
    /// The length of an on-hook break that ended while off-hook was
    /// reported, until the make after the break ends the signal.
    break_len: Option<Duration>,
    /// Dial pulses of the digit in progress.
    pulses: u8,
}

impl Hook {
    pub fn new(off: bool, now: Instant) -> Hook {
        Hook {
            off,
            raw: off,
            since: now,
            break_len: None,
            pulses: 0,
        }
    }

    pub fn off_hook(&self) -> bool {
        self.off
    }

    /// Takes the hook state the chip shows at `now`.
    pub fn raw(&mut self, off: bool, now: Instant) {
        if off == self.raw {
            return;
        }
        self.break_len = None;
        if off && self.off {
            let len = now - self.since;
            if (PULSE_MIN..=PULSE_MAX).contains(&len) {
                self.pulses = self.pulses.saturating_add(1);
            } else {
                // Any other break ends the digit in progress.
                self.pulses = 0;
                self.break_len = Some(len);
            }
        }
        self.raw = off;
        self.since = now;
    }

    pub fn poll(&mut self, now: Instant) -> Option<HookEvent> {
        let held = now - self.since;
        match (self.raw, self.off) {
            (true, false) if held >= DEBOUNCE => {
                self.off = true;
                self.pulses = 0;
                Some(HookEvent::OffHook)
            }
            (false, true) if held >= FLASH_MAX => {
                self.off = false;
                self.pulses = 0;
                Some(HookEvent::OnHook)
            }
            (true, true) if self.pulses > 0 && held >= INTERDIGIT => {
                let n = core::mem::take(&mut self.pulses);
                (n <= 10).then_some(HookEvent::Digit(n % 10))
            }
            (true, true) if held >= INTERDIGIT => {
                let len = self.break_len.take()?;
                (len > PULSE_MAX && len < FLASH_MAX).then_some(HookEvent::Flash)
            }
            _ => None,
        }
    }

    /// When [`Hook::poll`] may next report an event.
    pub fn deadline(&self) -> Option<Instant> {
        match (self.raw, self.off) {
            (true, false) => Some(self.since + DEBOUNCE),
            (false, true) => Some(self.since + FLASH_MAX),
            (true, true) if self.pulses > 0 || self.break_len.is_some() => {
                Some(self.since + INTERDIGIT)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::*;

    fn at(ms: u64) -> Instant {
        Instant::from_millis(1_000 + ms)
    }

    #[test]
    fn off_hook_after_debounce() {
        let mut hook = Hook::new(false, at(0));
        hook.raw(true, at(0));
        assert_eq!(hook.poll(at(10)), None);
        assert_eq!(hook.deadline(), Some(at(20)));
        assert_eq!(hook.poll(at(20)), Some(HookEvent::OffHook));
        assert_eq!(hook.poll(at(30)), None);
    }

    #[test]
    fn bounce_is_ignored() {
        let mut hook = Hook::new(false, at(0));
        hook.raw(true, at(0));
        hook.raw(false, at(5));
        assert_eq!(hook.poll(at(40)), None);
        assert_eq!(hook.deadline(), None);
    }

    /// Plays hook signals to an off-hook line from `t`: `segments` alternate
    /// on-hook and off-hook lengths, starting on-hook, and then the line
    /// stays in the other state.  Polls every millisecond to `until` and
    /// returns the events with their times.
    fn play(hook: &mut Hook, t: u64, segments: &[u64], until: u64) -> Vec<(u64, HookEvent)> {
        let mut edges = Vec::new();
        let mut edge = t;
        for (i, len) in segments.iter().enumerate() {
            edges.push((edge, i % 2 == 1));
            edge += len;
        }
        edges.push((edge, segments.len() % 2 == 1));
        let mut events = Vec::new();
        for ms in t..=until {
            for &(_, off) in edges.iter().filter(|(e, _)| *e == ms) {
                hook.raw(off, at(ms));
            }
            if let Some(event) = hook.poll(at(ms)) {
                events.push((ms, event));
            }
        }
        events
    }

    #[test]
    fn flash_and_hang_up() {
        let mut hook = Hook::new(true, at(0));
        hook.raw(false, at(100));
        hook.raw(true, at(600));
        assert_eq!(hook.deadline(), Some(at(850)));
        assert_eq!(hook.poll(at(849)), None);
        assert_eq!(hook.poll(at(850)), Some(HookEvent::Flash));
        assert_eq!(hook.poll(at(900)), None);

        hook.raw(false, at(1000));
        assert_eq!(hook.poll(at(1700)), None);
        assert_eq!(hook.poll(at(1800)), Some(HookEvent::OnHook));
    }

    #[test]
    fn hang_up_with_bounce() {
        // On-hook and off-hook lengths of a landing handset; the last break
        // is the hang-up.
        let landings: [&[u64]; 6] = [
            &[300, 30],
            &[500, 200],
            &[150, 249],
            &[700, 5, 40, 60, 400, 100],
            &[60, 40, 60, 40, 300, 120, 10, 30],
            &[10, 80, 200, 20, 130, 150],
        ];
        for segments in landings {
            let mut hook = Hook::new(true, at(0));
            let events = play(&mut hook, 1000, segments, 5000);
            let last = 1000 + segments.iter().sum::<u64>();
            assert_eq!(events, [(last + 800, HookEvent::OnHook)], "{segments:?}");
        }
    }

    #[test]
    fn flash_then_dial() {
        let mut hook = Hook::new(true, at(0));
        // A 500 ms flash, the dial wound and let go, then 2, 0, and 2.
        let mut segments = std::vec![500, 400];
        for pulses in [2, 10, 2] {
            for _ in 0..pulses {
                segments.extend([60, 40]);
            }
            *segments.last_mut().unwrap() = 600;
        }
        segments.pop();
        let events = play(&mut hook, 1000, &segments, 6000);
        let kinds: Vec<_> = events.iter().map(|&(_, e)| e).collect();
        assert_eq!(
            kinds,
            [
                HookEvent::Flash,
                HookEvent::Digit(2),
                HookEvent::Digit(0),
                HookEvent::Digit(2),
            ]
        );
        assert_eq!(events[0].0, 1750);
        assert!(hook.off_hook());
    }

    #[test]
    fn bounce_in_call_is_nothing() {
        let mut hook = Hook::new(true, at(0));
        hook.raw(false, at(100));
        hook.raw(true, at(110));
        assert_eq!(hook.poll(at(1000)), None);
        assert!(hook.off_hook());
    }

    /// Dials `pulses` pulses from `t` with the given break and make, and
    /// returns the time of the last make.
    fn dial(hook: &mut Hook, t: u64, pulses: u8, brk: u64, make: u64) -> u64 {
        let mut t = t;
        for _ in 0..pulses {
            hook.raw(false, at(t));
            hook.raw(true, at(t + brk));
            assert_eq!(hook.poll(at(t + brk + make - 1)), None);
            t += brk + make;
        }
        t - make
    }

    #[test]
    fn pulse_digits() {
        let mut hook = Hook::new(true, at(0));
        // 10 pps at 60 % break.
        let end = dial(&mut hook, 1000, 3, 60, 40);
        assert_eq!(hook.deadline(), Some(at(end + 250)));
        assert_eq!(hook.poll(at(end + 249)), None);
        assert_eq!(hook.poll(at(end + 250)), Some(HookEvent::Digit(3)));
        let end = dial(&mut hook, 5000, 10, 60, 40);
        assert_eq!(hook.poll(at(end + 250)), Some(HookEvent::Digit(0)));
    }

    #[test]
    fn pulse_extremes() {
        let mut hook = Hook::new(true, at(0));
        // (pps, % break): slow worn dials, fast dials, and skewed ratios.
        for (i, (pps, brk_pct)) in [(6, 50), (7, 80), (8, 50), (12, 70), (20, 50), (20, 80)]
            .into_iter()
            .enumerate()
        {
            let period = 1000 / pps;
            let brk = period * brk_pct / 100;
            let end = dial(&mut hook, 5000 * (i as u64 + 1), 9, brk, period - brk);
            assert_eq!(
                hook.poll(at(end + 250)),
                Some(HookEvent::Digit(9)),
                "{pps} pps at {brk_pct} % break"
            );
        }
    }

    #[test]
    fn breaks_by_length() {
        let mut hook = Hook::new(true, at(0));
        // A lone 115 ms break is the digit 1, a 125 ms break a flash.
        hook.raw(false, at(1000));
        hook.raw(true, at(1115));
        assert_eq!(hook.poll(at(1365)), Some(HookEvent::Digit(1)));
        hook.raw(false, at(2000));
        hook.raw(true, at(2125));
        assert_eq!(hook.poll(at(2375)), Some(HookEvent::Flash));
    }

    #[test]
    fn hang_up_after_pulses_is_no_digit() {
        let mut hook = Hook::new(true, at(0));
        let end = dial(&mut hook, 1000, 2, 60, 40);
        hook.raw(false, at(end + 50));
        assert_eq!(hook.poll(at(end + 850)), Some(HookEvent::OnHook));
        assert_eq!(hook.poll(at(end + 2000)), None);
    }
}
