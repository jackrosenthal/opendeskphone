//! The flash layouts of the tests: small D-series partitions, and the
//! Edge B's partitions with the device's geometry.

pub use opendeskphone_hal::memnand::MemNand;

pub const PAGE: u32 = 512;
pub const BLOCK: u32 = 4096;

/// Stock partition order, so that `root0` is mtd6 and `root1` mtd7.
pub const PARTS: [(&str, u32); 9] = [
    ("boot1", 1),
    ("boot2", 1),
    ("ctrl", 4),
    ("nvdata", 1),
    ("k0", 6),
    ("k1", 6),
    ("root0", 10),
    ("root1", 10),
    ("userdata", 1),
];

pub fn new() -> MemNand {
    MemNand::with_layout(PAGE, BLOCK, &PARTS, &[])
}

/// Fewer blocks in each partition, and the root file system volumes in
/// place of `ubi`.
pub fn edge_b() -> MemNand {
    use odp_edge_b_boot::layout::{
        BLOCK, BOOTENV, FACTORY, KERNEL_A, KERNEL_B, LOADER, PAGE, RECOVERY,
    };
    let parts = [
        (LOADER.name, 2),
        (FACTORY.name, 1),
        (BOOTENV.name, 8),
        (KERNEL_A.name, 6),
        (KERNEL_B.name, 6),
        (RECOVERY.name, 6),
    ];
    MemNand::with_layout(PAGE, BLOCK, &parts, &[("rootfs_a", 6), ("rootfs_b", 6)])
}
