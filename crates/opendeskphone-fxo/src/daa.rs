//! Detectors for a DAA read through pins: ring validation, battery and
//! open-switching interval, line polarity, and a parallel telephone off
//! hook.
//!
//! A driver feeds [`Daa::input`] each pin change with its time stamp, and
//! calls [`Daa::poll`] at [`Daa::deadline`] and before each input, until
//! [`Daa::poll`] returns `None`.

use embassy_time::{Duration, Instant};

use crate::{DEFAULT_MAX_OSI, FxoEvent, Line, MIN_MAX_OSI, Polarity};

/// Edge-to-edge intervals of the ring signal that count as peaks.
const PEAK_MIN: Duration = Duration::from_millis(20);
const PEAK_MAX: Duration = Duration::from_millis(70);
/// From the first edge, the window whose peak count qualifies a ring.
const RING_WINDOW: Duration = Duration::from_millis(140);
const RING_PEAKS: core::ops::RangeInclusive<u32> = 2..=5;
/// Added to the average period to time the end of a ring.
const RING_HOLD: Duration = Duration::from_millis(30);
const BATTERY_CONFIRM: Duration = Duration::from_millis(10);
const DEBOUNCE: Duration = Duration::from_millis(70);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pin {
    Ring,
    Battery,
    Polarity,
    /// Another telephone off hook on the line (APOH).
    Parallel,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Low,
    High,
}

/// The level of each input while its signal is present.
#[derive(Clone, Copy, Debug)]
pub struct ActiveLevels {
    pub ring: Level,
    pub battery: Level,
    /// The level of the polarity input on a reversed line.
    pub reversed: Level,
    pub parallel: Level,
}

/// The detectors of one FXO port.
pub struct Daa {
    line: Line,
    active: ActiveLevels,
    ring: Ring,
    battery: Battery,
    polarity: Debounce,
    parallel: Debounce,
}

impl Daa {
    pub fn new(line: Line, active: ActiveLevels) -> Self {
        Daa {
            line,
            active,
            ring: Ring::Idle,
            battery: Battery {
                max_osi: DEFAULT_MAX_OSI,
                level: None,
                reported: None,
                pending: BatteryPending::None,
            },
            polarity: Debounce::default(),
            parallel: Debounce::default(),
        }
    }

    pub fn set_max_osi(&mut self, max: Duration) {
        self.battery.max_osi = max.max(MIN_MAX_OSI);
    }

