use crate::Hal;

const CTRL_C: u8 = 0x03;
/// More than a UART FIFO holds.
const POLL_BYTES: u32 = 256;

/// Watches the console for `count` Ctrl-C bytes in a row, which ask for
/// recovery.  Once seen, the request stays.
pub struct CtrlC {
    count: u32,
    run: u32,
}

impl CtrlC {
    pub const fn new(count: u32) -> CtrlC {
        CtrlC { count, run: 0 }
    }

    pub fn seen(&self) -> bool {
        self.run >= self.count
    }

    /// Feeds the watchdog and reads what the console holds, up to
    /// [`POLL_BYTES`], so that a console that never runs dry still lets the
    /// call return; returns [`CtrlC::seen`].
    pub fn poll<H: Hal>(&mut self) -> bool {
        H::poll_watchdog();
        for _ in 0..POLL_BYTES {
            if self.seen() {
                break;
            }
            let Some(c) = H::try_getc() else { break };
            self.run = if c == CTRL_C { self.run + 1 } else { 0 };
        }
        self.seen()
    }

    /// Polls until `ms` after `start`, a [`Hal::ticks`] value, or until the
    /// Ctrl-C bytes arrive; returns [`CtrlC::seen`].
    pub fn window<H: Hal>(&mut self, start: u32, ms: u32) -> bool {
        while !self.poll::<H>() && H::since(start) < ms * H::ticks_per_ms() {}
        self.seen()
    }
}

/// Waits `ms` for `count` Ctrl-C bytes in a row on the console.
pub fn window<H: Hal>(ms: u32, count: u32) -> bool {
    CtrlC::new(count).window::<H>(H::ticks(), ms)
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;

    std::thread_local! {
        static INPUT: RefCell<(u32, VecDeque<u8>)> = RefCell::default();
    }

    /// One byte of input per reading, on a clock that ticks once per
    /// reading.
    struct Fake;

    impl Hal for Fake {
        fn ticks() -> u32 {
            INPUT.with_borrow_mut(|(t, _)| {
                *t += 1;
                *t
            })
        }
        fn ticks_per_ms() -> u32 {
            1
        }
        fn feed_watchdog() {}
        fn putc(_: u8) {}
        fn try_getc() -> Option<u8> {
            INPUT.with_borrow_mut(|(_, input)| input.pop_front())
        }
    }

    fn window_on(input: &[u8], count: u32) -> bool {
        INPUT.set((0, input.iter().copied().collect()));
        window::<Fake>(1000, count)
    }

    #[test]
    fn needs_a_run_of_ctrl_c() {
        assert!(window_on(&[b'x', CTRL_C, CTRL_C], 2));
        assert!(!window_on(&[CTRL_C, b'x', CTRL_C], 2));
        assert!(window_on(&[b'x', CTRL_C], 1));
        assert!(!window_on(&[], 1));
    }

    #[test]
    fn ends_on_time_under_endless_input() {
        assert!(!window_on(&[b'x'; 1_000_000], 2));
        assert!(INPUT.with_borrow(|(_, input)| !input.is_empty()));
    }
}
