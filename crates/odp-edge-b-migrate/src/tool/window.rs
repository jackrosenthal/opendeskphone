//! Open Desk Phone's partitions as windows into stock's swap partition.

use odp_edge_b_boot::layout::Partition;
use opendeskphone_hal::{HalError, Mtd, MtdInfo, MtdPartition, Result};

use crate::stock::Part;

pub struct Window {
    swap: Box<dyn MtdPartition>,
    /// Where the window starts in the swap partition.
    start: u64,
    info: MtdInfo,
}

impl Window {
    /// `part`, inside `swap`, which must hold all of `part`.
    pub fn open(mtd: &mut dyn Mtd, swap: &Part, part: &Partition) -> Result<Window> {
        let (offset, size) = (u64::from(part.offset), u64::from(part.size));
        if offset < swap.offset || offset + size > swap.end() {
            return Err(HalError::Invalid(format!(
                "{} lies outside {}",
                part.name, swap.name
            )));
        }
        let inner = mtd.open(&swap.name)?;
        let info = MtdInfo {
            name: part.name.into(),
            size,
            ..inner.info().clone()
        };
        Ok(Window {
            swap: inner,
            start: offset - swap.offset,
            info,
        })
    }

    fn at(&self, offset: u64, len: usize) -> Result<u64> {
        match offset.checked_add(len as u64) {
            Some(end) if end <= self.info.size => Ok(self.start + offset),
            _ => Err(HalError::Invalid(format!(
                "{len} bytes at {offset:#x} lie outside {}",
                self.info.name
            ))),
        }
    }
}

impl MtdPartition for Window {
    fn info(&self) -> &MtdInfo {
        &self.info
    }

    fn is_bad(&mut self, offset: u64) -> Result<bool> {
        let at = self.at(offset, 1)?;
        self.swap.is_bad(at)
    }

    fn erase(&mut self, offset: u64) -> Result<()> {
        let at = self.at(offset, self.info.erase_size as usize)?;
        self.swap.erase(at)
    }

    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let at = self.at(offset, buf.len())?;
        self.swap.read(at, buf)
    }

    fn write(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        let at = self.at(offset, data.len())?;
        self.swap.write(at, data)
    }

    fn mark_bad(&mut self, offset: u64) -> Result<()> {
        let at = self.at(offset, 1)?;
        self.swap.mark_bad(at)
    }
}
