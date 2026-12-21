//! Stock's check of a `.sip.ld` header's metadata against the phone
//! (`hwBoardImageHdrCompare` and its caller in stock's updater): each
//! compatibility key sets a mismatch and a missing bit of an error word,
//! and options bits 23–30 clear some errors per image type.  The tables are
//! those the RE repo's `tools/dump-compat.py` dumps, identical in the
//! updater of every model.  An image passes with no error left.

use crate::hwdesc::Board;
use crate::layout::{Layout, NAND_128M};
use crate::stock;

/// Stock's image types, by the header's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    BootBlock,
    BootRom,
    Application,
    FlashImage,
    Container,
    BootL1,
}

impl Kind {
    pub fn from_name(name: &[u8]) -> Option<Kind> {
        Some(match name {
            b"BootBlock" => Kind::BootBlock,
            b"BootRom" => Kind::BootRom,
            b"Application" => Kind::Application,
            b"FlashImage" => Kind::FlashImage,
            b"Container" => Kind::Container,
            b"BootL1" => Kind::BootL1,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::BootBlock => "BootBlock",
            Kind::BootRom => "BootRom",
            Kind::Application => "Application",
            Kind::FlashImage => "FlashImage",
            Kind::Container => "Container",
            Kind::BootL1 => "BootL1",
        }
    }

    /// Whether options word `options` agrees with the type: each type
    /// bit set must be the type's own.  0x08 goes with `BootRom`'s 0x10.
    pub fn agrees(self, options: u32) -> bool {
        let own: &[u32] = match self {
            Kind::BootBlock => &[0x20],
            Kind::BootRom => &[0x08, 0x10],
            Kind::Application => &[0x02],
            Kind::FlashImage => &[0x40],
            Kind::Container => &[0x80],
            Kind::BootL1 => &[0x200],
        };
        [0x02, 0x08, 0x10, 0x20, 0x40, 0x80, 0x200]
            .iter()
            .all(|bit| options & bit == 0 || own.contains(bit))
    }

    /// The options bits that override errors: non-fatal, then fatal.
    fn overrides(self) -> Option<(u32, u32)> {
        match self {
            Kind::BootL1 => Some((1 << 23, 1 << 24)),
            Kind::Application => Some((1 << 25, 1 << 26)),
            Kind::BootRom => Some((1 << 27, 1 << 28)),
            Kind::BootBlock => Some((1 << 29, 1 << 30)),
            Kind::FlashImage | Kind::Container => None,
        }
    }
}

/// What the check reads of the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Phone {
    pub board: Board,
    /// Stock's flash ID: 9 for 128 MiB, 10 for 256 MiB ([`flash_id`]).
    pub flash: u8,
    /// [`region`] of `hwDesc`'s `Region`.
    pub region: i32,
}

/// Stock's NAND ECC type, BCH-8, on every VVX.
const NAND_ECC: i32 = 4;

/// Stock's flash ID for a layout, which picks stock's sector layout.
pub fn flash_id(layout: &Layout) -> u8 {
    match layout.blocks {
        b if b == NAND_128M.blocks => 9,
        _ => 10,
    }
}

/// The phone's region from `hwDesc`'s `Region` value: decimal, and 0 when
/// absent or above 2.
pub fn region(value: &str) -> i32 {
    match strtol(value) {
        n if n > 2 => 0,
        n => n,
    }
}

pub const FLASH: u32 = 0x1;
pub const METADATA_CHECKSUM: u32 = 0x4000_0000;
pub const METADATA_CHECKSUM_MISSING: u32 = 0x8000_0000;
/// A `BootRom` whose version starts with `1.`, which stock does not
/// downgrade to.
pub const DOWNGRADE: u32 = 0x8000;
/// The missing bits, and [`DOWNGRADE`], which a non-fatal override clears.
const MISSING: u32 = 0x2aaa_aaaa;

