//! Reset vector and early start code.
//!
//! The reset path runs uncached from flash through KSEG1 with no stack:
//! watchdog, caches, memory controller, then a copy of the rest of boot0 to
//! RAM.

use core::arch::global_asm;

use opendeskphone_ht5xx_image::boot0::{LEN, MAGIC, VERSION};

const fn version() -> u32 {
    let v = env!("ODP_SMOL_VERSION").as_bytes();
    let (mut word, mut field, mut i) = (0u32, 0u32, 0);
    while i < v.len() {
        if v[i] == b'.' {
            word = (word << 8) | field;
            field = 0;
        } else {
            field = field * 10 + (v[i] - b'0') as u32;
        }
        i += 1;
    }
    ((word << 8) | field) << 8
}

global_asm!(
    r#"
    .set noreorder
    .set noat

    # Index-store a zero tag into every line of both caches, then make KSEG0
    # cacheable (write-back).  Stale or random lines are dropped unwritten.
    .macro CACHE_RESET
    mtc0    $0, $28
    mfc0    $8, $16, 1
    # I-cache: line 2 << IL (bits 21:19), sets 64 << IS (24:22), ways IA+1 (18:16)
    srl     $9, $8, 19
    andi    $9, $9, 7
    beqz    $9, 2f
     li     $10, 2
    sllv    $9, $10, $9
    srl     $10, $8, 22
    andi    $10, $10, 7
    li      $11, 64
    sllv    $10, $11, $10
    srl     $11, $8, 16
    andi    $11, $11, 7
    addiu   $11, $11, 1
    mul     $10, $10, $11
    mul     $10, $10, $9
    lui     $11, 0x8000
    addu    $10, $10, $11
1:  cache   0x08, 0($11)
    addu    $11, $11, $9
    bne     $11, $10, 1b
     nop
2:
    # D-cache: line 2 << DL (12:10), sets 64 << DS (15:13), ways DA+1 (9:7)
    srl     $9, $8, 10
    andi    $9, $9, 7
    beqz    $9, 2f
     li     $10, 2
    sllv    $9, $10, $9
    srl     $10, $8, 13
    andi    $10, $10, 7
    li      $11, 64
    sllv    $10, $11, $10
    srl     $11, $8, 7
    andi    $11, $11, 7
    addiu   $11, $11, 1
    mul     $10, $10, $11
    mul     $10, $10, $9
    lui     $11, 0x8000
    addu    $10, $10, $11
1:  cache   0x09, 0($11)
    addu    $11, $11, $9
    bne     $11, $10, 1b
     nop
2:
    mfc0    $8, $16
    ori     $8, $8, 7
    xori    $8, $8, 4
    mtc0    $8, $16
    .endm

    # Status = CU0 | BEV (ERL cleared), Count zeroed for boot timing, and the
    # watchdog's WDI driven with one edge.  The Watch registers power up
    # undefined, and a match while ERL is set stays pending in Cause.WP, so
    # both are cleared before ERL.  Instructions already fetched can still
    # match until the Watch clear takes effect.
    .macro CPU_INIT
    mtc0    $0, $18
    mtc0    $0, $19
    ssnop
    ssnop
    ssnop
    mtc0    $0, $13
    mtc0    $0, $9
    li      $8, 0x10400000
    mtc0    $8, $12
    li      $8, 0xB20000B8
    lw      $9, 0($8)
    li      $10, 0x00800000
    or      $9, $9, $10
    sw      $9, 0($8)
    li      $10, 0x80000000
    xor     $9, $9, $10
    sw      $9, 0($8)
    xor     $9, $9, $10
    sw      $9, 0($8)
    .endm

    # Waits \ticks of the switch timer (640 ns each).
    .macro TIMER_WAIT ticks
    li      $8, 0xFFFF
    sw      $8, 0xF4($4)
    li      $8, 0x10001
    sw      $8, 0xF0($4)
    li      $8, 0x10000 | (\ticks)
    sw      $8, 0xF4($4)
1:  lw      $8, 0xF0($4)
    andi    $8, $8, 1
    beqz    $8, 1b
     nop
    .endm

    .macro STATIC_CS reg
    addiu   $6, $5, \reg
    li      $8, 0x81
    sw      $8, 0x00($6)
    sw      $0, 0x04($6)
    sw      $0, 0x08($6)
    li      $8, 9
    sw      $8, 0x0C($6)
    li      $8, 31
    sw      $8, 0x10($6)
    li      $8, 9
    sw      $8, 0x14($6)
    li      $8, 5
    sw      $8, 0x18($6)
    .endm

    .macro DYN_CTRL val
    li      $8, \val
    sw      $8, 0x20($5)
    sync
    .endm

    # Stock stage 1's MEMCTRL, static bank, port LED, and PL172 SDRAM
    # sequence (16 MiB, 32-bit, CAS 3).  MEMCTRL takes the value stock U-Boot
    # leaves for a 4 MiB flash: stage 1's 0x00040403 decodes only the low
    # 2 MiB of the flash and aliases the rest onto them.  Stage 1 builds the
    # SDRAM commands on 0x222, which its LED setup leaves in the register
    # meant to hold DynamicControl; the values below are the ones it ships.
    .macro MEM_INIT
    li      $4, 0xB2000000
    li      $5, 0xB1000000
    li      $8, 0x00050403
    sw      $8, 0x1C($4)
    STATIC_CS 0x220
    STATIC_CS 0x200
    lw      $8, 0($5)
    li      $9, ~2
    and     $8, $8, $9
    sw      $8, 0($5)
    addiu   $6, $5, 0x30
    .irp    val, 2, 5, 15, 1, 4, 2, 8, 7, 8, 2, 1
    li      $8, \val
    sw      $8, 0($6)
    addiu   $6, $6, 4
    .endr
    lw      $8, 0x20($5)
    li      $9, ~0x181
    and     $8, $8, $9
    ori     $8, $8, 3
    sw      $8, 0x20($5)
    lw      $8, 0x100($5)
    li      $9, ~0x80000
    and     $8, $8, $9
    sw      $8, 0x100($5)
    .irp    led, 0x002, 0x332, 0x333, 0x333, 0x222
    li      $8, \led
    sw      $8, 0x100($4)
    addiu   $4, $4, 4
    .endr
    li      $4, 0xB2000000
    TIMER_WAIT (157 << 4)
    DYN_CTRL 0x3A2
    TIMER_WAIT (157 << 1)
    DYN_CTRL 0x322
    li      $8, 2
    sw      $8, 0x24($5)
    TIMER_WAIT 157
    li      $8, 85
    sw      $8, 0x24($5)
    li      $8, 0x303
    sw      $8, 0x104($5)
    li      $8, 0x14804280
    sw      $8, 0x100($5)
    DYN_CTRL 0x2A2
    li      $8, 0xA0032000
    lw      $9, 0($8)
    sync
    DYN_CTRL 0x222
    lw      $8, 0x100($5)
    li      $9, 0x80000
    or      $8, $8, $9
    sw      $8, 0x100($5)
    .endm

    .section .text.reset, "ax"
    .globl _start
_start:
    b       reset
     nop

    .org    {magic}
    .ascii  "ODP0"
    .org    {version_at}
    .globl  boot0_version
boot0_version:
    .word   {version}
    .org    {len}
    .word   _boot0_size

    .org    0x200
    b       exception
     nop
    .org    0x280
    b       exception
     nop
    .org    0x300
    b       exception
     nop
    .org    0x380
    b       exception
     nop
    .org    0x400
    b       exception
     nop
    # Debug exception.
    .org    0x480
1:  b       1b
     nop

exception:
    la      $26, boot0_exception
    jr      $26
     nop

reset:
    CPU_INIT
    CACHE_RESET
    MEM_INIT
    la      $8, _ram_lma
    la      $9, _ram_start
    la      $10, _ram_end
    lui     $11, 0x2000
    or      $9, $9, $11
    or      $10, $10, $11
1:  lw      $12, 0($8)
    addiu   $8, $8, 4
    sw      $12, 0($9)
    addiu   $9, $9, 4
    bne     $9, $10, 1b
     nop
    la      $8, _ram_continue
    jr      $8
     nop

    .section .text._ram_continue, "ax"
_ram_continue:
    la      $8, _bss_start
    la      $9, _bss_end
1:  beq     $8, $9, 2f
     nop
    sw      $0, 0($8)
    b       1b
     addiu  $8, $8, 4
2:  la      $29, _stack_top
    la      $25, boot0_main
    jr      $25
     nop
    "#,
    magic = const MAGIC.start,
    version_at = const VERSION.start,
    version = const version(),
    len = const LEN.start,
);

unsafe extern "C" {
    static boot0_version: u32;
}

pub fn id_version() -> u32 {
    // SAFETY: a word in flash, written only by a boot sector write.
    unsafe { boot0_version }
}
