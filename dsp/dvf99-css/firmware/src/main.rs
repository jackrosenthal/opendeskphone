//! Firmware for the CSS core of the DVF99: on each frame interrupt, moves
//! samples between the DVF9A codecs, the loudspeaker, and rings in DRAM
//! that Linux shares (`dvf99_css_shm`).

#![no_std]
#![no_main]

use dvf99_css_audio::Engine;
use dvf99_css_firmware::{Global, halt, hw, report_fault, run};

static ENGINE: Global<Engine> = Global::new(Engine::new());

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    run(|_| {})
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
