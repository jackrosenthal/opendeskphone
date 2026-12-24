//! The replacement of a volume in a simulated flash chip, with the `ubifs`
//! crate as the judge.

use std::collections::{BTreeMap, BTreeSet};
use std::vec::Vec;

use ubifs::ubi::{Dump, UbiGeometry};
use ubifs::ubinize::{self, IniVolume, VolType};

use super::*;

const BLOCKS: u32 = 40;
/// The blocks of each root file system.
const ROOT: u32 = 8;

#[derive(Clone)]
struct Chip {
    data: Vec<u8>,
    bad: BTreeSet<u32>,
    /// The changes until the power is cut.
    power: Option<u32>,
    /// The blocks whose nth change fails.
    worn: BTreeMap<u32, u32>,
}

impl Chip {
    fn block(&mut self, block: u32) -> &mut [u8] {
        assert!(!self.bad.contains(&block), "use of a bad block");
        &mut self.data[block as usize * PEB..][..PEB]
    }

    fn change(&mut self, block: u32) -> Result<bool, NoAnswer> {
        if let Some(power) = &mut self.power {
            *power = power.checked_sub(1).ok_or(NoAnswer)?;
        }
        Ok(self.worn.get_mut(&block).is_none_or(|left| {
            *left = left.saturating_sub(1);
            *left > 0
        }))
    }

    /// The bytes that UBI scans.
    fn dump(&self) -> Vec<u8> {
        let mut data = self.data.clone();
        for &block in &self.bad {
            data[block as usize * PEB..][..PEB].fill(0xff);
        }
        data
    }
}

impl Flash for Chip {
    fn is_bad(&mut self, block: u32) -> Result<bool, NoAnswer> {
        Ok(self.bad.contains(&block))
    }

    fn read(&mut self, page: u32, column: usize, buf: &mut [u8]) -> Result<(), NoAnswer> {
        let at = (page % BLOCK_PAGES) as usize * PAGE + column;
        buf.copy_from_slice(&self.block(page / BLOCK_PAGES)[at..][..buf.len()]);
        Ok(())
    }
}

impl Program for Chip {
    fn erase(&mut self, block: u32) -> Result<bool, NoAnswer> {
        let result = self.change(block);
        if result == Ok(true) {
            self.block(block).fill(0xff);
        }
        result
    }

    fn program(&mut self, page: u32, data: &[u8]) -> Result<bool, NoAnswer> {
        let result = self.change(page / BLOCK_PAGES);
        let at = (page % BLOCK_PAGES) as usize * PAGE;
        let out = &mut self.block(page / BLOCK_PAGES)[at..][..PAGE];
        assert!(out.iter().all(|&b| b == 0xff), "a second write");
        let len = if result == Ok(true) { PAGE } else { PAGE / 3 };
        out[..len].copy_from_slice(&data[..len]);
        result
    }

    fn mark_bad(&mut self, block: u32) -> Result<(), NoAnswer> {
        self.change(BLOCKS)?;
        self.bad.insert(block);
        Ok(())
    }
}

fn content(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i / 5) as u8 ^ seed).collect()
}

/// Two root file systems and the phone's data.
fn device() -> Chip {
    let volume = |id: u32, name: &str, vol_type, data| {
        let ini = IniVolume {
            section: name.into(),
            vol_type,
            image: None,
            vol_id: id,
            vol_size: Some(u64::from(ROOT) * LEB as u64),
            vol_name: name.into(),
            vol_alignment: 1,
            vol_flags: None,
        };
        ubinize::Volume::from_ini(ini, Some(data)).unwrap()
    };
    let mut options = ubinize::Options::new(PEB as u32, PAGE as u32);
    options.image_seq = 77;
    let volumes = [
        volume(0, "rootfs_a", VolType::Static, content(1, 7 * LEB)),
        volume(1, "rootfs_b", VolType::Static, content(2, 5 * LEB + 9)),
        volume(2, "data", VolType::Dynamic, content(3, 3 * LEB)),
    ];
    let mut data = ubinize::build_image(&options, &volumes).unwrap();
    data.resize(BLOCKS as usize * PEB, 0xff);
    Chip {
        data,
        bad: BTreeSet::new(),
        power: None,
        worn: BTreeMap::new(),
    }
}

