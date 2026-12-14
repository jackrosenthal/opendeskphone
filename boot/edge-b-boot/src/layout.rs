//! The NAND layout.  Offsets and sizes are bytes in the whole flash.

pub const PAGE: u32 = 2048;
pub const BLOCK: u32 = 128 * 1024;
pub const FLASH_SIZE: u32 = 128 << 20;

const MIB: u32 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    pub name: &'static str,
    pub offset: u32,
    pub size: u32,
}

/// mtd0: block 0 with the boot header and the preloader, stock U-Boot's
/// blocks, and the loader's two copies ([`Placement`]).
pub const LOADER: Partition = Partition {
    name: "loader",
    offset: 0x000_0000,
    size: 2 * MIB,
};

/// The blocks of [`LOADER`].
pub const MTD0_BLOCKS: u32 = LOADER.size / BLOCK;

/// The preloader looks for a loader's header at each step from offset 0
/// to [`SCAN_END`].
pub const SCAN_STEP: u32 = 0x1_0000;
pub const SCAN_END: u32 = 0x40_0000;

/// Stock U-Boot, as stock's header in block 0 loads it, and as the
/// factory left it: from `offset` in mtd0 on, skipping bad blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StockLoader {
    pub offset: u32,
    pub size: u32,
    /// CRC-32/JAMCRC.
    pub crc: u32,
}

pub const STOCK_LOADER: StockLoader = StockLoader {
    offset: 0x20ec,
    size: 0x6_bb1c,
    crc: 0x29a5_dd22,
};

/// The blocks after block 0 that stock U-Boot takes: stock's tail.
pub const TAIL_BLOCKS: u32 = (STOCK_LOADER.offset + STOCK_LOADER.size).div_ceil(BLOCK) - 1;

// The filler, the second step of the tail's last block, lies after stock
// U-Boot's last byte.
const _: () = assert!((STOCK_LOADER.offset + STOCK_LOADER.size) % BLOCK <= SCAN_STEP);

/// Where mtd0's blocks go, by the bad block marks, which Open Desk Phone
/// never changes: stock's tail on the first good blocks after block 0;
/// the loader's front copy and back copy on the next four good blocks, as
/// front header, back loader, back header, and front loader; and a return
/// to stock's copy of stock U-Boot from the block after the front loader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    /// Bit `n` for block `n` of mtd0 marked bad.
    pub bad: u32,
    pub tail: [u32; TAIL_BLOCKS as usize],
    pub front_header: u32,
    pub back_loader: u32,
    pub back_header: u32,
    pub front_loader: u32,
    /// Where a return to stock writes stock U-Boot from, skipping bad
    /// blocks as the preloader's reads do.
    pub stock: u32,
}

impl Placement {
    /// Places the blocks around the blocks for which `is_bad` holds;
    /// `None` when mtd0 lacks the good blocks.
    pub fn new(mut is_bad: impl FnMut(u32) -> bool) -> Option<Placement> {
        let mut bad = 0;
        let mut good = [0; TAIL_BLOCKS as usize + 4];
        let mut found = 0;
        for block in 1..MTD0_BLOCKS {
            if is_bad(block) {
                bad |= 1 << block;
            } else if found < good.len() {
                good[found] = block;
                found += 1;
            }
        }
        if found < good.len() {
            return None;
        }
        let t = TAIL_BLOCKS as usize;
        let mut tail = [0; TAIL_BLOCKS as usize];
        tail.copy_from_slice(&good[..t]);
        Some(Placement {
            bad,
            tail,
            front_header: good[t],
            back_loader: good[t + 1],
            back_header: good[t + 2],
            front_loader: good[t + 3],
            stock: good[t + 3] + 1,
        })
    }

    pub fn is_bad(&self, block: u32) -> bool {
        block < 32 && self.bad & 1 << block != 0
    }

    /// The step at which the scan meets a header in `block`: the block's
    /// offset, or that of the first of the bad blocks just before it,
    /// whose reads go on to `block`.
    pub fn meet(&self, mut block: u32) -> u32 {
        while block > 0 && self.is_bad(block - 1) {
            block -= 1;
        }
        block * BLOCK
    }

