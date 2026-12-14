//! The flash layouts of the tests: small D-series partitions, and the
//! Edge B's partitions with the device's geometry and a UBI device on `ubi`.

use opendeskphone_hal::UbiVolumeInfo;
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

/// The Edge B's UBI device's logical erase blocks with UBI's default
/// reserves; the `ubi` partition here has fewer blocks.
const EDGE_B_UBI_LEBS: u64 = 816;

pub fn new() -> MemNand {
    MemNand::with_layout(PAGE, BLOCK, &PARTS, Vec::new())
}

/// Fewer blocks in each partition but `loader`, `reserved`, and `fwvi`,
/// with out-of-band bytes as the device's NAND controller programs them.
/// `ubi` holds the layout's UBI device, attached.
pub fn edge_b() -> MemNand {
    use odp_edge_b_boot::layout::{
        BLOCK, BOOTENV, FACTORY, FWVI, KERNEL_A, KERNEL_B, LOADER, PAGE, RECOVERY, RESERVED, UBI,
        UBI_LEB, VOLUMES,
    };
    use odp_edge_b_boot::scan::{OOB, program_oob};
    let parts = [
        (LOADER.name, LOADER.size / BLOCK),
        (RESERVED.name, RESERVED.size / BLOCK),
        (FACTORY.name, 1),
        (FWVI.name, FWVI.size / BLOCK),
        (UBI.name, 4),
        (BOOTENV.name, 8),
        (KERNEL_A.name, 6),
        (KERNEL_B.name, 6),
        (RECOVERY.name, 6),
    ];
    let leb = u64::from(UBI_LEB);
    let fixed: u64 = VOLUMES.iter().filter_map(|v| v.bytes()).sum();
    let vols = VOLUMES
        .iter()
        .map(|v| UbiVolumeInfo {
            id: v.id,
            name: v.name.into(),
            size: v.bytes().unwrap_or(EDGE_B_UBI_LEBS * leb - fixed),
            is_static: v.is_static,
        })
        .collect();
    MemNand::with_layout(PAGE, BLOCK, &parts, vols)
        .with_oob(OOB as u32, program_oob)
        .with_ubi(UBI.name, leb, EDGE_B_UBI_LEBS)
}
