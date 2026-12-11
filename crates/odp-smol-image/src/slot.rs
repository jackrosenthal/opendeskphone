//! The A/B slot format and the choice of the slot to boot.
//!
//! A slot is a flash partition that starts with a 256-byte header, followed
//! by the payload: the image, copied (format 1) or LZMA-decompressed
//! (format 2, an LZMA "alone" stream with its size) to `load` and entered
//! at `entry`.  All fields are little-endian `u32`.
//!
//! ```text
//! 0x00  magic         "ODPS"
//! 0x04  format        1: raw payload; 2: LZMA payload
//! 0x08  len           payload bytes
//! 0x0C  crc32         CRC-32 (IEEE) of the payload
//! 0x10  load
//! 0x14  entry
//! 0x18  version       major<<24 | minor<<16 | patch<<8
//! 0x1C  board         the board's ID; a slot boots only on its board
//! 0x20  seq           install counter: 1 + the highest seq present
//! 0x24  golden_crc32  CRC-32 (IEEE) of the golden image installed with
//!                     the slot
//! 0x28  golden_len    the golden image's length
//! 0x2C  reserved      0xFF
//! 0x3C  header_crc32  CRC-32 of 0x00..0x3C
//! 0x40  tries         erased; one bit cleared per unconfirmed boot
//! 0x44  confirmed     erased; programmed by the running image
//! 0x48  revoked       erased; programmed to retire the slot
//! 0x4C  reserved      0xFF
//! 0x100 payload
//! ```
//!
//! The boot-time state words go from erased to programmed only, so
//! recording a boot attempt or a confirmation needs no erase.
//!
//! `len`, `crc32`, `golden_len`, and `golden_crc32` identify the firmware
//! that installed the slot, as `dpma_proto::firmware` reads them from the
//! firmware file.

use crate::CRC32;
use embedded_storage::nor_flash::{MultiwriteNorFlash, ReadNorFlash};

pub const MAGIC: u32 = u32::from_le_bytes(*b"ODPS");
pub const FORMAT_RAW: u32 = 1;
pub const FORMAT_LZMA: u32 = 2;
pub const HEADER_LEN: usize = 0x100;
/// Unconfirmed boots of a slot before it is passed over.
pub const MAX_TRIES: u32 = 3;
/// The part of the header that the updater programs: the fields and their
/// CRC.
pub const COMMIT_LEN: usize = 0x40;

const CRC_OFFSET: usize = 0x3C;
const TRIES: u32 = 0x40;
const CONFIRMED: u32 = 0x44;
const REVOKED: u32 = 0x48;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotHeader {
    /// The payload is an LZMA stream (format 2), not the raw image.
    pub lzma: bool,
    pub len: u32,
    pub crc32: u32,
    pub load: u32,
    pub entry: u32,
    pub version: u32,
    pub board: u32,
    pub seq: u32,
    pub golden_crc32: u32,
    pub golden_len: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderError {
    Magic,
    Format(u32),
    Crc,
}

impl core::fmt::Display for HeaderError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            HeaderError::Magic => f.write_str("not an odp-smol slot"),
            HeaderError::Format(v) => write!(f, "unknown slot format {v}"),
            HeaderError::Crc => f.write_str("slot header CRC mismatch"),
        }
    }
}

impl SlotHeader {
    /// The whole header as it is on flash, the state words erased.
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut b = [0xFF; HEADER_LEN];
        let fields = [
            MAGIC,
            if self.lzma { FORMAT_LZMA } else { FORMAT_RAW },
            self.len,
            self.crc32,
            self.load,
            self.entry,
            self.version,
            self.board,
            self.seq,
            self.golden_crc32,
            self.golden_len,
        ];
        for (i, v) in fields.into_iter().enumerate() {
            b[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        let crc = CRC32.checksum(&b[..CRC_OFFSET]);
        b[CRC_OFFSET..COMMIT_LEN].copy_from_slice(&crc.to_le_bytes());
        b
    }

    /// Parses the first [`COMMIT_LEN`] bytes of a header.
    pub fn decode(b: &[u8; COMMIT_LEN]) -> Result<Self, HeaderError> {
        let w = |i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap());
        if w(0) != MAGIC {
            return Err(HeaderError::Magic);
        }
        let lzma = match w(1) {
            FORMAT_RAW => false,
            FORMAT_LZMA => true,
            f => return Err(HeaderError::Format(f)),
        };
        if CRC32.checksum(&b[..CRC_OFFSET]) != w(CRC_OFFSET / 4) {
            return Err(HeaderError::Crc);
        }
        Ok(Self {
            lzma,
            len: w(2),
            crc32: w(3),
            load: w(4),
            entry: w(5),
            version: w(6),
            board: w(7),
            seq: w(8),
            golden_crc32: w(9),
            golden_len: w(10),
        })
    }
}

