//! Stock's flash: its partitions, the `.sip.ld` element header that stock
//! keeps in front of `BootBlock` and each kernel, the score by which
//! stock's updater ranks the two kernel slots, and the stock [`check`],
//! which tells whether a slot holds a committed stock kernel that
//! `vvx-boot0` boots.
//!
//! Stock's updater addresses each partition in logical sectors, a sector
//! per good block of the partition, in order: the partitions' bytes read
//! skipping bad blocks.

use odp_boot_slots::image::uimage;
use odp_boot_slots::nand::{self, Nand};
pub use odp_boot_slots::partition::Partition;

use crate::bootblock::Error;

const MIB: u32 = 1 << 20;

/// A stock kernel's MTD table, with the partitions of each kernel slot.
#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    /// In the order of stock's `/proc/mtd`.
    pub partitions: &'static [Partition],
    /// The partitions of kernel slots 1 and 2 that start with the slot's
    /// element.
    pub kernels: [Partition; 2],
    /// The second halves of the kernel slots, on a layout that splits each
    /// slot in two: the updater's SquashFS, written apart from the element.
    pub fs: Option<[Partition; 2]>,
    /// Where stock's kernels load and start.
    pub load: u32,
}

impl Layout {
    /// `uboot-config-nand`: `BootL1`, `BootBlock`, and the factory data.
    pub const fn uboot_config(&self) -> Partition {
        self.partitions[0]
    }

    pub const fn kernel(&self, slot: Slot) -> Partition {
        self.kernels[slot as usize]
    }

    pub fn fs(&self, slot: Slot) -> Option<Partition> {
        self.fs.map(|fs| fs[slot as usize])
    }

    /// `ubi-nand`, which holds `/ffs0`.
    pub const fn ubi(&self) -> Partition {
        self.partitions[3]
    }

    /// The flash's bytes, which the partitions cover.
    pub fn size(&self) -> u32 {
        self.partitions.iter().map(|p| p.size).sum()
    }
}

/// `BootL1`'s four copies, a block each.
pub const BOOTL1: Partition = part("BootL1", 0, 4 * BLOCK);
/// `BootBlock`: logical sectors 4–15.
pub const BOOTBLOCK: Partition = part("BootBlock", 4 * BLOCK, 12 * BLOCK);

const BLOCK: u32 = crate::layout::BLOCK;

const fn part(name: &'static str, offset: u32, size: u32) -> Partition {
    Partition { name, offset, size }
}

const UBOOT_CONFIG: &str = "uboot-config-nand";
const BOOTROM1: &str = "BootROM1-nand";
const BOOTROM2: &str = "BootROM2-nand";
const UBI: &str = "ubi-nand";
const BOOTROM1_FS: &str = "BootROM1-fs";
const BOOTROM2_FS: &str = "BootROM2-fs";

/// The VVX 300, 310, 400, and 410: 32 MiB kernel slots.
pub const VVX400: Layout = Layout {
    partitions: &[
        part(UBOOT_CONFIG, 0x0000_0000, 8 * MIB),
        part(BOOTROM1, 0x0080_0000, 32 * MIB),
        part(BOOTROM2, 0x0280_0000, 32 * MIB),
        part(UBI, 0x0480_0000, 184 * MIB),
    ],
    kernels: [
        part(BOOTROM1, 0x0080_0000, 32 * MIB),
        part(BOOTROM2, 0x0280_0000, 32 * MIB),
    ],
    fs: None,
    load: 0x0d00_0000,
};

/// The VVX 201 and 150: 16 MiB kernel slots.
pub const VVX201: Layout = Layout {
    partitions: &[
        part(UBOOT_CONFIG, 0x0000_0000, 4 * MIB),
        part(BOOTROM1, 0x0040_0000, 16 * MIB),
        part(BOOTROM2, 0x0140_0000, 16 * MIB),
        part(UBI, 0x0240_0000, 92 * MIB),
    ],
    kernels: [
        part(BOOTROM1, 0x0040_0000, 16 * MIB),
        part(BOOTROM2, 0x0140_0000, 16 * MIB),
    ],
    fs: None,
    load: 0x0a20_0000,
};

