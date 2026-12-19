//! The flash layouts of the tests: small D-series partitions, and the
//! Edge B's partitions with the device's geometry and a UBI device on `ubi`;
//! and what the Edge B's tests put in them.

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
    edge_b_with_ubi(4)
}

/// [`edge_b`], with `ubi` at its full size.
pub fn edge_b_full_ubi() -> MemNand {
    use odp_edge_b_boot::layout::{BLOCK, UBI};
    edge_b_with_ubi(UBI.size / BLOCK)
}

fn edge_b_with_ubi(ubi_blocks: u32) -> MemNand {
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
        (UBI.name, ubi_blocks),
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

/// Puts `flash` in an Edge B's mtd0, and in the boot state the bad blocks
/// that the migration placed the copies from.
pub fn put_mtd0(nand: &MemNand, flash: &odp_edge_b_boot::scan::Snapshot) {
    use odp_edge_b_boot::layout::{BOOTENV, LOADER, MTD0_BLOCKS};
    use odp_edge_b_boot::store;
    use opendeskphone_hal::{Mtd, MtdFlash};
    for (n, page) in flash.pages().iter().enumerate() {
        nand.set_raw_page(LOADER.name, n, &page.0);
    }
    for b in 0..MTD0_BLOCKS {
        if flash.block(b)[0].bad_mark() {
            nand.set_bad(LOADER.name, b as usize);
        }
    }
    if let Some(p) = flash.placement() {
        let mut nand = nand.clone();
        let mut part = nand.open(BOOTENV.name).unwrap();
        let mut flash = MtdFlash(part.as_mut());
        let mut loaded = store::load(&mut flash);
        let mut env = loaded.env.clone().expect("a boot state");
        store::set_bad(&mut env, p.bad).unwrap();
        store::save(&mut flash, &mut loaded, &env).unwrap();
    }
}

/// An Edge B's mtd0, as [`put_mtd0`] takes it.
pub fn mtd0(nand: &MemNand) -> odp_edge_b_boot::scan::Snapshot {
    use odp_edge_b_boot::layout::{LOADER, PAGE};
    let raw: Vec<u8> = (0..(LOADER.size / PAGE) as usize)
        .flat_map(|n| nand.raw_page(LOADER.name, n))
        .collect();
    odp_edge_b_boot::scan::Snapshot::from_raw(&raw)
}

/// A stock firmware file whose boot part holds
/// [`odp_edge_b_boot::mtd0::sample::stock_loader`].
pub fn stock_file() -> Vec<u8> {
    use crate::edge_b::stockfw::sample as s;
    s::file(&s::boot(), &s::ubifs(3), &s::obifs())
}
