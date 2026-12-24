//! The whole flash in blocks and pages, through the partitions that cover
//! each block: ODP's, and the whole chip's device for a read-only
//! partition, which the kernel lists with `CONFIG_MTD_PARTITIONED_MASTER`.

use std::collections::HashMap;

use odp_boot_slots::nand::{self, PAGE_LEN};
use odp_vvx_boot::bbm;
use odp_vvx_boot::layout::{BLOCK, Layout, PAGE, PAGES_PER_BLOCK};
use odp_vvx_stock::Markers;
use opendeskphone_hal::{Mtd, MtdInfo, MtdPartition};

use crate::error::{Result, UpdateError};

/// The whole chip's MTD device.
pub(crate) const MASTER: &str = "bcm_umi-nand";

pub(crate) struct Chip<'a> {
    mtd: &'a mut dyn Mtd,
    /// Each block's partition and the partition's first block.
    places: Vec<(String, u32)>,
    open: HashMap<String, Box<dyn MtdPartition>>,
}

impl<'a> Chip<'a> {
    pub fn open(mtd: &'a mut dyn Mtd, layout: &Layout) -> Result<Chip<'a>> {
        let parts = mtd.partitions()?;
        let master = parts.iter().any(|p| p.name == MASTER);
        let info = |name: &str| -> Result<&MtdInfo> {
            parts
                .iter()
                .find(|p| p.name == name)
                .ok_or_else(|| UpdateError::Layout(format!("no MTD partition named {name}")))
        };
        let mut places = Vec::with_capacity(layout.blocks as usize);
        for p in layout.partitions() {
            let i = info(p.name)?;
            if (i.erase_size, i.write_size) != (BLOCK, PAGE) || i.size != u64::from(p.size) {
                return Err(UpdateError::Layout(format!(
                    "{}: {} bytes in blocks of {} and pages of {}, not the VVX's",
                    i.name, i.size, i.erase_size, i.write_size
                )));
            }
            let first = p.offset / BLOCK;
            let place = match master && odp_vvx_boot::layout::READ_ONLY.contains(&p.name) {
                true => (MASTER.to_string(), 0),
                false => (p.name.to_string(), first),
            };
            places.extend((first..first + p.size / BLOCK).map(|_| place.clone()));
        }
        if places.len() != layout.blocks as usize {
            return Err(UpdateError::Layout(
                "the partitions do not cover the flash".into(),
            ));
        }
        Ok(Chip {
            mtd,
            places,
            open: HashMap::new(),
        })
    }

    /// `block`'s partition and where `block` starts in the partition.
    fn at(&mut self, block: u32) -> Result<(&mut dyn MtdPartition, u64)> {
        let (name, first) = self
            .places
            .get(block as usize)
            .cloned()
            .ok_or_else(|| UpdateError::Layout(format!("block {block} lies past the flash")))?;
        if !self.open.contains_key(&name) {
            let part = self.mtd.open(&name)?;
            self.open.insert(name.clone(), part);
        }
        let part = self.open.get_mut(&name).expect("opened");
        Ok((part.as_mut(), u64::from((block - first) * BLOCK)))
    }

    pub fn is_bad(&mut self, block: u32) -> Result<bool> {
        let (p, at) = self.at(block)?;
        Ok(p.is_bad(at)?)
    }

    pub fn erase(&mut self, block: u32) -> Result<()> {
        let (p, at) = self.at(block)?;
        Ok(p.erase(at)?)
    }

    /// Reads whole pages from `offset` in `block`.
    pub fn read(&mut self, block: u32, offset: u32, buf: &mut [u8]) -> Result<()> {
        let (p, at) = self.at(block)?;
        Ok(p.read(at + u64::from(offset), buf)?)
    }

    pub fn write(&mut self, block: u32, offset: u32, data: &[u8]) -> Result<()> {
        let (p, at) = self.at(block)?;
        Ok(p.write(at + u64::from(offset), data)?)
    }

    /// OOB byte 0 of `page` in `block`.
    fn marker(&mut self, block: u32, page: u32) -> Result<u8> {
        let (p, at) = self.at(block)?;
        let oob = p.info().oob_size as usize;
        let mut raw = vec![0; PAGE as usize + oob];
        p.read_raw(at + u64::from(page * PAGE), &mut raw)?;
        Ok(raw[PAGE as usize])
    }
}

impl Markers for Chip<'_> {
    fn markers(&mut self, block: u32) -> Result<[u8; 3]> {
        let mut markers = [0; 3];
        for (marker, page) in markers.iter_mut().zip(bbm::BBM_PAGES) {
            *marker = self.marker(block, page)?;
        }
        Ok(markers)
    }
}

impl nand::Nand for Chip<'_> {
    type Error = UpdateError;

    fn is_bad(&mut self, block: u32) -> Result<bool> {
        Chip::is_bad(self, block)
    }

    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<()> {
        self.read(page / PAGES_PER_BLOCK, page % PAGES_PER_BLOCK * PAGE, buf)
    }

    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<()> {
        self.write(page / PAGES_PER_BLOCK, page % PAGES_PER_BLOCK * PAGE, data)
    }

    fn erase_block(&mut self, block: u32) -> Result<()> {
        self.erase(block)
    }
}

impl From<nand::Error<UpdateError>> for UpdateError {
    fn from(e: nand::Error<UpdateError>) -> UpdateError {
        match e {
            nand::Error::Nand(e) => e,
            e => UpdateError::Layout(e.to_string()),
        }
    }
}
