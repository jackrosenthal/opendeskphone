use core::cell::Cell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::{Spawner, raw};

use crate::{cp0, timer, watchdog, worker};

static PENDING: AtomicBool = AtomicBool::new(false);

/// CP0 count ticks spent in `wait`, interrupt handlers included.
struct Idle(Cell<u64>);

// SAFETY: only the executor's thread touches the cell, outside interrupt
// handlers: the executor loop and the tasks that it polls.
unsafe impl Sync for Idle {}

static IDLE: Idle = Idle(Cell::new(0));

#[unsafe(export_name = "__pender")]
fn pender(_context: *mut ()) {
    PENDING.store(true, Ordering::Release);
}

/// A task is ready.
pub(crate) fn pending() -> bool {
    PENDING.load(Ordering::Acquire)
}

/// Runs the async executor forever.  `init` spawns the first tasks.  Each
/// pass of the loop marks the watchdog alive; with no task ready the
/// [`worker`] runs, or else the CPU sleeps until the next interrupt (at
/// most 1 ms).
pub fn run_executor(init: impl FnOnce(Spawner)) -> ! {
    static mut EXECUTOR: MaybeUninit<raw::Executor> = MaybeUninit::uninit();
    // Runs once: this function never returns.
    let p = (&raw mut EXECUTOR).cast::<raw::Executor>();
    let executor: &'static raw::Executor = unsafe {
        p.write(raw::Executor::new(core::ptr::null_mut()));
        &*p
    };
    init(executor.spawner());
    loop {
        PENDING.store(false, Ordering::Release);
        unsafe { executor.poll() };
        watchdog::alive();
        if !pending() && !worker::resume() {
            let start = cp0::count();
            cp0::wait();
            let slept = cp0::count().wrapping_sub(start);
            IDLE.0.set(IDLE.0.get() + u64::from(slept));
        }
    }
}

/// Milliseconds the CPU has run since [`crate::init`], not counting the
/// executor's sleep.  Call from a task.
pub fn busy_ms() -> u64 {
    timer::now_ms().saturating_sub(IDLE.0.get() / u64::from(timer::counts_per_ms()))
}
