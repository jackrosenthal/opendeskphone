use crate::Hal;

const BLINK_MS: u32 = 250;

/// What the keys down at power-up ask for, as `pressed` reports, once the
/// same keys stay down for `ms`; `None` when no such keys are down or the
/// keys change earlier.  `led` switches an LED, which blinks meanwhile and
/// stays untouched when no such keys are down.
pub fn held<H: Hal, T: PartialEq>(
    ms: u32,
    pressed: impl Fn() -> Option<T>,
    mut led: impl FnMut(bool),
) -> Option<T> {
    let first = pressed()?;
    H::puts("recovery keys held\n");
    let mut lit = false;
    let start = H::ticks();
    while H::since(start) < ms * H::ticks_per_ms() {
        H::poll_watchdog();
        let on = (H::since(start) / (BLINK_MS * H::ticks_per_ms())).is_multiple_of(2);
        if on != lit {
            led(on);
            lit = on;
        }
        if pressed().as_ref() != Some(&first) {
            led(false);
            H::puts("recovery keys released\n");
            return None;
        }
    }
    led(false);
    Some(first)
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use super::*;

    std::thread_local! {
        static NOW: Cell<u32> = const { Cell::new(0) };
    }

    /// A clock that ticks once per reading.
    struct Fake;

    impl Hal for Fake {
        fn ticks() -> u32 {
            NOW.set(NOW.get() + 1);
            NOW.get()
        }
        fn ticks_per_ms() -> u32 {
            1
        }
        fn feed_watchdog() {}
        fn putc(_: u8) {}
        fn try_getc() -> Option<u8> {
            None
        }
    }

    /// The result, and what the LED was told, for keys that change to
    /// `then` at 1500 ms.
    fn hold(at_first: Option<u8>, then: Option<u8>) -> (Option<u8>, std::vec::Vec<bool>) {
        NOW.set(0);
        let mut led = std::vec::Vec::new();
        let pressed = || if NOW.get() < 1500 { at_first } else { then };
        let got = held::<Fake, _>(3000, pressed, |on| led.push(on));
        (got, led)
    }

    #[test]
    fn needs_the_same_keys_throughout() {
        let (got, led) = hold(Some(1), Some(1));
        assert_eq!(got, Some(1));
        assert!(led.len() > 4 && led.ends_with(&[false]));
        for then in [None, Some(2)] {
            let (got, led) = hold(Some(1), then);
            assert_eq!(got, None);
            assert!(led.ends_with(&[false]));
        }
        assert_eq!(hold(None, Some(1)), (None, std::vec![]));
    }
}