/// The VVX 101: the VVX 201's 16 MiB kernel slots, each split in two.
pub const VVX101: Layout = Layout {
    partitions: &[
        part(UBOOT_CONFIG, 0x0000_0000, 4 * MIB),
        part(BOOTROM1, 0x0040_0000, 8 * MIB),
        part(BOOTROM2, 0x0140_0000, 8 * MIB),
        part(UBI, 0x0240_0000, 92 * MIB),
        part(BOOTROM1_FS, 0x00c0_0000, 8 * MIB),
        part(BOOTROM2_FS, 0x01c0_0000, 8 * MIB),
    ],
    kernels: [
        part(BOOTROM1, 0x0040_0000, 8 * MIB),
        part(BOOTROM2, 0x0140_0000, 8 * MIB),
    ],
    fs: Some([
        part(BOOTROM1_FS, 0x00c0_0000, 8 * MIB),
        part(BOOTROM2_FS, 0x01c0_0000, 8 * MIB),
    ]),
    load: 0x0a20_0000,
};

/// Every layout.
pub const LAYOUTS: [&Layout; 3] = [&VVX400, &VVX201, &VVX101];

/// A stock kernel slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    One,
    Two,
}

impl Slot {
    pub const BOTH: [Slot; 2] = [Slot::One, Slot::Two];

    pub fn number(self) -> u8 {
        self as u8 + 1
    }
}

/// The shortest header: the words, then the strings.
pub const HEADER_MIN: usize = 0x24;
/// The longest header this crate takes.
pub const HEADER_MAX: usize = 0x1000;

/// What the header checksum at 0x14 sums.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checksum {
    /// Words 0x04, 0x08, 0x0c, and 0x10.
    Words,
    /// Those words and the payload byte sum at 0x18, as in `BootRom`
    /// elements.
    WithPayloadSum,
}

/// An element: the header, and the payload when the bytes parsed hold all
/// of the payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Element<'a> {
    header: &'a [u8],
    payload: Option<&'a [u8]>,
}

impl<'a> Element<'a> {
    /// Parses the header at the start of `bytes`.  Only the header's
    /// length is checked; the checksums are for the caller.
    pub fn parse(bytes: &'a [u8]) -> Result<Element<'a>, Error> {
        let w = |i| word(bytes, i);
        if bytes.len() < HEADER_MIN {
            return Err(Error::Short);
        }
        let hlen = w(0x08) as usize;
        if !(HEADER_MIN..=HEADER_MAX).contains(&hlen) {
            return Err(Error::HeaderLength);
        }
        let header = bytes.get(..hlen).ok_or(Error::Short)?;
        let payload = hlen
            .checked_add(w(0x04) as usize)
            .and_then(|end| bytes.get(hlen..end));
        Ok(Element { header, payload })
    }

    pub fn header(&self) -> &'a [u8] {
        self.header
    }

    pub fn payload(&self) -> Option<&'a [u8]> {
        self.payload
    }

    /// Word 0, the commit marker: 0 once the element is whole in flash.
    pub fn commit(&self) -> u32 {
        word(self.header, 0)
    }

    pub fn payload_len(&self) -> u32 {
        word(self.header, 0x04)
    }

    pub fn header_len(&self) -> u32 {
        word(self.header, 0x08)
    }

    /// The header and the payload.
    pub fn len(&self) -> u64 {
        u64::from(self.header_len()) + u64::from(self.payload_len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn stored_checksum(&self) -> u32 {
        word(self.header, 0x14)
    }

    pub fn payload_sum(&self) -> u32 {
        word(self.header, 0x18)
    }

    pub fn options(&self) -> u32 {
        word(self.header, 0x20)
    }

    /// What the stored header checksum sums, if it matches.
    pub fn checksum(&self) -> Option<Checksum> {
        let stored = self.stored_checksum();
        if stored == checksum(self.header, Checksum::Words) {
            Some(Checksum::Words)
        } else if stored == checksum(self.header, Checksum::WithPayloadSum) {
            Some(Checksum::WithPayloadSum)
        } else {
            None
        }
    }

    /// Whether the payload's byte sum matches; `None` without the payload.
    pub fn payload_sum_ok(&self) -> Option<bool> {
        self.payload.map(|p| byte_sum(p) == self.payload_sum())
    }

    pub fn name(&self) -> &'a [u8] {
        self.string(0)
    }

    pub fn date(&self) -> &'a [u8] {
        self.string(1)
    }

    pub fn version(&self) -> &'a [u8] {
        self.string(2)
    }

    /// `key=value;` pairs.
    pub fn metadata(&self) -> &'a [u8] {
        self.string(3)
    }

    pub fn copyright(&self) -> &'a [u8] {
        self.string(4)
    }

    /// The `n`th NUL-terminated string after the words; empty when the
    /// header ends first.
    fn string(&self, n: usize) -> &'a [u8] {
        self.header[HEADER_MIN..]
            .split(|&b| b == 0)
            .nth(n)
            .unwrap_or_default()
    }
}

