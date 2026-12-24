//! The installation of `.rom` files into a simulated flash chip.

use odp_boot_recovery::Error;
use odp_boot_ubi::{PEB, Program, WriteError, counter, format};
use odp_t5x_boot::ROM_DEVICE;
use opendeskphone_yealink_image::rom::{Block, Header as RomHeader, Kind, Rom, Text};
use opendeskphone_yealink_image::{BlockCipher, HEADER_LEN};

use super::*;
use crate::bank::blocks;
use crate::firmware::{Firmware, check_start};
use crate::model::Version;

const ALL: u32 = 0x378_0000 / BLOCK as u32;

fn version(id: u8) -> Version {
    Version([id, 0, 0, 0, 0, 0, 0])
}

impl Chip {
    /// Whether the chip answers and has power for one more change.
    fn change(&mut self) -> Result<(), NoAnswer> {
        if let Some(power) = &mut self.power {
            *power = power.checked_sub(1).ok_or(NoAnswer)?;
        }
        Ok(())
    }

    fn fails(&mut self, block: u32) -> bool {
        self.worn.get_mut(&block).is_some_and(|left| {
            *left = left.saturating_sub(1);
            *left == 0
        })
    }
}

impl Program for Chip {
    fn erase(&mut self, block: u32) -> Result<bool, NoAnswer> {
        self.touched.insert(block);
        assert!(!self.bad.contains(&block), "an erase of a bad block");
        if self.change().is_err() {
            // The power is cut in the middle.
            if let Some(data) = self.blocks.get_mut(&block) {
                data[..BLOCK / 3].fill(0xff);
            }
            return Err(NoAnswer);
        }
        if self.fails(block) {
            return Ok(false);
        }
        self.blocks.remove(&block);
        Ok(true)
    }

    fn program(&mut self, page: u32, data: &[u8]) -> Result<bool, NoAnswer> {
        let block = page / BLOCK_PAGES;
        self.touched.insert(block);
        let has_power = self.change().is_ok();
        let fails = self.fails(block);
        let at = (page % BLOCK_PAGES) as usize * PAGE;
        let out = &mut self
            .blocks
            .entry(block)
            .or_insert_with(|| vec![0xff; BLOCK])[at..];
        assert!(out[..PAGE].iter().all(|&b| b == 0xff), "a second write");
        assert!(out.iter().all(|&b| b == 0xff), "a write out of order");
        let len = if has_power && !fails { PAGE } else { PAGE / 3 };
        out[..len].copy_from_slice(&data[..len]);
        match has_power {
            true => Ok(!fails),
            false => Err(NoAnswer),
        }
    }

    fn mark_bad(&mut self, block: u32) -> Result<(), NoAnswer> {
        self.change()?;
        self.bad.insert(block);
        Ok(())
    }
}

fn plain(name: &str, data: &[u8]) -> Block {
    let data = data.to_vec();
    Block::new(Kind::BIN, 0, name, "1", BlockCipher::None, data).unwrap()
}

fn zimage() -> Vec<u8> {
    let mut kernel = kernel();
    kernel.truncate(300_000);
    kernel[0x24..0x28].copy_from_slice(&0x016f_2818u32.to_le_bytes());
    kernel
}

fn squashfs() -> Vec<u8> {
    kernel().repeat(3)
}

fn odp_blocks() -> Vec<Block> {
    vec![
        plain("manifest", b"manifest"),
        plain("stub", &[7; 4096]),
        plain("kernel", &zimage()),
        plain("dtb-t54w", &[54; 1000]),
        plain("dtb-t57w", &[57; 1000]),
        plain("rootfs", &squashfs()),
    ]
}

fn rom(blocks: Vec<Block>, device: &str) -> Vec<u8> {
    let mut header = RomHeader::t5x("26.12.3.0").unwrap();
    header.device = Text::new(device).unwrap();
    Rom {
        header,
        blocks,
        trailer: vec![],
    }
    .encode()
    .unwrap()
}

fn odp() -> Vec<u8> {
    rom(odp_blocks(), ROM_DEVICE)
}

/// Stock's file, with the cipher of the UBIFS nodes, and a signature.
fn stock() -> Vec<u8> {
    stock_of(stock_ubi("uImage"))
}

fn stock_ubi(kernel_name: &str) -> Vec<u8> {
    let image = image(&kernel(), ENTRY);
    ubi(ciphered(volume(kernel_name, image, Compr::Lzo)))
}

