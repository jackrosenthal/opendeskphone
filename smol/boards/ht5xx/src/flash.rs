//! The partition table, in CPU-order offsets.  The chip (S29GL032N, bottom
//! boot) sees each address with A16 inverted, which puts its eight 8 KiB
//! sectors at 0x010000-0x01FFFF.
//!
//! Partitions are `Copy` handles to one locked chip.  The blocking
//! `embedded_storage` traits work before the executor starts (the chain
//! decision); the `embedded_storage_async` traits let other tasks run
//! during an erase.

use odp_smol_adm5120::flash::Error;
use odp_smol_adm5120::flash::{Nor, Partition, ReadOnly, Region};
use opendeskphone_ht5xx_image::{FLASH_IDS, SLOT_SIZE, SLOTS, factory, stock};

const KIB: u32 = 1024;

static NOR: Nor = Nor::new(
    0xBFC0_0000,
    &[
        Region {
            offset: 0,
            sector_size: 64 * KIB,
            count: 1,
        },
        Region {
            offset: 0x01_0000,
            sector_size: 8 * KIB,
            count: 8,
        },
        Region {
            offset: 0x02_0000,
            sector_size: 64 * KIB,
            count: 62,
        },
    ],
);

/// Reads the chip's ID, and allows erase and write on a chip in
/// [`FLASH_IDS`].
pub fn identify() -> Result<[u16; 4], Error> {
    NOR.identify(&FLASH_IDS)
}

/// A partition of 8 KiB sectors.
pub type Small = Partition<{ 8 * 1024 }>;
/// A partition of 64 KiB sectors.
pub type Large = Partition<{ 64 * 1024 }>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    A,
    B,
}

/// The unused, erased 8 KiB sector at 0x010000.
pub fn spare() -> Small {
    Small::new(&NOR, 0x01_0000, 8 * KIB)
}

/// The Grandstream factory record at 0x012000 (MAC, model, part number).
pub fn factory() -> ReadOnly {
    ReadOnly::new(&NOR, factory::OFFSET, factory::SIZE)
}

/// Six 8 KiB journal sectors at 0x014000.
pub fn nvram() -> Small {
    Small::new(&NOR, 0x01_4000, 48 * KIB)
}

/// The stock "core" partition at 0x020000, which stock U-Boot boots.
pub fn golden() -> Large {
    Large::new(&NOR, 0x02_0000, 640 * KIB)
}

pub fn slot(slot: Slot) -> Large {
    match slot {
        Slot::A => Large::new(&NOR, SLOTS[0], SLOT_SIZE),
        Slot::B => Large::new(&NOR, SLOTS[1], SLOT_SIZE),
    }
}

/// The sectors kept erased so stock U-Boot finds no base, prog, or extra
/// trailer: 0x230000, 0x3B0000, and 0x3F0000.
pub fn guards() -> [Large; 3] {
    [0x23_0000, 0x3B_0000, 0x3F_0000].map(|start| Large::new(&NOR, start, 64 * KIB))
}

/// Reserved space at 0x3C0000 (crash log, future use).
pub fn aux() -> Large {
    Large::new(&NOR, 0x3C_0000, 192 * KIB)
}

/// Grandstream's stock partitions, as [`stock::PARTITIONS`] lists them.
///
/// # Safety
///
/// The first is the boot sector: a failed write leaves a board that does
/// not boot.
pub unsafe fn stock() -> [Large; 5] {
    stock::PARTITIONS.map(|p| Large::new(&NOR, p.offset, p.size))
}

/// The boot sector at 0x000000.
///
/// # Safety
///
/// A failed write leaves a board that does not boot.
pub unsafe fn boot() -> Large {
    Large::new(&NOR, 0, 64 * KIB)
}
