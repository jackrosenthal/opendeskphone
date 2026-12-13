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

/// The stock header, the stock preloader, and the loader, all in block 0.
pub const LOADER: Partition = Partition {
    name: "loader",
    offset: 0x000_0000,
    size: 2 * MIB,
};

/// The stock U-Boot environment, left as is.
pub const RESERVED: Partition = Partition {
    name: "reserved",
    offset: 0x020_0000,
    size: MIB,
};

/// Read-only.
pub const FACTORY: Partition = Partition {
    name: "factory",
    offset: 0x030_0000,
    size: MIB,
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
pub const PARTITIONS: [Partition; 8] = [
    LOADER, RESERVED, FACTORY, UBI, BOOTENV, KERNEL_A, KERNEL_B, RECOVERY,
];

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