fn stock_of(ubi: Vec<u8>) -> Vec<u8> {
    let image = [ubi, vec![0x5a; 512]].concat();
    let rfs = Block::encoded(Kind::BIN, 0, "rfs", "1", BlockCipher::Lzma, &image).unwrap();
    let mut app = Rom {
        header: RomHeader::t5x_app("96.87.0.1").unwrap(),
        blocks: vec![rfs],
        trailer: vec![],
    };
    let blocks = vec![
        plain("bootloader", &[1; 100]),
        plain("app", &app.encode().unwrap()),
    ];
    rom(blocks, "T54W")
}

/// Checks and installs a file for a T54W.
fn put(chip: &mut Chip, bank: Bank, file: &[u8]) -> Result<(), Error> {
    let mut file = file.to_vec();
    let firmware = Firmware::check(&mut file, version(96), &mut || {})?;
    let mut last = 0;
    let needed = firmware.blocks_needed();
    let image = |good| firmware.image(good);
    let result = format(chip, blocks(bank), needed, image, |percent| {
        assert!((last..=100).contains(&percent));
        last = percent;
    });
    assert!(chip.touched.iter().all(|b| blocks(bank).contains(b)));
    result.map_err(|e: WriteError<Error>| Error::from_write(e, needed as usize * PEB))
}

fn is_odp(chip: &mut Chip, bank: Bank) -> bool {
    let Ok(uimage) = chip.load(bank) else {
        return false;
    };
    let odp = ubi::Volume::attach(chip, blocks(bank), b"odp").unwrap();
    let mut root = vec![0; squashfs().len()];
    for (leb, data) in root.chunks_mut(LEB).enumerate() {
        odp.read(chip, leb as u32, 0, data).unwrap();
    }
    uimage[..4096] == [7; 4096] && uimage.ends_with(&[54; 1000]) && root == squashfs()
}

#[test]
fn both_systems_in_both_banks() {
    for bank in [Bank::One, Bank::Two] {
        let mut chip = Chip::default();
        put(&mut chip, bank, &odp()).unwrap();
        assert!(is_odp(&mut chip, bank));
        put(&mut chip, bank, &stock()).unwrap();
        assert!(chip.load(bank).unwrap() == kernel());
        put(&mut chip, bank, &odp()).unwrap();
        assert!(is_odp(&mut chip, bank));
        // Two more for blocks of the volume table.
        for block in blocks(bank) {
            let count = counter(&mut chip, block).unwrap().unwrap();
            assert!((3..=5).contains(&count), "{count}");
        }
    }
}

#[test]
fn bad_files_change_nothing() {
    let without = |name: &str| {
        let mut blocks = odp_blocks();
        blocks.retain(|b| !b.header.name.is(name));
        rom(blocks, ROM_DEVICE)
    };
    let with = |name: &str, data: &[u8]| {
        let mut blocks = odp_blocks();
        let block = blocks.iter_mut().find(|b| b.header.name.is(name));
        block.unwrap().set_data(data.to_vec());
        rom(blocks, ROM_DEVICE)
    };
    let changed = |at: usize| {
        let mut file = odp();
        file[at] ^= 1;
        file
    };
    let mut other = RomHeader::t5x("1.2.3.4").unwrap();
    (other.device_id, other.cids) = (124, [0; 16]);
    other.device = Text::new("T31P").unwrap();
    let other = Rom {
        header: other,
        blocks: vec![],
        trailer: vec![],
    }
    .encode()
    .unwrap();
    // Stock's, without a UBI image.
    let no_image = rom(vec![plain("rfs", &[1; 2 * BLOCK])], "T54W");
    let good_ubi = stock_ubi("uImage");
    // The first two blocks hold the volume table.
    let (tables, volume) = good_ubi.split_at(2 * BLOCK);
    let mut damaged = tables.to_vec();
    (damaged[2 * PAGE], damaged[BLOCK + 2 * PAGE]) = (1, 1);
    let len = odp().len();
    let good = odp();
    let mut answers = vec![];
    for file in [
        vec![],
        good[..100].to_vec(),
        good[..len / 2].to_vec(),
        good[..len - 1].to_vec(),
        changed(20),
        changed(len / 2),
        changed(HEADER_LEN + 9),
        without("manifest"),
        without("rootfs"),
        without("dtb-t54w"),
        with("kernel", &[0; 4096]),
        with("rootfs", &[]),
        with("kernel", &[&zimage()[..], &vec![1; 8 << 20]].concat()),
        with("rootfs", &vec![1; 380 * LEB]),
        other,
        no_image,
        stock_of(volume.to_vec()),
        stock_of([&damaged, volume].concat()),
        stock_of([&tables.repeat(20), volume].concat()),
        stock_of(stock_ubi("zImage")),
    ] {
        let mut chip = Chip::default();
        let error = put(&mut chip, Bank::One, &file).unwrap_err();
        assert!(chip.touched.is_empty(), "{error:?}");
        answers.push(error.to_string());
    }
    assert_eq!(
        answers,
        [
            "File truncated",
            "File truncated",
            "File truncated",
            "File truncated",
            "Checksum mismatch: header",
            "Checksum mismatch: rootfs",
            "Checksum mismatch: header",
            "Missing from file: manifest",
            "Missing from file: rootfs",
            "Missing from file: dtb-t54w",
            "Invalid data: kernel",
            "Missing from file: rootfs",
            "Image too large.  Limit 7340032, got 8693704.",
            "Image too large.  Limit 58195968, got 60817408.",
            "Incorrect model.  Expected T54W, got T31P.",
            "Invalid data: rfs",
            "Invalid data: rfs",
            "Invalid data: rfs",
            "Invalid data: rfs",
            "Missing from file: uImage",
        ]
    );
}

