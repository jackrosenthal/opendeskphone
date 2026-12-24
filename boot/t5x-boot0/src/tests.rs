//! The load of a kernel from a simulated flash chip.

mod install;

use std::collections::{BTreeMap, BTreeSet};

use odp_boot_ubi::{self as ubi, BLOCK_PAGES, CRC, Flash, LEB, NoAnswer, PAGE};
use odp_boot0::uimage::{self, Header};
use odp_t5x_boot::Bank;
use opendeskphone_yealink_image::ubifs::cipher;
use ubifs::Compr;
use ubifs::mkfs;
use ubifs::tree::Inode;
use ubifs::ubinize::{self, IniVolume, VolType, Volume};

use crate::bank::{Crashes, ENTRY, Error, load, load_any};
use crate::ubifs as reader;

const BLOCK: usize = PAGE * BLOCK_PAGES as usize;
const FIRST: [u32; 2] = [0x38_0000 / BLOCK as u32, 0x47c_0000 / BLOCK as u32];

#[derive(Clone, Default)]
struct Chip {
    blocks: BTreeMap<u32, Vec<u8>>,
    bad: BTreeSet<u32>,
    /// Every read of the page is corrupt this many more times.
    noise: BTreeMap<u32, u32>,
    dead: bool,
    /// The changes until the power is cut.
    power: Option<u32>,
    /// From this many changes on, all fail.
    worn: BTreeMap<u32, u32>,
    /// The blocks that somebody tried to change.
    touched: BTreeSet<u32>,
}

impl Flash for Chip {
    fn is_bad(&mut self, block: u32) -> Result<bool, NoAnswer> {
        Ok(self.bad.contains(&block))
    }

    fn read(&mut self, page: u32, column: usize, buf: &mut [u8]) -> Result<(), NoAnswer> {
        let block = page / BLOCK_PAGES;
        assert!(!self.bad.contains(&block), "a read of a bad block");
        if self.dead {
            return Err(NoAnswer);
        }
        let at = (page % BLOCK_PAGES) as usize * PAGE + column;
        match self.blocks.get(&block) {
            Some(data) => buf.copy_from_slice(&data[at..][..buf.len()]),
            None => buf.fill(0xff),
        }
        if let Some(n) = self.noise.get_mut(&page).filter(|n| **n > 0) {
            *n -= 1;
            buf[0] ^= 1;
        }
        Ok(())
    }
}

impl Chip {
    /// Writes `image` to `bank` as stock does, i.e., around the bad blocks.
    fn write(&mut self, bank: Bank, image: &[u8]) {
        let mut block = FIRST[bank as usize];
        for data in image.chunks(BLOCK) {
            while self.bad.contains(&block) {
                block += 1;
            }
            self.blocks.insert(block, data.to_vec());
            block += 1;
        }
    }

    fn load(&mut self, bank: Bank) -> Result<Vec<u8>, Error> {
        let mut out = vec![0x55; 0x10_0000];
        load(self, bank, &mut out).map(|h| out[64..64 + h.size as usize].to_vec())
    }
}

/// A kernel with parts that do and do not compress, and a hole.
fn kernel() -> Vec<u8> {
    let mut seed = 1u32;
    (0..300_001)
        .map(|i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            match i / 50_000 {
                0 | 3 => (seed >> 24) as u8,
                2 => 0,
                _ => (i / 7) as u8,
            }
        })
        .collect()
}

fn image(data: &[u8], load: u32) -> Vec<u8> {
    let header = Header {
        time: 1,
        size: data.len() as u32,
        load,
        entry: load,
        data_crc: uimage::data_crc(data),
        os: uimage::OS_LINUX,
        arch: uimage::ARCH_ARM,
        kind: uimage::TYPE_KERNEL,
        comp: uimage::COMP_NONE,
        name: [0; uimage::NAME_LEN],
    };
    [&header.to_bytes()[..], data].concat()
}

fn volume(file: &str, data: Vec<u8>, compression: Compr) -> Vec<u8> {
    let files = (0..40)
        .map(|i| (format!("other{i}"), Inode::file(0o644, vec![i; 5000])))
        .chain([(file.to_owned(), Inode::file(0o644, data))])
        .collect();
    let mut options = mkfs::Options::new(PAGE as u32, LEB as u32, 400);
    options.default_compr = compression;
    mkfs::mkfs(&Inode::dir(0o755, files), &options)
        .unwrap()
        .to_vec()
}