/// The header checksum of `header` for `kind`.
pub fn checksum(header: &[u8], kind: Checksum) -> u32 {
    let words = [0x04, 0x08, 0x0c, 0x10]
        .into_iter()
        .fold(0u32, |s, i| s.wrapping_add(word(header, i)));
    match kind {
        Checksum::Words => words,
        Checksum::WithPayloadSum => words.wrapping_add(word(header, 0x18)),
    }
}

/// The metadata's `Checksum=` value for `header`: the byte sum of the
/// header from 0x24 on, less the bytes of the value.  Returns the value's
/// position in `header` and the sum; `None` without the key.
pub fn metadata_checksum(header: &[u8]) -> Option<(core::ops::Range<usize>, u32)> {
    const KEY: &[u8] = b"Checksum=";
    let strings = header.get(HEADER_MIN..)?;
    let meta_start = HEADER_MIN
        + strings
            .split(|&b| b == 0)
            .take(3)
            .map(|s| s.len() + 1)
            .sum::<usize>();
    let meta = header.get(meta_start..)?;
    let meta = &meta[..meta.iter().position(|&b| b == 0).unwrap_or(meta.len())];
    let key = meta.windows(KEY.len()).position(|w| w == KEY)?;
    let start = meta_start + key + KEY.len();
    let len = header[start..]
        .iter()
        .position(|&b| b == b';' || b == 0)
        .unwrap_or(header.len() - start);
    let value = start..start + len;
    let sum = byte_sum(&header[HEADER_MIN..]).wrapping_sub(byte_sum(&header[value.clone()]));
    Some((value, sum))
}

/// The score by which stock's updater ranks a slot from the slot's
/// element: 4 for a header checksum with the payload sum, plus 2 for word
/// 0 = 0.
pub fn score(e: &Element) -> u8 {
    let checksum = e.stored_checksum() == checksum(e.header, Checksum::WithPayloadSum);
    4 * u8::from(checksum) + 2 * u8::from(e.commit() == 0)
}

/// The score of a whole element, which stock U-Boot boots.
pub const VALID: u8 = 6;

/// Each slot's [`score`] (0 without an element), plus 1 for each slot
/// whose payload sum matches when the two tie.
pub fn scores(slots: [Option<Element>; 2]) -> [u8; 2] {
    let mut s = slots.map(|e| e.as_ref().map_or(0, score));
    if s[0] == s[1] {
        for (s, e) in s.iter_mut().zip(slots) {
            *s += u8::from(e.and_then(|e| e.payload_sum_ok()) == Some(true));
        }
    }
    s
}

/// Why a slot fails the stock check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotError {
    /// A page does not read, or the slot's good blocks end first.
    Read,
    /// The slot starts with no `BootRom` element.
    Element,
    /// Word 0 is not 0.
    Uncommitted,
    /// Word 0x14 is not the sum of the words with the payload sum.
    HeaderChecksum,
    Image(uimage::Error),
    /// The uImage loads elsewhere than the layout's stock kernels.
    Load(u32),
    /// The kernel is longer than the slot or the buffer.
    TooBig,
}

impl core::fmt::Display for SlotError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Read => f.write_str("read failed"),
            Self::Element => f.write_str("no BootRom element"),
            Self::Uncommitted => f.write_str("not committed"),
            Self::HeaderChecksum => f.write_str("header checksum mismatch"),
            Self::Image(e) => write!(f, "{e}"),
            Self::Load(at) => write!(f, "the kernel loads at {at:#x}"),
            Self::TooBig => f.write_str("too big"),
        }
    }
}