#[test]
fn the_first_packet_tells_the_length_and_the_model() {
    let (odp, stock) = (odp(), stock());
    assert_eq!(check_start(&odp[..512], version(96)).unwrap(), odp.len());
    assert_eq!(
        check_start(&stock[..512], version(142)).unwrap(),
        stock.len()
    );
    assert!(matches!(
        check_start(&stock[..512], version(66)),
        Err(Error::UnknownModel(_))
    ));
}

/// The changes of a whole installation.
fn changes(chip: &Chip, file: &[u8]) -> u32 {
    let mut chip = chip.clone();
    chip.power = Some(u32::MAX);
    put(&mut chip, Bank::One, file).unwrap();
    u32::MAX - chip.power.unwrap()
}

#[test]
fn power_cuts() {
    let mut old = Chip::default();
    put(&mut old, Bank::One, &stock()).unwrap();
    old.touched.clear();
    let file = odp();
    let all = changes(&old, &file);
    let mut ends = [0; 3];
    for cut in (0..all).filter(|c| c % 149 == 0 || *c < 5 || all - c < 5) {
        let mut chip = old.clone();
        chip.power = Some(cut);
        assert!(put(&mut chip, Bank::One, &file).is_err());
        chip.power = None;
        // The old system, no system, or the new one.
        let end = match chip.load(Bank::One) {
            Ok(data) if data == kernel() => 0,
            Err(_) => 1,
            Ok(_) => {
                assert!(is_odp(&mut chip, Bank::One), "{cut}");
                2
            }
        };
        ends[end] += 1;
        put(&mut chip, Bank::One, &file).unwrap();
        assert!(is_odp(&mut chip, Bank::One), "{cut}");
    }
    assert!(ends.iter().all(|&n| n > 0), "{ends:?}");
}

#[test]
fn worn_blocks() {
    let first = FIRST[0];
    let mut chip = Chip {
        bad: [first, first + 7].into(),
        // The first erase, the first page, and a later page fail.
        worn: [(first + 1, 1), (first + 2, 2), (first + 9, 30)].into(),
        ..Chip::default()
    };
    // A read that is wrong once does not make a block bad.
    chip.noise = [((first + 12) * BLOCK_PAGES + 5, 1)].into();
    put(&mut chip, Bank::One, &odp()).unwrap();
    assert!(is_odp(&mut chip, Bank::One));
    let bad = [0, 1, 2, 7, 9].map(|b| first + b);
    assert_eq!(chip.bad, bad.into());

    // A chip that fails as a whole keeps most blocks.
    let mut chip = Chip {
        worn: blocks(Bank::One).map(|b| (b, 1)).collect(),
        ..Chip::default()
    };
    assert!(matches!(
        put(&mut chip, Bank::One, &odp()),
        Err(Error::FlashWrite { .. })
    ));
    assert!(chip.bad.len() < 30);
    let mut chip = Chip {
        bad: blocks(Bank::One).skip(20).collect(),
        ..Chip::default()
    };
    assert!(matches!(
        put(&mut chip, Bank::One, &odp()),
        Err(Error::BadBlocks { .. })
    ));
    assert!(chip.touched.is_empty());
}

#[test]
fn volumes_fit() {
    for bad in [0, 30, 300] {
        let mut chip = Chip {
            bad: blocks(Bank::Two).take(bad).collect(),
            ..Chip::default()
        };
        put(&mut chip, Bank::Two, &odp()).unwrap();
        let table = chip
            .blocks
            .values()
            .find(|b| b[PAGE..].starts_with(b"UBI!") && b[PAGE + 8] == 0x7f)
            .unwrap();
        let size = |i: usize| ubi::be32(table, 2 * PAGE + i * 172);
        // UBI keeps two blocks for the table, and two more.
        let left = ALL - bad as u32 - 4 - size(0) - size(1);
        assert!(size(1) as usize * LEB >= squashfs().len());
        assert!(left <= 40, "{left}");
    }
}
