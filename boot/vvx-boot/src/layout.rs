//! The NAND layouts under Open Desk Phone, one for each flash size.
//! Offsets and sizes are bytes in the whole flash.  The geometry, `bootl1`,
//! and `loader` are the same in every layout.

use core::ops::Range;

pub use odp_boot_slots::partition::Partition;
use odp_boot_slots::policy::Slot;

pub const PAGE: u32 = 2048;
pub const OOB: u32 = 64;
pub const BLOCK: u32 = 128 * 1024;
pub const PAGES_PER_BLOCK: u32 = BLOCK / PAGE;

const KIB: u32 = 1 << 10;
const MIB: u32 = 1 << 20;

/// Blocks 0–3, `BootL1`.  Read-only.
pub const BOOTL1: Partition = Partition {
    name: "bootl1",
    offset: 0x0000_0000,
    size: 512 * KIB,
};

/// Blocks 4–15: the loader in the first good block
/// ([`crate::bootblock::block`]), then stock U-Boot's tail.
pub const LOADER: Partition = Partition {
    name: "loader",
    offset: 0x0008_0000,
    size: 1536 * KIB,
};

/// The partitions Linux gets read-only.
pub const READ_ONLY: [&str; 2] = [BOOTL1.name, "factory"];

/// A layout: Open Desk Phone's partitions, the UBI volumes, and where
/// stock keeps its factory data.
#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    pub blocks: u32,
    /// From block 16: `hwDesc`, the configuration with the device keys,
    /// and `hwVar`.  Read-only.
    pub factory: Partition,
    pub kernel_a: Partition,
    pub recovery: Partition,
    /// The boot state ([`odp_boot_slots::store`]).
    pub bootenv: Partition,
    pub kernel_b: Partition,
    pub ubi: Partition,
    /// The layout as the kernel's command line gives the layout.
    pub mtdparts: &'static str,
    /// The logical erase blocks of each root file system's volume.
    pub root_lebs: u32,
    /// `hwDesc`'s logical sector in stock's updater: the good block that
    /// many blocks from block 4, counting good blocks.
    pub hwdesc_sector: u32,
    /// `hwVar`'s logical sector, counted as [`Layout::hwdesc_sector`] is.
    pub hwvar_sector: u32,
    /// The blocks [`crate::hwdesc::find`] searches.
    pub hwdesc_search: Range<u32>,
    /// Where the factory data that never leaves the phone starts, with no
    /// bad blocks: `hwDesc`, the keys, and `hwVar`.  Backups end here.
    pub private: u32,
}

/// 256 MiB: the VVX 300, 310, 400, and 410.
pub const NAND_256M: Layout = Layout {
    blocks: 2048,
    factory: Partition {
        name: "factory",
        offset: 0x0020_0000,
        size: 6 * MIB,
    },
    kernel_a: Partition {
        name: "kernel_a",
        offset: 0x0080_0000,
        size: 8 * MIB,
    },
    recovery: Partition {
        name: "recovery",
        offset: 0x0100_0000,
        size: 16 * MIB,
    },
    bootenv: Partition {
        name: "bootenv",
        offset: 0x0200_0000,
        size: MIB,
    },
    kernel_b: Partition {
        name: "kernel_b",
        offset: 0x0210_0000,
        size: 8 * MIB,
    },
    ubi: Partition {
        name: "ubi",
        offset: 0x0290_0000,
        size: 215 * MIB,
    },
    mtdparts: "mtdparts=bcm_umi-nand:512k(bootl1)ro,1536k(loader),6m(factory)ro,8m(kernel_a),16m(recovery),1m(bootenv),8m(kernel_b),-(ubi)",
    root_lebs: 512,
    hwdesc_sector: 20,
    hwvar_sector: 22,
    hwdesc_search: 20..64,
    private: 0x0028_0000,
};

/// 128 MiB: the VVX 101, 150, and 201.
pub const NAND_128M: Layout = Layout {
    blocks: 1024,
    factory: Partition {
        name: "factory",
        offset: 0x0020_0000,
        size: 2 * MIB,
    },
    kernel_a: Partition {
        name: "kernel_a",
        offset: 0x0040_0000,
        size: 4 * MIB,
    },
    recovery: Partition {
        name: "recovery",
        offset: 0x0080_0000,
        size: 6 * MIB,
    },
    bootenv: Partition {
        name: "bootenv",
        offset: 0x00e0_0000,
        size: MIB,
    },
    kernel_b: Partition {
        name: "kernel_b",
        offset: 0x00f0_0000,
        size: 4 * MIB,
    },
    ubi: Partition {
        name: "ubi",
        offset: 0x0130_0000,
        size: 109 * MIB,
    },
    mtdparts: "mtdparts=bcm_umi-nand:512k(bootl1)ro,1536k(loader),2m(factory)ro,4m(kernel_a),6m(recovery),1m(bootenv),4m(kernel_b),-(ubi)",
    root_lebs: 372,
    hwdesc_sector: 23,
    hwvar_sector: 21,
    hwdesc_search: 23..32,
    private: 0x002a_0000,
};

