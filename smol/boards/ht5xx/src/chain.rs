//! The chain decision: the golden image boots the newest good A/B slot
//! when there is one.  boot0 makes the same choice before it starts the
//! golden image, so the chain starts a slot under stock U-Boot: on the
//! first boot after an install over stock firmware.

use alloc::vec::Vec;
use core::arch::{asm, global_asm};

use lzma_turbo::{FinishMode, LZMA_ALONE_HEADER_SIZE, LzmaAloneHeader, LzmaDecoder, LzmaProps};
use odp_smol_image::slot::{self, Choice, HEADER_LEN, SlotHeader};

use crate::{chip, flash};

/// `a0` of an image a slot chain started; `a1` holds the slot index.
pub const MAGIC_SLOT: u32 = u32::from_le_bytes(*b"ODPS");

/// Where the stub runs, uncached, while the slot image overwrites the
/// golden one.
const STUB: usize = 0xA0F0_0000;
const FLASH_KSEG1: usize = 0xBFC0_0000;
/// The largest image a slot may unpack to: up to the heap's end, leaving
/// room for its `.bss` and heap.
const IMAGE_MAX: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Boot {
    Golden,
    Slot(u8),
}

impl Boot {
    /// The slot index the application reports as running.
    pub fn slot(self) -> Option<u8> {
        match self {
            Boot::Slot(i) => Some(i),
            _ => None,
        }
    }

    /// How the image was entered, from the loader's `a0` and `a1`: a slot
    /// chain, else the boot loader (golden).
    pub fn of(a0: u32, a1: u32) -> Boot {
        match a0 {
            MAGIC_SLOT => Boot::Slot(a1 as u8),
            _ => Boot::Golden,
        }
    }
}

/// In the golden image entered by the boot loader, starts the newest good
/// slot and does not return; returns the boot otherwise, or when the
/// chosen slot does not unpack.  Call after [`crate::init`].
pub fn decide(a0: u32, a1: u32) -> Boot {
    let boot = Boot::of(a0, a1);
    if boot != Boot::Golden {
        return boot;
    }
    let mut slots = [flash::slot(flash::Slot::A), flash::slot(flash::Slot::B)];
    let Choice::Slot { index, header } =
        crate::blocking(|| slot::choose(&mut slots, crate::board_id(), &mut || {}))
    else {
        log::info!("chain: no bootable slot");
        return boot;
    };
    let name = if index == 0 { 'A' } else { 'B' };
    let src = FLASH_KSEG1 + (slots[index as usize].start() as usize) + HEADER_LEN;
    let payload = unsafe { core::slice::from_raw_parts(src as *const u8, header.len as usize) };
    log::info!(
        "chain: slot {name}, {} seq {}",
        slot::Version(header.version),
        header.seq
    );
    if !header.lzma {
        unsafe { jump(src, header.len, &header, index) }
    }
    match crate::blocking(|| unpack(payload)) {
        Ok(image) => {
            let start = image.as_ptr() as usize;
            chip::cache::flush_dcache(start, image.len());
            unsafe { jump(start | 0x2000_0000, image.len() as u32, &header, index) }
        }
        Err(e) => {
            log::error!("chain: slot {name}: {e}");
            boot
        }
    }
}

fn unpack(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    let head: &[u8; LZMA_ALONE_HEADER_SIZE] = data
        .get(..LZMA_ALONE_HEADER_SIZE)
        .and_then(|h| h.try_into().ok())
        .ok_or("short LZMA header")?;
    let head = LzmaAloneHeader::parse(head).map_err(|_| "bad LZMA header")?;
    let size = head
        .uncompressed_size
        .filter(|&s| s <= IMAGE_MAX as u64)
        .ok_or("no size, or too large")? as usize;
    let p = head.props;
    let dict = p.dict_size().min(size.max(4096) as u32);
    let props = LzmaProps::new(p.lc(), p.lp(), p.pb(), dict).map_err(|_| "bad LZMA properties")?;
    let mut dec = LzmaDecoder::new(props).map_err(|_| "out of memory")?;
    let mut out = alloc::vec![0; size];
    let input = &data[LZMA_ALONE_HEADER_SIZE..];
    let (mut read, mut written) = (0, 0);
    while written < size {
        let progress = dec
            .decode(&input[read..], &mut out[written..], FinishMode::Any)
            .map_err(|_| "corrupt LZMA data")?;
        if progress.written == 0 {
            return Err("LZMA data ends early");
        }
        read += progress.read;
        written += progress.written;
    }
    Ok(out)
}

unsafe extern "C" {
    static __chain_stub: u8;
    static __chain_stub_end: u8;
}

/// Copies the stub to [`STUB`] and runs it with interrupts off: the stub
/// copies `len` bytes from `src` (a KSEG1 address) to the header's
/// `load`, feeding the watchdog, and enters `entry` with `a0` = `ODPS` and
/// `a1` = `index`.  Caches need no more maintenance: every access goes
/// through KSEG1, and the image's start code resets both caches without
/// writing back.
unsafe fn jump(src: usize, len: u32, header: &SlotHeader, index: u8) -> ! {
    let start = &raw const __chain_stub as usize;
    let end = &raw const __chain_stub_end as usize;
    log::logger().flush();
    unsafe {
        let _ = critical_section::acquire();
        for off in (0..end - start).step_by(4) {
            let w = core::ptr::read_volatile((start + off) as *const u32);
            core::ptr::write_volatile((STUB + off) as *mut u32, w);
        }
        asm!(
            "jr $25",
            in("$25") STUB,
            in("$4") src,
            in("$5") len.next_multiple_of(4),
            in("$6") header.load | 0x2000_0000,
            in("$7") header.entry | 0x2000_0000,
            in("$8") u32::from(index),
            options(noreturn),
        )
    }
}

// a0 source, a1 length (a multiple of 4), a2 destination, a3 entry, t0
// slot.  Position-independent.  WDI is GPIO_CONF0 bit 31 (GPIO7 output
// value), pulsed every 64 KiB.
global_asm!(
    r#"
    .pushsection .text.chain_stub, "ax", @progbits
    .set push
    .set noreorder
    .set noat
    .globl __chain_stub
    .globl __chain_stub_end
__chain_stub:
    lui     $9, 0xB200
    ori     $9, $9, 0x00B8
    lui     $10, 0x8000
1:  beqz    $5, 3f
    nop
    lw      $11, 0($4)
    sw      $11, 0($6)
    addiu   $4, $4, 4
    addiu   $6, $6, 4
    addiu   $5, $5, -4
    andi    $12, $5, 0xFFFC
    bnez    $12, 1b
    nop
    lw      $12, 0($9)
    xor     $13, $12, $10
    sw      $13, 0($9)
    sw      $12, 0($9)
    b       1b
    nop
3:  sync
    lui     $4, 0x5350
    ori     $4, $4, 0x444F
    move    $5, $8
    jr      $7
    nop
__chain_stub_end:
    .set pop
    .popsection
    "#
);