/// A stock kernel that passed the stock check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kernel {
    pub header_len: usize,
    pub image: uimage::Header,
    score: u8,
    payload_sum_ok: bool,
}

impl Kernel {
    /// The element's header and the uImage, which the check reads.
    pub fn len(&self) -> usize {
        self.header_len + uimage::HEADER_LEN + self.image.size as usize
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// The uImage's data, in the bytes the check read.
    pub fn data<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        &bytes[self.header_len + uimage::HEADER_LEN..self.len()]
    }
}

/// The stock check, which tells whether `slot` holds a committed stock
/// kernel: an element of header length 0x24 to 0x1000, options low byte
/// 0x10, and the name `BootRom`, with word 0 = 0 and the header checksum
/// with the payload sum; then a uImage whose CRCs pass and which loads at
/// the layout's address.  The kernel's bytes fill `buf[..len]`.
pub fn check<N: Nand>(
    nand: &mut N,
    layout: &Layout,
    slot: Slot,
    buf: &mut [u8],
) -> Result<Kernel, SlotError> {
    let part = layout.kernel(slot);
    let head_len = HEADER_MAX + uimage::HEADER_LEN;
    let head = buf.get_mut(..head_len).ok_or(SlotError::TooBig)?;
    nand::read(nand, &part, head).map_err(|_| SlotError::Read)?;
    let e = Element::parse(head).map_err(|_| SlotError::Element)?;
    if e.options() & 0xff != 0x10 || e.name() != b"BootRom" {
        return Err(SlotError::Element);
    }
    if e.commit() != 0 {
        return Err(SlotError::Uncommitted);
    }
    if e.stored_checksum() != checksum(e.header(), Checksum::WithPayloadSum) {
        return Err(SlotError::HeaderChecksum);
    }
    let header_len = e.header().len();
    let image = uimage::Header::parse(&head[header_len..]).map_err(SlotError::Image)?;
    if image.load != layout.load || image.entry != layout.load {
        return Err(SlotError::Load(image.load));
    }
    let mut k = Kernel {
        header_len,
        image,
        score: 0,
        payload_sum_ok: false,
    };
    let bytes = buf
        .get_mut(..k.len())
        .filter(|b| b.len() <= part.size as usize)
        .ok_or(SlotError::TooBig)?;
    nand::read(nand, &part, bytes).map_err(|_| SlotError::Read)?;
    image.check(k.data(bytes)).map_err(SlotError::Image)?;
    let e = Element::parse(bytes).map_err(|_| SlotError::Element)?;
    k.score = score(&e);
    k.payload_sum_ok = e.payload_sum_ok() == Some(true);
    Ok(k)
}

/// The slot `vvx-boot0` boots in stock mode: of the slots that pass the
/// [`check`], the one with the higher of [`scores`], or slot 1 on a tie.
/// The slot's bytes fill `buf`.  `failed` gets each slot that fails.
pub fn find<N: Nand>(
    nand: &mut N,
    layout: &Layout,
    buf: &mut [u8],
    mut failed: impl FnMut(Slot, SlotError),
) -> Option<(Slot, Kernel)> {
    let kernels = Slot::BOTH.map(|s| {
        check(nand, layout, s, buf)
            .inspect_err(|&e| failed(s, e))
            .ok()
    });
    let slot = match kernels {
        [None, None] => return None,
        [Some(_), None] => Slot::One,
        [None, Some(_)] => Slot::Two,
        [Some(one), Some(two)] => {
            let tie = one.score == two.score;
            let rank = |k: Kernel| k.score + u8::from(tie && k.payload_sum_ok);
            if rank(two) > rank(one) {
                Slot::Two
            } else {
                Slot::One
            }
        }
    };
    match slot {
        // Slot 2's check read last, over slot 1's bytes.
        Slot::One => check(nand, layout, slot, buf).ok(),
        Slot::Two => kernels[1],
    }
    .map(|k| (slot, k))
}