fn ubi(volume: Vec<u8>) -> Vec<u8> {
    let ini = IniVolume {
        section: "rootfs".into(),
        vol_type: VolType::Dynamic,
        image: None,
        vol_id: 0,
        vol_size: None,
        vol_name: "rootfs".into(),
        vol_alignment: 1,
        vol_flags: None,
    };
    ubinize::build_image(
        &ubinize::Options::new(BLOCK as u32, PAGE as u32),
        &[Volume::from_ini(ini, Some(volume)).unwrap()],
    )
    .unwrap()
}

fn bank(compression: Compr) -> Vec<u8> {
    ubi(volume("uImage", image(&kernel(), ENTRY), compression))
}

/// Ciphers a volume's nodes as stock's newest form does.
fn ciphered(mut volume: Vec<u8>) -> Vec<u8> {
    for leb in volume.chunks_mut(LEB) {
        let mut at = 0;
        while at + 24 <= leb.len() {
            if leb[at..at + 4] != [0x31, 0x18, 0x10, 0x06] {
                at += 8;
                continue;
            }
            let len = u32::from_le_bytes(leb[at + 16..at + 20].try_into().unwrap()) as usize;
            let clear = match leb[at + 20] {
                0 => 0xa0,
                1 => 0x30,
                2 => 0x38,
                6 => 4,
                _ => 0,
            };
            // The log has shorter nodes without a type.
            if clear != 0 && clear < len {
                let node = cipher(0, &leb[at..at + len], clear);
                leb[at..at + len].copy_from_slice(&node);
            }
            at += len.next_multiple_of(8);
        }
    }
    volume
}

#[test]
fn every_form_loads() {
    let plain = volume("uImage", image(&kernel(), ENTRY), Compr::None);
    let lzo = volume("uImage", image(&kernel(), ENTRY), Compr::Lzo);
    let mut superblock = lzo.clone();
    superblock[..4].copy_from_slice(&[0x37, 0x26, 0x90, 0x05]);
    for volume in [plain, lzo.clone(), superblock, ciphered(lzo)] {
        let mut chip = Chip::default();
        chip.write(Bank::Two, &ubi(volume));
        assert!(chip.load(Bank::Two).unwrap() == kernel());
        assert!(chip.load(Bank::One).is_err());
    }
}

#[test]
fn bad_blocks_and_noise() {
    let mut chip = Chip {
        bad: [0, 1, 4, 9].map(|b| FIRST[0] + b).into(),
        ..Chip::default()
    };
    chip.write(Bank::One, &bank(Compr::Lzo));
    let (first, last) = (FIRST[0] * BLOCK_PAGES, (FIRST[0] + 40) * BLOCK_PAGES);
    chip.noise = (first..last).step_by(3).map(|p| (p, 1)).collect();
    assert!(chip.load(Bank::One).unwrap() == kernel());
}

/// Bytes of the VID header of a block.
fn vid(chip: &mut Chip, block: u32, change: impl FnOnce(&mut [u8])) {
    let header = &mut chip.blocks.get_mut(&block).unwrap()[PAGE..][..64];
    change(header);
    let crc = CRC.checksum(&header[..60]);
    header[60..].copy_from_slice(&crc.to_be_bytes());
}

#[test]
fn moved_blocks() {
    let mut chip = Chip::default();
    chip.write(Bank::One, &bank(Compr::Lzo));
    // The volume's first LEB follows the two of the volume table.
    let (old, new) = (FIRST[0] + 2, FIRST[0] + 300);
    let data = chip.blocks[&old].clone();
    chip.blocks.insert(new, data.clone());
    let crc = CRC.checksum(&data[2 * PAGE..][..LEB]);
    vid(&mut chip, new, |h| {
        h[6] = 1;
        h[20..24].copy_from_slice(&(LEB as u32).to_be_bytes());
        h[32..36].copy_from_slice(&crc.to_be_bytes());
        h[47] = 9;
    });
    chip.blocks.get_mut(&old).unwrap()[2 * PAGE..].fill(0);
    assert!(chip.load(Bank::One).unwrap() == kernel(), "the newer copy");

    // A copy that did not end.
    chip.blocks.insert(old, data);
    chip.blocks.get_mut(&new).unwrap()[3 * PAGE] ^= 1;
    assert!(chip.load(Bank::One).unwrap() == kernel(), "the older copy");
}

