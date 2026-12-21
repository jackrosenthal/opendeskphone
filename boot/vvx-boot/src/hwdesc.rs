//! The hardware descriptor, `hwDesc`: the MAC address in bytes 0–5 of the
//! block's page 0, then text such as
//! `Part number=3111-46157-002;Revision=3;Region=14;`, ending at the first
//! NUL or `0xff`.

use core::fmt;
use core::ops::Deref;

use crate::layout::{Layout, NAND_128M, NAND_256M, PAGE};

/// Text of at most `N` bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Text<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Text<N> {
    /// `None` when `s` is longer than `N` bytes.
    pub fn new(s: &str) -> Option<Self> {
        let mut bytes = [0; N];
        bytes.get_mut(..s.len())?.copy_from_slice(s.as_bytes());
        Some(Text {
            bytes,
            len: s.len(),
        })
    }

    pub fn as_str(&self) -> &str {
        // Built from a `str` only.
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

impl<const N: usize> Default for Text<N> {
    fn default() -> Self {
        Text {
            bytes: [0; N],
            len: 0,
        }
    }
}

impl<const N: usize> Deref for Text<N> {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> PartialEq<str> for Text<N> {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<const N: usize> PartialEq<&str> for Text<N> {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl<const N: usize> fmt::Debug for Text<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl<const N: usize> fmt::Display for Text<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HwDesc {
    pub mac: [u8; 6],
    pub part: Text<32>,
    /// Empty when absent or longer than the field.
    pub revision: Text<16>,
    /// Empty when absent or longer than the field.
    pub region: Text<16>,
}

/// A row of stock's board table, with the model's flash layout.  The
/// versions are the hardware IDs that stock's updater checks a file's
/// metadata against ([`crate::compat`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Board {
    /// The model's ODP name, such as `VVX400`.
    pub name: &'static str,
    pub phone_type: u8,
    pub gpio: u8,
    pub phy: u8,
    pub dsp: u8,
    /// The display's version, which picks the panel.
    pub lcd: u8,
    pub key: u8,
    pub target_flash: u8,
    pub layout: &'static Layout,
    /// The variant of the package's images that the board takes, such as
    /// [`SWAPPED`], or empty.
    pub variant: &'static str,
}

/// The variant of the VVX 250, 350, and 450 boards whose Speaker and
/// Headset keys and LEDs trade places.
pub const SWAPPED: &str = "swapped";

/// The variant of the VVX 500 boards with the VVX 400's panel, LCD version
/// 0x17.
pub const FX03056: &str = "fx03056";

impl Board {
    /// A board of the model Open Desk Phone names `name`, such as
    /// `VVX400`, whatever the revision.
    pub fn named(name: &str) -> Option<Board> {
        BOARDS.iter().map(|&(_, _, b)| b).find(|b| b.name == name)
    }

    /// Whether ODP has a driver for the board's panel.
    pub fn supported(&self) -> bool {
        let lcds: &[u8] = match self.name {
            "VVX300" | "VVX301" | "VVX310" | "VVX311" => &[0x18],
            "VVX101" | "VVX150" | "VVX201" => &[0x20],
            "VVX250" => &[0x24],
            "VVX450" => &[0x21],
            "VVX500" => &[0x14, 0x17],
            "VVX600" => &[0x12],
            _ => &[0x19],
        };
        lcds.contains(&self.lcd)
    }
}

/// Stock's board table for the supported part numbers, every revision, as
/// the RE repo's `tools/dump-compat.py` dumps the table.
const BOARDS: [(&str, &str, Board); 39] = [
    ("3111-46135-002", "1", VVX300),
    ("3111-46135-002", "3", VVX300),
    ("3111-46157-002", "1", VVX400),
    ("3111-46157-002", "3", VVX400),
    (
        "3111-46161-001",
        "1",
        Board {
            lcd: 0x1a,
            ..VVX310
        },
    ),
    ("3111-46161-001", "2", VVX310),
    ("3111-46161-001", "3", VVX310),
    (
        "3111-46162-001",
        "1",
        Board {
            lcd: 0x17,
            ..VVX410
        },
    ),
    ("3111-46162-001", "2", VVX410),
    ("3111-46162-001", "3", VVX410),
    ("3111-48300-001", "1", VVX301),
    ("3111-48350-001", "1", VVX311),
    ("3111-48400-001", "1", VVX401),
    ("3111-48450-001", "1", VVX411),
    ("3111-40250-001", "1", VVX101),
    ("3111-40450-001", "1", VVX201),
    ("3111-48810-001", "X1", VVX150),
    ("3111-48810-001", "1", VVX150),
    ("3111-48810-001", "2", VVX150),
    ("3111-48820-001", "X1", VVX250),
    (
        "3111-48820-001",
        "1",
        Board {
            variant: SWAPPED,
            ..VVX250
        },
    ),
    ("3111-48820-001", "2", VVX250),
    ("3111-48830-001", "1", VVX350),
    ("3111-48830-001", "2", Board { gpio: 58, ..VVX350 }),
    (
        "3111-48830-001",
        "3",
        Board {
            variant: SWAPPED,
            ..VVX350
        },
    ),
    ("3111-48830-001", "4", VVX350),
    ("3111-48840-001", "1", Board { gpio: 57, ..VVX450 }),
    ("3111-48840-001", "2", VVX450),
    (
        "3111-48840-001",
        "3",
        Board {
            variant: SWAPPED,
            ..VVX450
        },
    ),
    ("3111-48840-001", "4", VVX450),
    ("3111-44500-001", "2", VVX500),
    ("3111-44500-001", "3", VVX500),
    ("3111-44500-001", "4", VVX500),
    ("3111-44500-001", "5", VVX500),
    ("3111-44500-001", "6", VVX500_FX03056),
    (
        "3111-44500-001",
        "7",
        Board {
            gpio: 35,
            ..VVX500_FX03056
        },
    ),
    ("3111-44600-001", "1", VVX600),
    ("3111-44600-001", "2", VVX600),
    ("3111-44600-001", "3", Board { gpio: 40, ..VVX600 }),
];

const fn record(
    name: &'static str,
    [phone_type, gpio, phy, dsp, lcd, key, target_flash]: [u8; 7],
    layout: &'static Layout,
) -> Board {
    Board {
        name,
        phone_type,
        gpio,
        phy,
        dsp,
        lcd,
        key,
        target_flash,
        layout,
        variant: "",
    }
}

// Type, GPIO, PHY, DSP, LCD, key, and target flash.
const VVX300: Board = record("VVX300", [35, 38, 22, 10, 0x18, 27, 5], &NAND_256M);
const VVX400: Board = record("VVX400", [36, 39, 22, 10, 0x19, 28, 5], &NAND_256M);
const VVX310: Board = record("VVX310", [37, 38, 14, 10, 0x18, 27, 5], &NAND_256M);
const VVX410: Board = record("VVX410", [38, 39, 14, 10, 0x19, 28, 5], &NAND_256M);
const VVX301: Board = record("VVX301", [43, 45, 22, 14, 0x18, 27, 5], &NAND_256M);
const VVX311: Board = record("VVX311", [45, 45, 14, 14, 0x18, 27, 5], &NAND_256M);
const VVX401: Board = record("VVX401", [44, 46, 22, 14, 0x19, 28, 5], &NAND_256M);
const VVX411: Board = record("VVX411", [46, 46, 14, 14, 0x19, 28, 5], &NAND_256M);
const VVX101: Board = record("VVX101", [41, 43, 26, 10, 0x20, 31, 4], &NAND_128M);
const VVX201: Board = record("VVX201", [42, 44, 22, 10, 0x20, 31, 4], &NAND_128M);
const VVX150: Board = record("VVX150", [51, 54, 22, 10, 0x20, 34, 4], &NAND_128M);
const VVX250: Board = record("VVX250", [52, 55, 14, 14, 0x24, 35, 5], &NAND_256M);
const VVX350: Board = record("VVX350", [53, 56, 14, 14, 0x19, 27, 5], &NAND_256M);
const VVX450: Board = record("VVX450", [54, 59, 14, 14, 0x21, 28, 5], &NAND_256M);
const VVX500: Board = record("VVX500", [30, 32, 14, 9, 0x14, 24, 5], &NAND_256M);
const VVX500_FX03056: Board = Board {
    lcd: 0x17,
    variant: FX03056,
    ..VVX500
};
const VVX600: Board = record("VVX600", [27, 37, 14, 9, 0x12, 24, 5], &NAND_256M);

/// The block that holds `hwDesc` in `layout`, by the bad block rule: the
/// stock updater's logical sector, counted in good blocks from block 4.
pub fn block(layout: &Layout, mut is_bad: impl FnMut(u32) -> bool) -> Option<u32> {
    (4..layout.hwdesc_search.end)
        .filter(|&b| !is_bad(b))
        .nth((layout.hwdesc_sector - 4) as usize)
}

/// Parses page 0 of the block; `None` without a MAC address and a part
/// number.
pub fn parse(page: &[u8]) -> Option<HwDesc> {
    let mac: [u8; 6] = page.get(..6)?.try_into().ok()?;
    if mac == [0; 6] || mac == [0xff; 6] || mac[0] & 1 != 0 {
        return None;
    }
    let text = &page[6..];
    let text = &text[..text
        .iter()
        .position(|&b| b == 0 || b == 0xff)
        .unwrap_or(text.len())];
    let text = match core::str::from_utf8(text) {
        Ok(t) => t,
        Err(e) => core::str::from_utf8(&text[..e.valid_up_to()]).ok()?,
    };
    let mut d = HwDesc {
        mac,
        part: Text::default(),
        revision: Text::default(),
        region: Text::default(),
    };
    for (key, value) in text.split(';').filter_map(|kv| kv.split_once('=')) {
        match key {
            "Part number" => d.part = Text::new(value).unwrap_or_default(),
            "Revision" => d.revision = Text::new(value).unwrap_or_default(),
            "Region" => d.region = Text::new(value).unwrap_or_default(),
            _ => {}
        }
    }
    (!d.part.is_empty()).then_some(d)
}

/// The descriptor and its block in `layout`: page 0 of [`block`]'s block,
/// or, when that page does not parse, of the first good block in
/// [`Layout::hwdesc_search`] whose page 0 does.  `read(block)` reads page 0
/// of `block`; `None` is a read failure.
pub fn find(
    layout: &Layout,
    mut read: impl FnMut(u32) -> Option<[u8; PAGE as usize]>,
    mut is_bad: impl FnMut(u32) -> bool,
) -> Option<(u32, HwDesc)> {
    let first = block(layout, &mut is_bad);
    let mut try_block = |b: u32| read(b).and_then(|p| parse(&p)).map(|d| (b, d));
    if let Some(found) = first.and_then(&mut try_block) {
        return Some(found);
    }
    layout
        .hwdesc_search
        .clone()
        .filter(|&b| Some(b) != first && !is_bad(b))
        .find_map(try_block)
}

/// The board for a part number and revision.
pub fn board(part: &str, revision: &str) -> Option<Board> {
    BOARDS
        .iter()
        .find(|(p, r, _)| *p == part && *r == revision)
        .map(|&(_, _, b)| b)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec::Vec;

    use super::*;

    const MAC: [u8; 6] = [0x00, 0x04, 0xf2, 0x01, 0x02, 0x03];

    fn page(mac: [u8; 6], text: &[u8]) -> [u8; PAGE as usize] {
        let mut p = [0xff; PAGE as usize];
        p[..6].copy_from_slice(&mac);
        p[6..6 + text.len()].copy_from_slice(text);
        p
    }

    #[test]
    fn parses_a_descriptor() {
        let d = parse(&page(
            MAC,
            b"Part number=3111-46157-002;Revision=3;Region=14;\0junk=1;",
        ))
        .unwrap();
        assert_eq!(d.mac, MAC);
        assert_eq!(d.part, "3111-46157-002");
        assert_eq!(d.revision, "3");
        assert_eq!(d.region, "14");

        // 0xff ends the text as NUL does.
        let d = parse(&page(MAC, b"Region=1;Part number=3111-46162-001")).unwrap();
        assert_eq!(
            (d.part.as_str(), d.revision.as_str()),
            ("3111-46162-001", "")
        );

        let long = [
            b"Part number=3111-46157-002;Revision=".as_slice(),
            &[b'1'; 17],
        ]
        .concat();
        assert_eq!(parse(&page(MAC, &long)).unwrap().revision, "");
    }

    #[test]
    fn needs_a_mac_and_a_part_number() {
        let text = b"Part number=3111-46157-002;";
        assert!(parse(&page([0xff; 6], text)).is_none());
        assert!(parse(&page([0; 6], text)).is_none());
        assert!(parse(&page([0x01, 0, 0, 0, 0, 1], text)).is_none());
        assert!(parse(&page(MAC, b"Revision=3;")).is_none());
        assert!(parse(&page(MAC, b"Part number=;")).is_none());
        assert!(
            parse(&page(
                MAC,
                &[b"Part number=".as_slice(), &[b'9'; 33]].concat()
            ))
            .is_none()
        );
    }

    #[test]
    fn counts_good_blocks_from_block_4() {
        let block = |is_bad: &dyn Fn(u32) -> bool| block(&NAND_256M, is_bad);
        assert_eq!(block(&|_| false), Some(20));
        assert_eq!(block(&|b| b == 4), Some(21));
        assert_eq!(block(&|b| b == 10 || b == 20), Some(22));
        assert_eq!(block(&|b| b == 21), Some(20));
        assert_eq!(block(&|b| (5..60).contains(&b)), None);

        let block = |is_bad: &dyn Fn(u32) -> bool| super::block(&NAND_128M, is_bad);
        assert_eq!(block(&|_| false), Some(23));
        assert_eq!(block(&|b| b == 4 || b == 23), Some(25));
        assert_eq!(block(&|b| (20..30).contains(&b)), None);
    }

    #[test]
    fn finds_a_moved_descriptor() {
        let good = page(MAC, b"Part number=3111-46157-002;Revision=3;");
        let bad = [24];
        let at = |want: u32| {
            move |b: u32| {
                Some(if b == want {
                    good
                } else {
                    [0xff; PAGE as usize]
                })
            }
        };
        let is_bad = |b: u32| bad.contains(&b);
        let l = &NAND_256M;
        assert_eq!(find(l, at(20), is_bad).map(|f| f.0), Some(20));
        assert_eq!(find(l, at(30), is_bad).map(|f| f.0), Some(30));
        // A block marked bad is not searched.
        assert_eq!(find(l, at(24), is_bad), None);
        let mut reads = Vec::new();
        let r = find(
            l,
            |b| {
                reads.push(b);
                None
            },
            |_| false,
        );
        assert_eq!(r, None);
        assert_eq!(reads[0], 20);
        assert_eq!(reads.len(), l.hwdesc_search.len());
    }

    #[test]
    fn boards() {
        let b = board("3111-46157-002", "3").unwrap();
        assert_eq!(b.name, "VVX400");
        assert!(b.supported());
        assert!(board("3111-46300-001", "1").is_none());
        assert!(board("3111-46157-002", "2").is_none());
        assert!(!board("3111-46162-001", "1").unwrap().supported());
        assert!(!board("3111-46161-001", "1").unwrap().supported());
        assert!(board("3111-46161-001", "2").unwrap().supported());
        assert!(board("3111-46135-002", "1").unwrap().supported());
        assert!(board("3111-48350-001", "1").unwrap().supported());
        assert!(board("3111-48810-001", "X1").unwrap().supported());
        assert!(board("3111-48820-001", "X1").unwrap().supported());
        assert_eq!(board("3111-40450-001", "1").unwrap().layout, &NAND_128M);
        assert_eq!(Board::named("VVX150").unwrap().layout, &NAND_128M);
        assert_eq!(Board::named("VVX310").unwrap().layout, &NAND_256M);
        assert!(board("3111-44500-001", "2").unwrap().supported());
        let b = board("3111-44500-001", "6").unwrap();
        assert!(b.supported());
        assert_eq!(b.variant, FX03056);
        assert!(board("3111-44600-001", "3").unwrap().supported());
        assert_eq!(Board::named("VVX700"), None);
    }
}
