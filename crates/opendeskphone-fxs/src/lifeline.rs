//! When the lifeline relay hands the FXS port to the PSTN line.
//!
//! A caller feeds [`Policy::set_registered`] and [`Policy::set_mode`],
//! calls [`Policy::poll`] after each and at [`Policy::deadline`], and
//! drives the relay with what [`Policy::poll`] returns.

use embassy_time::{Duration, Instant};

/// How long no account must have been registered before
/// [`Mode::Auto`] connects the relay.
pub const AUTO_DELAY: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Connected while no account is registered, so the telephone reaches
    /// the PSTN when the PBX does not.
    Auto,
    Connected,
    Disconnected,
}

pub struct Policy {
    mode: Mode,
    /// Since when no account has been registered; `None` while one is.
    unregistered_since: Option<Instant>,
    connected: bool,
}

impl Policy {
    /// A policy with no account registered since `now`, and the relay
    /// disconnected, as a board leaves the relay at early init.
    pub fn new(mode: Mode, now: Instant) -> Self {
        Policy {
            mode,
            unregistered_since: Some(now),
            connected: false,
        }
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    /// Whether any account is registered.  A repeated `false` keeps the
    /// time of the first.
    pub fn set_registered(&mut self, any: bool, now: Instant) {
        if any {
            self.unregistered_since = None;
        } else if self.unregistered_since.is_none() {
            self.unregistered_since = Some(now);
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        match (self.mode, self.unregistered_since) {
            (Mode::Auto, Some(since)) if !self.connected => Some(since + AUTO_DELAY),
            _ => None,
        }
    }

    /// The relay state to set (`true` connects), when the state changes.
    pub fn poll(&mut self, now: Instant) -> Option<bool> {
        let connected = match self.mode {
            Mode::Connected => true,
            Mode::Disconnected => false,
            Mode::Auto => self
                .unregistered_since
                .is_some_and(|since| now >= since + AUTO_DELAY),
        };
        (connected != self.connected).then(|| {
            self.connected = connected;
            connected
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Instant {
        Instant::from_millis(ms)
    }

    #[test]
    fn auto_connects_after_delay_without_registration() {
        let mut p = Policy::new(Mode::Auto, at(0));
        assert_eq!(p.deadline(), Some(at(3000)));
        assert_eq!(p.poll(at(2999)), None);
        assert_eq!(p.poll(at(3000)), Some(true));
        assert_eq!(p.deadline(), None);
        assert_eq!(p.poll(at(4000)), None);
    }

    #[test]
    fn auto_registration_disconnects_at_once() {
        let mut p = Policy::new(Mode::Auto, at(0));
        assert_eq!(p.poll(at(3000)), Some(true));
        p.set_registered(true, at(5000));
        assert_eq!(p.deadline(), None);
        assert_eq!(p.poll(at(5000)), Some(false));
    }

    #[test]
    fn auto_registration_before_delay_keeps_disconnected() {
        let mut p = Policy::new(Mode::Auto, at(0));
        p.set_registered(true, at(1000));
        assert_eq!(p.deadline(), None);
        assert_eq!(p.poll(at(10_000)), None);
    }

    #[test]
    fn auto_delay_restarts_at_each_unregistration() {
        let mut p = Policy::new(Mode::Auto, at(0));
        p.set_registered(true, at(1000));
        p.set_registered(false, at(2000));
        p.set_registered(false, at(4000));
        assert_eq!(p.deadline(), Some(at(5000)));
        assert_eq!(p.poll(at(4999)), None);
        assert_eq!(p.poll(at(5000)), Some(true));
    }

    #[test]
    fn fixed_modes_ignore_registration() {
        let mut p = Policy::new(Mode::Connected, at(0));
        assert_eq!(p.deadline(), None);
        assert_eq!(p.poll(at(0)), Some(true));
        p.set_registered(true, at(1000));
        assert_eq!(p.poll(at(1000)), None);

        p.set_mode(Mode::Disconnected);
        assert_eq!(p.poll(at(2000)), Some(false));
        p.set_registered(false, at(3000));
        assert_eq!(p.deadline(), None);
        assert_eq!(p.poll(at(10_000)), None);
    }

    #[test]
    fn auto_after_fixed_mode_counts_from_unregistration() {
        let mut p = Policy::new(Mode::Disconnected, at(0));
        assert_eq!(p.poll(at(5000)), None);
        p.set_mode(Mode::Auto);
        assert_eq!(p.poll(at(5000)), Some(true));
    }
}
