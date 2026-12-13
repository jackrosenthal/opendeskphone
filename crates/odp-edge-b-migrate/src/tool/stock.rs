//! What the stock firmware tells about the phone: the kernel command line,
//! the swap areas, and the mounts.

use odp_edge_b_boot::layout::{BLOCK, BOOTENV, FLASH_SIZE};

/// One stock MTD partition.  Offsets and sizes are bytes in the whole
/// flash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    /// `mtdN`.
    pub index: u32,
    pub offset: u64,
    pub size: u64,
}

impl Part {
    pub fn end(&self) -> u64 {
        self.offset + self.size
    }

    pub fn contains(&self, offset: u64) -> bool {
        (self.offset..self.end()).contains(&offset)
    }
}

/// The stock partitions, in flash order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub parts: Vec<Part>,
}

/// The partition stock swaps to.  Open Desk Phone's `bootenv`, `kernel_a`,
/// `kernel_b`, and `recovery` lie in its end.
pub const SWAP: &str = "swap";
/// The partition whose UBI volume of the same name holds stock's root
/// file system, which stock U-Boot reads the flip's files from.
pub const ROOTFS: &str = "rootfs";

impl Layout {
    pub fn containing(&self, offset: u64) -> Option<&Part> {
        self.parts.iter().find(|p| p.contains(offset))
    }

    /// The swap partition, once [`Layout::check`] has passed.
    pub fn swap(&self) -> &Part {
        self.containing(BOOTENV.offset.into()).expect("checked")
    }

    /// What stock's swap keeps, in KiB: the swap partition up to
    /// `bootenv`.
    pub fn swap_kib(&self) -> u64 {
        (u64::from(BOOTENV.offset) - self.swap().offset) / 1024
    }

    /// Checks that block 0 starts a partition, that Open Desk Phone's
    /// partitions lie in the end of the swap partition and in no other,
    /// and that the swap partition keeps some swap.
    pub fn check(&self) -> Result<(), String> {
        let first = self.containing(0).ok_or("no partition holds block 0")?;
        if first.offset != 0 || first.size < BLOCK.into() {
            return Err(format!("{} does not hold all of block 0", first.name));
        }
        let start = u64::from(BOOTENV.offset);
        let end = u64::from(FLASH_SIZE);
        let swap = self
            .containing(start)
            .ok_or_else(|| format!("no partition holds {start:#x}"))?;
        if swap.name != SWAP {
            return Err(format!(
                "{} holds {start:#x}, in place of the swap partition",
                swap.name
            ));
        }
        if swap.end() != end || swap.offset >= start {
            return Err(format!(
                "the swap partition lies at {:#x} to {:#x}, and does not reach from before \
                 {start:#x} to the end of flash, {end:#x}",
                swap.offset,
                swap.end()
            ));
        }
        if let Some(other) = self
            .parts
            .iter()
            .find(|p| p.index != swap.index && p.offset < end && p.end() > start)
        {
            return Err(format!("{} overlaps the swap partition's end", other.name));
        }
        Ok(())
    }
}

/// The value of `key=` on the command line.
pub fn cmdline_value<'a>(cmdline: &'a str, key: &str) -> Option<&'a str> {
    cmdline
        .split_ascii_whitespace()
        .find_map(|w| w.strip_prefix(key)?.strip_prefix('='))
}

/// A size or offset of `mtdparts=`: decimal or `0x` hexadecimal, with an
/// optional `k`, `m`, or `g`.
fn number(text: &str) -> Option<u64> {
    let (digits, shift) = match text.as_bytes().last()? {
        b'k' | b'K' => (&text[..text.len() - 1], 10),
        b'm' | b'M' => (&text[..text.len() - 1], 20),
        b'g' | b'G' => (&text[..text.len() - 1], 30),
        _ => (text, 0),
    };
    let n = match digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        Some(hex) => u64::from_str_radix(hex, 16).ok()?,
        None => digits.parse().ok()?,
    };
    n.checked_mul(1 << shift)
}

/// The partitions of the first device in `mtdparts=` on the command line,
/// by name, offset, and size.  `-` as a size means the rest of the flash.
pub fn mtdparts(cmdline: &str) -> Result<Vec<(String, u64, u64)>, String> {
    let value = cmdline_value(cmdline, "mtdparts").ok_or("no mtdparts= on the command line")?;
    let device = value.split(';').next().unwrap_or_default();
    let (_, list) = device
        .split_once(':')
        .ok_or_else(|| format!("mtdparts={value} names no partitions"))?;
    let mut parts = Vec::new();
    let mut next = 0;
    for def in list.split(',') {
        let bad = || format!("mtdparts={value}: cannot read {def:?}");
        let (spec, rest) = def.split_once('(').ok_or_else(bad)?;
        let (name, flags) = rest.split_once(')').ok_or_else(bad)?;
        if !matches!(flags, "" | "ro" | "lk" | "rolk") {
            return Err(bad());
        }
        let (size, offset) = match spec.split_once('@') {
            Some((size, offset)) => (size, Some(number(offset).ok_or_else(bad)?)),
            None => (spec, None),
        };
        let offset = offset.unwrap_or(next);
        let size = match size {
            "-" => u64::from(FLASH_SIZE).checked_sub(offset).ok_or_else(bad)?,
            n => number(n).ok_or_else(bad)?,
        };
        next = offset.checked_add(size).ok_or_else(bad)?;
        parts.push((name.to_owned(), offset, size));
    }
    Ok(parts)
}

