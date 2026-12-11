//! The golden image's partition: the uImage that boot0 falls back to,
//! then 0xFF, then the Grandstream header of the installed file in the
//! last 32 bytes, as the stock installer writes the partition.

use alloc::vec;
use alloc::vec::Vec;

use embedded_storage::nor_flash::{NorFlashError, NorFlashErrorKind};
use embedded_storage_async::nor_flash::{NorFlash, ReadNorFlash};
use opendeskphone_ht5xx_image::{gs, uimage};

const CHUNK: usize = 4096;

/// The `core` entry of `<stem>fw.bin`, buffered as it arrives.
pub struct Entry {
    header: gs::ImageHeader,
    body: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Updated,
    /// The partition holds the entry already.
    Unchanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Flash(NorFlashErrorKind),
    /// The partition does not read back as written.
    Verify,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Flash(k) => write!(f, "flash error: {k:?}"),
            Error::Verify => f.write_str("the partition does not read back as written"),
        }
    }
}

fn flash_error<E: NorFlashError>(e: E) -> Error {
    Error::Flash(e.kind())
}

impl Entry {
    /// An entry with `header` for a partition of `capacity` bytes; `None`
    /// when the header names another partition size, or the body cannot
    /// hold a uImage or does not fit before the trailer.
    pub fn new(header: gs::ImageHeader, capacity: usize) -> Option<Self> {
        let len = header.size_used as usize;
        (header.size as usize == capacity
            && (uimage::HEADER_LEN..=capacity.saturating_sub(gs::HEADER_LEN)).contains(&len))
        .then(|| Self {
            header,
            body: Vec::with_capacity(len),
        })
    }

    /// The CRC-32 and length that the slot installed with the entry
    /// records.
    pub fn identity(&self) -> (u32, u32) {
        opendeskphone_ht5xx_image::golden_identity(&self.body)
    }

    /// Takes the next bytes of the body; checks the uImage once the body
    /// is complete.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), uimage::Error> {
        self.body.extend_from_slice(bytes);
        if self.body.len() < self.header.size_used as usize {
            return Ok(());
        }
        uimage::parse(&self.body).map(|_| ())
    }
}

/// Whether the partition starts with a uImage whose CRCs check out.
pub async fn intact<F: ReadNorFlash>(flash: &mut F) -> bool {
    let mut buf = vec![0; flash.capacity()];
    flash.read(0, &mut buf).await.is_ok() && uimage::parse(&buf).is_ok()
}

/// Whether the partition holds `body` and the trailer `header`.
async fn holds<F: ReadNorFlash>(
    flash: &mut F,
    header: &gs::ImageHeader,
    body: &[u8],
) -> Result<bool, Error> {
    let mut buf = vec![0; CHUNK];
    for (i, want) in body.chunks(CHUNK).enumerate() {
        let got = &mut buf[..want.len()];
        flash
            .read((i * CHUNK) as u32, got)
            .await
            .map_err(flash_error)?;
        if got != want {
            return Ok(false);
        }
    }
    let mut trailer = [0; gs::HEADER_LEN];
    let at = flash.capacity() - gs::HEADER_LEN;
    flash
        .read(at as u32, &mut trailer)
        .await
        .map_err(flash_error)?;
    Ok(trailer == header.to_bytes())
}

/// Writes `entry` to the partition unless the partition holds it already.
/// The partition stops holding a bootable image with the first erase.
pub async fn write<F: NorFlash>(flash: &mut F, entry: &Entry) -> Result<Outcome, Error> {
    write_partition(flash, &entry.header, &entry.body).await
}

