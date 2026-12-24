//! The entry, the exception vectors, the MMU, and the jump to a kernel.
//!
//! BL31 starts the loader in non-secure SVC mode, with the MMU and the
//! interrupts off.

use core::arch::{asm, global_asm};
use core::ptr::addr_of_mut;

// A U-Boot that loaded the loader as a kernel starts `_start` at another
// address.  `_start` uses no address of its own until after the move.
global_asm!(
    r#"
    .section .text.start, "ax"
    .global _start
    .arm
_start:
    cpsid   aif, #0x13
    mrc     p15, 0, r0, c1, c0, 0
    bic     r0, r0, #0x1000
    bic     r0, r0, #0x0005
    @ An earlier program, such as Linux, may have set TE, AFE, and TRE, which
    @ change the exceptions and the MMU's map, and V, which moves the vectors.
    bic     r0, r0, #0x70000000
    bic     r0, r0, #0x2000
    mcr     p15, 0, r0, c1, c0, 0
    isb
    @ What an earlier program left in the cache must not land on the
    @ loader's memory later.
    bl      6f
    adr     r0, _start
    ldr     r1, =_start
    ldr     r2, =_image_end
    cmp     r0, r1
    beq     2f
1:  ldr     r3, [r0], #4
    str     r3, [r1], #4
    cmp     r1, r2
    blo     1b
2:  dsb
    mov     r0, #0
    mcr     p15, 0, r0, c7, c5, 0
    mcr     p15, 0, r0, c7, c5, 6
    mcr     p15, 0, r0, c8, c7, 0
    dsb
    isb
    ldr     pc, =3f
3:  ldr     r1, =_bss_start
    ldr     r2, =_bss_end
4:  cmp     r1, r2
    strlo   r0, [r1], #4
    blo     4b
    ldr     r0, =vectors
    mcr     p15, 0, r0, c12, c0, 0
    ldr     sp, =0x00700000
    ldr     pc, ={main}

    .balign 32
vectors:
    .rept   8
    b       5f
    .endr
5:  ldr     sp, =0x00700000
    ldr     pc, ={fault}

    @ start_kernel(entry, tags).  No memory is written after the first
    @ pass, so that no dirty line is left to land on the kernel.
    .global start_kernel
    .type   start_kernel, %function
start_kernel:
    mov     r4, r0
    mov     r5, r1
    bl      6f
    mrc     p15, 0, r0, c1, c0, 0
    bic     r0, r0, #0x1000
    bic     r0, r0, #0x0005
    mcr     p15, 0, r0, c1, c0, 0
    isb
    bl      6f
    mov     r0, #0
    mcr     p15, 0, r0, c7, c5, 0
    mcr     p15, 0, r0, c7, c5, 6
    mcr     p15, 0, r0, c8, c7, 0
    dsb
    isb
    mov     r1, #0
    mov     r2, r5
    bx      r4

    @ Cleans and invalidates the data cache for the 62 MiB that can be
    @ cached.  Changes only r0 and r1.
6:  ldr     r0, =0x00200000
    ldr     r1, =0x04000000
7:  mcr     p15, 0, r0, c7, c14, 1
    add     r0, r0, #64
    cmp     r0, r1
    blo     7b
    dsb
    bx      lr
    .ltorg
"#,
    main = sym super::main,
    fault = sym super::fault,
);

unsafe extern "C" {
    fn start_kernel(entry: u32, tags: u32) -> !;
}

/// # Safety
///
/// `entry` and `tags` are a kernel and its ATAGs, and no DMA runs.
pub unsafe fn kernel(entry: u32, tags: u32) -> ! {
    unsafe { start_kernel(entry, tags) }
}

const MIB: usize = 1 << 20;

/// What the network shares with the DMA.
pub const DMA: usize = 0x00b0_0000;

#[repr(C, align(16384))]
struct Table([u32; 4096]);

static mut TABLE: Table = Table([0; 4096]);

/// Maps memory to the same addresses, and turns on the caches.
pub fn enable_mmu() {
    // Sections with full access.
    const STRONGLY_ORDERED: u32 = 0xc12;
    const DEVICE: u32 = 0xc16;
    const UNCACHED: u32 = 0x1c12;
    const CACHED: u32 = 0x1c1e;
    const EXECUTE_NEVER: u32 = 1 << 4;

    let table = addr_of_mut!(TABLE);
    let image = _start as *const () as usize / MIB;
    for i in 0..4096 {
        let attributes = match i {
            // BL31 is in the first section.
            0..2 => STRONGLY_ORDERED,
            _ if i == image => CACHED & !EXECUTE_NEVER,
            _ if i == DMA / MIB => UNCACHED,
            2..64 => CACHED,
            0xff0.. => DEVICE,
            _ => 0,
        };
        let entry = match attributes {
            0 => 0,
            a => (i * MIB) as u32 | a,
        };
        // SAFETY: the one use of the table before the MMU is on.
        unsafe { (&raw mut (*table).0[i]).write_volatile(entry) };
    }
    // SAFETY: the map keeps every address that the loader uses.
    unsafe {
        asm!(
            "dsb",
            "mcr p15, 0, {zero}, c2, c0, 2",
            "mcr p15, 0, {table}, c2, c0, 0",
            "mcr p15, 0, {one}, c3, c0, 0",
            "mcr p15, 0, {zero}, c8, c7, 0",
            "dsb",
            "isb",
            "mrc p15, 0, {v}, c1, c0, 0",
            "bic {v}, {v}, #2",
            "orr {v}, {v}, #0x1000",
            "orr {v}, {v}, #0x0005",
            "mcr p15, 0, {v}, c1, c0, 0",
            "isb",
            zero = in(reg) 0,
            one = in(reg) 1,
            table = in(reg) table,
            v = out(reg) _,
        );
    }
}

unsafe extern "C" {
    fn _start();
}

/// Restarts the phone through BL31, as U-Boot does.
pub fn system_reset() {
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
}

/// The generic timer's counter, at 24 MHz.
pub fn ticks() -> u32 {
    let low: u32;
    // SAFETY: reads a register.
    unsafe {
        asm!("isb", "mrrc p15, 0, {}, {}, c14", out(reg) low, out(reg) _, options(nomem, nostack));
    }
    low
}
