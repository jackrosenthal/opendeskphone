//! The flash through stock's partitions, by offset in the whole flash, and
//! Open Desk Phone's partitions as windows into them.

use std::ops::Range;

use odp_vvx_boot::layout::{BLOCK, PAGE, Partition};
use odp_vvx_boot::stock::{self, Element};
use opendeskphone_hal::{self as hal, HalError, Mtd, MtdInfo, MtdPartition, Result};

/// Stock's partitions, open.
pub struct Flash {
    parts: Vec<(Partition, MtdInfo, Box<dyn MtdPartition>)>,
}

impl Flash {
    /// Opens stock's partitions, which must be those of one of
    /// [`stock::LAYOUTS`] with the flash's geometry.  Answers the layout.
    pub fn open(mtd: &mut dyn Mtd) -> std::result::Result<(Flash, &'static stock::Layout), String> {
        let mut kernel = mtd.partitions().map_err(|e| e.to_string())?;
        kernel.sort_by_key(|p| p.index);
        let layout = stock::LAYOUTS
            .into_iter()
            .find(|l| {
                kernel.len() == l.partitions.len()
                    && kernel
                        .iter()
                        .zip(l.partitions)
                        .enumerate()
                        .all(|(i, (k, p))| {
                            k.index == i as u32 && k.name == p.name && k.size == u64::from(p.size)
                        })
            })
            .ok_or_else(|| {
                let table: Vec<String> = kernel
                    .iter()
                    .map(|p| format!("mtd{} {} of {:#x} bytes", p.index, p.name, p.size))
                    .collect();
                format!(
                    "the kernel's partitions ({}) are no stock VVX layout",
                    table.join(", ")
                )
            })?;
        let mut parts = Vec::new();
        for &want in layout.partitions {
            let part = mtd.open(want.name).map_err(|e| e.to_string())?;
            let got = part.info();
            if got.erase_size != BLOCK || got.write_size != PAGE || got.oob_size != 64 {
                return Err(format!(
                    "{} has {}-byte blocks, {}-byte pages, and {} out-of-band bytes, not {BLOCK}, \
                     {PAGE}, and 64",
                    want.name, got.erase_size, got.write_size, got.oob_size
                ));
            }
            parts.push((want, got.clone(), part));
        }
        Ok((Flash { parts }, layout))
    }

    /// The partition that holds `block`, its index, and the block's offset
    /// in it.
    pub fn locate(&self, block: u32) -> Result<(u32, u64)> {
        let offset = block * BLOCK;
        self.parts
            .iter()
            .find(|(p, ..)| (p.offset..p.offset + p.size).contains(&offset))
            .map(|(p, info, _)| (info.index, u64::from(offset - p.offset)))
            .ok_or_else(|| HalError::Invalid(format!("block {block} lies outside the flash")))
    }

    pub fn part(&mut self, which: &Partition) -> &mut dyn MtdPartition {
        let (_, _, p) = self
            .parts
            .iter_mut()
            .find(|(p, ..)| p.name == which.name)
            .expect("one of stock's partitions");
        p.as_mut()
    }

    /// Whether the kernel reports `block` bad.
    pub fn is_bad(&mut self, block: u32) -> Result<bool> {
        let (index, offset) = self.locate(block)?;
        self.parts[index as usize].2.is_bad(offset)
    }

    /// Reads `buf.len()` bytes at `offset` in the whole flash, within one
    /// partition.
    pub fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<()> {
        let (index, rel) = self.locate(offset / BLOCK)?;
        let part = &mut self.parts[index as usize].2;
        part.read(rel + u64::from(offset % BLOCK), buf)
    }
}

/// `part` of Open Desk Phone's layout, through the stock partitions that
/// hold it.  Refuses to mark blocks bad.
pub struct Window<'a> {
    flash: &'a mut Flash,
    start: u32,
    info: MtdInfo,
}

