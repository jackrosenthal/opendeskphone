use crate::CRC32;
use crate::slot::{COMMIT_LEN, HEADER_LEN, HeaderError, SlotHeader};
use embedded_storage::nor_flash::{NorFlashError, NorFlashErrorKind};
use embedded_storage_async::nor_flash::NorFlash;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateError {
    Flash(NorFlashErrorKind),
    Header(HeaderError),
    WrongBoard {
        expected: u32,
        found: u32,
    },
    /// The payload does not fit the slot.
    TooLarge,
    /// Fewer bytes than the header announced.
    Truncated,
    /// The payload read back from flash does not match the header's CRC.
    Crc,
}

impl core::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            UpdateError::Flash(k) => write!(f, "flash error: {k:?}"),
            UpdateError::Header(e) => e.fmt(f),
            UpdateError::WrongBoard { expected, found } => {
                write!(f, "image is for board {found:#x}, not {expected:#x}")
            }
            UpdateError::TooLarge => f.write_str("image does not fit the slot"),
            UpdateError::Truncated => f.write_str("image is truncated"),
            UpdateError::Crc => f.write_str("image CRC mismatch after writing"),
        }
    }
}

fn flash<E: NorFlashError>(e: E) -> UpdateError {
    UpdateError::Flash(e.kind())
}

const BUF: usize = 256;

/// Writes a streamed slot image (header and payload, as [`crate::slot::pack`]
/// makes them) into one slot, with the `seq` given to [`Updater::begin`]
/// in place of the image's.  Bytes after the payload are ignored.
///
/// The slot stops being bootable with the first payload byte: the sector
/// holding its header is erased before anything else is written.  The new
/// header is programmed last, by [`Checked::commit`], after
/// [`Updater::finish`] has read the payload back and checked it, so a
/// power cut at any point leaves a slot that is either the complete new
/// image or not bootable.
pub struct Updater<F> {
    flash: F,
    board: u32,
    seq: u32,
    golden: Option<(u32, u32)>,
    header: Option<SlotHeader>,
    head: [u8; COMMIT_LEN],
    /// Bytes of the image received, header included.
    received: usize,
    buf: [u8; BUF],
    buffered: usize,
    /// Payload bytes programmed.
    written: u32,
    /// Flash offset up to which the slot is erased.
    erased: u32,
}

impl<F: NorFlash> Updater<F> {
    /// `seq` comes from [`crate::slot::next_seq`] and the slot from
    /// [`crate::slot::install_target`].
    pub fn begin(slot: F, seq: u32, board: u32) -> Self {
        assert!(BUF.is_multiple_of(F::WRITE_SIZE) && HEADER_LEN.is_multiple_of(F::WRITE_SIZE));
        Self {
            flash: slot,
            board,
            seq,
            golden: None,
            header: None,
            head: [0; COMMIT_LEN],
            received: 0,
            buf: [0xFF; BUF],
            buffered: 0,
            written: 0,
            erased: 0,
        }
    }

    /// The header of the image being written, once its first 256 bytes have
    /// arrived.
    pub fn header(&self) -> Option<&SlotHeader> {
        self.header.as_ref()
    }

    /// Records the CRC-32 and length of the golden image installed with
    /// the slot, in place of the image's.
    pub fn set_golden(&mut self, crc32: u32, len: u32) {
        self.golden = Some((crc32, len));
    }

    /// Bytes of the image received so far.
    pub fn received(&self) -> usize {
        self.received
    }

    /// The next part of the image.
    pub async fn write(&mut self, mut chunk: &[u8]) -> Result<(), UpdateError> {
        while self.received < HEADER_LEN && !chunk.is_empty() {
            let n = (HEADER_LEN - self.received).min(chunk.len());
            if self.received < COMMIT_LEN {
                let m = n.min(COMMIT_LEN - self.received);
                self.head[self.received..self.received + m].copy_from_slice(&chunk[..m]);
            }
            self.received += n;
            chunk = &chunk[n..];
            if self.received == HEADER_LEN {
                self.start().await?;
            }
        }
        let Some(header) = self.header else {
            return Ok(());
        };
        let total = HEADER_LEN + header.len as usize;
        chunk = &chunk[..chunk.len().min(total - self.received)];
        self.received += chunk.len();
        while !chunk.is_empty() {
            let n = (BUF - self.buffered).min(chunk.len());
            self.buf[self.buffered..self.buffered + n].copy_from_slice(&chunk[..n]);
            self.buffered += n;
            chunk = &chunk[n..];
            if self.buffered == BUF {
                self.flush().await?;
            }
        }
        Ok(())
    }

