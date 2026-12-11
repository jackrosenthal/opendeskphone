//! Exception vectors and dispatch: IP7 is the CP0 timer, IP2 the INTC,
//! and `syscall` switches to the other thread ([`crate::worker`]);
//! any other exception prints a register dump and resets.

use core::fmt::Write;

use crate::{cache, cp0, intc, reset, timer, uart, worker};

core::arch::global_asm!(include_str!("trap.S"), options(raw));

/// The registers at the exception, as `trap.S` saves them.
#[repr(C)]
#[derive(Debug)]
pub struct TrapFrame {
    pub at: u32,
    pub v: [u32; 2],
    pub a: [u32; 4],
    pub t: [u32; 10],
    pub ra: u32,
    pub hi: u32,
    pub lo: u32,
    pub epc: u32,
    pub status: u32,
    pub cause: u32,
    pub badvaddr: u32,
    pub sp: u32,
    pub s: [u32; 8],
    pub gp: u32,
    pub fp: u32,
}

unsafe extern "C" {
    static __adm5120_vector: u8;
    static __adm5120_vector_end: u8;
}

/// Copies the vector stub to the TLB refill, general exception, and
/// interrupt vectors, then clears Status.BEV and enables the timer (IP7)
/// and INTC (IP2) lines.  Status.IE stays as it was.
///
/// # Safety
///
/// Call once, before enabling interrupts.
pub unsafe fn install() {
    let start = &raw const __adm5120_vector as usize;
    let len = &raw const __adm5120_vector_end as usize - start;
    for vector in [0x8000_0000usize, 0x8000_0180, 0x8000_0200] {
        cache::invalidate_dcache(vector, len);
        unsafe {
            core::ptr::copy_nonoverlapping(
                start as *const u8,
                (vector | 0x2000_0000) as *mut u8,
                len,
            );
        }
        cache::invalidate_icache(vector, len);
    }
    cp0::set_cause(0);
    let status = cp0::status() & !(cp0::STATUS_BEV | cp0::STATUS_ERL | cp0::STATUS_EXL | 0xFF00);
    unsafe { cp0::set_status(status | cp0::status_im(2) | cp0::status_im(7)) };
}

const SYSCALL: u32 = 8;
/// Cause.BD: the exception came in a branch delay slot, and EPC points at
/// the branch.
const CAUSE_BD: u32 = 1 << 31;

/// Returns the frame to resume.
#[unsafe(no_mangle)]
extern "C" fn __adm5120_trap(frame: &mut TrapFrame) -> *mut TrapFrame {
    let code = (frame.cause >> 2) & 0x1F;
    match code {
        0 => {
            let pending = frame.cause & frame.status & 0xFF00;
            if pending & cp0::status_im(7) != 0 {
                timer::isr();
            }
            if pending & cp0::status_im(2) != 0 {
                intc::isr();
            }
        }
        SYSCALL if frame.cause & CAUSE_BD == 0 => frame.epc += 4,
        _ => fatal(frame, code),
    }
    worker::switch(frame, code == SYSCALL)
}

const NAMES: [&str; 14] = [
    "interrupt",
    "TLB modified",
    "TLB load",
    "TLB store",
    "address error load",
    "address error store",
    "bus error fetch",
    "bus error data",
    "syscall",
    "breakpoint",
    "reserved instruction",
    "coprocessor unusable",
    "overflow",
    "trap",
];

fn fatal(f: &TrapFrame, code: u32) -> ! {
    let mut w = uart::PanicWriter::new();
    let name = NAMES.get(code as usize).copied().unwrap_or("exception");
    let _ = write!(
        w,
        "\r\n*** {name} ({code}) at epc {:08x}, badvaddr {:08x}\r\n\
         status {:08x} cause {:08x} sp {:08x} ra {:08x}\r\n\
         at {:08x} v0 {:08x} v1 {:08x} gp {:08x} fp {:08x}\r\n",
        f.epc, f.badvaddr, f.status, f.cause, f.sp, f.ra, f.at, f.v[0], f.v[1], f.gp, f.fp,
    );
    let _ = write!(
        w,
        "a  {:08x?}\r\nt  {:08x?}\r\ns  {:08x?}\r\n",
        f.a, f.t, f.s
    );
    reset::reset()
}
