//! The kernel image that U-Boot loads from a bank: `/uImage` in the bank's
//! volume `rootfs`.

use core::fmt;
#[cfg(feature = "std")]
use std::io::{Read, Write};

use odp_boot0::uimage::{ARCH_ARM, COMP_NONE, HEADER_LEN, Header, NAME_LEN, OS_LINUX, TYPE_KERNEL};

use crate::CRC32;
#[cfg(feature = "std")]
use crate::Error;

/// The most bytes of a `uImage`, the header included, that stay below the
/// boot logo's frame buffer when U-Boot loads the file.
pub const MAX_LEN: usize = 14 << 20;

/// Where U-Boot copies the payload to, and starts it.
const LOAD: u32 = 0x0200_8000;

/// Why no `uImage` can be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfit {
    Unaligned,
    /// The payload has so many bytes.
    TooLarge(usize),
}

impl fmt::Display for Unfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unfit::Unaligned => {
                f.write_str("the stub's or the kernel's length is not a multiple of 8")
            }
            Unfit::TooLarge(size) => write!(
                f,
                "the stub, the kernel, and the device tree have {size} bytes, and U-Boot takes {}",
                MAX_LEN - HEADER_LEN
            ),
        }
    }
}

/// The header of the `uImage` whose payload is `parts`: the entry stub
/// (`boot/t5x-stub`), the zImage, and the device tree.  `version` goes in the
/// image's name.
pub fn header(parts: [&[u8]; 3], version: &str) -> Result<Header, Unfit> {
    // The stub starts the kernel right after the stub, and the kernel finds
    // the device tree right after the zImage, and takes the device tree in
    // place, at a multiple of 8.
    if parts[..2].iter().any(|p| p.len() % 8 != 0) {
        return Err(Unfit::Unaligned);
    }
    let size = parts.iter().map(|p| p.len()).sum::<usize>();
    if size > MAX_LEN - HEADER_LEN {
        return Err(Unfit::TooLarge(size));
    }
    let mut crc = CRC32.digest();
    parts.iter().for_each(|p| crc.update(p));
    let mut name = [0; NAME_LEN];
    let title = "Open Desk Phone ".bytes().chain(version.bytes());
    // The last byte stays 0.
    for (to, from) in name[..NAME_LEN - 1].iter_mut().zip(title) {
        *to = from;
    }
    Ok(Header {
        time: 0,
        size: size as u32,
        load: LOAD,
        entry: LOAD,
        data_crc: crc.finalize(),
        os: OS_LINUX,
        arch: ARCH_ARM,
        kind: TYPE_KERNEL,
        comp: COMP_NONE,
        name,
    })
}

/// Writes the `uImage` of `stub`, `zimage`, and `dtb` as [`header`] describes.
/// An image above [`MAX_LEN`] is an error, before the first byte is written.
#[cfg(feature = "std")]
pub fn write(
    out: &mut dyn Write,
    stub: &[u8],
    zimage: &[u8],
    dtb: &[u8],
    version: &str,
) -> Result<(), Error> {
    let parts = [stub, zimage, dtb];
    let header = header(parts, version).map_err(|e| Error::Invalid(e.to_string()))?;
    out.write_all(&header.to_bytes())?;
    for part in parts {
        out.write_all(part)?;
    }
    Ok(())
}

/// Checks that U-Boot takes the `uImage` that `image` reads: stock's or Open
/// Desk Phone's.
#[cfg(feature = "std")]
pub fn check(image: &mut dyn Read) -> Result<(), Error> {
    let invalid = |e: odp_boot0::uimage::Error| Error::Invalid(e.to_string());
    let mut head = [0; HEADER_LEN];
    image.read_exact(&mut head)?;
    let header = Header::parse(&head).map_err(invalid)?;
    let mut data = image.take(header.size.into());
    let mut crc = CRC32.digest();
    let mut buf = vec![0; 64 << 10];
    let mut size = 0;
    loop {
        let n = data.read(&mut buf)?;
        if n == 0 {
            break;
        }
        crc.update(&buf[..n]);
        size += n;
    }
    if size != header.size as usize {
        return Err(invalid(odp_boot0::uimage::Error::Short));
    }
    if crc.finalize() != header.data_crc {
        return Err(invalid(odp_boot0::uimage::Error::DataCrc));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use odp_boot0::uimage::parse;

    #[test]
    fn stub_then_kernel_then_device_tree() {
        let mut image = Vec::new();
        write(&mut image, b"the stub", b"a zImage", b"dtb", "3.5.0").unwrap();
        let (header, data) = parse(&image).unwrap();
        assert_eq!(data, b"the stuba zImagedtb");
        assert_eq!(header.name(), b"Open Desk Phone 3.5.0");
    }

    #[test]
    fn checks_the_header_and_the_data() {
        let mut image = Vec::new();
        write(&mut image, b"the stub", b"a zImage", b"dtb", "3.5.0").unwrap();
        check(&mut &image[..]).unwrap();
        assert!(check(&mut &image[..image.len() - 1]).is_err());
        for at in [40, HEADER_LEN + 1] {
            let mut image = image.clone();
            image[at] ^= 1;
            assert!(check(&mut &image[..]).is_err(), "{at}");
        }
    }

    #[test]
    fn size_limit() {
        let kernel = vec![0; MAX_LEN - HEADER_LEN - 16];
        let mut image = Vec::new();
        write(&mut image, b"the stub", &kernel, &[0; 8], "3.5.0").unwrap();
        assert_eq!(image.len(), MAX_LEN);

        let mut image = Vec::new();
        assert!(write(&mut image, b"the stub", &kernel, &[0; 9], "3.5.0").is_err());
        assert!(image.is_empty());
    }

    #[test]
    fn alignment() {
        let mut image = Vec::new();
        assert!(write(&mut image, b"stub", b"a zImage", b"dtb", "3.5.0").is_err());
        assert!(write(&mut image, b"the stub", b"zImage", b"dtb", "3.5.0").is_err());
        assert!(image.is_empty());
    }
}