    async fn start(&mut self) -> Result<(), UpdateError> {
        let h = SlotHeader::decode(&self.head).map_err(UpdateError::Header)?;
        if h.board != self.board {
            return Err(UpdateError::WrongBoard {
                expected: self.board,
                found: h.board,
            });
        }
        if h.len as usize > self.flash.capacity().saturating_sub(HEADER_LEN) {
            return Err(UpdateError::TooLarge);
        }
        self.header = Some(h);
        self.erase_to(HEADER_LEN as u32).await
    }

    async fn erase_to(&mut self, end: u32) -> Result<(), UpdateError> {
        while self.erased < end {
            let next = self.erased + F::ERASE_SIZE as u32;
            self.flash.erase(self.erased, next).await.map_err(flash)?;
            self.erased = next;
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), UpdateError> {
        let n = self.buffered.next_multiple_of(F::WRITE_SIZE);
        self.buf[self.buffered..n].fill(0xFF);
        let at = HEADER_LEN as u32 + self.written;
        self.erase_to(at + n as u32).await?;
        self.flash.write(at, &self.buf[..n]).await.map_err(flash)?;
        self.written += self.buffered as u32;
        self.buffered = 0;
        Ok(())
    }

    /// Checks the written payload.  The slot does not boot until
    /// [`Checked::commit`].
    pub async fn finish(mut self) -> Result<Checked<F>, UpdateError> {
        let mut h = self.header.ok_or(UpdateError::Truncated)?;
        if self.received != HEADER_LEN + h.len as usize {
            return Err(UpdateError::Truncated);
        }
        if self.buffered > 0 {
            self.flush().await?;
        }
        let mut digest = CRC32.digest();
        let mut pos = 0;
        while pos < h.len {
            let n = (h.len - pos).min(BUF as u32) as usize;
            self.flash
                .read(HEADER_LEN as u32 + pos, &mut self.buf[..n])
                .await
                .map_err(flash)?;
            digest.update(&self.buf[..n]);
            pos += n as u32;
        }
        if digest.finalize() != h.crc32 {
            return Err(UpdateError::Crc);
        }
        h.seq = self.seq;
        if let Some((crc32, len)) = self.golden {
            (h.golden_crc32, h.golden_len) = (crc32, len);
        }
        Ok(Checked {
            flash: self.flash,
            header: h,
        })
    }
}

/// A slot whose payload checks out, without its header.
pub struct Checked<F> {
    flash: F,
    header: SlotHeader,
}

impl<F: NorFlash> Checked<F> {
    pub fn header(&self) -> &SlotHeader {
        &self.header
    }

    /// Programs the header; the slot is then bootable and unconfirmed.
    pub async fn commit(mut self) -> Result<SlotHeader, UpdateError> {
        let bytes = self.header.encode();
        self.flash
            .write(0, &bytes[..COMMIT_LEN])
            .await
            .map_err(flash)?;
        let mut back = [0; COMMIT_LEN];
        self.flash.read(0, &mut back).await.map_err(flash)?;
        if back[..] != bytes[..COMMIT_LEN] {
            return Err(UpdateError::Crc);
        }
        Ok(self.header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::NorMock;
    use crate::slot::{self, Choice, test_pack};
    use embassy_futures::block_on;
    use std::vec::Vec;

    const BOARD: u32 = 0xFF32;
    type Slot = NorMock<0x1000>;

    fn payload(n: usize, seed: u8) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(31) ^ seed).collect()
    }