#[test]
fn damage_is_an_error() {
    let good = bank(Compr::Lzo);
    let load = |change: &dyn Fn(&mut Chip)| {
        let mut chip = Chip::default();
        chip.write(Bank::One, &good);
        change(&mut chip);
        chip.load(Bank::One)
    };
    let file = |e| Err(Error::File(e));
    assert_eq!(
        load(&|c| c.dead = true),
        file(reader::Error::Ubi(ubi::Error::Flash))
    );
    assert_eq!(
        load(&|c| c.blocks.clear()),
        file(reader::Error::Ubi(ubi::Error::NoVolume))
    );
    // Zeros, as a chip that ignores the bus answers.
    assert!(load(&|c| c.blocks.values_mut().for_each(|b| b.fill(0))).is_err());
    // Any lost block is an error, unless the file does not need the block.
    for block in 0..good.len() / BLOCK {
        let lost = load(&|c| drop(c.blocks.remove(&(FIRST[0] + block as u32))));
        assert!(lost.is_err() || lost.unwrap() == kernel(), "{block}");
    }
    // As is a corrupt page.
    for page in (0..good.len() / PAGE).step_by(5) {
        let corrupt = load(&|c| {
            let block = c.blocks.get_mut(&(FIRST[0] + page as u32 / BLOCK_PAGES));
            block.unwrap()[page % BLOCK_PAGES as usize * PAGE..][100..140].fill(0x5a);
        });
        assert!(corrupt.is_err() || corrupt.unwrap() == kernel(), "{page}");
    }
}

#[test]
fn unsuitable_images() {
    let load = |file: &str, data: Vec<u8>| {
        let mut chip = Chip::default();
        chip.write(Bank::One, &ubi(volume(file, data, Compr::Lzo)));
        chip.load(Bank::One)
    };
    assert_eq!(
        load("zImage", kernel()),
        Err(Error::File(reader::Error::NotFound))
    );
    assert_eq!(
        load("uImage", image(&kernel(), 0x0100_0000)),
        Err(Error::Unsupported)
    );
    let mut corrupt = image(&kernel(), ENTRY);
    corrupt[5000] ^= 1;
    assert_eq!(
        load("uImage", corrupt),
        Err(Error::Image(uimage::Error::DataCrc))
    );
    assert_eq!(
        load("uImage", vec![1; 0x10_0001]),
        Err(Error::File(reader::Error::TooLarge))
    );
}

#[test]
fn falls_back_to_the_other_bank() {
    let good = bank(Compr::Lzo);
    let run = |banks: &[Bank], selected, crashes| {
        let mut chip = Chip::default();
        for &bank in banks {
            chip.write(bank, &good);
        }
        let mut marks = vec![];
        let mut out = vec![0; 0x10_0000];
        let mark = |c: Crashes| marks.push(c.to_register());
        let found = load_any(&mut chip, selected, crashes, &mut out, mark, |_| {});
        (found.ok().map(|(bank, _)| bank), marks)
    };
    let none = Crashes::from_register(0);
    let (one, two) = (Bank::One, Bank::Two);
    let register = |c: Crashes| c.to_register();
    let (found, marks) = run(&[one, two], two, none);
    assert_eq!(found, Some(two));
    assert_eq!(marks, [register(none.with(two)), register(none)]);
    assert_eq!(run(&[one], two, none).0, Some(one));
    assert_eq!(run(&[], one, none).0, None);

    // The start after a crash finds the bank that was loading.
    let after = Crashes::from_register(marks[0]);
    assert_eq!(run(&[one, two], two, after).0, Some(one));
    let (found, marks) = run(&[one, two], two, after.with(one));
    assert_eq!((found, marks), (None, vec![]));
    // Not a marker, e.g., after a power cycle.
    assert_eq!(Crashes::from_register(3), none);
}