/// Each key's mismatch bit; its missing bit is the next bit up.
pub const KEYS: [(&str, u32); 11] = [
    ("Flash", FLASH),
    ("TargetFlash", 0x4),
    ("Lcd", 0x10),
    ("Key", 0x40),
    ("Phy", 0x100),
    ("Dsp", 0x400),
    ("Gpio", 0x1000),
    ("PhoneType", 0x1_0000),
    ("NandEcc", 0x4_0000),
    ("Cpu", 0x40_0000),
    ("Region", 0x1000_0000),
];

/// `{id, bit}` entries; the last, with a negative ID, gives the bit for an
/// ID the table lacks.
type Pairs = &'static [(i32, u32)];
/// `{id, bit for the first key, bit for the second}` entries, as [`Pairs`].
type Triples = &'static [(i32, u32, u32)];

const FLASH_IDS: Pairs = &[
    (3, 0x200),
    (4, 0x800),
    (5, 0x1000),
    (6, 0x1_0000),
    (7, 0x2_0000),
    (8, 0x2000),
    (9, 0x4_0000),
    (10, 0x8_0000),
    (11, 0x10_0000),
    (12, 0x20_0000),
    (13, 0x40_0000),
    (15, 0x80_0000),
    (-1, 0x400),
];
const TARGET_FLASH_IDS: Pairs = &[
    (1, 8),
    (4, 32),
    (5, 64),
    (6, 128),
    (7, 256),
    (8, 512),
    (9, 1024),
    (10, 2048),
    (-1, 16),
];
const NAND_ECC_IDS: Pairs = &[(0, 2), (1, 4), (2, 32), (3, 16), (4, 8), (-1, 1)];
const PHY_IDS: Pairs = &[
    (10, 1 << 10),
    (14, 1 << 14),
    (22, 1 << 15),
    (26, 1 << 21),
    (24, 1 << 18),
    (25, 1 << 16),
    (27, 1 << 19),
    (28, 1 << 22),
    (29, 1 << 20),
    (-1, 1 << 7),
];
const DSP_IDS: Pairs = &[
    (7, 1 << 8),
    (9, 1 << 10),
    (10, 1 << 11),
    (11, 1 << 14),
    (14, 1 << 13),
    (15, 1 << 15),
    (16, 1 << 16),
    (17, 1 << 17),
    (-1, 1 << 6),
];
const REGION_IDS: Pairs = &[(0, 2), (1, 4), (2, 8), (-1, 1)];
const LCD_IDS: Triples = &[
    (14, 1 << 16, 0),
    (20, 1 << 22, 0),
    (22, 1 << 23, 0),
    (23, 1 << 24, 0),
    (27, 1 << 31, 0),
    (28, 0, 1 << 1),
    (18, 1 << 20, 0),
    (19, 1 << 28, 0),
    (24, 1 << 27, 0),
    (32, 1 << 30, 0),
    (25, 1 << 28, 0),
    (26, 1 << 25, 0),
    (34, 0, 1 << 3),
    (38, 0, 1 << 6),
    (35, 0, 1 << 2),
    (33, 1 << 28, 0),
    (36, 0, 1 << 4),
    (37, 0, 1 << 5),
    (39, 0, 1 << 7),
    (40, 0, 1 << 8),
    (-1, 1 << 13, 0),
];
const KEY_IDS: Triples = &[
    (15, 1 << 12, 0),
    (24, 1 << 23, 0),
    (26, 1 << 24, 0),
    (27, 1 << 25, 0),
    (28, 1 << 26, 0),
    (30, 1 << 17, 0),
    (31, 1 << 27, 0),
    (32, 1 << 28, 0),
    (33, 1 << 29, 0),
    (34, 1 << 30, 0),
    (35, 1 << 31, 0),
    (36, 0, 1 << 0),
    (37, 0, 1 << 1),
    (38, 0, 1 << 2),
    (39, 0, 1 << 3),
    (-1, 1 << 10, 0),
];
const GPIO_IDS: Triples = &[
    (21, 1 << 21, 0),
    (23, 1 << 23, 0),
    (32, 1 << 31, 0),
    (35, 0, 1 << 3),
    (37, 0, 1 << 5),
    (40, 0, 1 << 8),
    (34, 0, 1 << 2),
    (38, 0, 1 << 6),
    (43, 0, 1 << 14),
    (44, 0, 1 << 15),
    (39, 0, 1 << 7),
    (45, 0, 1 << 16),
    (46, 0, 1 << 17),
    (47, 0, 1 << 13),
    (48, 0, 1 << 18),
    (50, 0, 1 << 10),
    (52, 0, 1 << 19),
    (51, 0, 1 << 11),
    (53, 0, 1 << 20),
    (54, 0, 1 << 21),
    (55, 0, 1 << 22),
    (56, 0, 1 << 23),
    (57, 0, 1 << 24),
    (58, 0, 1 << 25),
    (59, 0, 1 << 26),
    (60, 0, 1 << 27),
    (61, 0, 1 << 28),
    (62, 0, 1 << 29),
    (63, 0, 1 << 30),
    (-1, 1 << 14, 0),
];
const PHONE_TYPE_IDS: Triples = &[
    (18, 1 << 22, 0),
    (30, 0, 1 << 2),
    (27, 0, 1 << 0),
    (33, 0, 1 << 4),
    (35, 0, 1 << 7),
    (41, 0, 1 << 13),
    (42, 0, 1 << 14),
    (36, 0, 1 << 8),
    (37, 0, 1 << 9),
    (38, 0, 1 << 10),
    (43, 0, 1 << 15),
    (44, 0, 1 << 16),
    (45, 0, 1 << 17),
    (46, 0, 1 << 18),
    (40, 0, 1 << 12),
    (49, 0, 1 << 11),
    (47, 0, 1 << 19),
    (48, 0, 1 << 20),
    (50, 0, 1 << 21),
    (51, 0, 1 << 22),
    (52, 0, 1 << 23),
    (53, 0, 1 << 24),
    (54, 0, 1 << 25),
    (55, 0, 1 << 26),
    (56, 0, 1 << 27),
    (57, 0, 1 << 28),
    (58, 0, 1 << 29),
    (-1, 1 << 14, 0),
];

