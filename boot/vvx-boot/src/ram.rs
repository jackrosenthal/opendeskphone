//! The memory map: physical addresses, with the MMU off in the loader.

use core::ops::Range;

pub use odp_boot_slots::image::Ram;

/// Where `BootL1` loads the boot image's header.
pub const BOOT_IMAGE: u32 = 0x0000_4000;
/// Where `BootL1` jumps, into the header's zeros.
pub const ENTRY: u32 = 0x0000_4010;
/// The loader's link address, after the boot image's header.
pub const LINK: u32 = 0x0000_4040;
/// The end of the loader's code, data, and `.bss`.
pub const LOADER_END: u32 = 0x0004_4000;
pub const STACK_TOP: u32 = 0x0010_0000;
/// The RAM-boot module's stub, only on a RAM boot.
pub const RAMBOOT_STUB: u32 = 0x001f_0000;
/// r4 and r5 at the loader's entry when the RAM-boot module's stub starts
/// the loader: `ODPR` and `BOOT`, as little-endian words.
pub const RAM_BOOT_MARK: [u32; 2] = [u32::from_le_bytes(*b"ODPR"), u32::from_le_bytes(*b"BOOT")];

/// Linux's RAM, as `ATAG_MEM` gives the RAM: from the end of the low
/// 2 MiB, which the kernel reserves, to [`LOG`].
pub const LINUX_RAM: Range<u32> = 0x0020_0000..LOG;
pub const ATAGS: u32 = 0x0020_0100;

/// Where a kernel's uImage data may lie.
pub const KERNEL_RAM: Range<u32> = 0x0400_0000..0x0500_0000;
/// Where the loader copies and enters a kernel's uImage data.
pub const KERNEL_LOAD: u32 = 0x0400_0040;
/// XMODEM, NAND reads, and standalone programs.
pub const BUFFER: Range<u32> = 0x0500_0000..0x0600_0000;

/// The RAM log of the loader's console output.
pub const LOG: u32 = 0x0fff_0000;
pub const LOG_LEN: u32 = 0x1_0000;

/// On-chip RAM that the loader touches only at [`START_TYPE`].
pub const ARAM: Range<u32> = 0x3010_0000..0x3011_0000;
/// Stock's start type record, 8 words: six magic words, a word, and the
/// start type, which `vvx-boot0` reads and clears in stock mode.
pub const START_TYPE: u32 = 0x3010_ffe0;
pub const VRAM: Range<u32> = 0x4000_0000..0x4001_0000;
/// The kernel's ramoops region, in VRAM.
pub const RAMOOPS: u32 = 0x4000_c000;

pub const RAM: Ram = Ram {
    kernel: KERNEL_RAM,
    buffer: BUFFER,
};

const _: () = assert!(LINUX_RAM.end - LINUX_RAM.start == 0x0fdf_0000);
const _: () = assert!(LOADER_END <= STACK_TOP && STACK_TOP <= RAMBOOT_STUB);
const _: () = assert!(RAMBOOT_STUB < LINUX_RAM.start);
