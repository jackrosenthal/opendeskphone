//! The images boot0 starts: an A/B slot ([`odp_smol_image::slot`]), or the
//! golden image.

use lzma_turbo::{FinishMode, LZMA_ALONE_HEADER_SIZE, LzmaAloneHeader, LzmaDecoder, LzmaProps};
use odp_smol_image::slot::{HEADER_LEN, SlotHeader};

use crate::Board;

const CHUNK: usize = 64 * 1024;

/// What an image puts in RAM: its data, copied or LZMA-decompressed to
/// `load`.
pub struct Payload<'a> {
    pub load: u32,
    pub entry: u32,
    /// LZMA-alone data, else uncompressed.
    pub lzma: bool,
    pub data: &'a [u8],
}

pub struct Golden<'a> {
    pub name: &'a [u8],
    /// Bytes of the image, header included.
    pub len: usize,
    pub payload: Payload<'a>,
}

fn ram<B: Board>(load: u32) -> Result<u32, &'static str> {
    let load = B::load_address(load);
    match B::RAM.contains(&load) {
        true => Ok(load),
        false => Err("load address outside RAM"),
    }
}

/// The golden image at the start of `buf`, which the board checked.
pub fn golden<B: Board>(buf: &[u8]) -> Result<Golden<'_>, &'static str> {
    let mut image = B::golden(buf)?;
    image.payload.load = ram::<B>(image.payload.load)?;
    Ok(image)
}

/// The payload of the slot at flash `start`, whose header
/// [`odp_smol_image::slot::choose`] checked.
pub fn slot<B: Board>(start: u32, header: &SlotHeader) -> Result<Payload<'static>, &'static str> {
    Ok(Payload {
        load: ram::<B>(header.load)?,
        entry: header.entry,
        lzma: header.lzma,
        data: B::flash(start + HEADER_LEN as u32, header.len),
    })
}

/// Copies or decompresses `payload` to its load address, calling `poll`
/// between chunks.
pub fn load<B: Board>(
    payload: &Payload<'_>,
    poll: &mut dyn FnMut(),
) -> Result<usize, &'static str> {
    let room = (B::RAM.end - payload.load) as usize;
    // SAFETY: `ram` checked the load address; boot0 stays out of `B::RAM`.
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