/// Erases the first good block of each slot that passes the stock
/// [`check`], so that `vvx-boot0` leaves stock mode.  Returns the slots
/// erased.
pub fn leave<N: Nand>(
    nand: &mut N,
    layout: &Layout,
    buf: &mut [u8],
) -> Result<[bool; 2], N::Error> {
    let mut erased = [false; 2];
    for s in Slot::BOTH {
        if check(nand, layout, s, buf).is_err() {
            continue;
        }
        let part = layout.kernel(s);
        let first = part.offset / BLOCK;
        for b in first..first + part.size / BLOCK {
            if !nand.is_bad(b)? {
                nand.erase_block(b)?;
                erased[s as usize] = true;
                break;
            }
        }
    }
    Ok(erased)
}

pub fn byte_sum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0u32, |s, &b| s.wrapping_add(b.into()))
}

pub fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::{format, vec};

    use super::*;
    use crate::layout;
    use crate::sim::Snapshot;
    use crate::sim::sample::{self, element};

    #[test]
    fn parses_an_element() {
        let payload = [1u8, 2, 3, 250];
        let bytes = element("BootRom", &payload, Checksum::WithPayloadSum);
        let e = Element::parse(&bytes).unwrap();
        assert_eq!(e.name(), b"BootRom");
        assert_eq!(e.version(), b"5.9.8");
        assert_eq!(e.copyright(), b"(c) 2015");
        assert_eq!(e.payload(), Some(&payload[..]));
        assert_eq!(e.checksum(), Some(Checksum::WithPayloadSum));
        assert_eq!(e.payload_sum_ok(), Some(true));

        let short = Element::parse(&bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(short.payload(), None);
        assert_eq!(short.payload_sum_ok(), None);

        assert_eq!(Element::parse(&bytes[..0x23]), Err(Error::Short));
        assert_eq!(Element::parse(&[0xff; 64]), Err(Error::HeaderLength));
        let mut long = bytes.clone();
        long[8..12].copy_from_slice(&(bytes.len() as u32 + 1).to_le_bytes());
        assert_eq!(Element::parse(&long), Err(Error::Short));
    }

    #[test]
    fn metadata_checksum_skips_its_value() {
        let bytes = element("BootRom", &[0; 4], Checksum::WithPayloadSum);
        let e = Element::parse(&bytes).unwrap();
        let (at, sum) = metadata_checksum(e.header()).unwrap();
        assert_eq!(&e.header()[at.clone()], format!("{sum:#010x}").as_bytes());
        let mut other = bytes.clone();
        other[at.start + 9] ^= 1;
        assert_eq!(metadata_checksum(&other).unwrap().1, sum);
        other[at.end + 1] ^= 1;
        assert_ne!(metadata_checksum(&other).unwrap().1, sum);
    }

    #[test]
    fn scores_slots() {
        let good = element("BootRom", &[9; 100], Checksum::WithPayloadSum);
        let mut uncommitted = good.clone();
        uncommitted[..4].fill(0xff);
        let mut bad_sum = good.clone();
        *bad_sum.last_mut().unwrap() ^= 1;
        let words = element("BootRom", &[9; 100], Checksum::Words);
        let p = |b| Element::parse(b).ok();

        assert_eq!(scores([p(&good), None]), [6, 0]);
        assert_eq!(scores([p(&uncommitted), p(&good)]), [4, 6]);
        assert_eq!(scores([p(&words), p(&good)]), [2, 6]);
        assert_eq!(scores([p(&good), p(&bad_sum)]), [7, 6]);
        assert_eq!(scores([p(&good), p(&good)]), [7, 7]);
        assert_eq!(scores([p(&[0xff; 4096]), None]), [0, 0]);
    }

    fn kernel_element(layout: &Layout) -> std::vec::Vec<u8> {
        element(
            "BootRom",
            &sample::stock_kernel(layout),
            Checksum::WithPayloadSum,
        )
    }

    fn flash(slots: [Option<&[u8]>; 2]) -> Snapshot {
        let mut s = Snapshot::new();
        for (slot, bytes) in Slot::BOTH.into_iter().zip(slots) {
            if let Some(b) = bytes {
                s.put(&VVX400.kernel(slot), b);
            }
        }
        s
    }

    fn checked(bytes: &[u8]) -> Result<Kernel, SlotError> {
        let mut buf = vec![0; 1 << 20];
        check(
            &mut flash([Some(bytes), None]),
            &VVX400,
            Slot::One,
            &mut buf,
        )
    }

    #[test]
    fn checks_a_stock_slot() {
        let good = kernel_element(&VVX400);
        let k = checked(&good).unwrap();
        assert_eq!(k.len(), good.len());

        let mut e = good.clone();
        e[..4].fill(0xff);
        assert_eq!(checked(&e), Err(SlotError::Uncommitted));
        let mut e = good.clone();
        e[0x14] ^= 1;
        assert_eq!(checked(&e), Err(SlotError::HeaderChecksum));
        let mut e = good.clone();
        *e.last_mut().unwrap() ^= 1;
        assert_eq!(checked(&e), Err(SlotError::Image(uimage::Error::DataCrc)));
        assert_eq!(
            checked(&kernel_element(&VVX201)),
            Err(SlotError::Load(VVX201.load))
        );
        let other = element(
            "BootBlock",
            &sample::stock_kernel(&VVX400),
            Checksum::WithPayloadSum,
        );
        assert_eq!(checked(&other), Err(SlotError::Element));
        assert_eq!(checked(&[0xff; 4096]), Err(SlotError::Element));
    }

    #[test]
    fn finds_the_slot_to_boot() {
        let good = kernel_element(&VVX400);
        let mut bad_sum = good.clone();
        let at = Element::parse(&good).unwrap().header().len() + uimage::HEADER_LEN;
        // A data byte and the data CRC change; the payload sum does not
        // match.
        bad_sum[at] ^= 1;
        let h = uimage::Header::parse(&bad_sum[at - uimage::HEADER_LEN..]).unwrap();
        let fixed = uimage::Header {
            data_crc: uimage::data_crc(&bad_sum[at..]),
            ..h
        };
        bad_sum[at - uimage::HEADER_LEN..at].copy_from_slice(&fixed.to_bytes());
        let mut uncommitted = good.clone();
        uncommitted[..4].fill(0xff);

        let found = |slots| {
            let mut buf = vec![0; 1 << 20];
            let mut f = flash(slots);
            let (slot, k) = find(&mut f, &VVX400, &mut buf, |_, _| ())?;
            let bytes = slots[slot as usize].unwrap();
            assert_eq!(&buf[..k.len()], bytes);
            Some(slot)
        };
        assert_eq!(found([None, None]), None);
        assert_eq!(found([Some(&uncommitted), Some(&uncommitted)]), None);
        assert_eq!(found([Some(&uncommitted), Some(&good)]), Some(Slot::Two));
        assert_eq!(found([Some(&good), None]), Some(Slot::One));
        assert_eq!(found([Some(&good), Some(&good)]), Some(Slot::One));
        assert_eq!(found([Some(&bad_sum), Some(&good)]), Some(Slot::Two));
        assert_eq!(found([Some(&good), Some(&bad_sum)]), Some(Slot::One));
    }

    #[test]
    fn leaving_stock_erases_committed_slots() {
        let good = kernel_element(&VVX400);
        let mut f = Snapshot::new();
        f.mark_bad(VVX400.kernel(Slot::Two).offset / layout::BLOCK);
        for slot in Slot::BOTH {
            f.put(&VVX400.kernel(slot), &good);
        }
        let mut buf = vec![0; 1 << 20];
        assert_eq!(leave(&mut f, &VVX400, &mut buf), Ok([true, true]));
        assert_eq!(leave(&mut f, &VVX400, &mut buf), Ok([false, false]));
    }

    #[test]
    fn odp_partitions_lie_in_the_stock_slots() {
        let inside = |p: Partition, q: Partition| {
            q.offset <= p.offset && p.offset + p.size <= q.offset + q.size
        };
        for stock in LAYOUTS {
            let l = layout::Layout::for_blocks(stock.size() / layout::BLOCK).unwrap();
            let mut slot1 = stock.kernel(Slot::One);
            if let Some(fs) = stock.fs(Slot::One) {
                assert_eq!(fs.offset, slot1.offset + slot1.size);
                slot1.size += fs.size;
            }
            assert_eq!(l.kernel_a.offset, slot1.offset);
            assert!(inside(l.recovery, slot1));
            assert!(inside(l.bootenv, slot1));
            assert!(inside(l.factory, stock.uboot_config()));
            assert!(inside(layout::LOADER, stock.uboot_config()));
        }
    }
}