    /// The filler's offset: the step page after stock U-Boot's end.
    pub fn filler(&self) -> u32 {
        self.tail[TAIL_BLOCKS as usize - 1] * BLOCK + SCAN_STEP
    }
}

/// The stock U-Boot environment, which only a return to stock writes.
pub const RESERVED: Partition = Partition {
    name: "reserved",
    offset: 0x020_0000,
    size: MIB,
};

/// The manufacturing data.  Read-only.
pub const FACTORY: Partition = Partition {
    name: "factory",
    offset: 0x030_0000,
    size: MIB / 2,
};

/// Stock's firmware version records, which a return to stock erases.
pub const FWVI: Partition = Partition {
    name: "fwvi",
    offset: 0x038_0000,
    size: MIB / 2,
};

/// The model field of the manufacturing data at the start of [`FACTORY`]:
/// text, padded with NULs, such as `MJ1`.
pub const MFD_MODEL: u32 = 0x64;
pub const MFD_MODEL_LEN: usize = 16;

pub const UBI: Partition = Partition {
    name: "ubi",
    offset: 0x040_0000,
    size: 105 * MIB,
};

/// The boot state ([`crate::store`]).
pub const BOOTENV: Partition = Partition {
    name: "bootenv",
    offset: 0x6d0_0000,
    size: MIB,
};

pub const KERNEL_A: Partition = Partition {
    name: "kernel_a",
    offset: 0x6e0_0000,
    size: 6 * MIB,
};

pub const KERNEL_B: Partition = Partition {
    name: "kernel_b",
    offset: 0x740_0000,
    size: 6 * MIB,
};

pub const RECOVERY: Partition = Partition {
    name: "recovery",
    offset: 0x7a0_0000,
    size: 6 * MIB,
};

/// The largest image for `kernel_a`, `kernel_b`, or `recovery`: the
/// partition less four blocks, for bad blocks.
pub const IMAGE_MAX: u32 = RECOVERY.size - 4 * BLOCK;

/// In flash order.
pub const PARTITIONS: [Partition; 9] = [
    LOADER, RESERVED, FACTORY, FWVI, UBI, BOOTENV, KERNEL_A, KERNEL_B, RECOVERY,
];

/// The usable bytes of a logical erase block of the UBI device in [`UBI`]:
/// a block less UBI's two headers, a page each.
pub const UBI_LEB: u32 = BLOCK - 2 * PAGE;

/// A volume of the UBI device in [`UBI`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Volume {
    pub id: u32,
    pub name: &'static str,
    /// Logical erase blocks; `None` for every block the other volumes
    /// leave.
    pub lebs: Option<u32>,
    pub is_static: bool,
}

impl Volume {
    /// The bytes reserved for the volume; `None` for the rest of the
    /// device.
    pub const fn bytes(&self) -> Option<u64> {
        match self.lebs {
            Some(n) => Some(n as u64 * UBI_LEB as u64),
            None => None,
        }
    }
}

/// Slot A's root file system.
pub const ROOTFS_A: Volume = Volume {
    id: 0,
    name: "rootfs_a",
    lebs: Some(331),
    is_static: true,
};

/// Slot B's root file system.
pub const ROOTFS_B: Volume = Volume {
    id: 1,
    name: "rootfs_b",
    lebs: Some(331),
    is_static: true,
};

/// UBIFS for nvdata: 154 logical erase blocks with UBI's default reserves
/// and no bad blocks.
pub const DATA: Volume = Volume {
    id: 2,
    name: "data",
    lebs: None,
    is_static: false,
};

