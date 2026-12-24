//! The entry, and the jump to the loader or to U-Boot.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use odp_boot0::Hal;
use odp_t5x_boot::mark::{self, Mark};

use crate::flash::Nand;
use crate::uboot::{self, LOAD};

// `_start` runs at another address than its own, and moves the guard.
global_asm!(
    r#"
    .section .text.start, "ax"
    .global _start
    .arm
_start:
    cpsid   aif, #0x13
    @ An earlier program, such as Linux, may have left the MMU and the
    @ caches on, dirty lines, and TE, AFE, TRE, and V.
    bl      7f
    @ After a power cycle, a hang before the watchdog runs would come back
    @ at each start, so nothing that can wait comes before this.
    mov     r9, #0
    ldr     r0, ={register}
    ldr     r1, [r0]
    bic     r1, r1, #0xf0
    ldr     r2, ={magic}
    eor     r1, r1, r2
    sub     r1, r1, #1
    cmp     r1, #{marks}
    blo     1f
    ldr     r1, ={first}
    str     r1, [r0]
    bl      arm_watchdog
    mov     r9, #1
1:
    bl      6f
    adr     r0, _start
    ldr     r1, =_start
    ldr     r2, =_image_end
    @ Where the loader's length is.
    sub     r8, r2, r1
    add     r8, r8, r0
2:  ldr     r3, [r0], #4
    str     r3, [r1], #4
    cmp     r1, r2
    blo     2b
    ldr     r1, =_bss_start
    ldr     r2, =_bss_end
    mov     r0, #0
3:  cmp     r1, r2
    strlo   r0, [r1], #4
    blo     3b
    ldr     r0, =vectors
    mcr     p15, 0, r0, c12, c0, 0
    ldr     sp, =0x00510000
    @ The instruction cache, for speed.
    mrc     p15, 0, r0, c1, c0, 0
    orr     r0, r0, #0x1000
    mcr     p15, 0, r0, c1, c0, 0
    bl      8f
    mov     r0, r8
    mov     r1, r9
    ldr     pc, ={main}

    .balign 32
vectors:
    .rept   8
    b       5f
    .endr
5:  ldr     sp, =0x00510000
    ldr     pc, ={reset}

    @ The phone restarts 43 s after the last feed, at 50 MHz, which is the
    @ most there is.
    .global arm_watchdog
arm_watchdog:
    ldr     r0, =0xff080000
    mov     r1, #0xf
    str     r1, [r0, #0x4]
    mov     r1, #0x76
    str     r1, [r0, #0xc]
    mov     r1, #0x9
    str     r1, [r0]
    dsb
    bx      lr

    @ start_image(entry)
    .global start_image
start_image:
    mov     r4, r0
    bl      7f
    mov     r0, #0
    mov     r1, #0
    mov     r2, #0
    mov     r3, #0
    bx      r4

    @ Cleans and invalidates the data cache for the RAM that can be cached.
6:  ldr     r0, =0x00200000
    ldr     r1, =0x04000000
9:  mcr     p15, 0, r0, c7, c14, 1
    add     r0, r0, #64
    cmp     r0, r1
    blo     9b
    dsb
    bx      lr

    @ Turns off the MMU and the caches.
7:  mrc     p15, 0, r0, c1, c0, 0
    bic     r0, r0, #0x70000000
    bic     r0, r0, #0x3000
    bic     r0, r0, #0x0005
    mcr     p15, 0, r0, c1, c0, 0
8:  dsb
    mov     r0, #0
    mcr     p15, 0, r0, c7, c5, 0
    mcr     p15, 0, r0, c7, c5, 6
    mcr     p15, 0, r0, c8, c7, 0
    dsb
    isb
    bx      lr
    .ltorg
"#,
    main = sym main,
    register = const mark::REGISTER,
    magic = const mark::MAGIC,
    marks = const mark::MARKS,
    first = const Mark::Loader(1).to_register(),
    reset = sym reset,
);

pub mod soc {
    use core::ptr::{read_volatile, write_volatile};

    pub fn read(address: usize) -> u32 {
        // SAFETY: the callers pass addresses of registers.
        unsafe { read_volatile(address as *const u32) }
    }

    pub fn write(address: usize, value: u32) {
        // SAFETY: as for `read`.
        unsafe { write_volatile(address as *mut u32, value) }
    }
}

/// Counts its calls in place of time, so that every wait ends.
pub struct Phone;

impl Hal for Phone {
    fn ticks() -> u32 {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let calls = CALLS.load(Relaxed).wrapping_add(1);
        CALLS.store(calls, Relaxed);
        calls
    }

    /// At least a millisecond, since a call takes more than 50 ns.
    fn ticks_per_ms() -> u32 {
        20_000
    }

    fn feed_watchdog() {}
    fn putc(_: u8) {}

    fn try_getc() -> Option<u8> {
        None
    }
}

/// The most that fits before the RAM that the loader's heap uses.
const ROOM: usize = 0x10_0000;
const LOADS: u32 = 5;

fn set(mark: Mark) {
    soc::write(mark::REGISTER, mark.to_register());
}

/// `payload` is the length of the loader, and then the loader.  With
/// `first`, the entry has set the mark, and the watchdog runs.
extern "C" fn main(payload: *const u32, first: bool) -> ! {
    let mut next = Mark::from_register(soc::read(mark::REGISTER));
    if !first {
        next = next.next();
        set(next);
    }
    if next == Mark::LoadingUBoot {
        // SAFETY: RAM that nothing else uses: the guard has left, and the
        // loader is not needed anymore.
        let out = unsafe { core::slice::from_raw_parts_mut(LOAD as *mut u8, ROOM) };
        // The bus has no check of its data, so one wrong bit spoils the hash.
        let loaded = (0..LOADS).any(|_| {
            Nand::open().is_ok_and(|mut nand| {
                nand.strict = true;
                uboot::load(&mut nand, out).is_some()
            })
        });
        if !loaded {
            // The load may have overwritten the loader.
            set(Mark::Alone);
            reset();
        }
        set(Mark::UBoot);
    } else {
        if !first && next != Mark::Alone {
            // SAFETY: the function writes the watchdog's registers alone.
            unsafe { arm_watchdog() };
        }
        // SAFETY: the image has the loader after the guard, and the loader
        // moves down.
        unsafe {
            let len = payload.read() as usize;
            core::ptr::copy(payload.add(1).cast::<u8>(), LOAD as *mut u8, len);
        }
    }
    // SAFETY: a checked image is at its address.
    unsafe { start_image(LOAD) }
}

unsafe extern "C" {
    fn arm_watchdog();
    fn start_image(entry: u32) -> !;
}

/// Also the end of every exception.
extern "C" fn reset() -> ! {
    // SAFETY: PSCI's `SYSTEM_RESET`.
    unsafe {
        asm!(
            ".arch_extension sec",
            "dsb",
            "smc #0",
            inout("r0") 0x8400_0009u32 => _,
            out("r1") _,
            out("r2") _,
            out("r3") _,
        );
    }
    loop {
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    reset()
}
