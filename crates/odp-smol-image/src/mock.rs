//! A RAM-backed NOR flash for host tests.
//!
//! Programming can only clear bits, an erase sets a whole sector to 0xFF,
//! and a power cut can be scheduled after any number of operations (one
//! `write` call or one sector of an erase).  The interrupted operation is
//! left half done: an erase sets only the first half of the sector, and a
//! write programs only the first half of its words.  Every operation after
//! the cut fails until [`NorMock::power_on`].

use embedded_storage::nor_flash::{
    ErrorType, MultiwriteNorFlash, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use std::vec;
use std::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockError {
    PowerCut,
    OutOfBounds,
    NotAligned,
}

impl NorFlashError for MockError {
    fn kind(&self) -> NorFlashErrorKind {
        match self {
            MockError::PowerCut => NorFlashErrorKind::Other,
            MockError::OutOfBounds => NorFlashErrorKind::OutOfBounds,
            MockError::NotAligned => NorFlashErrorKind::NotAligned,
        }
    }
}

/// `ERASE` bytes per sector, 16-bit words.
#[derive(Clone)]
pub struct NorMock<const ERASE: usize> {
    pub data: Vec<u8>,
    /// Operations left before the power cut; `None` for no cut.
    budget: Option<usize>,
    dead: bool,
    /// Writes and sector erases so far.
    pub ops: usize,
}

impl<const ERASE: usize> NorMock<ERASE> {
    pub fn new(sectors: usize) -> Self {
        Self {
            data: vec![0xFF; sectors * ERASE],
            budget: None,
            dead: false,
            ops: 0,
        }
    }

    /// Cuts the power when `ops` more operations have run.
    pub fn cut_after(&mut self, ops: usize) {
        self.budget = Some(ops);
    }

    pub fn power_on(&mut self) {
        self.budget = None;
        self.dead = false;
    }

    /// Whether the next operation is cut; consumes one from the budget.
    fn step(&mut self) -> Result<bool, MockError> {
        if self.dead {
            return Err(MockError::PowerCut);
        }
        self.ops += 1;
        match &mut self.budget {
            Some(0) => {
                self.dead = true;
                Ok(true)
            }
            Some(n) => {
                *n -= 1;
                Ok(false)
            }
            None => Ok(false),
        }
    }
}

impl<const ERASE: usize> ErrorType for NorMock<ERASE> {
    type Error = MockError;
}

impl<const ERASE: usize> ReadNorFlash for NorMock<ERASE> {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), MockError> {
        if self.dead {
            return Err(MockError::PowerCut);
        }
        let o = offset as usize;
        let src = self
            .data
            .get(o..o + bytes.len())
            .ok_or(MockError::OutOfBounds)?;
        bytes.copy_from_slice(src);
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.data.len()
    }
}

impl<const ERASE: usize> NorFlash for NorMock<ERASE> {
    const WRITE_SIZE: usize = 2;
    const ERASE_SIZE: usize = ERASE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), MockError> {
        let (from, to) = (from as usize, to as usize);
        if from % ERASE != 0 || to % ERASE != 0 {
            return Err(MockError::NotAligned);
        }
        if from > to || to > self.data.len() {
            return Err(MockError::OutOfBounds);
        }
        for s in (from..to).step_by(ERASE) {
            if self.step()? {
                self.data[s..s + ERASE / 2].fill(0xFF);
                return Err(MockError::PowerCut);
            }
            self.data[s..s + ERASE].fill(0xFF);
        }
        Ok(())
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), MockError> {
        let o = offset as usize;
        if !o.is_multiple_of(2) || !bytes.len().is_multiple_of(2) {
            return Err(MockError::NotAligned);
        }
        if o + bytes.len() > self.data.len() {
            return Err(MockError::OutOfBounds);
        }
        let cut = self.step()?;
        let n = if cut {
            bytes.len() / 4 * 2
        } else {
            bytes.len()
        };
        for (d, b) in self.data[o..o + n].iter_mut().zip(bytes) {
            *d &= b;
        }
        if cut {
            return Err(MockError::PowerCut);
        }
        Ok(())
    }
}

impl<const ERASE: usize> MultiwriteNorFlash for NorMock<ERASE> {}

impl<const ERASE: usize> embedded_storage_async::nor_flash::ReadNorFlash for NorMock<ERASE> {
    const READ_SIZE: usize = 1;

    async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), MockError> {
        ReadNorFlash::read(self, offset, bytes)
    }

    fn capacity(&self) -> usize {
        self.data.len()
    }
}

impl<const ERASE: usize> embedded_storage_async::nor_flash::NorFlash for NorMock<ERASE> {
    const WRITE_SIZE: usize = 2;
    const ERASE_SIZE: usize = ERASE;

    async fn erase(&mut self, from: u32, to: u32) -> Result<(), MockError> {
        NorFlash::erase(self, from, to)
    }

    async fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), MockError> {
        NorFlash::write(self, offset, bytes)
    }
}

impl<const ERASE: usize> embedded_storage_async::nor_flash::MultiwriteNorFlash for NorMock<ERASE> {}