/// A slot's contents: `header`, with `len` and `crc32` those of
/// `payload`, then `payload`.
#[cfg(feature = "alloc")]
pub fn pack(header: SlotHeader, payload: &[u8]) -> alloc::vec::Vec<u8> {
    let header = SlotHeader {
        len: payload.len() as u32,
        crc32: CRC32.checksum(payload),
        ..header
    };
    let mut out = header.encode().to_vec();
    out.extend_from_slice(payload);
    out
}

/// A raw image's slot, without a golden image.
#[cfg(test)]
pub(crate) fn test_pack(
    payload: &[u8],
    load: u32,
    entry: u32,
    version: u32,
    board: u32,
    seq: u32,
) -> alloc::vec::Vec<u8> {
    let header = SlotHeader {
        load,
        entry,
        version,
        board,
        seq,
        ..Default::default()
    };
    pack(header, payload)
}

/// A version as [`opendeskphone_state::FirmwareVersion`] parses it, in the
/// header's form.  `None` if a part is above 255.
#[cfg(feature = "alloc")]
pub fn parse_version(s: &str) -> Option<u32> {
    let v: opendeskphone_state::FirmwareVersion = s.parse().ok()?;
    let [a, b, c] = [v.major, v.minor, v.patch].map(u8::try_from);
    Some(u32::from_be_bytes([a.ok()?, b.ok()?, c.ok()?, 0]))
}

/// Formats an encoded version as `a.b.c`.
pub struct Version(pub u32);

impl core::fmt::Display for Version {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let [a, b, c, _] = self.0.to_be_bytes();
        write!(f, "{a}.{b}.{c}")
    }
}

/// The boot-time state words of a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotState {
    /// Unconfirmed boots recorded.
    pub tries: u32,
    pub confirmed: bool,
    pub revoked: bool,
    tries_word: u32,
}