    /// Streams `file` in uneven chunks.
    fn run(slot: &mut Slot, file: &[u8], seq: u32) -> Result<SlotHeader, UpdateError> {
        block_on(async {
            let mut u = Updater::begin(&mut *slot, seq, BOARD);
            for chunk in file.chunks(77) {
                u.write(chunk).await?;
            }
            u.finish().await?.commit().await
        })
    }

    #[test]
    fn installs_a_bootable_unconfirmed_slot() {
        let mut slots = [Slot::new(4), Slot::new(4)];
        let body = payload(5001, 1);
        let file = test_pack(&body, 0x8000_2000, 0x8000_2040, 0x0100_6301, BOARD, 1);
        let h = run(&mut slots[1], &file, 7).unwrap();
        assert_eq!(h.seq, 7);
        assert_eq!(
            &slots[1].data[HEADER_LEN..HEADER_LEN + body.len()],
            &body[..]
        );
        let (_, state) = slot::inspect(&mut slots[1], BOARD).unwrap();
        assert!(!state.confirmed && state.tries == 0);
        assert_eq!(
            slot::choose(&mut slots, BOARD, &mut || {}),
            Choice::Slot {
                index: 1,
                header: h
            }
        );
    }

    #[test]
    fn rejects_bad_files() {
        let mut s = Slot::new(4);
        let file = test_pack(&payload(100, 2), 0, 0, 0, BOARD + 1, 1);
        assert_eq!(
            run(&mut s, &file, 1),
            Err(UpdateError::WrongBoard {
                expected: BOARD,
                found: BOARD + 1
            })
        );
        let file = test_pack(&payload(4 * 0x1000, 2), 0, 0, 0, BOARD, 1);
        assert_eq!(run(&mut s, &file, 1), Err(UpdateError::TooLarge));
        let mut file = test_pack(&payload(100, 2), 0, 0, 0, BOARD, 1);
        file[0x10] ^= 1;
        assert_eq!(
            run(&mut s, &file, 1),
            Err(UpdateError::Header(HeaderError::Crc))
        );
        let file = test_pack(&payload(100, 2), 0, 0, 0, BOARD, 1);
        assert_eq!(run(&mut s, &file[..200], 1), Err(UpdateError::Truncated));
        let mut file = test_pack(&payload(100, 2), 0, 0, 0, BOARD, 1);
        file[HEADER_LEN + 3] ^= 1;
        assert_eq!(run(&mut s, &file, 1), Err(UpdateError::Crc));
    }

    /// A power cut at every flash operation of an update over a confirmed
    /// slot leaves a board that boots either the old slot or the new one.
    #[test]
    fn power_cut_at_every_operation() {
        let mut base = [Slot::new(4), Slot::new(4)];
        let old_file = test_pack(&payload(3000, 3), 0, 0, 1, BOARD, 1);
        let old = run(&mut base[0], &old_file, 1).unwrap();
        slot::confirm(&mut base[0]).unwrap();
        // The target held an older install, so it is not blank.
        run(
            &mut base[1],
            &test_pack(&payload(9000, 4), 0, 0, 0, BOARD, 1),
            0,
        )
        .unwrap();
        let new_file = test_pack(&payload(7000, 5), 0, 0, 2, BOARD, 1);

        let mut ops = Slot::clone(&base[1]);
        ops.ops = 0;
        let new = run(&mut ops, &new_file, 2).unwrap();
        let total = ops.ops;

        let mut saw_new = false;
        for cut in 0..=total {
            let mut slots = base.clone();
            slots[1].cut_after(cut);
            let done = run(&mut slots[1], &new_file, 2);
            slots[1].power_on();
            match slot::choose(&mut slots, BOARD, &mut || {}) {
                Choice::Slot { index: 0, header } => {
                    assert_eq!(header, old);
                    assert!(done.is_err(), "cut {cut}");
                }
                Choice::Slot { index: 1, header } => {
                    assert_eq!(header, new);
                    saw_new = true;
                }
                c => panic!("cut {cut}: {c:?}"),
            }
        }
        assert!(saw_new);
    }
}