impl<'a> Window<'a> {
    pub fn new(flash: &'a mut Flash, part: &Partition) -> Window<'a> {
        let info = MtdInfo {
            name: part.name.into(),
            size: part.size.into(),
            ..flash.parts[0].1.clone()
        };
        Window {
            flash,
            start: part.offset,
            info,
        }
    }

    /// Runs `op` on each piece of the `len` bytes at `offset` that lies in
    /// one stock partition, with the piece's offset there and its range in
    /// the bytes.
    fn each(
        &mut self,
        offset: u64,
        len: usize,
        mut op: impl FnMut(&mut dyn MtdPartition, u64, Range<usize>) -> Result<()>,
    ) -> Result<()> {
        if offset
            .checked_add(len as u64)
            .is_none_or(|end| end > self.info.size)
        {
            return Err(HalError::Invalid(format!(
                "{len} bytes at {offset:#x} lie outside {}",
                self.info.name
            )));
        }
        let mut done = 0;
        while done < len.max(1) {
            let at = u64::from(self.start) + offset + done as u64;
            let (index, rel) = self.flash.locate((at / u64::from(BLOCK)) as u32)?;
            let (p, _, part) = &mut self.flash.parts[index as usize];
            let rel = rel + at % u64::from(BLOCK);
            let n = (len - done).min((u64::from(p.size) - rel) as usize);
            op(part.as_mut(), rel, done..done + n)?;
            done += n.max(1);
        }
        Ok(())
    }
}

impl MtdPartition for Window<'_> {
    fn info(&self) -> &MtdInfo {
        &self.info
    }

    fn is_bad(&mut self, offset: u64) -> Result<bool> {
        let mut bad = false;
        self.each(offset, 0, |p, at, _| {
            bad = p.is_bad(at)?;
            Ok(())
        })?;
        Ok(bad)
    }

    fn erase(&mut self, offset: u64) -> Result<()> {
        let len = self.info.erase_size as usize;
        self.each(offset, len, |p, at, _| p.erase(at))
    }

    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.each(offset, buf.len(), |p, at, r| p.read(at, &mut buf[r]))
    }

    fn write(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        self.each(offset, data.len(), |p, at, r| p.write(at, &data[r]))
    }

    fn mark_bad(&mut self, _offset: u64) -> Result<()> {
        Err(HalError::Unsupported(
            "marking blocks bad during the migration",
        ))
    }
}

/// The bytes of `part`'s good blocks, up to the last page that holds any.
pub fn read_used(part: &mut dyn MtdPartition) -> Result<Vec<u8>> {
    let block = part.info().erase_size;
    let page = part.info().write_size as usize;
    let mut data = Vec::new();
    for off in (0..part.info().size).step_by(block as usize) {
        if !part.is_bad(off)? {
            let at = data.len();
            data.resize(at + block as usize, 0);
            part.read(off, &mut data[at..])?;
        }
    }
    let used = data.iter().rposition(|&b| b != 0xff).map_or(0, |i| i + 1);
    data.truncate(used.next_multiple_of(page));
    Ok(data)
}

