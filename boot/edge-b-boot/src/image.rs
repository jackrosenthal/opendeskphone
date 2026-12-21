//! The images the loader starts ([`odp_boot_slots::image`]), in the Edge
//! B's RAM.

use core::convert::Infallible;
use core::ops::Range;

pub use odp_boot_slots::image::{Error, HEADER_LEN, Header, Kind, Ram, uimage};

use crate::layout::Partition;
use crate::nand::Nand;

/// Where a kernel's data may lie: the first 16 MiB of SDRAM bank 1.
pub const KERNEL_RAM: Range<u32> = 0xcc00_0000..0xcd00_0000;
/// Where the loader holds an image while checking the image.  A standalone
/// program's data lies in the buffer too, and the loader moves the data
/// into place there.
pub const BUFFER: Range<u32> = 0xcd00_0000..0xcda0_0000;
pub const RAM: Ram = Ram {
    kernel: KERNEL_RAM,
    buffer: BUFFER,
};

/// [`odp_boot_slots::image::kind`] in [`RAM`].
pub fn kind(h: &Header) -> Option<Kind> {
    odp_boot_slots::image::kind(&RAM, h)
}

/// [`odp_boot_slots::image::check_header`] in [`RAM`].
pub fn check_header(head: &[u8], len: u64) -> Result<(Header, Kind), Error<Infallible>> {
    odp_boot_slots::image::check_header(&RAM, head, len)
}

/// [`odp_boot_slots::image::read`] in [`RAM`].
pub fn read<N: Nand>(
    nand: &mut N,
    part: &Partition,
    buf: &mut [u8],
) -> Result<(Header, Kind), Error<N::Error>> {
    odp_boot_slots::image::read(&RAM, nand, part, buf)
}
