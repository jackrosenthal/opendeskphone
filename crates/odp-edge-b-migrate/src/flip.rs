//! The flip: stock U-Boot writes NAND block 0 from a one-shot `bootcmd`.
//!
//! [`ODP_FILE`], block 0 with edge-b-boot0, and [`STOCK_FILE`], the phone's
//! stock block 0, wait in stock's `/boot`.  At the next boot, stock U-Boot
//! runs [`variables`]' `bootcmd`: it puts its default `bootcmd` back and
//! saves its environment, loads both files, and checks their CRC-32.  Then
//! it erases block 0, writes [`ODP_FILE`], reads the block back, and resets
//! when the block compares equal; after three tries it writes
//! [`STOCK_FILE`] back and resets.  When a file does not load or check,
//! stock boots with block 0 unchanged.

use core::fmt;

use crc::{CRC_32_ISO_HDLC, Crc};
use odp_edge_b_boot::layout::{BLOCK, PAGE};

/// In stock's `/boot`, on its root file system.
pub const ODP_FILE: &str = "odp-mtd0.bin";
pub const STOCK_FILE: &str = "stock-mtd0.bin";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// [`ODP_FILE`] is not whole pages of block 0.
    Odp(usize),
    /// [`STOCK_FILE`] is not one block.
    Stock(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Odp(n) => write!(
                f,
                "{ODP_FILE} is {n} bytes, not whole pages of at most one block"
            ),
            Error::Stock(n) => write!(f, "{STOCK_FILE} is {n} bytes, not one block"),
        }
    }
}

impl std::error::Error for Error {}

/// The flip's variables for stock U-Boot's environment, to be set in this
/// order: `bootcmd` last, since the flip runs at the first boot after
/// `bootcmd` is saved.
pub fn variables(odp: &[u8], stock: &[u8]) -> Result<[(&'static str, String); 5], Error> {
    let n = odp.len();
    if n == 0 || n > BLOCK as usize || !n.is_multiple_of(PAGE as usize) {
        return Err(Error::Odp(n));
    }
    if stock.len() != BLOCK as usize {
        return Err(Error::Stock(stock.len()));
    }
    let crc = Crc::<u32>::new(&CRC_32_ISO_HDLC);
    let (c1, c2) = (crc.checksum(odp), crc.checksum(stock));
    Ok([
        (
            "odp_flip",
            "run chk_parts; ubi part rootfs && ubifsmount ubi0:rootfs && run odp_ld1 && run \
             odp_ld2 && run odp_write"
                .into(),
        ),
        (
            "odp_ld1",
            format!(
                "ubifsload 0xcc000000 boot/{ODP_FILE} && crc32 0xcc000000 {n:#x} 0xcc3ffff0 && \
                 itest.l *0xcc3ffff0 == {c1:#010x}"
            ),
        ),
        (
            "odp_ld2",
            format!(
                "ubifsload 0xcc100000 boot/{STOCK_FILE} && crc32 0xcc100000 {BLOCK:#x} \
                 0xcc3ffff4 && itest.l *0xcc3ffff4 == {c2:#010x}"
            ),
        ),
        (
            "odp_write",
            format!(
                "for i in 1 2 3; do nand erase 0 {BLOCK:#x}; nand write 0xcc000000 0 {n:#x}; \
                 nand read 0xcc200000 0 {n:#x}; if cmp.b 0xcc000000 0xcc200000 {n:#x}; then \
                 reset; fi; done; nand erase 0 {BLOCK:#x}; nand write 0xcc100000 0 {BLOCK:#x}; \
                 reset"
            ),
        ),
        (
            "bootcmd",
            "env default bootcmd; saveenv; run odp_flip; run linux_boot".into(),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stock U-Boot runs the flip blind, so the text changes only along
    /// with a new rehearsal of the flip on a phone.
    #[test]
    fn text() {
        let odp = vec![0x5a; 0x1f000];
        let stock = vec![0xff; BLOCK as usize];
        let vars = variables(&odp, &stock).unwrap();
        let text: Vec<String> = vars.iter().map(|(k, v)| format!("{k}={v}")).collect();
        assert_eq!(
            text,
            [
                "odp_flip=run chk_parts; ubi part rootfs && ubifsmount ubi0:rootfs && run odp_ld1 \
                 && run odp_ld2 && run odp_write",
                "odp_ld1=ubifsload 0xcc000000 boot/odp-mtd0.bin && crc32 0xcc000000 0x1f000 \
                 0xcc3ffff0 && itest.l *0xcc3ffff0 == 0xbc9b80c7",
                "odp_ld2=ubifsload 0xcc100000 boot/stock-mtd0.bin && crc32 0xcc100000 0x20000 \
                 0xcc3ffff4 && itest.l *0xcc3ffff4 == 0x154803cc",
                "odp_write=for i in 1 2 3; do nand erase 0 0x20000; nand write 0xcc000000 0 \
                 0x1f000; nand read 0xcc200000 0 0x1f000; if cmp.b 0xcc000000 0xcc200000 \
                 0x1f000; then reset; fi; done; nand erase 0 0x20000; nand write 0xcc100000 0 \
                 0x20000; reset",
                "bootcmd=env default bootcmd; saveenv; run odp_flip; run linux_boot",
            ]
        );
    }

    #[test]
    fn refuses_files_that_are_not_block_images() {
        let stock = vec![0; BLOCK as usize];
        for n in [0, 100, BLOCK as usize + PAGE as usize] {
            assert_eq!(variables(&vec![0; n], &stock), Err(Error::Odp(n)));
        }
        assert_eq!(
            variables(&[0; PAGE as usize], &stock[1..]),
            Err(Error::Stock(BLOCK as usize - 1))
        );
    }
}
