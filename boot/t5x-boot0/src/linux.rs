//! What the kernels get, as from stock's U-Boot: the command line and the
//! ATAGs.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use odp_t5x_boot::Bank;
use odp_t5x_boot::block::{self, ENV_LEN};

use crate::model::{Model, Version};

const PARTITIONS: &str = "mtdparts=rk_nand:\
0x00100000@0x00000000(ubl)rw,0x00100000@0x00180000(uboot)rw,\
0x00080000@0x00280000(env)rw,0x00080000@0x00300000(userenv)rw,\
0x00000000@0x00380000(logo)rw,0x00000000@0x00380000(smkern)rw,\
0x00000000@0x00380000(smrfs)rw,0x00000000@0x00380000(kernel)rw,\
0x03780000@0x00380000(rfs)rw,0x00000000@0x03B00000(boot)rw,\
0x00000000@0x03B00000(app)rw,0x00CC0000@0x03B00000(cfg)rw,\
0x00000000@0x047C0000(data)rw,0x00000000@0x047C0000(logo2)rw,\
0x00000000@0x047C0000(smkern2)rw,0x00000000@0x047C0000(smrfs2)rw,\
0x00000000@0x047C0000(kernel2)rw,0x03780000@0x047C0000(rfs2)rw,\
0x00000000@0x07F40000(boot2)rw,0x00000000@0x07F40000(app2)rw,\
0x000C0000@0x07F40000(klog)rw,0x00000000@0x08000000(back)rw,\
0x00080000@0x00100000(trust)rw,";

pub struct Phone<'a> {
    pub version: Version,
    pub model: &'a Model,
    /// MiB.
    pub ram: u32,
    /// The partition `env`, which holds the address and the start's number.
    pub factory: Option<&'a [u8; ENV_LEN]>,
    pub loader: &'a str,
}

impl Phone<'_> {
    fn factory(&self, name: &str) -> Option<&str> {
        core::str::from_utf8(block::get(self.factory?, name)?)
            .ok()
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_graphic()))
    }

    pub fn mac(&self) -> Option<[u8; 6]> {
        let mut mac = [0; 6];
        let mut parts = self.factory("ethaddr")?.split(':');
        for byte in &mut mac {
            *byte = u8::from_str_radix(parts.next()?, 16).ok()?;
        }
        // A station's address, not a group's.
        (parts.next().is_none() && mac[0] & 1 == 0 && mac != [0; 6]).then_some(mac)
    }

    pub fn cmdline(&self, root: Bank) -> String {
        format!(
            "eth={} noinitrd ubi.mtd={} root=ubi0:rootfs ro rootfstype=ubifs mem={}M@2M \
             envsize=0x2000 hwversion={} blversion={} fb={} randomness={} {PARTITIONS}",
            self.factory("ethaddr").unwrap_or("00:15:65:00:00:00"),
            match root {
                Bank::One => 8,
                Bank::Two => 17,
            },
            self.ram - 2,
            self.version,
            self.loader,
            self.model.fb,
            self.factory("randomness").unwrap_or("0"),
        )
    }
}

/// The RAM in MiB, from what the DDR's setup leaves in `GRF_OS_REG2`.
pub fn ram(register: u32) -> u32 {
    let field = |shift: u32, mask: u32| register >> shift & mask;
    // Columns, rows, banks, and the bus.
    let bits = 9 + field(9, 3) + 13 + field(6, 3) + (3 - field(8, 1)) + (2 >> field(2, 3));
    let size = 1u64 << bits >> 20;
    // Every phone of the series has at least 64 MiB.
    if register != 0 && (64..=512).contains(&size) {
        size as u32
    } else {
        64
    }
}

/// `ATAG_CORE`, the command line, and the end.
pub fn atags(cmdline: &str) -> Vec<u32> {
    let mut words = alloc::vec![5, 0x5441_0001, 0, 0, 0];
    // Room for a NUL, as U-Boot counts.
    let len = (cmdline.len() as u32 + 13) >> 2;
    words.extend([len, 0x5441_0009]);
    let text = |i: usize| cmdline.as_bytes().get(i).copied().unwrap_or(0);
    words.extend((0..len as usize - 2).map(|w| {
        let i = 4 * w;
        u32::from_le_bytes([text(i), text(i + 1), text(i + 2), text(i + 3)])
    }));
    words.extend([0, 0]);
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(text: &str) -> [u8; ENV_LEN] {
        let mut env = [0; ENV_LEN];
        env[4..4 + text.len()].copy_from_slice(text.as_bytes());
        env
    }

    fn phone(factory: Option<&[u8; ENV_LEN]>) -> Phone<'_> {
        let version = Version([96, 0, 1, 0, 0, 0, 0]);
        Phone {
            version,
            model: version.model(),
            ram: 64,
            factory,
            loader: "test",
        }
    }

    #[test]
    fn command_lines() {
        let env = env("ethaddr=02:00:00:00:00:01\0randomness=7\0");
        let line = phone(Some(&env)).cmdline(Bank::Two);
        assert!(line.starts_with(
            "eth=02:00:00:00:00:01 noinitrd ubi.mtd=17 root=ubi0:rootfs ro rootfstype=ubifs \
             mem=62M@2M envsize=0x2000 hwversion=96.0.1.0.0.0.0 blversion=test \
             fb=0x2e40000:0x80000 randomness=7 mtdparts=rk_nand:0x00100000@0x00000000(ubl)rw,"
        ));
        // The kernel's limit, with the NUL.
        assert!(line.len() < 2048);
        assert_eq!(Bank::running(&line), Some(Bank::Two));

        let line = phone(None).cmdline(Bank::One);
        assert!(line.starts_with("eth=00:15:65:00:00:00 noinitrd ubi.mtd=8 "));
    }

    #[test]
    fn addresses() {
        for (text, mac) in [
            (
                "ethaddr=02:00:5e:10:0a:FF\0",
                Some([2, 0, 0x5e, 0x10, 10, 255]),
            ),
            ("ethaddr=03:00:00:00:00:01\0", None),
            ("ethaddr=02:00:00:00:01\0", None),
            ("ethaddr=02:00:00:00:00:01:02\0", None),
            ("other=1\0", None),
        ] {
            assert_eq!(phone(Some(&env(text))).mac(), mac, "{text}");
        }
    }

    #[test]
    fn ram_size() {
        // A T54W's value, one more row, and garbage.
        assert_eq!([0x4305, 0x4345, 0, !0].map(ram), [64, 128, 64, 64]);
    }

    #[test]
    fn tags() {
        for len in 1..9 {
            let line = "x".repeat(len);
            let tags = atags(&line);
            assert_eq!(tags[tags.len() - 2..], [0, 0]);
            assert_eq!(tags[5] as usize, tags.len() - 7);
            let text: Vec<u8> = tags[7..tags.len() - 2]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect();
            assert!(text.starts_with(line.as_bytes()) && text[len..].iter().all(|&b| b == 0));
            assert!(text.len() > len);
        }
    }
}
