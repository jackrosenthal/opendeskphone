//! Coherency control unit 0, which buffers the NAND controller's DMA writes
//! on their way to SDRAM.  A barrier makes the CCU write a dummy word behind
//! them, so the data is in SDRAM once the barrier ends.

use core::cell::UnsafeCell;

use crate::cmu::{self, Reset};
use crate::regs::{self, CCU0};

const CONT: usize = CCU0;
const STAT: usize = CCU0 + 0x04;
const SWTRIG: usize = CCU0 + 0x0C;
const DUMADR: usize = CCU0 + 0x10;
const DUMDAT: usize = CCU0 + 0x14;

const FIFO_DEPTH: u32 = 16;
/// Bits 17:16 as the stock drivers set them; their meaning is unknown.
const CONT_MODE: u32 = 3 << 16;
const STAT_BUSY: u32 = 1 << 16;
const SWTRIG_KEY: u32 = 0x90EE;
const BUSY_POLLS: u32 = 100_000;

#[repr(C, align(64))]
struct Dummy(UnsafeCell<[u32; 16]>);

// SAFETY: only the CCU writes the dummy word, and the CPU never reads the word.
unsafe impl Sync for Dummy {}

#[unsafe(link_section = ".bss.dma")]
static DUMMY: Dummy = Dummy(UnsafeCell::new([0; 16]));

/// Sets the CCU up; its reset must be released.
pub fn init() {
    regs::write(CONT, (FIFO_DEPTH - 1) << 18 | CONT_MODE);
    regs::write(DUMADR, DUMMY.0.get() as usize as u32);
    regs::write(DUMDAT, 0xBADC_0FFE);
}

fn wait_idle() {
    for _ in 0..BUSY_POLLS {
        if regs::read(STAT) & STAT_BUSY == 0 {
            return;
        }
    }
}

pub fn barrier() {
    wait_idle();
    regs::write(SWTRIG, SWTRIG_KEY);
    wait_idle();
}

/// Holds both CCUs in reset.
pub fn shutdown() {
    cmu::assert_reset(Reset::CCU);
}