fn put(chip: &mut Chip, data: &[u8]) -> Result<(), WriteError<()>> {
    let mut rest = data;
    let source = |out: &mut [u8]| {
        let (now, next) = rest.split_at(out.len());
        out.copy_from_slice(now);
        rest = next;
        Ok(())
    };
    replace(chip, 0..BLOCKS, b"rootfs_b", data.len(), source, |_| ())
}

/// The content of the volume `id`, block by block.
fn volume(chip: &Chip, id: u32) -> Vec<Option<Vec<u8>>> {
    let raw = chip.dump();
    let geometry = UbiGeometry::from_peb_size(PEB as u32, PAGE as u32);
    Dump::parse(&raw, geometry).unwrap().volume_lebs(id)
}

/// The volume holds `data`, and the other volumes are as before.
fn check(chip: &Chip, data: &[u8]) {
    let raw = chip.dump();
    let geometry = UbiGeometry::from_peb_size(PEB as u32, PAGE as u32);
    let dump = Dump::parse(&raw, geometry).unwrap();
    dump.verify_static(0).unwrap();
    dump.verify_static(1).unwrap();
    let lebs = dump.volume_lebs(1);
    let lebs: Vec<u8> = lebs.into_iter().flatten().flatten().collect();
    assert!(lebs[..data.len()] == *data);
    let vids = dump.volume_vids(1);
    let used = data.len().div_ceil(LEB) as u32;
    assert!(vids.iter().flatten().all(|v| v.used_ebs == used));
    assert_eq!(vids.iter().flatten().count(), used as usize);
    check_others(chip);
}

fn check_others(chip: &Chip) {
    let old = device();
    assert!(volume(chip, 0) == volume(&old, 0));
    assert!(volume(chip, 2) == volume(&old, 2));
}

#[test]
fn replaces_one_volume() {
    let mut chip = device();
    for (seed, len) in [(4, 8 * LEB), (5, 1), (6, 3 * LEB)] {
        put(&mut chip, &content(seed, len)).unwrap();
        check(&chip, &content(seed, len));
    }
    // Every block has a counter, and the device's number.
    for block in chip.data.chunks(PEB) {
        assert!(block.starts_with(b"UBI#"));
        assert_eq!(be32(block, 24), 77);
    }
    let error = put(&mut chip, &content(0, 8 * LEB + 1)).unwrap_err();
    assert!(matches!(error, WriteError::TooLarge { limit } if limit == 8 * LEB));
    check(&chip, &content(6, 3 * LEB));
}

#[test]
fn clears_the_mark_of_an_update() {
    let mut chip = device();
    for table in 0..2 {
        let record = &mut chip.data[table * PEB + 2 * PAGE + 172..][..172];
        record[13] = 1;
        let crc = CRC.checksum(&record[..168]);
        record[168..].copy_from_slice(&crc.to_be_bytes());
    }
    let attach = |chip: &mut Chip| Volume::attach(chip, 0..BLOCKS, b"rootfs_b").map(|_| ());
    assert_eq!(attach(&mut chip), Err(Error::Unfinished));
    put(&mut chip, &content(4, 2 * LEB)).unwrap();
    assert_eq!(attach(&mut chip), Ok(()));
    check(&chip, &content(4, 2 * LEB));
}

#[test]
fn power_cuts() {
    let new = content(4, 6 * LEB);
    let mut chip = device();
    chip.power = Some(u32::MAX);
    put(&mut chip, &new).unwrap();
    let all = u32::MAX - chip.power.unwrap();
    for cut in (0..all).step_by(29) {
        let mut chip = device();
        chip.power = Some(cut);
        assert!(put(&mut chip, &new).is_err());
        chip.power = None;
        check_others(&chip);
        put(&mut chip, &new).unwrap();
        check(&chip, &new);
    }
}

#[test]
fn worn_blocks() {
    let mut chip = device();
    // An erase, a program, and an erase of a free block fail.
    chip.worn = [(10, 1), (12, 9), (30, 1)].into();
    chip.bad = [39].into();
    let new = content(4, 8 * LEB);
    put(&mut chip, &new).unwrap();
    check(&chip, &new);
    assert_eq!(chip.bad, [10, 12, 30, 39].into());
}
