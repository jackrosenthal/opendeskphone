//! LZMA "alone" streams, the cipher 1 of blocks: the stock `rfs` block holds
//! one, with a UBI image in it.

use alloc::string::ToString;
use alloc::vec::Vec;
use core::fmt;

use lzma_rust2::LzmaReader;

use crate::rom::Error;

#[cfg(not(feature = "std"))]
use lzma_rust2::Read;
#[cfg(feature = "std")]
use std::io::Read;

/// The header of a stream: a properties byte, the dictionary size, and the
/// uncompressed size, the last two little-endian.
pub const HEADER_LEN: usize = 13;
/// The dictionary the stock `rfs` stream is compressed with.  Its
/// properties byte, 0x5d, is LZMA's default: lc 3, lp 0, pb 2.
pub const DICT_SIZE: u32 = 0x4_0000;
/// What the dictionary and the probability model of a stream may take, in
/// KiB, when this crate decodes one: enough for the 8 MiB that LZMA tools use
/// by default, on a phone with 64 MiB of RAM.
pub const MEM_LIMIT_KB: u32 = 9 * 1024;
const CHUNK: usize = 16 * 1024;

/// The uncompressed size the stream in `data` declares, or `None` when it
/// says the size is unknown.
pub fn unpack_size(data: &[u8]) -> Result<Option<u64>, Error> {
    let h = data
        .get(..HEADER_LEN)
        .ok_or_else(|| Error::Lzma("the stream is shorter than its header".to_string()))?;
    let size = u64::from_le_bytes(h[5..13].try_into().unwrap());
    Ok((size != u64::MAX).then_some(size))
}

/// Decompresses a stream in memory in parts.
pub struct Reader<'a>(LzmaReader<&'a [u8]>);

impl<'a> Reader<'a> {
    /// A stream whose dictionary and probability model need more than
    /// `limit_kb` KiB is an error.
    pub fn new(data: &'a [u8], limit_kb: u32) -> Result<Reader<'a>, Error> {
        LzmaReader::new_mem_limit(data, limit_kb, None)
            .map(Reader)
            .map_err(lzma)
    }

    /// Fills `buf`, or its start with what is left, and returns the length.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        let mut len = 0;
        while len < buf.len() {
            match self.0.read(&mut buf[len..]).map_err(lzma)? {
                0 => break,
                n => len += n,
            }
        }
        Ok(len)
    }
}

/// Decompresses the stream in `data`.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, Error> {
    // The header may promise more than the data holds.
    let reserve = unpack_size(data)?.unwrap_or(0).min(1 << 26) as usize;
    drain(Vec::with_capacity(reserve), data)
}

fn drain(mut out: Vec<u8>, data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut reader = Reader::new(data, MEM_LIMIT_KB)?;
    let mut buf = [0u8; CHUNK];
    loop {
        let n = reader.read(&mut buf)?;
        out.extend_from_slice(&buf[..n]);
        if n < CHUNK {
            return Ok(out);
        }
    }
}

/// Compresses `data` into a stream with the stock `rfs` stream's properties.
#[cfg(feature = "std")]
pub fn compress(data: &[u8]) -> Result<Vec<u8>, Error> {
    use lzma_rust2::{LzmaOptions, LzmaWriter};
    use std::io::Write;

    let mut options = LzmaOptions::with_preset(9);
    options.dict_size = DICT_SIZE;
    let mut writer =
        LzmaWriter::new_use_header(Vec::new(), &options, Some(data.len() as u64)).map_err(lzma)?;
    writer.write_all(data).map_err(lzma)?;
    writer.finish().map_err(lzma)
}

/// The error of the LZMA decoder, which has no message without `std`.
#[cfg(feature = "std")]
fn lzma(e: impl fmt::Display) -> Error {
    Error::Lzma(e.to_string())
}

#[cfg(not(feature = "std"))]
fn lzma(e: impl fmt::Debug) -> Error {
    Error::Lzma(alloc::format!("{e:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Hello, world!", as the `lzma-rust2` documentation's example holds it.
    const HELLO: &[u8] = &[
        93, 0, 0, 128, 0, 255, 255, 255, 255, 255, 255, 255, 255, 0, 36, 25, 73, 152, 111, 22, 2,
        140, 232, 230, 91, 177, 71, 198, 206, 183, 99, 255, 255, 60, 172, 0, 0,
    ];

    #[test]
    fn decodes_a_known_stream() {
        assert_eq!(unpack_size(HELLO).unwrap(), None);
        assert_eq!(decompress(HELLO).unwrap(), b"Hello, world!".as_slice());
        assert_eq!(
            decompress(&HELLO[..10]).unwrap_err().to_string(),
            "LZMA: the stream is shorter than its header"
        );
        let mut large = HELLO.to_vec();
        large[1..5].copy_from_slice(&(16u32 << 20).to_le_bytes());
        assert!(decompress(&large).is_err());
    }

    #[test]
    #[cfg(feature = "std")]
    fn compresses_with_the_stock_properties() {
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 1000 / 300) as u8).collect();
        let stream = compress(&data).unwrap();
        assert_eq!(stream[0], 0x5d);
        assert_eq!(&stream[1..5], &DICT_SIZE.to_le_bytes());
        assert_eq!(unpack_size(&stream).unwrap(), Some(data.len() as u64));
        assert!(stream.len() < 1000);
        assert_eq!(decompress(&stream).unwrap(), data);
        assert_eq!(decompress(&compress(b"").unwrap()).unwrap(), b"".as_slice());
    }
}