impl SlotState {
    pub fn bootable(&self) -> bool {
        !self.revoked && (self.confirmed || self.tries < MAX_TRIES)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Golden,
    Slot { index: u8, header: SlotHeader },
}

fn read_u32<F: ReadNorFlash>(flash: &mut F, offset: u32) -> Option<u32> {
    let mut b = [0; 4];
    flash.read(offset, &mut b).ok()?;
    Some(u32::from_le_bytes(b))
}

/// The header and state of an installed slot for `board`, or `None` when
/// the slot holds none.  The payload is not checked.
pub fn inspect<F: ReadNorFlash>(flash: &mut F, board: u32) -> Option<(SlotHeader, SlotState)> {
    let mut b = [0; COMMIT_LEN];
    flash.read(0, &mut b).ok()?;
    let h = SlotHeader::decode(&b).ok()?;
    if h.board != board || h.len as usize > flash.capacity().saturating_sub(HEADER_LEN) {
        return None;
    }
    let tries_word = read_u32(flash, TRIES)?;
    let state = SlotState {
        tries: tries_word.count_zeros(),
        confirmed: read_u32(flash, CONFIRMED)? != u32::MAX,
        revoked: read_u32(flash, REVOKED)? != u32::MAX,
        tries_word,
    };
    Some((h, state))
}

/// Whether the payload matches the header's CRC.  `feed` is called at
/// least every 64 KiB.
pub fn verify_payload<F: ReadNorFlash>(
    flash: &mut F,
    header: &SlotHeader,
    feed: &mut dyn FnMut(),
) -> bool {
    let mut digest = CRC32.digest();
    let mut buf = [0u8; 256];
    let mut pos = 0u32;
    while pos < header.len {
        let n = (header.len - pos).min(buf.len() as u32) as usize;
        if flash.read(HEADER_LEN as u32 + pos, &mut buf[..n]).is_err() {
            return false;
        }
        digest.update(&buf[..n]);
        pos += n as u32;
        if pos.is_multiple_of(0x10000) {
            feed();
        }
    }
    digest.finalize() == header.crc32
}

/// Picks the slot to boot: the bootable slot with the highest `seq` whose
/// payload is intact.  An unconfirmed choice has one more try recorded
/// before this returns.  Blocking and allocation-free; at most 32 slots.
/// `feed` is called at least every 64 KiB of flash read.
pub fn choose<F: ReadNorFlash + MultiwriteNorFlash>(
    slots: &mut [F],
    board: u32,
    feed: &mut dyn FnMut(),
) -> Choice {
    let mut passed: u32 = 0;
    loop {
        let mut best: Option<(usize, SlotHeader, SlotState)> = None;
        for (i, slot) in slots.iter_mut().enumerate() {
            if passed & 1 << i != 0 {
                continue;
            }
            match inspect(slot, board) {
                Some((h, s)) if s.bootable() => {
                    if best.is_none_or(|(_, b, _)| h.seq > b.seq) {
                        best = Some((i, h, s));
                    }
                }
                _ => passed |= 1 << i,
            }
        }
        let Some((i, header, state)) = best else {
            return Choice::Golden;
        };
        let slot = &mut slots[i];
        // A try that cannot be recorded would let a bad image boot forever.
        if verify_payload(slot, &header, feed)
            && (state.confirmed || {
                let w = state.tries_word & state.tries_word.wrapping_sub(1);
                slot.write(TRIES, &w.to_le_bytes()).is_ok()
            })
        {
            return Choice::Slot {
                index: i as u8,
                header,
            };
        }
        passed |= 1 << i;
    }
}

/// Marks the running slot good: it no longer counts tries.
pub fn confirm<F: MultiwriteNorFlash>(slot: &mut F) -> Result<(), F::Error> {
    slot.write(CONFIRMED, &0u32.to_le_bytes())
}

/// Retires a slot: it never boots again until reinstalled.
pub fn revoke<F: MultiwriteNorFlash>(slot: &mut F) -> Result<(), F::Error> {
    slot.write(REVOKED, &0u32.to_le_bytes())
}

/// The `seq` for the next install: 1 + the highest installed.
pub fn next_seq<F: ReadNorFlash>(slots: &mut [F], board: u32) -> u32 {
    slots
        .iter_mut()
        .filter_map(|s| inspect(s, board))
        .map(|(h, _)| h.seq)
        .max()
        .map_or(1, |s| s + 1)
}

/// The slot an update should overwrite: a slot that cannot boot if there
/// is one, else the oldest install.  A confirmed `running` slot is never
/// the target.  While `running` is unconfirmed, a confirmed slot is not
/// the target either, so the running slot is overwritten in its place.
pub fn install_target<F: ReadNorFlash>(slots: &mut [F], board: u32, running: Option<u8>) -> u8 {
    let running_confirmed = running
        .and_then(|i| slots.get_mut(usize::from(i)))
        .and_then(|s| inspect(s, board))
        .map(|(_, s)| s.confirmed);
    let mut target = None;
    for (i, slot) in slots.iter_mut().enumerate() {
        let rank = match inspect(slot, board) {
            _ if Some(i as u8) == running => match running_confirmed {
                Some(false) => u64::MAX,
                _ => continue,
            },
            Some((_, s)) if s.bootable() && s.confirmed && running_confirmed == Some(false) => {
                continue;
            }
            Some((h, s)) if s.bootable() => u64::from(h.seq),
            _ => 0,
        };
        if target.is_none_or(|(_, r)| rank < r) {
            target = Some((i as u8, rank));
        }
    }
    target.map_or(0, |(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::NorMock;
    use embedded_storage::nor_flash::NorFlash;
    use std::string::ToString;

    const BOARD: u32 = 0x1234;
    type Slot = NorMock<0x1000>;

    fn install(slot: &mut Slot, payload: &[u8], seq: u32) -> SlotHeader {
        let mut file = test_pack(
            payload,
            0x8000_2000,
            0x8000_2000,
            0x0100_0000 | seq,
            BOARD,
            seq,
        );
        file.resize(file.len().next_multiple_of(2), 0xFF);
        slot.write(0, &file).unwrap();
        SlotHeader::decode(file[..COMMIT_LEN].try_into().unwrap()).unwrap()
    }

    fn slots() -> [Slot; 2] {
        [Slot::new(4), Slot::new(4)]
    }

    fn pick(s: &mut [Slot; 2]) -> Choice {
        choose(s, BOARD, &mut || {})
    }

    #[test]
    fn empty_slots_boot_golden() {
        assert_eq!(pick(&mut slots()), Choice::Golden);
    }

    #[test]
    fn highest_seq_wins() {
        let mut s = slots();
        install(&mut s[0], b"older!", 1);
        let h = install(&mut s[1], b"newer!", 2);
        assert_eq!(
            pick(&mut s),
            Choice::Slot {
                index: 1,
                header: h
            }
        );
    }

    #[test]
    fn wrong_board_never_boots() {
        let mut s = slots();
        let file = test_pack(b"abcd", 0, 0, 0, BOARD + 1, 1);
        s[0].write(0, &file).unwrap();
        assert_eq!(pick(&mut s), Choice::Golden);
    }

    #[test]
    fn corrupt_payload_falls_back() {
        let mut s = slots();
        let old = install(&mut s[0], b"good", 1);
        install(&mut s[1], b"bad!", 2);
        s[1].data[HEADER_LEN] = 0;
        assert_eq!(
            pick(&mut s),
            Choice::Slot {
                index: 0,
                header: old
            }
        );
    }

    #[test]
    fn unconfirmed_slot_gets_three_tries() {
        let mut s = slots();
        let old = install(&mut s[0], b"old", 1);
        confirm(&mut s[0]).unwrap();
        let new = install(&mut s[1], b"new", 2);
        for _ in 0..MAX_TRIES {
            assert_eq!(
                pick(&mut s),
                Choice::Slot {
                    index: 1,
                    header: new
                }
            );
        }
        assert_eq!(
            pick(&mut s),
            Choice::Slot {
                index: 0,
                header: old
            }
        );
        assert_eq!(
            pick(&mut s),
            Choice::Slot {
                index: 0,
                header: old
            }
        );
    }

    #[test]
    fn confirmed_slot_keeps_booting() {
        let mut s = slots();
        let h = install(&mut s[1], b"new", 2);
        assert_eq!(
            pick(&mut s),
            Choice::Slot {
                index: 1,
                header: h
            }
        );
        confirm(&mut s[1]).unwrap();
        for _ in 0..10 {
            assert_eq!(
                pick(&mut s),
                Choice::Slot {
                    index: 1,
                    header: h
                }
            );
        }
    }

    #[test]
    fn revoked_slot_is_passed_over() {
        let mut s = slots();
        let old = install(&mut s[0], b"old", 1);
        install(&mut s[1], b"new", 2);
        confirm(&mut s[1]).unwrap();
        revoke(&mut s[1]).unwrap();
        assert_eq!(
            pick(&mut s),
            Choice::Slot {
                index: 0,
                header: old
            }
        );
    }

    #[test]
    fn unrecordable_try_is_passed_over() {
        let mut s = slots();
        let old = install(&mut s[0], b"old", 1);
        confirm(&mut s[0]).unwrap();
        install(&mut s[1], b"new", 2);
        s[1].cut_after(0);
        assert_eq!(
            pick(&mut s),
            Choice::Slot {
                index: 0,
                header: old
            }
        );
    }

    #[test]
    fn install_target_and_seq() {
        let mut s = slots();
        assert_eq!(next_seq(&mut s, BOARD), 1);
        assert_eq!(install_target(&mut s, BOARD, None), 0);
        install(&mut s[0], b"a", 1);
        assert_eq!(install_target(&mut s, BOARD, None), 1);
        assert_eq!(install_target(&mut s, BOARD, Some(1)), 0);
        install(&mut s[1], b"b", 2);
        assert_eq!(next_seq(&mut s, BOARD), 3);
        assert_eq!(install_target(&mut s, BOARD, None), 0);
        assert_eq!(install_target(&mut s, BOARD, Some(0)), 1);
    }

    #[test]
    fn unconfirmed_running_slot_keeps_the_confirmed_one() {
        let mut s = slots();
        install(&mut s[0], b"a", 1);
        confirm(&mut s[0]).unwrap();
        install(&mut s[1], b"b", 2);
        assert_eq!(install_target(&mut s, BOARD, Some(1)), 1);
        confirm(&mut s[1]).unwrap();
        assert_eq!(install_target(&mut s, BOARD, Some(1)), 0);
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("1.0.99"), Some(0x0100_6300));
        assert_eq!(parse_version("1.0.99.0"), None);
        assert_eq!(parse_version("1.0.256"), None);
        assert_eq!(Version(0x0100_6300).to_string(), "1.0.99");
    }
}
