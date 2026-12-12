use core::sync::atomic::{AtomicUsize, Ordering};

use crate::{regs, switch, timer, watchdog};

static HOOK: AtomicUsize = AtomicUsize::new(0);

/// Sets a function that [`reset`] runs first, e.g., to hold a peripheral
/// in reset.
pub fn set_hook(hook: fn()) {
    HOOK.store(hook as usize, Ordering::Relaxed);
}

/// Disables the switch ports, runs the hook, then [`wait_for_reset`].
pub fn reset() -> ! {
    unsafe { crate::cp0::set_status(crate::cp0::status() & !crate::cp0::STATUS_IE) };
    switch::quiesce();
    let hook = HOOK.load(Ordering::Relaxed);
    if hook != 0 {
        let hook: fn() = unsafe { core::mem::transmute(hook) };
        hook();
    }
    wait_for_reset()
}

/// Stops the watchdog feed and waits for the supervisor; writes SOFT_RESET
/// if the board is still running after 3 s.
pub fn wait_for_reset() -> ! {
    watchdog::stop();
    for _ in 0..30 {
        timer::delay_us(100_000);
    }
    regs::write(regs::SOFT_RESET, 1);
    loop {
        core::hint::spin_loop();
    }
}
