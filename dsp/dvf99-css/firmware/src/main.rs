//! Firmware for the CSS core of the DVF99: on each frame interrupt, moves
//! samples between the DVF9A codecs, the loudspeaker, and rings in DRAM
//! that Linux shares (`dvf99_css_shm`), and in between runs the echo
//! cancellers.

#![no_std]
#![no_main]

use dvf99_css_audio::{Engine, Queues, Worker};
use dvf99_css_eac::Eac;
use dvf99_css_firmware::{Global, halt, hw, report_fault, run};

static QUEUES: Queues = Queues::new();
static ENGINE: Global<Engine<'static>> = Global::new(Engine::new(&QUEUES));
static WORKER: Global<Worker<Eac>> = Global::new(Worker::new([Eac::new(), Eac::new()]));

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    // SAFETY: the main loop alone touches the worker.
    let worker = unsafe { WORKER.get() };
    run(|_| {}, |shm| worker.poll(&QUEUES, shm, hw::timer2::cycles))
}

#[unsafe(no_mangle)]
extern "C" fn fiq() {
    // SAFETY: the FIQ handler.
    let shm = unsafe { dvf99_css_firmware::frame() };
    // SAFETY: the FIQ handler alone touches the engine.
    unsafe { ENGINE.get() }.frame(shm, &mut hw::Board);
}

#[unsafe(no_mangle)]
extern "C" fn fault(code: u32, address: u32) -> ! {
    report_fault(code, address);
    halt()
}