/// The active swap areas in `/proc/swaps`, by file name and size in KiB.
pub fn swaps(text: &str) -> Vec<(&str, u64)> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let mut words = line.split_ascii_whitespace();
            let name = words.next()?;
            let size = words.nth(1)?.parse().ok()?;
            Some((name, size))
        })
        .collect()
}

/// The device, mount point, and type of the mount that holds `path`, from
/// `/proc/mounts`.
pub fn mount_of<'a>(mounts: &'a str, path: &str) -> Option<(&'a str, &'a str, &'a str)> {
    mounts
        .lines()
        .filter_map(|line| {
            let mut words = line.split_ascii_whitespace();
            Some((words.next()?, words.next()?, words.next()?))
        })
        .filter(|(_, at, _)| {
            path.strip_prefix(at)
                .is_some_and(|rest| at.ends_with('/') || rest.is_empty() || rest.starts_with('/'))
        })
        .max_by_key(|(_, at, _)| at.len())
}

/// `fw_printenv`'s output, as names and values.
pub fn env(text: &str) -> Vec<(&str, &str)> {
    text.lines().filter_map(|l| l.split_once('=')).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_mtdparts() {
        let cmdline = "console=ttyS0 mtdparts=nand:2m(boot)ro,0x100000(env),512k@0x400000(a),\
                       -(rest) quiet";
        assert_eq!(
            mtdparts(cmdline).unwrap(),
            [
                ("boot".into(), 0, 0x20_0000),
                ("env".into(), 0x20_0000, 0x10_0000),
                ("a".into(), 0x40_0000, 0x8_0000),
                ("rest".into(), 0x48_0000, u64::from(FLASH_SIZE) - 0x48_0000),
            ]
        );
        for bad in [
            "quiet",
            "mtdparts=nand",
            "mtdparts=nand:2m",
            "mtdparts=nand:2x(a)",
            "mtdparts=nand:2m(a)rw",
            "mtdparts=nand:-@0x9000000(a)",
        ] {
            assert!(mtdparts(bad).is_err(), "{bad}");
        }
    }

    fn layout(parts: &[(&str, u64, u64)]) -> Layout {
        Layout {
            parts: parts
                .iter()
                .enumerate()
                .map(|(i, (name, offset, size))| Part {
                    name: (*name).into(),
                    index: i as u32,
                    offset: *offset,
                    size: *size,
                })
                .collect(),
        }
    }

    #[test]
    fn checks_the_layout() {
        let start = u64::from(BOOTENV.offset);
        let end = u64::from(FLASH_SIZE);
        let good = layout(&[
            ("boot", 0, 0x20_0000),
            ("swap", start - 0x10_0000, end - start + 0x10_0000),
        ]);
        assert_eq!(good.check(), Ok(()));
        assert_eq!(good.swap_kib(), 1024);
        for parts in [
            vec![
                ("boot", 0x2_0000, 0x20_0000),
                ("swap", start - 0x10_0000, end - start + 0x10_0000),
            ],
            vec![
                ("boot", 0, 0x1000),
                ("swap", start - 0x10_0000, end - start + 0x10_0000),
            ],
            vec![
                ("boot", 0, 0x20_0000),
                ("data", start - 0x10_0000, end - start + 0x10_0000),
            ],
            vec![("boot", 0, 0x20_0000), ("swap", start, end - start)],
            vec![
                ("boot", 0, 0x20_0000),
                ("swap", start - 0x10_0000, end - start),
            ],
            vec![
                ("boot", 0, 0x20_0000),
                ("swap", start - 0x10_0000, end - start + 0x10_0000),
                ("x", end - 0x2_0000, 0x2_0000),
            ],
            vec![("boot", 0, 0x20_0000)],
        ] {
            assert!(layout(&parts).check().is_err(), "{parts:?}");
        }
    }

    #[test]
    fn finds_the_mount_of_a_path() {
        let mounts = "ubi0:rootfs / ubifs rw 0 0\nproc /proc proc rw 0 0\n\
                      tmpfs /bootx tmpfs rw 0 0\n";
        assert_eq!(
            mount_of(mounts, "/boot"),
            Some(("ubi0:rootfs", "/", "ubifs"))
        );
        assert_eq!(mount_of(mounts, "/proc/x"), Some(("proc", "/proc", "proc")));
        assert_eq!(
            mount_of(mounts, "/bootx"),
            Some(("tmpfs", "/bootx", "tmpfs"))
        );
    }
}