/// Every layout.
pub const LAYOUTS: [&Layout; 2] = [&NAND_256M, &NAND_128M];

impl Layout {
    /// The layout of a flash of `blocks` blocks.
    pub fn for_blocks(blocks: u32) -> Option<&'static Layout> {
        LAYOUTS.into_iter().find(|l| l.blocks == blocks)
    }

    pub const fn size(&self) -> u32 {
        self.blocks * BLOCK
    }

    /// In flash order.
    pub const fn partitions(&self) -> [Partition; 8] {
        [
            BOOTL1,
            LOADER,
            self.factory,
            self.kernel_a,
            self.recovery,
            self.bootenv,
            self.kernel_b,
            self.ubi,
        ]
    }

    pub const fn kernel(&self, slot: Slot) -> Partition {
        match slot {
            Slot::A => self.kernel_a,
            Slot::B => self.kernel_b,
        }
    }

    /// The largest image for `kernel_a` or `kernel_b`: the partition less
    /// four blocks, for bad blocks.
    pub const fn image_max(&self) -> u32 {
        self.kernel_a.size - 4 * BLOCK
    }

    /// The two copies of the recovery program, a half of `recovery` each.
    pub const fn recovery_copies(&self) -> [Partition; 2] {
        let first = Partition {
            size: self.recovery.size / 2,
            ..self.recovery
        };
        [first, self.recovery.second_half()]
    }

    /// The largest image for a copy in `recovery`, by the same rule.
    pub const fn recovery_image_max(&self) -> u32 {
        self.recovery.size / 2 - 4 * BLOCK
    }

    /// The blocks that Linux's UBI keeps for bad blocks: its default of 20
    /// per 1024 of the whole flash.
    pub const fn ubi_reserve(&self) -> u32 {
        20 * self.blocks / 1024
    }

    /// The logical erase blocks of the UBI device in `ubi` with no bad
    /// blocks: the blocks less UBI's layout volume, wear-leveling, and
    /// atomic change blocks, and [`Layout::ubi_reserve`].
    pub const fn ubi_lebs(&self) -> u32 {
        self.ubi.size / BLOCK - 4 - self.ubi_reserve()
    }

    /// Slot `slot`'s root file system.
    pub const fn rootfs(&self, slot: Slot) -> Volume {
        let (id, name) = match slot {
            Slot::A => (0, "rootfs_a"),
            Slot::B => (1, "rootfs_b"),
        };
        Volume {
            id,
            name,
            lebs: Some(self.root_lebs),
            is_static: true,
        }
    }

    /// In id order.
    pub const fn volumes(&self) -> [Volume; 3] {
        [self.rootfs(Slot::A), self.rootfs(Slot::B), DATA]
    }
}

/// The usable bytes of a logical erase block of the UBI device in `ubi`:
/// a block less UBI's two headers, a page each.
pub const UBI_LEB: u32 = BLOCK - 2 * PAGE;

/// A volume of the UBI device in `ubi`.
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

/// UBIFS for nvdata.
pub const DATA: Volume = Volume {
    id: 2,
    name: "data",
    lebs: None,
    is_static: false,
};

#[cfg(test)]
mod tests {
    extern crate std;

    use std::format;
    use std::string::String;
    use std::vec::Vec;

    use super::*;

    #[test]
    fn partitions_tile_the_flash() {
        for l in LAYOUTS {
            let mut end = 0;
            for p in l.partitions() {
                assert_eq!(p.offset, end, "{} does not follow its predecessor", p.name);
                assert!(
                    p.size > 0 && p.size.is_multiple_of(BLOCK),
                    "{} is not whole blocks",
                    p.name
                );
                end = p.offset + p.size;
            }
            assert_eq!(end, l.size());
        }
    }

    #[test]
    fn mtdparts_matches_the_table() {
        for l in LAYOUTS {
            let size = |p: &Partition| match p.size {
                s if p.offset + s == l.size() => String::from("-"),
                s if s.is_multiple_of(MIB) => format!("{}m", s / MIB),
                s => format!("{}k", s / KIB),
            };
            let parts: Vec<String> = l
                .partitions()
                .iter()
                .map(|p| {
                    let ro = if READ_ONLY.contains(&p.name) {
                        "ro"
                    } else {
                        ""
                    };
                    format!("{}({}){ro}", size(p), p.name)
                })
                .collect();
            assert_eq!(
                l.mtdparts,
                format!("mtdparts=bcm_umi-nand:{}", parts.join(","))
            );
        }
    }

    #[test]
    fn data_keeps_the_rest() {
        for (l, data) in [(&NAND_256M, 652), (&NAND_128M, 104)] {
            let fixed: u32 = l.volumes().iter().filter_map(|v| v.lebs).sum();
            assert_eq!(l.ubi_lebs() - fixed, data);
        }
    }
}