/// Writes a partition as `prov_unpack_fw` does, unless the partition holds
/// the image already: `body`, 0xFF, and the plaintext `header` in the last
/// 32 bytes.
pub async fn write_partition<F: NorFlash>(
    flash: &mut F,
    header: &gs::ImageHeader,
    body: &[u8],
) -> Result<Outcome, Error> {
    if holds(flash, header, body).await? {
        return Ok(Outcome::Unchanged);
    }
    let capacity = flash.capacity();
    flash.erase(0, capacity as u32).await.map_err(flash_error)?;
    let mut buf = vec![0xFF; CHUNK.next_multiple_of(F::WRITE_SIZE)];
    for (i, part) in body.chunks(CHUNK).enumerate() {
        let n = part.len().next_multiple_of(F::WRITE_SIZE);
        buf[..part.len()].copy_from_slice(part);
        buf[part.len()..n].fill(0xFF);
        flash
            .write((i * CHUNK) as u32, &buf[..n])
            .await
            .map_err(flash_error)?;
    }
    let at = capacity - gs::HEADER_LEN;
    flash
        .write(at as u32, &header.to_bytes())
        .await
        .map_err(flash_error)?;
    match holds(flash, header, body).await? {
        true => Ok(Outcome::Updated),
        false => Err(Error::Verify),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use core::cell::RefCell;
    use embassy_futures::block_on;
    use embedded_storage::nor_flash as blocking;
    use odp_smol_image::mock::{MockError, NorMock};
    use odp_smol_image::slot::{self, Choice};
    use opendeskphone_ht5xx_image::build::update_file;
    use std::rc::Rc;

    const SECTOR: usize = 0x1000;
    const BOARD: u32 = 0xFF32;
    type Chip = NorMock<SECTOR>;

    /// A partition of one chip, so that a write past its end shows.
    #[derive(Clone)]
    struct Part {
        chip: Rc<RefCell<Chip>>,
        start: u32,
        len: usize,
    }

    impl Part {
        fn at(&self, off: u32, len: usize) -> Result<u32, MockError> {
            match off as usize + len <= self.len {
                true => Ok(self.start + off),
                false => Err(MockError::OutOfBounds),
            }
        }
    }

    impl blocking::ErrorType for Part {
        type Error = MockError;
    }

    impl blocking::ReadNorFlash for Part {
        const READ_SIZE: usize = 1;
        fn read(&mut self, off: u32, bytes: &mut [u8]) -> Result<(), MockError> {
            let at = self.at(off, bytes.len())?;
            blocking::ReadNorFlash::read(&mut *self.chip.borrow_mut(), at, bytes)
        }
        fn capacity(&self) -> usize {
            self.len
        }
    }

    impl blocking::NorFlash for Part {
        const WRITE_SIZE: usize = 2;
        const ERASE_SIZE: usize = SECTOR;
        fn erase(&mut self, from: u32, to: u32) -> Result<(), MockError> {
            let at = self.at(from, (to - from) as usize)?;
            blocking::NorFlash::erase(&mut *self.chip.borrow_mut(), at, at + to - from)
        }
        fn write(&mut self, off: u32, bytes: &[u8]) -> Result<(), MockError> {
            let at = self.at(off, bytes.len())?;
            blocking::NorFlash::write(&mut *self.chip.borrow_mut(), at, bytes)
        }
    }

    impl blocking::MultiwriteNorFlash for Part {}

    impl ReadNorFlash for Part {
        const READ_SIZE: usize = 1;
        async fn read(&mut self, off: u32, bytes: &mut [u8]) -> Result<(), MockError> {
            blocking::ReadNorFlash::read(self, off, bytes)
        }
        fn capacity(&self) -> usize {
            self.len
        }
    }

    impl NorFlash for Part {
        const WRITE_SIZE: usize = 2;
        const ERASE_SIZE: usize = SECTOR;
        async fn erase(&mut self, from: u32, to: u32) -> Result<(), MockError> {
            blocking::NorFlash::erase(self, from, to)
        }
        async fn write(&mut self, off: u32, bytes: &[u8]) -> Result<(), MockError> {
            blocking::NorFlash::write(self, off, bytes)
        }
    }

    /// The golden partition, then slots A and B, four sectors each.
    fn board() -> (Rc<RefCell<Chip>>, Part, [Part; 2]) {
        let chip = Rc::new(RefCell::new(Chip::new(12)));
        let part = |i: u32| Part {
            chip: chip.clone(),
            start: i * 4 * SECTOR as u32,
            len: 4 * SECTOR,
        };
        (chip.clone(), part(0), [part(1), part(2)])
    }

    fn entry(seed: u8, capacity: usize) -> Entry {
        let raw: std::vec::Vec<u8> = (0..20_000u32).map(|i| (i * 7) as u8 ^ seed).collect();
        let image = uimage::wrap_lzma(&raw, 0x2000, 0x8000_2000, "golden", 1);
        let file = update_file(
            BOARD as u16,
            gs::ID_CORE,
            capacity as u32,
            &image,
            seed.into(),
            0,
        );
        let (header, body) = gs::decrypt_file(&file).unwrap();
        let mut e = Entry::new(header, capacity).unwrap();
        e.push(&body[..header.size_used as usize]).unwrap();
        e
    }

    fn install(slot: &mut Part, seq: u32) {
        let header = slot::SlotHeader {
            version: seq,
            board: BOARD,
            seq,
            ..Default::default()
        };
        let mut file = slot::pack(header, &[seq as u8; 999]);
        file.resize(file.len().next_multiple_of(2), 0xFF);
        blocking::NorFlash::write(slot, 0, &file).unwrap();
    }

    #[test]
    fn rejects_a_body_that_is_not_a_uimage() {
        let file = update_file(BOARD as u16, gs::ID_CORE, 0x4000, &[0x55; 1000], 1, 0);
        let (header, body) = gs::decrypt_file(&file).unwrap();
        let mut e = Entry::new(header, 0x4000).unwrap();
        assert_eq!(e.push(&body[..500]), Ok(()));
        assert_eq!(e.push(&body[500..1000]), Err(uimage::Error::Magic));
        assert!(Entry::new(header, 1000).is_none());
    }

    /// A power cut at every flash operation of a golden image update leaves
    /// the slots as they were.
    #[test]
    fn power_cut_at_every_operation() {
        let (chip, mut golden, mut slots) = board();
        install(&mut slots[0], 1);
        slot::confirm(&mut slots[0]).unwrap();
        install(&mut slots[1], 2);
        let old = entry(1, golden.len);
        assert_eq!(block_on(write(&mut golden, &old)), Ok(Outcome::Updated));
        let new = entry(2, golden.len);
        let base = chip.borrow().clone();

        chip.borrow_mut().ops = 0;
        assert_eq!(block_on(write(&mut golden, &new)), Ok(Outcome::Updated));
        let total = chip.borrow().ops;
        assert!(block_on(intact(&mut golden)));
        assert_eq!(block_on(write(&mut golden, &new)), Ok(Outcome::Unchanged));

        for cut in 0..total {
            *chip.borrow_mut() = base.clone();
            chip.borrow_mut().cut_after(cut);
            assert!(block_on(write(&mut golden, &new)).is_err(), "cut {cut}");
            chip.borrow_mut().power_on();
            match slot::choose(&mut slots, BOARD, &mut || {}) {
                Choice::Slot { index: 1, .. } => {}
                c => panic!("cut {cut}: {c:?}"),
            }
        }
    }
}
