//! An empty, plain UBIFS for the volume `rootfs` of a bank.
//!
//! Stock's kernels from 96.86.0.5 on cipher the file systems that they
//! format, which the U-Boot of older releases cannot read.  A kernel keeps
//! the form of the superblock that is there, so the updater writes the file
//! system that Linux makes of an empty volume (`create_default_filesystem`
//! in `fs/ubifs/sb.c`), in format version 4.

use crc::{CRC_16_MODBUS, CRC_32_JAMCRC, Crc};
use opendeskphone_yealink_image::ubifs::MAGIC_PLAIN;

/// The size of a logical erase block, and the only one that fits stock's
/// UBI images.
pub(super) const LEB: usize = 124 * 1024;
/// The blocks of the volume.
pub(super) const LEBS: u32 = 80;
/// The bytes of a kernel that the volume holds next to a manifest.  Linux
/// 4.9.75 and 7.3.10 reported the volume full after 7.5 million bytes.
pub(super) const KERNEL_MAX: u64 = 7 << 20;
const PAGE: usize = 2048;

const NODE_CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_JAMCRC);
const LPT_CRC: Crc<u16> = Crc::<u16>::new(&CRC_16_MODBUS);

// The file system's areas, in blocks: the superblock, two copies of the
// master node, the log, the LEB properties tree (LPT), the orphans, and the
// main area, with the index in the first block and the root inode in the
// second.
const MASTER: u32 = 1;
const LOG: u32 = 3;
const LOG_LEBS: u32 = 3;
const LPT: u32 = LOG + LOG_LEBS;
const LPT_LEBS: u32 = 2;
const ORPHAN_LEBS: u32 = 2;
const INDEX: u32 = LPT + LPT_LEBS + ORPHAN_LEBS;
const ROOT: u32 = INDEX + 1;
const MAIN_LEBS: u32 = LEBS - INDEX;

const INODE_LEN: usize = 160;
const INDEX_LEN: usize = 48;
const ROOT_INUM: u32 = 1;
const FIRST_INUM: u64 = 64;
/// The most space at the end of a block that UBIFS counts as unusable.
const DARK: u64 = 6144;

/// The branches of an LPT node.
const FANOUT: usize = 4;
const PNODE_LEN: usize = 17;
const NNODE_LEN: usize = 12;

/// The bytes that [`blocks`] yields; the rest of the volume is empty.
pub(super) const LEN: u64 = (ROOT as usize * LEB + PAGE) as u64;

/// The volume's blocks in order, the last without its empty pages.
pub(super) fn blocks() -> impl Iterator<Item = Vec<u8>> {
    (0..=ROOT).map(|lnum| {
        let mut block = match lnum {
            0 => superblock(),
            MASTER | 2 => padded(master(3 + u64::from(lnum))),
            LOG => padded(node(10, 6, &[0; 8])),
            LPT => lpt().0,
            INDEX => padded(index()),
            ROOT => return padded(root()),
            _ => Vec::new(),
        };
        block.resize(LEB, 0xff);
        block
    })
}

/// Little-endian fields in a row.
#[derive(Default)]
struct Fields(Vec<u8>);

impl Fields {
    fn u16s(mut self, vs: &[u16]) -> Self {
        self.0.extend(vs.iter().flat_map(|v| v.to_le_bytes()));
        self
    }

    fn u32s(mut self, vs: &[u32]) -> Self {
        self.0.extend(vs.iter().flat_map(|v| v.to_le_bytes()));
        self
    }

    fn u64s(mut self, vs: &[u64]) -> Self {
        self.0.extend(vs.iter().flat_map(|v| v.to_le_bytes()));
        self
    }

    /// Zeros up to the length `len` of the node, its header included.
    fn pad(mut self, len: usize) -> Vec<u8> {
        self.0.resize(len - 24, 0);
        self.0
    }
}

/// A node with the common header.
fn node(kind: u32, sqnum: u64, body: &[u8]) -> Vec<u8> {
    let head = Fields::default()
        .u64s(&[sqnum])
        .u32s(&[24 + body.len() as u32, kind]);
    let checked = [&head.0, body].concat();
    let crc = NODE_CRC.checksum(&checked).to_le_bytes();
    [&MAGIC_PLAIN[..], &crc, &checked].concat()
}

/// `node`, and a padding node for the rest of its page.
fn padded(mut node: Vec<u8>) -> Vec<u8> {
    let rest = PAGE - node.len() - 28;
    node.extend(self::node(5, 0, &(rest as u32).to_le_bytes()));
    node.resize(PAGE, 0);
    node
}

