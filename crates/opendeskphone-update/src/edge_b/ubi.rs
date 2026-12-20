//! The Edge B's UBI volumes.

use odp_edge_b_boot::Slot;
use odp_edge_b_boot::layout::{ROOTFS_A, ROOTFS_B, Volume};
#[cfg(test)]
use {crate::error::Result, opendeskphone_hal::Mtd, opendeskphone_state::UpdatePhase};

pub(crate) const fn rootfs(slot: Slot) -> Volume {
    match slot {
        Slot::A => ROOTFS_A,
        Slot::B => ROOTFS_B,
    }
}

/// [`crate::slots::ubi::prepare`] with the Edge B's volumes.
#[cfg(test)]
pub(crate) fn prepare(mtd: &mut dyn Mtd, phase: &mut dyn FnMut(UpdatePhase)) -> Result<bool> {
    crate::slots::ubi::prepare(mtd, &super::LAYOUT.volumes, phase)
}
