//! A second thread, below the executor, for long computations such as a TLS
//! handshake's.  The worker runs only while no task is ready, and the
//! executor takes the CPU back at the first interrupt that readies one, so
//! the tasks keep their timing.  To code on the worker, the executor's
//! tasks are like interrupt handlers: shared state needs critical sections.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;

use crate::exception::TrapFrame;
use crate::executor;

type Job = Box<dyn FnOnce() + Send>;

const STACK_BYTES: usize = 128 * 1024;
const CANARY: u64 = 0x5354_4143_4B5F_454E;

static JOBS: Channel<CriticalSectionRawMutex, Job, 4> = Channel::new();
/// The worker holds a job from [`JOBS`].
static BUSY: AtomicBool = AtomicBool::new(false);
/// The worker is the running thread.
static ON_WORKER: AtomicBool = AtomicBool::new(false);
/// The frame of the thread that is not running; null until the first job.
static PARKED: AtomicPtr<TrapFrame> = AtomicPtr::new(null_mut());

/// The worker's stack, from the heap: the boot loader limits `.bss`.
static STACK: AtomicPtr<u64> = AtomicPtr::new(null_mut());

/// Runs `f` on the worker and returns its result.  Jobs run one at a time,
/// in order; a dropped future leaves its job to run.
pub async fn run<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    start();
    let done = Arc::new(Signal::<CriticalSectionRawMutex, R>::new());
    let tx = done.clone();
    JOBS.send(Box::new(move || tx.signal(f()))).await;
    done.wait().await
}

/// Parks a first frame on the worker's stack that enters [`thread`].
/// Tasks call this, never interrupt handlers, so the check needs no lock.
fn start() {
    if !STACK.load(Ordering::Relaxed).is_null() {
        return;
    }
    let stack = vec![0u64; STACK_BYTES / 8].leak().as_mut_ptr();
    STACK.store(stack, Ordering::Relaxed);
    // SAFETY: the frame lies in the stack, which only the worker uses from
    // here on.
    unsafe {
        stack.write(CANARY);
        // The frame sits where trap.S leaves sp 16 bytes below the top, the
        // o32 argument area of the entry function.
        let top = stack.add(STACK_BYTES / 8).cast::<u8>();
        let frame = top.sub(160).cast::<TrapFrame>();
        frame.write_bytes(0, 1);
        (*frame).epc = thread as *const () as u32;
        PARKED.store(frame, Ordering::Relaxed);
    }
}

extern "C" fn thread() -> ! {
    loop {
        let job = critical_section::with(|_| {
            let job = JOBS.try_receive().ok();
            BUSY.store(job.is_some(), Ordering::Relaxed);
            job
        });
        if let Some(job) = job {
            job();
            // SAFETY: a read of the stack's lowest word, which only an
            // overflow writes.
            if unsafe { STACK.load(Ordering::Relaxed).read() } != CANARY {
                panic!("worker: stack overflow");
            }
            BUSY.store(false, Ordering::Relaxed);
        }
        syscall();
    }
}

fn has_work() -> bool {
    BUSY.load(Ordering::Relaxed) || !JOBS.is_empty()
}

/// Gives the CPU to the worker when it has work, until a task is ready;
/// false when it has none.  Call from the executor's idle loop.
pub(crate) fn resume() -> bool {
    if !has_work() {
        return false;
    }
    syscall();
    true
}

/// Whether the worker was running when the current interrupt came.
pub(crate) fn running() -> bool {
    ON_WORKER.load(Ordering::Relaxed)
}

fn syscall() {
    // SAFETY: the trap handler resumes here with every register restored.
    unsafe { core::arch::asm!("syscall") };
}

/// The frame for the trap handler to resume: `frame`, or the other
/// thread's.  The worker yields at a `syscall` and whenever a task is
/// ready; the executor yields at a `syscall` when the worker has work and
/// no task is ready.
pub(crate) fn switch(frame: *mut TrapFrame, syscall: bool) -> *mut TrapFrame {
    let on_worker = ON_WORKER.load(Ordering::Relaxed);
    let go = if on_worker {
        syscall || executor::pending()
    } else {
        syscall && has_work() && !executor::pending()
    };
    if !go {
        return frame;
    }
    ON_WORKER.store(!on_worker, Ordering::Relaxed);
    PARKED.swap(frame, Ordering::Relaxed)
}