    /// Every ring input at the active level is one edge of the ring
    /// signal, so a driver that sees only interrupts on that edge feeds
    /// each one.  The other pins take levels; a repeated level is ignored.
    pub fn input(&mut self, pin: Pin, level: Level, at: Instant) {
        match pin {
            Pin::Ring if level == self.active.ring => self.ring.edge(at),
            Pin::Ring => {}
            Pin::Battery => self.battery.input(level == self.active.battery, at),
            Pin::Polarity => self.polarity.input(level == self.active.reversed, at),
            Pin::Parallel => self.parallel.input(level == self.active.parallel, at),
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        [
            self.ring.deadline(),
            self.battery.deadline(),
            self.polarity.deadline(),
            self.parallel.deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// The event of the earliest deadline at or before `now`.
    pub fn poll(&mut self, now: Instant) -> Option<FxoEvent> {
        loop {
            let due = |d: Option<Instant>| d.filter(|&d| d <= now);
            let (_, pin) = [
                due(self.ring.deadline()).map(|d| (d, Pin::Ring)),
                due(self.battery.deadline()).map(|d| (d, Pin::Battery)),
                due(self.polarity.deadline()).map(|d| (d, Pin::Polarity)),
                due(self.parallel.deadline()).map(|d| (d, Pin::Parallel)),
            ]
            .into_iter()
            .flatten()
            .min_by_key(|&(d, _)| d)?;
            if let Some(event) = self.expire(pin) {
                return Some(event);
            }
        }
    }

    fn expire(&mut self, pin: Pin) -> Option<FxoEvent> {
        let line = self.line;
        match pin {
            Pin::Ring => self.ring.expire().map(|start| {
                if start {
                    FxoEvent::RingStart(line)
                } else {
                    FxoEvent::RingStop(line)
                }
            }),
            Pin::Battery => self.battery.expire().map(|e| match e {
                BatteryEvent::Present => FxoEvent::BatteryPresent(line),
                BatteryEvent::Lost => FxoEvent::BatteryLost(line),
                BatteryEvent::OpenSwitching => FxoEvent::OpenSwitching(line),
            }),
            Pin::Polarity => Some(FxoEvent::Polarity(
                line,
                if self.polarity.expire() {
                    Polarity::Reversed
                } else {
                    Polarity::Normal
                },
            )),
            Pin::Parallel => Some(if self.parallel.expire() {
                FxoEvent::ParallelOffHook(line)
            } else {
                FxoEvent::ParallelOnHook(line)
            }),
        }
    }
}

enum Ring {
    Idle,
    Qualifying { first: Instant, peaks: Peaks },
    Ringing { peaks: Peaks },
}

struct Peaks {
    last: Instant,
    count: u32,
    total: Duration,
}

impl Peaks {
    fn edge(&mut self, at: Instant) {
        let interval = at - self.last;
        if (PEAK_MIN..=PEAK_MAX).contains(&interval) {
            self.count += 1;
            self.total += interval;
        }
        self.last = at;
    }

    fn end(&self) -> Instant {
        self.last + self.total / self.count + RING_HOLD
    }
}

impl Ring {
    fn edge(&mut self, at: Instant) {
        match self {
            Ring::Idle => {
                *self = Ring::Qualifying {
                    first: at,
                    peaks: Peaks {
                        last: at,
                        count: 0,
                        total: Duration::from_ticks(0),
                    },
                }
            }
            Ring::Qualifying { peaks, .. } | Ring::Ringing { peaks } => peaks.edge(at),
        }
    }

    fn deadline(&self) -> Option<Instant> {
        match self {
            Ring::Idle => None,
            Ring::Qualifying { first, .. } => Some(*first + RING_WINDOW),
            Ring::Ringing { peaks } => Some(peaks.end()),
        }
    }

    /// `Some(true)` when ringing starts, `Some(false)` when ringing stops.
    fn expire(&mut self) -> Option<bool> {
        match core::mem::replace(self, Ring::Idle) {
            Ring::Qualifying { peaks, .. } if RING_PEAKS.contains(&peaks.count) => {
                *self = Ring::Ringing { peaks };
                Some(true)
            }
            Ring::Ringing { .. } => Some(false),
            _ => None,
        }
    }
}

struct Battery {
    max_osi: Duration,
    /// Whether the input shows battery.
    level: Option<bool>,
    reported: Option<bool>,
    pending: BatteryPending,
}

#[derive(Clone, Copy)]
enum BatteryPending {
    None,
    /// The input differs from the reported state since `at`.
    Confirm {
        at: Instant,
    },
    /// A reported battery went away at `since`.
    Interrupted {
        since: Instant,
    },
    /// The battery came back at `at` within the open-switching limit.
    Returning {
        since: Instant,
        at: Instant,
    },
}

enum BatteryEvent {
    Present,
    Lost,
    OpenSwitching,
}

impl Battery {
    fn input(&mut self, present: bool, at: Instant) {
        if self.level == Some(present) {
            return;
        }
        self.level = Some(present);
        self.pending = match self.pending {
            BatteryPending::Interrupted { since } => BatteryPending::Returning { since, at },
            // The open-switching limit still runs from the start of the
            // interruption.
            BatteryPending::Returning { since, .. } => BatteryPending::Interrupted { since },
            _ if self.reported == Some(present) => BatteryPending::None,
            _ => BatteryPending::Confirm { at },
        };
    }

    fn deadline(&self) -> Option<Instant> {
        match self.pending {
            BatteryPending::None => None,
            BatteryPending::Confirm { at } | BatteryPending::Returning { at, .. } => {
                Some(at + BATTERY_CONFIRM)
            }
            BatteryPending::Interrupted { since } => Some(since + self.max_osi),
        }
    }

    fn expire(&mut self) -> Option<BatteryEvent> {
        let (pending, event) = match self.pending {
            BatteryPending::None => return None,
            BatteryPending::Confirm { at } if self.reported == Some(true) => {
                (BatteryPending::Interrupted { since: at }, None)
            }
            BatteryPending::Confirm { .. } => {
                self.reported = self.level;
                let event = if self.level == Some(true) {
                    BatteryEvent::Present
                } else {
                    BatteryEvent::Lost
                };
                (BatteryPending::None, Some(event))
            }
            BatteryPending::Interrupted { .. } => {
                self.reported = Some(false);
                (BatteryPending::None, Some(BatteryEvent::Lost))
            }
            BatteryPending::Returning { .. } => {
                (BatteryPending::None, Some(BatteryEvent::OpenSwitching))
            }
        };
        self.pending = pending;
        event
    }
}

/// A two-state input reported once the input has held a new level for
/// [`DEBOUNCE`].
#[derive(Default)]
struct Debounce {
    level: Option<bool>,
    reported: Option<bool>,
    changed: Option<Instant>,
}

impl Debounce {
    fn input(&mut self, active: bool, at: Instant) {
        if self.level == Some(active) {
            return;
        }
        self.level = Some(active);
        self.changed = (self.reported != self.level).then_some(at);
    }

    fn deadline(&self) -> Option<Instant> {
        self.changed.map(|at| at + DEBOUNCE)
    }

    fn expire(&mut self) -> bool {
        self.changed = None;
        self.reported = self.level;
        self.level == Some(true)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;

    const LINE: Line = Line(1);
    const ACTIVE: ActiveLevels = ActiveLevels {
        ring: Level::Low,
        battery: Level::Low,
        reversed: Level::High,
        parallel: Level::High,
    };

    fn at(ms: u64) -> Instant {
        Instant::from_millis(ms)
    }

    /// Feeds inputs as a driver does, polling each deadline up to `end`,
    /// and returns each event with its time in milliseconds.
    fn run(daa: &mut Daa, inputs: &[(u64, Pin, Level)], end: u64) -> Vec<(u64, FxoEvent)> {
        let mut events = Vec::new();
        let mut drain = |daa: &mut Daa, until: u64| {
            while let Some(d) = daa.deadline().filter(|&d| d <= at(until)) {
                while let Some(e) = daa.poll(d) {
                    events.push((d.as_millis(), e));
                }
            }
        };
        for &(t, pin, level) in inputs {
            drain(daa, t);
            daa.input(pin, level, at(t));
        }
        drain(daa, end);
        events
    }

    fn ring_edges(from: u64, period: u64, until: u64) -> impl Iterator<Item = (u64, Pin, Level)> {
        (from..until)
            .step_by(period as usize)
            .map(|t| (t, Pin::Ring, Level::Low))
    }

    #[test]
    fn ring_qualifies_on_two_to_five_peaks() {
        for (period, rings) in [
            (19, false),
            (23, false),
            (24, true),
            (50, true),
            (69, true),
            (70, false),
            (80, false),
        ] {
            let mut daa = Daa::new(LINE, ACTIVE);
            let inputs: Vec<_> = ring_edges(0, period, 1000).collect();
            let events = run(&mut daa, &inputs, 2000);
            assert_eq!(
                events.first() == Some(&(140, FxoEvent::RingStart(LINE))),
                rings,
                "period {period} ms: {events:?}"
            );
        }
    }

    #[test]
    fn ring_cadence() {
        let mut daa = Daa::new(LINE, ACTIVE);
        let inputs: Vec<_> = ring_edges(0, 50, 2000)
            .chain(ring_edges(6000, 50, 8000))
            .collect();
        assert_eq!(
            run(&mut daa, &inputs, 10000),
            [
                (140, FxoEvent::RingStart(LINE)),
                (1950 + 50 + 30, FxoEvent::RingStop(LINE)),
                (6140, FxoEvent::RingStart(LINE)),
                (7950 + 50 + 30, FxoEvent::RingStop(LINE)),
            ]
        );
    }

    #[test]
    fn ring_ignores_inactive_level() {
        let mut daa = Daa::new(LINE, ACTIVE);
        let inputs: Vec<_> = (0..1000)
            .step_by(25)
            .map(|t| {
                let level = if t % 50 == 0 { Level::Low } else { Level::High };
                (t, Pin::Ring, level)
            })
            .collect();
        assert_eq!(
            run(&mut daa, &inputs, 2000),
            [
                (140, FxoEvent::RingStart(LINE)),
                (950 + 50 + 30, FxoEvent::RingStop(LINE)),
            ]
        );
    }

    #[test]
    fn poll_passes_a_deadline_without_event() {
        let mut daa = Daa::new(LINE, ACTIVE);
        // One ring edge: the window closes at 140 ms without a ring.
        daa.input(Pin::Ring, Level::Low, at(0));
        daa.input(Pin::Battery, Level::Low, at(135));
        assert_eq!(daa.poll(at(145)), Some(FxoEvent::BatteryPresent(LINE)));
    }

    fn battery(changes: &[(u64, Level)]) -> Vec<(u64, Pin, Level)> {
        changes.iter().map(|&(t, l)| (t, Pin::Battery, l)).collect()
    }

    #[test]
    fn battery_at_start() {
        for (level, event) in [
            (Level::Low, FxoEvent::BatteryPresent(LINE)),
            (Level::High, FxoEvent::BatteryLost(LINE)),
        ] {
            let mut daa = Daa::new(LINE, ACTIVE);
            assert_eq!(run(&mut daa, &battery(&[(0, level)]), 1000), [(10, event)]);
        }
    }

    #[test]
    fn battery_interruptions() {
        use Level::{High as Off, Low as On};
        for (changes, expected) in [
            // Shorter than the confirmation.
            (&[(100, Off), (105, On)][..], &[][..]),
            (
                &[(100, Off), (250, On)],
                &[(260, FxoEvent::OpenSwitching(LINE))],
            ),
            // A bounce on the way back stays within the first interruption.
            (
                &[(100, Off), (250, On), (255, Off), (320, On)],
                &[
                    (300, FxoEvent::BatteryLost(LINE)),
                    (330, FxoEvent::BatteryPresent(LINE)),
                ],
            ),
            (
                &[(100, Off), (400, On)],
                &[
                    (300, FxoEvent::BatteryLost(LINE)),
                    (410, FxoEvent::BatteryPresent(LINE)),
                ],
            ),
        ] {
            let mut daa = Daa::new(LINE, ACTIVE);
            let mut inputs = battery(&[(0, On)]);
            inputs.extend(battery(changes));
            let mut events = run(&mut daa, &inputs, 1000);
            assert_eq!(events.remove(0), (10, FxoEvent::BatteryPresent(LINE)));
            assert_eq!(events, expected, "{changes:?}");
        }
    }

    #[test]
    fn open_switching_limit() {
        use Level::{High as Off, Low as On};
        for (max, event) in [
            (5, FxoEvent::BatteryLost(LINE)),
            (300, FxoEvent::OpenSwitching(LINE)),
        ] {
            let mut daa = Daa::new(LINE, ACTIVE);
            daa.set_max_osi(Duration::from_millis(max));
            let inputs = battery(&[(0, On), (100, Off), (115, On)][..]);
            let events = run(&mut daa, &inputs, 1000);
            assert_eq!(events[1].1, event, "{max} ms: {events:?}");
        }
    }

    #[test]
    fn polarity_debounce() {
        let mut daa = Daa::new(LINE, ACTIVE);
        let inputs: Vec<_> = [
            (0, Level::Low),
            (500, Level::High),
            (569, Level::Low),
            (1000, Level::High),
        ]
        .into_iter()
        .map(|(t, l)| (t, Pin::Polarity, l))
        .collect();
        assert_eq!(
            run(&mut daa, &inputs, 2000),
            [
                (70, FxoEvent::Polarity(LINE, Polarity::Normal)),
                (1070, FxoEvent::Polarity(LINE, Polarity::Reversed)),
            ]
        );
    }

    #[test]
    fn parallel_active_level() {
        for (parallel, event) in [
            (Level::High, FxoEvent::ParallelOffHook(LINE)),
            (Level::Low, FxoEvent::ParallelOnHook(LINE)),
        ] {
            let mut daa = Daa::new(LINE, ActiveLevels { parallel, ..ACTIVE });
            assert_eq!(
                run(&mut daa, &[(0, Pin::Parallel, Level::High)], 1000),
                [(70, event)]
            );
        }
    }
}
