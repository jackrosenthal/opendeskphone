//! A 1 ms tick from CP0 count/compare (IP7), which drives `embassy-time`
//! and the watchdog feed.

use core::cell::{Cell, RefCell};
use core::task::Waker;

use critical_section::Mutex;
use embassy_time_queue_utils::Queue;

use crate::{cp0, regs};

/// CP0 count ticks per millisecond; the count runs at half the CPU clock.
pub fn counts_per_ms() -> u32 {
    regs::cpu_mhz() * 500
}

/// Busy-waits, without interrupts or the timer.
pub fn delay_us(us: u32) {
    let counts = (us as u64 * counts_per_ms() as u64 / 1000) as u32;
    let start = cp0::count();
    while cp0::count().wrapping_sub(start) < counts {}
}

struct State {
    ticks: Cell<u64>,
    next_compare: Cell<u32>,
    period: Cell<u32>,
    next_alarm: Cell<u64>,
    queue: RefCell<Queue>,
}

static STATE: Mutex<State> = Mutex::new(State {
    ticks: Cell::new(0),
    next_compare: Cell::new(0),
    period: Cell::new(0),
    next_alarm: Cell::new(u64::MAX),
    queue: RefCell::new(Queue::new()),
});

pub(crate) unsafe fn start() {
    critical_section::with(|cs| {
        let s = STATE.borrow(cs);
        let period = counts_per_ms();
        s.period.set(period);
        let next = cp0::count().wrapping_add(period);
        s.next_compare.set(next);
        cp0::set_compare(next);
    });
}

/// Milliseconds since [`crate::init`].
pub fn now_ms() -> u64 {
    critical_section::with(|cs| STATE.borrow(cs).ticks.get())
}

#[cfg(feature = "rt")]
pub(crate) fn isr() {
    critical_section::with(|cs| {
        let s = STATE.borrow(cs);
        let period = s.period.get();
        let mut next = s.next_compare.get();
        let mut ticks = s.ticks.get();
        // Catch up on ticks missed while interrupts were off; writing
        // Compare acknowledges the interrupt.
        loop {
            next = next.wrapping_add(period);
            ticks += 1;
            cp0::set_compare(next);
            if (cp0::count().wrapping_sub(next) as i32) < 0 {
                break;
            }
        }
        s.next_compare.set(next);
        s.ticks.set(ticks);
        if ticks % 10 == 0 {
            crate::watchdog::tick(ticks as u32);
        }
        if ticks >= s.next_alarm.get() {
            s.next_alarm
                .set(s.queue.borrow_mut().next_expiration(ticks));
        }
    });
}

struct Driver;

impl embassy_time_driver::Driver for Driver {
    fn now(&self) -> u64 {
        now_ms()
    }

    fn schedule_wake(&self, at: u64, waker: &Waker) {
        critical_section::with(|cs| {
            let s = STATE.borrow(cs);
            s.queue.borrow_mut().schedule_wake(at, waker);
            if at < s.next_alarm.get() {
                s.next_alarm.set(at);
            }
        });
    }
}

embassy_time_driver::time_driver_impl!(static DRIVER: Driver = Driver);