fn superblock() -> Vec<u8> {
    let leb = LEB as u64;
    let body = Fields::default()
        // The R5 hash and simple keys, and the small LPT.
        .u32s(&[0, 0])
        .u32s(&[PAGE as u32, LEB as u32, LEBS, LEBS])
        .u64s(&[3 * leb])
        .u32s(&[LOG_LEBS, LPT_LEBS, ORPHAN_LEBS])
        // The journal heads, the index fanout, the LPT save table's size,
        // and the format version.
        .u32s(&[1, 8, 256, 4])
        // No compression, and root's reserve.
        .u32s(&[0, 0, 0])
        .u64s(&[u64::from(MAIN_LEBS) * leb * 5 / 100])
        // The time granularity in ns.
        .u32s(&[1_000_000_000])
        .pad(4096);
    node(6, 1, &body)
}

fn master(sqnum: u64) -> Vec<u8> {
    let (_, root, table, end) = lpt();
    let page = PAGE as u64;
    let (inode, index) = (INODE_LEN as u64, INDEX_LEN as u64);
    let body = Fields::default()
        .u64s(&[FIRST_INUM, 0])
        .u32s(&[0, LOG, INDEX, 0, INDEX_LEN as u32])
        // The block for garbage collection, and the index head.
        .u32s(&[ROOT + 1, INDEX, PAGE as u32])
        // The index size, then the free, dirty, used, dead, and dark space.
        .u64s(&[
            index,
            u64::from(MAIN_LEBS) * LEB as u64 - 2 * page,
            2 * page - index - inode,
            inode,
            0,
            u64::from(MAIN_LEBS - 1) * DARK,
        ])
        .u32s(&[LPT, root, LPT, end, LPT, table, 0, 0])
        // Where the LPT scan starts, and the counts of empty, index, and all
        // blocks.
        .u32s(&[INDEX, MAIN_LEBS - 2, 1, LEBS])
        .pad(512);
    node(7, sqnum, &body)
}

fn index() -> Vec<u8> {
    let body = Fields::default()
        .u16s(&[1, 0])
        .u32s(&[ROOT, 0, INODE_LEN as u32, ROOT_INUM, 0]);
    node(9, 3, &body.0)
}

fn root() -> Vec<u8> {
    let body = Fields::default()
        .u32s(&[ROOT_INUM, 0, 0, 0])
        // The creation's sequence number, the size, and three times.
        .u64s(&[1, INODE_LEN as u64, 0, 0, 0])
        .u32s(&[0, 0, 0])
        // The links, the owner, and the mode of a directory.
        .u32s(&[2, 0, 0, 0o040755])
        // Files are to be compressed, if the mount says so.
        .u32s(&[1])
        .pad(INODE_LEN);
    node(0, 2, &body)
}

/// An LPT node of `len` bytes: a CRC, a type, and numbers of a few bits.
fn packed(len: usize, kind: u32, numbers: impl IntoIterator<Item = (usize, u32)>) -> Vec<u8> {
    let mut out = vec![0; len];
    let mut at = 16;
    for (value, bits) in std::iter::once((kind as usize, 4)).chain(numbers) {
        for bit in 0..bits {
            out[at / 8] |= ((value >> bit & 1) as u8) << (at % 8);
            at += 1;
        }
    }
    let crc = LPT_CRC.checksum(&out[2..]);
    out[..2].copy_from_slice(&crc.to_le_bytes());
    out
}

/// The LPT, and the offsets of its root, of its own table, and of the first
/// free page.
fn lpt() -> (Vec<u8>, u32, u32, u32) {
    let used = |len: usize| (PAGE, len.next_multiple_of(8));
    let mut out = Vec::new();
    for i in 0..(MAIN_LEBS as usize).div_ceil(FANOUT) {
        let blocks = (0..FANOUT).flat_map(|j| {
            let (used, data) = match i * FANOUT + j {
                0 => used(INDEX_LEN),
                1 => used(INODE_LEN),
                _ => (0, 0),
            };
            let index = i + j == 0;
            [
                ((LEB - used) / 8, 14),
                ((used - data) / 8, 14),
                (index.into(), 1),
            ]
        });
        out.extend(packed(PNODE_LEN, 0, blocks));
    }
    // Each level points to the nodes of the level below.
    let (mut below, mut size) = (0, PNODE_LEN);
    let root = loop {
        let end = out.len();
        let nodes: Vec<usize> = (below..end).step_by(size).collect();
        for children in nodes.chunks(FANOUT) {
            let branches = (0..FANOUT).flat_map(|j| match children.get(j) {
                Some(&at) => [(0, 2), (at, 17)],
                None => [(LPT_LEBS as usize, 2), (0, 17)],
            });
            out.extend(packed(NNODE_LEN, 1, branches));
        }
        if nodes.len() <= FANOUT {
            break end;
        }
        (below, size) = (end, NNODE_LEN);
    };
    let table = out.len();
    let len = table + 11;
    let end = len.next_multiple_of(PAGE);
    let space = [(LEB - end, 17), (end - len, 17), (LEB, 17), (0, 17)];
    out.extend(packed(11, 2, space));
    out.resize(end, 0xff);
    (out, root as u32, table as u32, end as u32)
}
