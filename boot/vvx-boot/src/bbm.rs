//! `BootL1`'s bad block rule, which the loader, the migration, and ODP's
//! kernel share: a block is bad when OOB byte 0 of any page in
//! [`BBM_PAGES`] is not `0xff`.

/// The pages of a block whose OOB byte 0 marks the block bad.
pub const BBM_PAGES: [u32; 3] = [0, 1, 63];

/// Whether a block is bad, from OOB byte 0 of each page in [`BBM_PAGES`].
pub fn is_bad(markers: [u8; 3]) -> bool {
    markers.iter().any(|&m| m != 0xff)
}