/// Erases `part`'s good blocks, writes `data` to them, and reads it back.
pub fn copy_to(
    part: &mut dyn MtdPartition,
    data: &[u8],
    mut progress: impl FnMut(f64, &'static str),
) -> std::result::Result<(), String> {
    let name = part.info().name.clone();
    hal::erase_all(part, |done, total| {
        progress(done as f64 / total as f64 / 3.0, "Erasing")
    })
    .map_err(|e| format!("erasing {name}: {e}"))?;
    hal::write_skip_bad(part, 0, data, |done, total| {
        progress((1.0 + done as f64 / total as f64) / 3.0, "Writing")
    })
    .map_err(|e| format!("writing {name}: {e}"))?;
    progress(2.0 / 3.0, "Reading back");
    let mut back = vec![0; data.len()];
    hal::read_skip_bad(part, 0, &mut back).map_err(|e| format!("reading {name} back: {e}"))?;
    if back != data {
        return Err(format!("{name} did not read back"));
    }
    Ok(())
}

/// The element at the start of a stock slot, read skipping the blocks the
/// kernel reports bad: the header, then the payload when the whole element
/// reads.  `None` when the header does not read or parse.
pub fn read_element(part: &mut dyn MtdPartition) -> Option<Vec<u8>> {
    let mut head = vec![0; stock::HEADER_MAX];
    hal::read_skip_bad(part, 0, &mut head).ok()?;
    let len = Element::parse(&head).ok()?.len();
    if len > part.info().size {
        return Some(head);
    }
    let mut all = vec![0; len as usize];
    match hal::read_skip_bad(part, 0, &mut all) {
        Ok(_) => Some(all),
        Err(_) => Some(head),
    }
}

/// The good blocks, by offset, from the start of `part` that `len` bytes
/// take.
fn good_blocks(part: &mut dyn MtdPartition, len: usize) -> Result<Vec<u64>> {
    let block = u64::from(part.info().erase_size);
    let need = len.div_ceil(block as usize);
    let mut blocks = Vec::new();
    let mut off = 0;
    while blocks.len() < need {
        if off >= part.info().size {
            return Err(HalError::Invalid(format!(
                "{} lacks the good blocks for {len} bytes",
                part.info().name
            )));
        }
        if !part.is_bad(off)? {
            blocks.push(off);
        }
        off += block;
    }
    Ok(blocks)
}

/// Writes the element `data` to a stock slot as stock's updater does:
/// erases the slot's good blocks, programs every page past the first and
/// reads them back, then programs the first page and reads the element
/// back.  `data` must have word 0 = 0.
pub fn write_element(
    part: &mut dyn MtdPartition,
    data: &[u8],
    mut progress: impl FnMut(f64),
) -> std::result::Result<(), String> {
    let name = part.info().name.clone();
    let block = part.info().erase_size as usize;
    let page = part.info().write_size as usize;
    hal::erase_all(part, |done, total| {
        progress(done as f64 / total as f64 / 2.0)
    })
    .map_err(|e| format!("erasing {name}: {e}"))?;
    let blocks = good_blocks(part, data.len()).map_err(|e| e.to_string())?;
    let chunks: Vec<(u64, &[u8])> = blocks.iter().copied().zip(data.chunks(block)).collect();
    for (i, &(off, chunk)) in chunks.iter().enumerate() {
        progress(0.5 + i as f64 / chunks.len() as f64 / 2.0);
        let skip = if i == 0 { page.min(chunk.len()) } else { 0 };
        if skip < chunk.len() {
            part.write(off + skip as u64, &chunk[skip..])
                .map_err(|e| format!("writing {name}: {e}"))?;
        }
    }
    let mut back = vec![0; block];
    for (i, &(off, chunk)) in chunks.iter().enumerate() {
        let skip = if i == 0 { page.min(chunk.len()) } else { 0 };
        let back = &mut back[..chunk.len()];
        part.read(off, back)
            .map_err(|e| format!("reading {name} back: {e}"))?;
        if back[skip..] != chunk[skip..] {
            return Err(format!("{name} did not read back at {off:#x}"));
        }
    }
    let (off, first) = chunks[0];
    let first = &first[..page.min(first.len())];
    part.write(off, first)
        .map_err(|e| format!("writing {name}'s first page: {e}"))?;
    let back = &mut back[..first.len()];
    part.read(off, back)
        .map_err(|e| format!("reading {name}'s first page back: {e}"))?;
    if back != first {
        return Err(format!("{name}'s first page did not read back"));
    }
    Ok(())
}

/// Erases the first good block of `part`.
pub fn erase_first(part: &mut dyn MtdPartition) -> Result<u64> {
    let off = good_blocks(part, 1)?[0];
    part.erase(off)?;
    Ok(off)
}
