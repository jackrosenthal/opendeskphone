//! The images boot0 starts: an A/B slot ([`odp_smol_image::slot`]), or the
//! golden image, a legacy uImage at flash 0x20000 as stock U-Boot boots it.

use lzma_turbo::{FinishMode, LZMA_ALONE_HEADER_SIZE, LzmaAloneHeader, LzmaDecoder, LzmaProps};
use odp_smol_image::slot::{HEADER_LEN, SlotHeader};
use opendeskphone_ht5xx_image::uimage;

use crate::flash;

pub use opendeskphone_ht5xx_image::{GOLDEN_OFFSET, GOLDEN_SIZE};
/// Images decompress below the allocator's heap.
pub const RAM_END: u32 = 0x8080_0000;

const CHUNK: usize = 64 * 1024;

/// What an image puts in RAM: its data, copied or LZMA-decompressed to
/// `load`.
pub struct Payload<'a> {
    pub load: u32,
    pub entry: u32,
    lzma: bool,
    data: &'a [u8],
}

pub struct Golden<'a> {
    pub name: &'a [u8],
    /// Bytes of the uImage, header included.
    pub len: usize,
    pub payload: Payload<'a>,
}

fn kseg0(addr: u32) -> u32 {
    (addr & 0x1FFF_FFFF) | 0x8000_0000
}

fn ram(load: u32) -> Result<u32, &'static str> {
    let load = kseg0(load);
    match (0x8000_1000..RAM_END).contains(&load) {
        true => Ok(load),
        false => Err("load address outside RAM"),
    }
}

/// Checks the uImage at the start of `buf`: header, CRCs, and the fields
/// boot0 relies on.
pub fn golden(buf: &[u8]) -> Result<Golden<'_>, &'static str> {
    let (h, data) = uimage::parse(buf).map_err(|e| match e {
        uimage::Error::Short => "data runs past the partition",
        uimage::Error::Magic => "no uImage",
        uimage::Error::HeaderCrc => "bad header CRC",
        uimage::Error::DataCrc => "bad data CRC",
    })?;
    if h.arch != uimage::ARCH_MIPS
        || h.kind != uimage::TYPE_KERNEL
        || !matches!(h.comp, uimage::COMP_NONE | uimage::COMP_LZMA)
    {
        return Err("not a MIPS kernel image, or not LZMA or uncompressed");
    }
    let name = &buf[32..uimage::HEADER_LEN];
    Ok(Golden {
        name: &name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())],
        len: uimage::HEADER_LEN + data.len(),
        payload: Payload {
            load: ram(h.load)?,
            entry: h.entry,
            lzma: h.comp == uimage::COMP_LZMA,
            data,
        },
    })
}

/// The payload of the slot at flash `start`, whose header
/// [`odp_smol_image::slot::choose`] checked.
pub fn slot(start: u32, header: &SlotHeader) -> Result<Payload<'static>, &'static str> {
    Ok(Payload {
        load: ram(header.load)?,
        entry: header.entry,
        lzma: header.lzma,
        data: flash::cached(start + HEADER_LEN as u32, header.len),
    })
}

/// Copies or decompresses `payload` to its load address, calling `poll`
/// between chunks.
pub fn load(payload: &Payload<'_>, poll: &mut dyn FnMut()) -> Result<usize, &'static str> {
    let room = (RAM_END - payload.load) as usize;
    let out = unsafe { core::slice::from_raw_parts_mut(payload.load as *mut u8, room) };
    if !payload.lzma {
        let out = out
            .get_mut(..payload.data.len())
            .ok_or("image does not fit in RAM")?;
        for (out, data) in out.chunks_mut(CHUNK).zip(payload.data.chunks(CHUNK)) {
            out.copy_from_slice(data);
            poll();
        }
        return Ok(out.len());
    }

    let header: &[u8; LZMA_ALONE_HEADER_SIZE] = payload
        .data
        .get(..LZMA_ALONE_HEADER_SIZE)
        .and_then(|h| h.try_into().ok())
        .ok_or("short LZMA header")?;
    let header = LzmaAloneHeader::parse(header).map_err(|_| "bad LZMA properties")?;
    let size = match header.uncompressed_size {
        Some(s) if s > room as u64 => return Err("image does not fit in RAM"),
        Some(s) => s as usize,
        None => room,
    };
    // No match can reach further back than the output's start, so a
    // dictionary larger than the output only costs RAM.
    let p = header.props;
    let dict = p.dict_size().min(size.max(4096) as u32);
    let props = LzmaProps::new(p.lc(), p.lp(), p.pb(), dict).map_err(|_| "bad LZMA properties")?;
    let mut dec = LzmaDecoder::new(props).map_err(|_| "out of memory for LZMA")?;

    let input = &payload.data[LZMA_ALONE_HEADER_SIZE..];
    let (mut read, mut written) = (0, 0);
    while written < size {
        let end = (written + CHUNK).min(size);
        let progress = dec
            .decode(&input[read..], &mut out[written..end], FinishMode::Any)
            .map_err(|_| "corrupt LZMA data")?;
        read += progress.read;
        written += progress.written;
        poll();
        if progress.written == 0 {
            if header.uncompressed_size.is_none()
                && progress.status == lzma_turbo::Status::FinishedWithMark
            {
                break;
            }
            return Err("LZMA data ends early");
        }
    }
    Ok(written)
}
