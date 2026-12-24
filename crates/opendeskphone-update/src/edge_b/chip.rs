//! The Edge B's flash through Linux, for the code that Open Desk Phone
//! shares with the recovery program.

use std::io;

use odp_edge_b_boot::Env;
use odp_edge_b_boot::layout::{BLOCK, FWVI, LOADER, PAGE, Partition, RESERVED, UBI};
use odp_edge_b_boot::scan::OOB;
use odp_edge_b_stock as stock;
use opendeskphone_hal::{HalError, Mtd, MtdPartition};

use super::state::BootState;
use crate::error::{Result, UpdateError};
use crate::slots::LoaderHost;

const PARTITIONS: [Partition; 4] = [LOADER, RESERVED, FWVI, UBI];

pub(crate) struct Chip<'a, 'h> {
    mtd: &'a mut dyn Mtd,
    host: Option<&'a mut (dyn LoaderHost + 'h)>,
    /// The partition in use, and its number in [`PARTITIONS`].
    open: (usize, Box<dyn MtdPartition>),
}

impl<'a, 'h> Chip<'a, 'h> {
    /// Refused when mtd0 has another geometry than the Edge B's.
    pub fn open(
        mtd: &'a mut dyn Mtd,
        host: Option<&'a mut (dyn LoaderHost + 'h)>,
    ) -> Result<Chip<'a, 'h>> {
        let part = mtd.open(LOADER.name)?;
        let i = part.info();
        if (i.erase_size, i.write_size, i.oob_size as usize) != (BLOCK, PAGE, OOB)
            || i.size < u64::from(LOADER.size)
        {
            return Err(UpdateError::Layout(format!(
                "{}: {} bytes in blocks of {}, pages of {} and {} out-of-band bytes, not the Edge B's",
                LOADER.name, i.size, i.erase_size, i.write_size, i.oob_size
            )));
        }
        Ok(Chip {
            mtd,
            host,
            open: (0, part),
        })
    }

    /// Runs `f` on the partition that holds `offset`, with the offset in
    /// the partition.
    fn at<T>(
        &mut self,
        offset: u32,
        f: impl FnOnce(&mut dyn MtdPartition, u64) -> opendeskphone_hal::Result<T>,
    ) -> stock::Result<T> {
        let holds = |p: &Partition| (p.offset..p.offset + p.size).contains(&offset);
        let n = PARTITIONS.iter().position(holds).ok_or_else(|| {
            stock::Error::Refused(format!("{offset:#x} is in no partition of the return"))
        })?;
        if self.open.0 != n {
            self.open = (n, self.mtd.open(PARTITIONS[n].name).map_err(flash)?);
        }
        let at = u64::from(offset - PARTITIONS[n].offset);
        f(self.open.1.as_mut(), at).map_err(flash)
    }
}

fn flash(e: HalError) -> stock::Error {
    stock::Error::Chip(format!("flash: {e}"))
}

fn state(e: UpdateError) -> stock::Error {
    match e {
        UpdateError::Layout(m) => stock::Error::Layout(m),
        UpdateError::Verify(m) => stock::Error::Verify(m),
        e => stock::Error::Chip(e.to_string()),
    }
}

impl stock::Chip for Chip<'_, '_> {
    fn is_bad(&mut self, offset: u32) -> stock::Result<bool> {
        self.at(offset, |part, at| part.is_bad(at))
    }

    fn mark_bad(&mut self, offset: u32) -> stock::Result<()> {
        self.at(offset, |part, at| part.mark_bad(at))
    }

    fn read(&mut self, offset: u32, buf: &mut [u8]) -> stock::Result<()> {
        self.at(offset, |part, at| part.read(at, buf))
    }

    fn read_raw(&mut self, offset: u32, buf: &mut [u8]) -> stock::Result<()> {
        self.at(offset, |part, at| part.read_raw(at, buf))
    }

    fn program(&mut self, offset: u32, data: &[u8]) -> stock::Result<()> {
        self.at(offset, |part, at| part.write(at, data))
    }

    fn erase(&mut self, offset: u32) -> stock::Result<()> {
        self.at(offset, |part, at| part.erase(at))
    }

    fn env(&mut self) -> stock::Result<Env> {
        Ok(BootState::open(self.mtd).map_err(state)?.env())
    }

    fn save(&mut self, env: &Env) -> stock::Result<()> {
        let mut saved = BootState::open(self.mtd).map_err(state)?;
        saved.save(env).map_err(state)
    }

    fn feed_watchdog(&mut self) {
        if let Some(host) = &mut self.host {
            host.feed_watchdog();
        }
    }

    fn can_hold(&self) -> bool {
        self.host.is_some()
    }

    fn hold(&mut self) -> stock::Result<()> {
        match &mut self.host {
            Some(host) => host
                .hold()
                .map_err(|e| stock::Error::Chip(format!("holding memory: {e}"))),
            None => Err(stock::Error::Refused(
                "a write of mtd0 needs the watchdog's feeder".into(),
            )),
        }
    }

    fn release(&mut self) {
        if let Some(host) = &mut self.host {
            host.release();
        }
    }
}

impl From<stock::Error> for UpdateError {
    fn from(e: stock::Error) -> UpdateError {
        match e {
            stock::Error::Chip(m) => UpdateError::Io(io::Error::other(m)),
            stock::Error::Image(m) => UpdateError::Image(m),
            stock::Error::WrongModel { phone } => UpdateError::WrongModel {
                image: "Edge B board with another preloader".into(),
                phone,
            },
            stock::Error::Layout(m) => UpdateError::Layout(m),
            stock::Error::Verify(m) => UpdateError::Verify(m),
            stock::Error::Refused(m) => UpdateError::Refused(m),
        }
    }
}