/// In id order.
pub const VOLUMES: [Volume; 3] = [ROOTFS_A, ROOTFS_B, DATA];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_tile_the_flash() {
        let mut end = 0;
        for p in PARTITIONS {
            assert_eq!(p.offset, end, "{} does not follow its predecessor", p.name);
            assert!(
                p.size > 0 && p.size.is_multiple_of(BLOCK),
                "{} is not whole blocks",
                p.name
            );
            end = p.offset + p.size;
        }
        assert_eq!(end, FLASH_SIZE);
    }

    fn placed(bad: &[u32]) -> Placement {
        Placement::new(|b| bad.contains(&b)).unwrap()
    }

    #[test]
    fn places_the_blocks_without_bad_blocks() {
        let p = placed(&[]);
        assert_eq!(p.tail, [1, 2, 3]);
        assert_eq!(p.filler(), 0x7_0000);
        assert_eq!(
            (p.front_header, p.back_loader, p.back_header, p.front_loader),
            (4, 5, 6, 7)
        );
        assert_eq!((p.meet(4), p.meet(6)), (0x8_0000, 0xc_0000));
        assert_eq!(p.stock, 8);
    }

    #[test]
    fn places_around_a_bad_block() {
        let p = placed(&[2]);
        assert_eq!(p.tail, [1, 3, 4]);
        assert_eq!(p.filler(), 0x9_0000);
        assert_eq!(
            (p.front_header, p.back_loader, p.back_header, p.front_loader),
            (5, 6, 7, 8)
        );
        assert_eq!(p.stock, 9);

        let p = placed(&[4]);
        assert_eq!(p.tail, [1, 2, 3]);
        assert_eq!(p.front_header, 5);
        // The scan's step at the bad block 4 reads block 5.
        assert_eq!(p.meet(5), 0x8_0000);

        let p = placed(&[6]);
        assert_eq!((p.back_header, p.front_loader), (7, 8));
        assert_eq!(p.meet(7), 0xc_0000);

        assert_eq!(Placement::new(|b| b > 6), None);
    }

    #[test]
    fn copies_placed_around_bad_blocks_load() {
        use crate::mtd0::{copy_header, sample};
        use crate::scan::{self, State};
        extern crate std;
        use std::vec;

        for bad in [&[][..], &[1], &[3], &[4], &[5], &[6], &[7], &[8], &[2, 6]] {
            let p = placed(bad);
            let stock = sample::stock_flash(bad);
            assert_eq!(
                scan::state(&scan::boot(&stock), &p),
                State::Stock,
                "{bad:?}"
            );

            let front = sample::loader(70_001, 1);
            let (mut s, p) = sample::flipped(bad, &front);
            let boot = scan::boot(&s);
            assert_eq!(scan::state(&boot, &p), State::Front, "{bad:?}");
            assert_eq!(boot.loaded().unwrap().1, &front[..]);

            let back = sample::loader(70_001, 2);
            let device = s.read(p.front_header, BLOCK as usize).unwrap();
            let mut out = vec![0; BLOCK as usize];
            let at = p.meet(p.back_header);
            let n = copy_header(&device, at, p.back_loader * BLOCK, &back, &mut out).unwrap();
            s.write(p.back_loader * BLOCK, &back);
            s.write(p.back_header * BLOCK, &out[..n]);
            s.erase(p.front_header);
            let boot = scan::boot(&s);
            assert_eq!(scan::state(&boot, &p), State::Back, "{bad:?}");
            assert_eq!(boot.loaded().unwrap().1, &back[..]);

            s.erase(0);
            let boot = scan::boot(&s);
            if p.back_header < 8 {
                assert_eq!(scan::state(&boot, &p), State::Back, "{bad:?}");
            } else {
                // Past the boot ROM's tries, the back header leaves the boot
                // ROM no preloader while block 0 is erased.
                assert_eq!(boot.bootrom.end, scan::BootromEnd::Xmodem, "{bad:?}");
            }
        }
    }

    #[test]
    fn the_devicetree_has_the_same_partitions() {
        extern crate std;
        use std::format;

        let dts =
            include_str!("../../../kernel/files/arch/arm/boot/dts/dspg/dvf9918-poly-edge-b.dtsi");
        assert_eq!(dts.matches("partition@").count(), PARTITIONS.len());
        for p in PARTITIONS {
            let node = format!(
                "partition@{:x} {{\n\t\t\t\tlabel = \"{}\";\n\t\t\t\treg = <{:#09x} {:#09x}>;",
                p.offset, p.name, p.offset, p.size
            );
            assert!(dts.contains(&node), "{node}");
        }
    }
}
