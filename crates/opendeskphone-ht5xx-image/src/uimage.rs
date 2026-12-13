//! Legacy U-Boot images, the format stock U-Boot 1.1.3 boots from the core
//! partition, and the LZMA kernel images the bundles carry.

pub use odp_boot0::uimage::*;

#[cfg(feature = "std")]
use crate::CRC32;

/// An LZMA "alone" stream as the stock kernel's: lc 1, lp 2, pb 2
/// (properties byte 0x6D), an 8 MiB dictionary, and the uncompressed size
/// in the header.  The stream also ends with an end marker; a decoder
/// that knows the size stops before reading the marker.
#[cfg(feature = "std")]
pub fn lzma(raw: &[u8]) -> std::vec::Vec<u8> {
    use liblzma::stream::{Action, LzmaOptions, Status, Stream};
    let mut opts = LzmaOptions::new_preset(9 | liblzma::stream::PRESET_EXTREME).unwrap();
    opts.dict_size(0x80_0000)
        .literal_context_bits(1)
        .literal_position_bits(2)
        .position_bits(2);
    let mut s = Stream::new_lzma_encoder(&opts).unwrap();
    let mut out = std::vec::Vec::with_capacity(raw.len() + 1024);
    let mut input = raw;
    loop {
        if out.capacity() - out.len() < 4096 {
            out.reserve(64 * 1024);
        }
        let before = s.total_in();
        let status = s.process_vec(input, &mut out, Action::Finish).unwrap();
        input = &input[(s.total_in() - before) as usize..];
        if status == Status::StreamEnd {
            break;
        }
    }
    out[5..13].copy_from_slice(&(raw.len() as u64).to_le_bytes());
    out
}

/// A kernel uImage of `raw`, LZMA-compressed, with the stock kernel's
/// header fields.  `time` is the image's timestamp (`SOURCE_DATE_EPOCH`).
#[cfg(feature = "std")]
pub fn wrap_lzma(raw: &[u8], load: u32, entry: u32, name: &str, time: u32) -> std::vec::Vec<u8> {
    let data = lzma(raw);
    let mut n = [0; NAME_LEN];
    let len = name.len().min(NAME_LEN - 1);
    n[..len].copy_from_slice(&name.as_bytes()[..len]);
    let h = Header {
        time,
        size: data.len() as u32,
        load,
        entry,
        data_crc: CRC32.checksum(&data),
        os: OS_LINUX,
        arch: ARCH_MIPS,
        kind: TYPE_KERNEL,
        comp: COMP_LZMA,
        name: n,
    };
    let mut out = h.to_bytes().to_vec();
    out.extend_from_slice(&data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lzma_round_trip_with_stock_properties() {
        let raw: std::vec::Vec<u8> = (0..100_000u32).map(|i| (i * 7 / 13) as u8).collect();
        let image = wrap_lzma(&raw, 0x2000, 0x8000_2000, "odp-smol 1.0.99.1", 1);
        let (h, data) = parse(&image).unwrap();
        assert_eq!((h.load, h.entry, h.comp), (0x2000, 0x8000_2000, COMP_LZMA));
        assert_eq!(h.name(), b"odp-smol 1.0.99.1");
        assert_eq!(data[0], 0x6D);
        assert_eq!(&data[1..5], &0x80_0000u32.to_le_bytes());
        assert_eq!(&data[5..13], &(raw.len() as u64).to_le_bytes());

        let mut d = liblzma::stream::Stream::new_lzma_decoder(u64::MAX).unwrap();
        let mut out = std::vec::Vec::with_capacity(raw.len() + 16);
        d.process_vec(data, &mut out, liblzma::stream::Action::Finish)
            .unwrap();
        assert_eq!(out, raw);

        let mut bad = image.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(parse(&bad), Err(Error::DataCrc));
    }
}
