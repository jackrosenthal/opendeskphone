//! The entry, where U-Boot jumps with the MMU, the data cache, and
//! interrupts off, and the exit to the zImage with U-Boot's registers.

use core::arch::global_asm;
use core::ptr::{read_volatile, write_volatile};

use crate::Registers;
use crate::nand::enable_ecc;
use crate::trial::{Env, run};

// The memory from the buffers to the stub is free until the kernel starts.
// `_exit` works from any depth of the stack, for the panic handler.
global_asm!(
    r#"
    .section .text.start, "ax"
    .global _start, _exit
    .arm
_start:
    ldr     sp, =0x02008000
    push    {{r0, r1, r2, r3}}
    bl      {main}
_exit:
    ldr     sp, =0x02007ff0
    pop     {{r0, r1, r2, r3}}
    ldr     r3, =_end
    bx      r3
    .ltorg
"#,
    main = sym main,
);

const ENV: *mut Env = 0x0200_0000 as *mut Env;
const CHECK: *mut Env = 0x0200_2000 as *mut Env;

const WDT: usize = 0xff08_0000;
/// `GRF_OS_REG4`, which resets keep: `STATUS_RUNNING`, and then
/// `STATUS_DONE` and the [`Report`](crate::trial::Report).  The early stage
/// logs the value.
const STATUS: usize = 0xff00_0510;
const STATUS_RUNNING: u32 = 0x5354_00ff;
const STATUS_PANIC: u32 = 0x5354_00fe;
const STATUS_DONE: u32 = 0x5354_0000;

struct Soc;

impl Registers for Soc {
    fn read(&mut self, addr: usize) -> u32 {
        // SAFETY: the callers pass addresses of registers.
        unsafe { read_volatile(addr as *const u32) }
    }

    fn write(&mut self, addr: usize, value: u32) {
        // SAFETY: as for `read`.
        unsafe { write_volatile(addr as *mut u32, value) }
    }
}

extern "C" fn main() {
    // 43 s at 50 MHz, the most there is, with a reset at the first timeout.
    Soc.write(WDT + 0x4, 0xf);
    Soc.write(WDT + 0xc, 0x76);
    Soc.write(WDT, 0x9);

    Soc.write(STATUS, STATUS_RUNNING);
    // SAFETY: RAM that only this one call uses, and any bytes are an `Env`.
    let (env, check) = unsafe { (&mut *ENV, &mut *CHECK) };
    let report = run(&mut Soc, env, check);
    Soc.write(STATUS, STATUS_DONE | report.to_bits());
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe extern "C" {
        fn _exit() -> !;
    }
    // Once, should this panic too.
    if Soc.read(STATUS) != STATUS_PANIC {
        Soc.write(STATUS, STATUS_PANIC);
        let _ = enable_ecc(&mut Soc);
    }
    // SAFETY: `_exit` needs only what `_start` pushed.
    unsafe { _exit() }
}