/// The value of `key` in `meta`'s `key=value;` pairs, as stock looks keys
/// up: each search for `=` starts after the last `;`, so a pair without
/// `=` hides the pair after it.  Values keep at most 127 bytes.
pub fn value<'a>(meta: &'a [u8], key: &str) -> Option<&'a [u8]> {
    let mut at = 0;
    loop {
        let eq = at + meta[at..].iter().position(|&b| b == b'=')?;
        let start = eq + 1;
        let semi = meta[start..].iter().position(|&b| b == b';');
        if &meta[at..eq] == key.as_bytes() {
            let end = semi.map_or(meta.len(), |n| start + n);
            return Some(&meta[start..end.min(start + 127)]);
        }
        at = start + semi? + 1;
    }
}

/// C's `strtoul(s, NULL, 0)` on a 32-bit `unsigned long`.
fn strtoul(s: &[u8]) -> u32 {
    let s = s.trim_ascii_start();
    let (negative, s) = match s {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, s),
    };
    let (radix, digits) = match s {
        [b'0', b'x' | b'X', rest @ ..] if rest.first().is_some_and(u8::is_ascii_hexdigit) => {
            (16, rest)
        }
        [b'0', ..] => (8, s),
        _ => (10, s),
    };
    let mut n: u32 = 0;
    for &b in digits {
        let Some(d) = (b as char).to_digit(radix) else {
            break;
        };
        match n.checked_mul(radix).and_then(|n| n.checked_add(d)) {
            Some(v) => n = v,
            None => return u32::MAX,
        }
    }
    if negative { n.wrapping_neg() } else { n }
}

