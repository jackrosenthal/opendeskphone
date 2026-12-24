//! Stock U-Boot's environment, at the start of the `reserved` partition:
//! a copy of [`SIZE`] bytes, the little-endian CRC-32 of the copy's bytes
//! after the CRC, then NUL-terminated `key=value` strings, an empty
//! string, and zeros.  Stock U-Boot reads and writes the copy from the
//! partition's start, skipping blocks marked bad, and runs with
//! [`DEFAULT`] when the copy fails its CRC.

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use crc::{CRC_32_ISO_HDLC, Crc};
use odp_edge_b_boot::layout::{BLOCK, PAGE, RESERVED};

use crate::chip::Chip;
use crate::error::{Error, Result};
use crate::raw::TRIES;

pub const SIZE: usize = 0x4_0000;

pub type Vars = Vec<(Vec<u8>, Vec<u8>)>;

const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

/// The default environment of stock U-Boot in every public stock firmware
/// file, in order.
pub const DEFAULT: &[&str] = &[
    "sdramtype=sdramtype=2x32m",
    r#"bootcmd=if mmc rescan; then if run loadbootscript; then echo "Boot script found on SD card. Do 'run bootscript' to execute"; else run linux_boot; fi; else run linux_boot; fi"#,
    "bootdelay=4",
    "baudrate=115200",
    "ethaddr=54:89:07:9B:8A:0D",
    "ipaddr=192.168.0.240",
    "serverip=192.168.0.1",
    "netmask=255.255.255.0",
    "bootfile=uImage",
    "loadaddr=0xC8800000",
    "devtree_addr=0xC8C00000",
    "devicetree=dvf9918-evb.dtb",
    "loadbootscript=fatload mmc 0 ${loadaddr} boot.scr",
    "bootscript=echo Running bootscript from mmc ...; source ${loadaddr}",
    "dfu_manifest=run bootm",
    "console=console=ttyS0",
    "bootm=setenv bootargs ${console} ${linux_bootargs} ${mtdparts} ${sdramtype} && bootm ${loadaddr} - ${devtree_addr}",
    "linux_boot_nfs=tftp ${loadaddr} uImage && tftp ${devtree_addr} ${devicetree} && run bootm",
    "linux_bootargs_nfs=root=/dev/nfs ip=dhcp nfsroot=192.168.0.1:/",
    "setnfsmode=setenv linux_boot ${linux_boot_nfs} && setenv linux_bootargs ${linux_bootargs_nfs} && save",
    "erasecmd=nand erase.part",
    "readcmd=nand read",
    "writecmd=nand write",
    "ubootpart=u-boot",
    "rootfspart=rootfs",
    "linux_boot=run chk_parts; ubi part ${rootfspart} && ubifsmount ubi0:rootfs && ubifsload ${loadaddr} boot/uImage && ubifsload ${devtree_addr} boot/${devicetree} && run bootm",
    "linux_boot_flash=run chk_parts; ubi part ${rootfspart} && ubifsmount ubi0:rootfs && ubifsload ${loadaddr} boot/uImage && ubifsload ${devtree_addr} boot/${devicetree} && run bootm",
    "linux_bootargs=ubi.mtd=rootfs root=ubi0:rootfs rootfstype=ubifs rw",
    "linux_bootargs_flash=ubi.mtd=rootfs root=ubi0:rootfs rootfstype=ubifs rw",
    "setubimode=setenv linux_boot ${linux_boot_flash} && setenv linux_bootargs ${linux_bootargs_flash} && save",
    "chk_parts=test -n ${mtdparts} || mtdparts default",
    "dfu_manifest_2=run chk_parts; run dfu_manifest_u-boot-env",
    "dfu_manifest_u-boot=run u-boot-upgrade",
    "dfu_manifest_u-boot-env=${erasecmd} u-boot-env && ${writecmd} ${loadaddr} u-boot-env",
    "dfu_manifest_devtree=${erasecmd} devtree && ${writecmd} ${loadaddr} devtree ${filesize}",
    "dfu_manifest_kernel=${erasecmd} kernel && ${writecmd} ${loadaddr} kernel ${filesize}",
    "dfu_manifest_system=${erasecmd} ${rootfspart} && ubi part ${rootfspart} && ubi create rootfs && ubi write ${loadaddr} rootfs ${filesize} ; reset",
    "u-boot-upgrade=run chk_parts; ${erasecmd} ${ubootpart} && ${writecmd} ${loadaddr} ${ubootpart} && save && echo Done. Please do a power cycle to reset board",
    "bgvalue=100",
    "nandfile=nand.image.slice",
    "last_nand_offset=0",
    "nandfileloadcmd=tftp",
    r#"nand_sliced_update=if test "0" -ne $last_nand_offset; then $erasecmd $last_nand_offset; else nand erase.chip; fi; setenv slice 0;while $nandfileloadcmd $nandfile$slice; do $writecmd $loadaddr $last_nand_offset $filesize;setexpr slice $slice + 1; done"#,
];

fn split(var: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let at = var.iter().position(|&b| b == b'=')?;
    Some((var[..at].to_vec(), var[at + 1..].to_vec()))
}

/// The variables of `copy`, the partition's first [`SIZE`] bytes; `None`
/// when the copy fails its CRC.
pub fn parse(copy: &[u8]) -> Option<Vars> {
    let copy = copy.get(..SIZE)?;
    let (crc, data) = copy.split_at(4);
    if CRC.checksum(data) != u32::from_le_bytes(crc.try_into().unwrap()) {
        return None;
    }
    Some(
        data.split(|&b| b == 0)
            .take_while(|var| !var.is_empty())
            .filter_map(split)
            .collect(),
    )
}

