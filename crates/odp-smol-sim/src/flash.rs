//! NOR flash partitions kept in files: erase sets bytes to 0xFF, and a
//! write can only clear bits, as on the chip.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use embedded_storage::nor_flash::{
    ErrorType, MultiwriteNorFlash, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};

#[derive(Debug)]
pub struct FlashError(NorFlashErrorKind);

impl NorFlashError for FlashError {
    fn kind(&self) -> NorFlashErrorKind {
        self.0
    }
}

/// A partition of `ERASE`-byte sectors.  Clones share the data.
#[derive(Clone)]
pub struct FileFlash<const ERASE: usize> {
    path: PathBuf,
    data: Rc<RefCell<Vec<u8>>>,
}

impl<const ERASE: usize> FileFlash<ERASE> {
    /// Opens `path`, or makes it erased with `size` bytes.
    pub fn open(path: PathBuf, size: usize) -> std::io::Result<Self> {
        let mut data = std::fs::read(&path).unwrap_or_default();
        data.resize(size, 0xFF);
        std::fs::write(&path, &data)?;
        Ok(FileFlash {
            path,
            data: Rc::new(RefCell::new(data)),
        })
    }

    fn check(&self, offset: u32, len: usize) -> Result<(), FlashError> {
        if offset as usize + len > self.data.borrow().len() {
            return Err(FlashError(NorFlashErrorKind::OutOfBounds));
        }
        Ok(())
    }

    fn save(&self) {
        if let Err(e) = std::fs::write(&self.path, &*self.data.borrow()) {
            log::error!("flash {}: {e}", self.path.display());
        }
    }
}

impl<const ERASE: usize> ErrorType for FileFlash<ERASE> {
    type Error = FlashError;
}

impl<const ERASE: usize> ReadNorFlash for FileFlash<ERASE> {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), FlashError> {
        self.check(offset, bytes.len())?;
        let o = offset as usize;
        bytes.copy_from_slice(&self.data.borrow()[o..o + bytes.len()]);
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.data.borrow().len()
    }
}

impl<const ERASE: usize> NorFlash for FileFlash<ERASE> {
    const WRITE_SIZE: usize = 2;
    const ERASE_SIZE: usize = ERASE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), FlashError> {
        if !(from as usize).is_multiple_of(ERASE)
            || !(to as usize).is_multiple_of(ERASE)
            || from > to
        {
            return Err(FlashError(NorFlashErrorKind::NotAligned));
        }
        self.check(from, (to - from) as usize)?;
        self.data.borrow_mut()[from as usize..to as usize].fill(0xFF);
        self.save();
        Ok(())
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), FlashError> {
        if !(offset as usize).is_multiple_of(2) || !bytes.len().is_multiple_of(2) {
            return Err(FlashError(NorFlashErrorKind::NotAligned));
        }
        self.check(offset, bytes.len())?;
        let o = offset as usize;
        for (d, b) in self.data.borrow_mut()[o..o + bytes.len()]
            .iter_mut()
            .zip(bytes)
        {
            *d &= b;
        }
        self.save();
        Ok(())
    }
}

impl<const ERASE: usize> MultiwriteNorFlash for FileFlash<ERASE> {}

impl<const ERASE: usize> embedded_storage_async::nor_flash::ReadNorFlash for FileFlash<ERASE> {
    const READ_SIZE: usize = 1;

    async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), FlashError> {
        ReadNorFlash::read(self, offset, bytes)
    }

    fn capacity(&self) -> usize {
        ReadNorFlash::capacity(self)
    }
}

impl<const ERASE: usize> embedded_storage_async::nor_flash::NorFlash for FileFlash<ERASE> {
    const WRITE_SIZE: usize = 2;
    const ERASE_SIZE: usize = ERASE;

    async fn erase(&mut self, from: u32, to: u32) -> Result<(), FlashError> {
        NorFlash::erase(self, from, to)
    }

    async fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), FlashError> {
        NorFlash::write(self, offset, bytes)
    }
}

impl<const ERASE: usize> embedded_storage_async::nor_flash::MultiwriteNorFlash
    for FileFlash<ERASE>
{
}