/// C's `strtol(s, NULL, 10)` on a 32-bit `long`.
fn strtol(s: &str) -> i32 {
    let s = s.trim_ascii_start();
    let (negative, digits) = match s.as_bytes() {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        b => (false, b),
    };
    let mut n: i64 = 0;
    for d in digits.iter().take_while(|b| b.is_ascii_digit()) {
        n = (n * 10 + i64::from(d - b'0')).min(1 << 31);
    }
    let n = if negative { -n } else { n };
    n.clamp(i32::MIN.into(), i32::MAX.into()) as i32
}

/// The keys' shared found flag: set by a found key, cleared by a one-key
/// check of a missing key, and left as is by a two-key check of a missing
/// pair.
struct Lookup<'a> {
    meta: &'a [u8],
    found: bool,
}

impl Lookup<'_> {
    fn one(&mut self, key: &str, id: i32, table: Pairs, mismatch: u32) -> u32 {
        let missing = mismatch << 1;
        let Some(v) = value(self.meta, key) else {
            self.found = false;
            return missing;
        };
        self.found = true;
        let v = strtoul(v);
        match table.iter().find(|&&(t, _)| t == id || t < 0) {
            Some(&(t, bit)) if t >= 0 => {
                if v & bit == 0 {
                    mismatch
                } else {
                    0
                }
            }
            Some(&(_, bit)) if v & bit != 0 => 0,
            _ => mismatch | missing,
        }
    }

    fn two(&mut self, keys: [&str; 2], id: i32, table: Triples, mismatch: u32) -> u32 {
        let missing = mismatch << 1;
        let [v1, v2] = keys.map(|k| value(self.meta, k).map(strtoul));
        if v1.is_some() || v2.is_some() {
            self.found = true;
        }
        if !self.found {
            return missing;
        }
        let (v1, v2) = (v1.unwrap_or(0), v2.unwrap_or(0));
        match table.iter().find(|&&(t, ..)| t == id || t < 0) {
            Some(&(t, b1, b2)) if t >= 0 => {
                if v1 & b1 == 0 && v2 & b2 == 0 {
                    mismatch
                } else {
                    0
                }
            }
            Some(&(_, b1, _)) if v1 & b1 != 0 => 0,
            _ => mismatch | missing,
        }
    }
}

/// The error bits of the header's metadata against `phone`, before any
/// override (`hwBoardImageHdrCompare`).
pub fn errors(header: &[u8], phone: &Phone) -> u32 {
    let meta = stock::Element::parse(header).map_or(&[][..], |e| e.metadata());
    // The byte sum of the strings, less the value's bytes.
    let mut e = match value(meta, "Checksum") {
        None => return METADATA_CHECKSUM_MISSING,
        Some(v) => {
            let sum =
                stock::byte_sum(&header[stock::HEADER_MIN..]).wrapping_sub(stock::byte_sum(v));
            if strtoul(v) == sum {
                0
            } else {
                METADATA_CHECKSUM
            }
        }
    };
    let b = &phone.board;
    let mut l = Lookup { meta, found: false };
    // `Flash` leaves the found flag alone.
    let flash = l.found;
    e |= l.one("Flash", phone.flash.into(), FLASH_IDS, FLASH);
    l.found = flash;
    e |= l.one("TargetFlash", b.target_flash.into(), TARGET_FLASH_IDS, 0x4);
    e |= l.one("NandEcc", NAND_ECC, NAND_ECC_IDS, 0x4_0000);
    e |= l.two(["Lcd", "Lcd2"], b.lcd.into(), LCD_IDS, 0x10);
    e |= l.two(["Key", "Key2"], b.key.into(), KEY_IDS, 0x40);
    e |= l.one("Phy", b.phy.into(), PHY_IDS, 0x100);
    e |= l.one("Dsp", b.dsp.into(), DSP_IDS, 0x400);
    e |= l.two(["Gpio", "Gpio2"], b.gpio.into(), GPIO_IDS, 0x1000);
    e |= match value(meta, "Cpu").map(strtoul) {
        None => 0x80_0000,
        Some(v) if v & 0x800 == 0 => 0x40_0000,
        Some(_) => 0,
    };
    e |= l.two(
        ["PhoneType", "PhoneType2"],
        b.phone_type.into(),
        PHONE_TYPE_IDS,
        0x1_0000,
    );
    e |= l.one("Region", phone.region, REGION_IDS, 0x1000_0000);
    if !l.found && phone.region == 0 {
        e &= !0x2000_0000;
    }
    e
}