/// A copy of `vars`; refused when the variables do not fit.
pub fn encode(vars: &Vars) -> Result<Vec<u8>> {
    let mut copy = vec![0; 4];
    for (key, value) in vars {
        copy.extend_from_slice(key);
        copy.push(b'=');
        copy.extend_from_slice(value);
        copy.push(0);
    }
    // The empty string that ends the variables.
    copy.push(0);
    if copy.len() > SIZE {
        return Err(Error::Layout(format!(
            "stock U-Boot's environment takes {} bytes, past its {SIZE}",
            copy.len()
        )));
    }
    copy.resize(SIZE, 0);
    let crc = CRC.checksum(&copy[4..]);
    copy[..4].copy_from_slice(&crc.to_le_bytes());
    Ok(copy)
}

fn no_room() -> Error {
    Error::Layout(format!("{} lacks good blocks", RESERVED.name))
}

fn good_blocks(chip: &mut dyn Chip) -> Result<Vec<u32>> {
    let mut good = Vec::new();
    for offset in (RESERVED.offset..RESERVED.offset + RESERVED.size).step_by(BLOCK as usize) {
        if !chip.is_bad(offset)? {
            good.push(offset);
        }
    }
    Ok(good)
}

/// The copy, from the partition's start, skipping blocks marked bad.
pub fn read(chip: &mut dyn Chip) -> Result<Vec<u8>> {
    let mut copy = vec![0; SIZE];
    let blocks = good_blocks(chip)?;
    let chunks = copy.chunks_mut(BLOCK as usize);
    if blocks.len() < chunks.len() {
        return Err(no_room());
    }
    for (offset, chunk) in blocks.into_iter().zip(chunks) {
        chip.read(offset, chunk)?;
    }
    Ok(copy)
}

/// `copy`'s variables with `set` applied: a value replaces the variable
/// in place or appends the variable, and `None` removes the variable.
/// Starts from [`DEFAULT`] when the copy fails its CRC, and returns
/// whether the copy did.
pub fn set(copy: &[u8], set: &[(&str, Option<&str>)]) -> (Vars, bool) {
    let (mut vars, default) = match parse(copy) {
        Some(vars) => (vars, false),
        None => (
            DEFAULT.iter().filter_map(|v| split(v.as_bytes())).collect(),
            true,
        ),
    };
    for &(key, value) in set {
        let key = key.as_bytes();
        match value {
            Some(value) => match vars.iter_mut().find(|(k, _)| k == key) {
                Some((_, v)) => *v = value.as_bytes().to_vec(),
                None => vars.push((key.to_vec(), value.as_bytes().to_vec())),
            },
            None => vars.retain(|(k, _)| k != key),
        }
    }
    (vars, default)
}

/// Erases every good block of the partition, as stock U-Boot's `saveenv` does,
/// and writes a copy of `vars` from the start, skipping blocks marked bad,
/// up to [`TRIES`] times until the copy reads back.
pub fn save(chip: &mut dyn Chip, vars: &Vars) -> Result<()> {
    let copy = encode(vars)?;
    let name = RESERVED.name;
    for attempt in 1..=TRIES {
        let saved = (|| {
            let blocks = good_blocks(chip)?;
            if blocks.len() * (BLOCK as usize) < copy.len() {
                return Err(no_room());
            }
            for &offset in &blocks {
                chip.feed_watchdog();
                chip.erase(offset)?;
            }
            for (offset, block) in blocks.into_iter().zip(copy.chunks(BLOCK as usize)) {
                for (at, page) in (offset..)
                    .step_by(PAGE as usize)
                    .zip(block.chunks(PAGE as usize))
                {
                    chip.program(at, page)?;
                }
            }
            Ok::<_, Error>(read(chip)? == copy)
        })();
        match saved {
            Ok(true) => return Ok(()),
            Ok(false) => {
                log::warn!("{name}: stock U-Boot's environment read back wrong ({attempt})")
            }
            Err(e) => log::warn!("{name}: saving stock U-Boot's environment: {e} ({attempt})"),
        }
    }
    Err(Error::Verify(format!(
        "{name}: stock U-Boot's environment did not read back after {TRIES} writes"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> Vars {
        list.iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn set_replaces_appends_and_removes_in_order() {
        let copy = encode(&vars(&[("a", "1"), ("b", "2"), ("c", "3")])).unwrap();
        let (got, default) = set(&copy, &[("b", Some("x=y")), ("d", Some("4")), ("a", None)]);
        assert!(!default);
        assert_eq!(got, vars(&[("b", "x=y"), ("c", "3"), ("d", "4")]));
    }

    #[test]
    fn a_copy_failing_its_crc_takes_the_default() {
        let mut copy = encode(&vars(&[("a", "1")])).unwrap();
        copy[5] ^= 1;
        assert_eq!(parse(&copy), None);
        let (got, default) = set(&copy, &[("bootdelay", Some("0")), ("odp", Some("1"))]);
        assert!(default);
        assert_eq!(got.len(), DEFAULT.len() + 1);
        assert_eq!(got[0], (b"sdramtype".to_vec(), b"sdramtype=2x32m".to_vec()));
        assert_eq!(got[2], (b"bootdelay".to_vec(), b"0".to_vec()));
        assert_eq!(got[DEFAULT.len()], (b"odp".to_vec(), b"1".to_vec()));
    }

    #[test]
    fn encode_refuses_past_the_copy() {
        let long = "x".repeat(SIZE);
        assert!(matches!(
            encode(&vars(&[("a", &long)])),
            Err(Error::Layout(_))
        ));
    }
}