/// The errors of a header of `kind` against `phone` after the header's
/// overrides; 0 passes.
pub fn check(header: &[u8], kind: Kind, phone: &Phone) -> u32 {
    let mut e = errors(header, phone) & !0x8;
    let options = stock::word(header, 0x20);
    match kind {
        Kind::BootBlock => e &= 0xffcf_7ff7,
        Kind::BootL1 => e &= 0xcfcf_7ff7,
        Kind::BootRom => {
            e &= !DOWNGRADE;
            if stock::Element::parse(header).is_ok_and(|h| h.version().starts_with(b"1.")) {
                e |= DOWNGRADE;
            }
        }
        Kind::FlashImage => e &= 0xffcf_fff7,
        Kind::Application | Kind::Container => {}
    }
    if let Some((non_fatal, fatal)) = kind.overrides() {
        if options & non_fatal != 0 {
            e &= !MISSING;
        }
        if options & fatal != 0 {
            e = 0;
        }
    }
    e
}

/// The keys whose bits `errors` sets, by name.
pub fn failed(errors: u32) -> impl Iterator<Item = &'static str> {
    let checksum = [
        ("Checksum", METADATA_CHECKSUM),
        ("Checksum (missing)", METADATA_CHECKSUM_MISSING),
        ("the version, a downgrade", DOWNGRADE),
    ];
    KEYS.into_iter()
        .filter(move |&(_, bit)| errors & (bit | bit << 1) != 0)
        .chain(
            checksum
                .into_iter()
                .filter(move |&(_, bit)| errors & bit != 0),
        )
        .map(|(name, _)| name)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::string::String;
    use std::vec::Vec;

    use super::*;
    use crate::hwdesc;
    use crate::sim::sample::header;

    fn phone(part: &str, revision: &str, region: i32) -> Phone {
        let board = hwdesc::board(part, revision).unwrap();
        Phone {
            board,
            flash: flash_id(board.layout),
            region,
        }
    }

    /// The 5.9.8 VVX 400 image's `BootRom` keys.
    const VVX400: &str = "Iter=A;BuildID=4127;Config=11;Cpu=2048;Dsp=2048;Flash=524288;\
        Gpio2=192;Key=100663296;Lcd=402653184;NandEcc=8;PhoneType2=1920;Phy=49152;Region=14;\
        TargetFlash=64;";

    fn bootrom(meta: &str, options: u32) -> Vec<u8> {
        header("BootRom", "5.9.8", meta, 0x10 | options)
    }

    #[test]
    fn the_vvx400_image_fits_the_300_family() {
        let h = bootrom(VVX400, 0);
        for part in ["3111-46135-002", "3111-46157-002", "3111-46161-001"] {
            assert_eq!(check(&h, Kind::BootRom, &phone(part, "3", 0)), 0, "{part}");
        }
        assert_eq!(
            check(&h, Kind::BootRom, &phone("3111-46162-001", "2", 1)),
            0
        );
        // The 301's phone type and DSP, and the 201's flash, among others.
        let e = check(&h, Kind::BootRom, &phone("3111-48300-001", "1", 0));
        assert_eq!(e, 0x1_1400);
        let e = check(&h, Kind::BootRom, &phone("3111-40450-001", "1", 0));
        assert_eq!(e & 0x3, FLASH);
        let names: Vec<_> = failed(e).collect();
        assert!(
            names.contains(&"Flash") && names.contains(&"Lcd"),
            "{names:?}"
        );
    }

    #[test]
    fn missing_keys() {
        let p = phone("3111-46157-002", "3", 0);
        let without = |key: &str| {
            let meta: String = VVX400
                .split_inclusive(';')
                .filter(|kv| !kv.starts_with(&format!("{key}=")))
                .collect();
            check(&bootrom(&meta, 0), Kind::BootRom, &p)
        };
        assert_eq!(without("Flash"), 0x2);
        assert_eq!(without("Phy"), 0x200);
        assert_eq!(without("Cpu"), 0x80_0000);
        // TargetFlash's missing bit always clears.
        assert_eq!(without("TargetFlash"), 0);
        // Present keys before a missing pair check the pair as zeros.
        assert_eq!(without("Lcd"), 0x10);
        // A missing Region on a phone of region 0 passes.
        assert_eq!(without("Region"), 0);
        assert_eq!(
            check(
                &bootrom(&VVX400.replace("Region=14;", ""), 0),
                Kind::BootRom,
                &phone("3111-46157-002", "3", 1)
            ),
            0x2000_0000
        );
        let mut h = bootrom(VVX400, 0);
        let (at, _) = stock::metadata_checksum(&h).unwrap();
        h[at.start + 9] ^= 1;
        assert_eq!(check(&h, Kind::BootRom, &p), METADATA_CHECKSUM);
    }

    #[test]
    fn overrides() {
        let p = phone("3111-48300-001", "1", 1);
        let meta = VVX400.replace("Region=14;", "");
        let e = check(&bootrom(&meta, 0), Kind::BootRom, &p);
        assert_eq!(e, 0x2001_1400);
        assert_eq!(check(&bootrom(&meta, 1 << 27), Kind::BootRom, &p), 0x1_1400);
        assert_eq!(check(&bootrom(&meta, 1 << 28), Kind::BootRom, &p), 0);
        // Another type's bits do not count.
        assert_eq!(check(&bootrom(&meta, 1 << 30), Kind::BootRom, &p), e);
        let l1 = header("BootL1", "5.9.8", &meta, 0x200);
        assert_eq!(check(&l1, Kind::BootL1, &p), 0x1_1400);
        let old = header("BootRom", "1.2.3", VVX400, 0x10);
        let p = phone("3111-46157-002", "3", 0);
        assert_eq!(check(&old, Kind::BootRom, &p), DOWNGRADE);
        let old = header("BootRom", "1.2.3", VVX400, 0x10 | 1 << 27);
        assert_eq!(check(&old, Kind::BootRom, &p), 0);
    }

    #[test]
    fn looks_values_up_as_stock_does() {
        assert_eq!(value(b"A=1;B=2;", "B"), Some(&b"2"[..]));
        assert_eq!(value(b"A=1;B=2", "B"), Some(&b"2"[..]));
        assert_eq!(value(b"AB=1;", "B"), None);
        // A pair without `=` hides the next pair.
        assert_eq!(value(b"junk;B=2;C=3;", "B"), None);
        assert_eq!(value(b"junk;B=2;C=3;", "C"), Some(&b"3"[..]));
        assert_eq!(strtoul(b"0x1f;"), 0x1f);
        assert_eq!(strtoul(b"017"), 0o17);
        assert_eq!(strtoul(b"99999999999"), u32::MAX);
        assert_eq!(strtoul(b"x"), 0);
        assert_eq!(region("14"), 0);
        assert_eq!(region("2"), 2);
        assert_eq!(region(""), 0);
    }

    #[test]
    fn types_agree_with_options() {
        assert!(Kind::BootRom.agrees(0x18));
        assert!(Kind::Container.agrees(0x80 | 1 << 27));
        assert!(!Kind::Application.agrees(0x12));
        assert!(!Kind::BootBlock.agrees(0x10));
        assert!(Kind::BootBlock.agrees(0));
    }
}
