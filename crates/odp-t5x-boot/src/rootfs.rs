//! The volume `rootfs` of a bank with Open Desk Phone: a plain UBIFS, empty
//! or with a few files.
//!
//! Stock's kernels from 96.86.0.5 on cipher the file systems that they
//! format, which the U-Boot of older releases cannot read.  A kernel keeps
//! the form of the superblock that is there, so the updater writes the file
//! system that Linux makes of an empty volume (`create_default_filesystem`
//! in `fs/ubifs/sb.c`), in format version 4.  The loader, which cannot mount
//! the volume, writes the files too.

use alloc::vec;
use alloc::vec::Vec;

use crc::{CRC_16_MODBUS, CRC_32_JAMCRC, Crc};

/// The size of a logical erase block, and the only one that fits stock's
/// UBI images.
pub const LEB: usize = 124 * 1024;
/// The blocks of the volume.
pub const LEBS: u32 = 80;
/// The bytes of a kernel that the volume holds next to a manifest.  Linux
/// 4.9.75 and 7.3.10 reported the volume full after 7.5 million bytes.
pub const KERNEL_MAX: u64 = 7 << 20;
const PAGE: usize = 2048;

const NODE_CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_JAMCRC);
const LPT_CRC: Crc<u16> = Crc::<u16>::new(&CRC_16_MODBUS);
const MAGIC: [u8; 4] = 0x0610_1831u32.to_le_bytes();

// The file system's areas, in blocks: the superblock, two copies of the
// master node, the log, the LEB properties tree (LPT), the orphans, and the
// main area, with the index in the first block, the inodes and directory
// entries in the second, and the files' data in the next ones.
const MASTER: u32 = 1;
const LOG: u32 = 3;
const LOG_LEBS: u32 = 3;
const LPT: u32 = LOG + LOG_LEBS;
const LPT_LEBS: u32 = 2;
const ORPHAN_LEBS: u32 = 2;
const INDEX: u32 = LPT + LPT_LEBS + ORPHAN_LEBS;
const ROOT: u32 = INDEX + 1;
const DATA: u32 = ROOT + 1;
const MAIN_LEBS: u32 = LEBS - INDEX;
/// The blocks that stay empty, one of them for garbage collection.
const SPARE: u32 = 3;

const HEADER_LEN: usize = 24;
const INODE_LEN: usize = 160;
const ENTRY_LEN: usize = 56;
const DATA_LEN: usize = 48;
/// The bytes of a file in one node.
const CHUNK: usize = 4096;
/// The data nodes in a block.
const CHUNKS: usize = LEB / (DATA_LEN + CHUNK);
/// The branches of an index node.
const INDEX_FANOUT: usize = 8;
const ROOT_INUM: u32 = 1;
const FIRST_INUM: u32 = 64;

/// What UBIFS fills a gap with that is too short for a padding node.
const PADDING: u8 = 0xce;

// The types of nodes and of keys.
const INODE: u32 = 0;
const CONTENT: u32 = 1;
const ENTRY: u32 = 2;

// How UBIFS counts the space at the end of a block that is hard to use.
const DEAD: usize = PAGE;
const DARK: usize = 6144;
const MIN_WRITE: usize = 56;

/// The branches of an LPT node.
const FANOUT: usize = 4;
const PNODE_LEN: usize = 17;
const NNODE_LEN: usize = 12;

pub struct File<'a> {
    pub name: &'a str,
    /// The content, in parts.
    pub parts: &'a [&'a [u8]],
}

impl File<'_> {
    fn len(&self) -> usize {
        self.parts.iter().map(|p| p.len()).sum()
    }

    /// Fills `out` with the content from the byte `at` on.
    fn read(&self, mut at: usize, mut out: &mut [u8]) {
        for part in self.parts {
            let from = at.min(part.len());
            let n = out.len().min(part.len() - from);
            let (now, rest) = out.split_at_mut(n);
            now.copy_from_slice(&part[from..from + n]);
            (at, out) = (at - from, rest);
        }
    }
}

/// What a block of the main area holds, in bytes: whole pages, and the nodes
/// in them.
#[derive(Clone, Copy, Default)]
struct Usage {
    pages: usize,
    nodes: usize,
}

/// A node that the index names.
struct Branch {
    key: [u32; 2],
    leb: u32,
    at: usize,
    len: usize,
}

pub struct Volume<'a> {
    files: &'a [File<'a>],
    /// The blocks [`INDEX`] and [`ROOT`].
    index: Vec<u8>,
    inodes: Vec<u8>,
    /// Where the index's root is in the block.
    root: (usize, usize),
    /// Of the main area's blocks from the first on, up to the last that is
    /// not empty.
    usage: Vec<Usage>,
    /// Of the last node but for the master nodes and the log's.
    sqnum: u64,
}

impl<'a> Volume<'a> {
    /// `None` when `files` do not fit.
    pub fn new(files: &'a [File<'a>]) -> Option<Volume<'a>> {
        let mut volume = Volume {
            files,
            index: Vec::new(),
            inodes: Vec::new(),
            root: (0, 0),
            usage: vec![Usage::default(); 2],
            sqnum: 1,
        };
        let mut branches = volume.add_inodes();
        volume.count_data(&mut branches);
        if volume.len() > LEBS - SPARE {
            return None;
        }
        branches.sort_unstable_by_key(|b| b.key);
        volume.add_index(branches);
        (volume.index.len() <= LEB && volume.inodes.len() <= LEB).then_some(volume)
    }

    /// The number of blocks up to the last that is not empty.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> u32 {
        INDEX + self.usage.len() as u32
    }

    /// Whether the block `lnum` is not empty.
    pub fn is_used(&self, lnum: u32) -> bool {
        matches!(lnum, 0..=LOG | LPT | INDEX..) && lnum < self.len()
    }

    /// The block `lnum`, without the empty pages at the end.
    pub fn block(&self, lnum: u32) -> Vec<u8> {
        match lnum {
            0 => superblock(),
            MASTER | 2 => padded(self.master(self.sqnum + u64::from(lnum))),
            LOG => padded(node(10, self.sqnum + 3, &[0; 8])),
            LPT => self.lpt().0,
            INDEX => self.index.clone(),
            ROOT => self.inodes.clone(),
            DATA.. => self.data(lnum - DATA),
            _ => Vec::new(),
        }
    }

    fn next(&mut self) -> u64 {
        self.sqnum += 1;
        self.sqnum
    }

    fn add_inodes(&mut self) -> Vec<Branch> {
        let mut branches = Vec::new();
        let mut out = Vec::new();
        let mut add = |out: &mut Vec<u8>, key, node: Vec<u8>| {
            branches.push(Branch {
                key,
                leb: ROOT,
                at: out.len(),
                len: node.len(),
            });
            out.extend(node);
            align(out);
        };
        let entries = self.files.iter().map(|f| entry_len(f.name));
        let size = INODE_LEN + entries.map(|n| n.next_multiple_of(8)).sum::<usize>();
        let root = inode(self.next(), ROOT_INUM, size, 2, 0o040755);
        add(&mut out, [ROOT_INUM, 0], root);
        for (file, inum) in self.files.iter().zip(FIRST_INUM + 1..) {
            let key = [ROOT_INUM, ENTRY << 29 | hash(file.name.as_bytes())];
            let mut body = Fields::default()
                .u32s(&[key[0], key[1], 0, 0])
                .u64s(&[inum.into()])
                // The type of a file, and the length of its name.
                .u16s(&[0, file.name.len() as u16])
                .u32s(&[0])
                .0;
            body.extend(file.name.as_bytes());
            body.push(0);
            add(&mut out, key, node(ENTRY, self.next(), &body));
            let file = inode(self.next(), inum, file.len(), 1, 0o100644);
            add(&mut out, [inum, 0], file);
        }
        let nodes = out.len();
        pad(&mut out);
        self.usage[1] = Usage {
            pages: out.len(),
            nodes,
        };
        self.inodes = out;
        branches
    }

    /// The data nodes of all files, in order: the file, the number of the
    /// node in the file, and the length of the data.
    fn chunks(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        self.files.iter().enumerate().flat_map(|(i, file)| {
            let len = file.len();
            (0..len.div_ceil(CHUNK)).map(move |n| (i, n, CHUNK.min(len - n * CHUNK)))
        })
    }

    fn count_data(&mut self, branches: &mut Vec<Branch>) {
        let mut usage = Vec::new();
        for (count, (file, n, len)) in self.chunks().enumerate() {
            if count % CHUNKS == 0 {
                usage.push(Usage::default());
            }
            let now = usage.last_mut().expect("the first chunk adds one");
            branches.push(Branch {
                key: [FIRST_INUM + 1 + file as u32, CONTENT << 29 | n as u32],
                leb: DATA + (count / CHUNKS) as u32,
                at: now.nodes,
                len: DATA_LEN + len,
            });
            now.nodes += (DATA_LEN + len).next_multiple_of(8);
            now.pages = now.nodes.next_multiple_of(PAGE);
        }
        self.usage.extend(usage);
    }

    /// The `i`-th block of the files' data.
    fn data(&self, i: u32) -> Vec<u8> {
        let first = i as usize * CHUNKS;
        let mut out = Vec::new();
        for (count, (file, n, len)) in self.chunks().enumerate().skip(first).take(CHUNKS) {
            let mut body = Fields::default()
                .u32s(&[FIRST_INUM + 1 + file as u32, CONTENT << 29 | n as u32, 0, 0])
                // Not compressed.
                .u32s(&[len as u32, 0])
                .0;
            let start = body.len();
            body.resize(start + len, 0);
            self.files[file].read(n * CHUNK, &mut body[start..]);
            let before = 2 + 2 * self.files.len() + count;
            out.extend(node(CONTENT, 1 + before as u64, &body));
            align(&mut out);
        }
        pad(&mut out);
        out
    }

    fn add_index(&mut self, mut branches: Vec<Branch>) {
        // `data` counts its nodes from the last inode's on.
        self.sqnum += self.chunks().count() as u64;
        let mut out = Vec::new();
        for level in 0.. {
            let mut above = Vec::new();
            for children in branches.chunks(INDEX_FANOUT) {
                let mut body = Fields::default().u16s(&[children.len() as u16, level]);
                for b in children {
                    body = body.u32s(&[b.leb, b.at as u32, b.len as u32, b.key[0], b.key[1]]);
                }
                let node = node(9, self.next(), &body.0);
                self.root = (out.len(), node.len());
                above.push(Branch {
                    key: children[0].key,
                    leb: INDEX,
                    at: out.len(),
                    len: node.len(),
                });
                out.extend(node);
                align(&mut out);
            }
            branches = above;
            if branches.len() == 1 {
                break;
            }
        }
        let nodes = out.len();
        pad(&mut out);
        self.usage[0] = Usage {
            pages: out.len(),
            nodes,
        };
        self.index = out;
    }

    fn master(&self, sqnum: u64) -> Vec<u8> {
        let (_, root, table, end) = self.lpt();
        let index = self.usage[0];
        let main = MAIN_LEBS as usize * LEB;
        let pages: usize = self.usage.iter().map(|u| u.pages).sum();
        let nodes: usize = self.usage.iter().map(|u| u.nodes).sum();
        // The index does not count here.
        let empty = Usage::default();
        let others = (1..MAIN_LEBS as usize).map(|i| self.usage.get(i).unwrap_or(&empty));
        let (mut dead, mut dark) = (0, 0);
        for space in others.map(|u| LEB - u.nodes) {
            match space {
                ..DEAD => dead += space,
                _ => dark += dark_space(space),
            }
        }
        let used = self.usage.len() as u32;
        let body = Fields::default()
            .u64s(&[u64::from(FIRST_INUM) + self.files.len() as u64, 0])
            .u32s(&[0, LOG, INDEX, self.root.0 as u32, self.root.1 as u32])
            // The block for garbage collection, and the index head.
            .u32s(&[INDEX + used, INDEX, index.pages as u32])
            // The index size, then the free, dirty, used, dead, and dark
            // space.
            .u64s(&[
                index.nodes as u64,
                (main - pages) as u64,
                (pages - nodes) as u64,
                (nodes - index.nodes) as u64,
                dead as u64,
                dark as u64,
            ])
            .u32s(&[LPT, root, LPT, end, LPT, table, 0, 0])
            // Where the LPT scan starts, and the counts of empty, index, and
            // all blocks.
            .u32s(&[INDEX, MAIN_LEBS - used, 1, LEBS])
            .pad(512);
        node(7, sqnum, &body)
    }

    /// The LPT, and the offsets of its root, of its own table, and of the first
    /// free page.
    fn lpt(&self) -> (Vec<u8>, u32, u32, u32) {
        let mut out = Vec::new();
        for i in 0..(MAIN_LEBS as usize).div_ceil(FANOUT) {
            let blocks = (0..FANOUT).flat_map(|j| {
                let usage = self.usage.get(i * FANOUT + j).copied().unwrap_or_default();
                let index = i + j == 0;
                [
                    ((LEB - usage.pages) / 8, 14),
                    ((usage.pages - usage.nodes) / 8, 14),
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
        self.0.resize(len - HEADER_LEN, 0);
        self.0
    }
}

/// A node with the common header.
fn node(kind: u32, sqnum: u64, body: &[u8]) -> Vec<u8> {
    let head = Fields::default()
        .u64s(&[sqnum])
        .u32s(&[(HEADER_LEN + body.len()) as u32, kind]);
    let checked = [&head.0, body].concat();
    let crc = NODE_CRC.checksum(&checked).to_le_bytes();
    [&MAGIC[..], &crc, &checked].concat()
}

/// Fills up to a multiple of 8 bytes.
fn align(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(8), PADDING);
}

/// Fills up the last page.
fn pad(out: &mut Vec<u8>) {
    align(out);
    let end = out.len().next_multiple_of(PAGE);
    match (end - out.len()).checked_sub(HEADER_LEN + 4) {
        Some(rest) => {
            out.extend(node(5, 0, &(rest as u32).to_le_bytes()));
            out.resize(end, 0);
        }
        None => out.resize(end, PADDING),
    }
}

fn padded(mut node: Vec<u8>) -> Vec<u8> {
    pad(&mut node);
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

fn inode(sqnum: u64, inum: u32, size: usize, links: u32, mode: u32) -> Vec<u8> {
    let body = Fields::default()
        .u32s(&[inum, 0, 0, 0])
        // The creation's sequence number, the size, and three times.
        .u64s(&[sqnum - 1, size as u64, 0, 0, 0])
        .u32s(&[0, 0, 0])
        .u32s(&[links, 0, 0, mode])
        // The data is to be compressed, if the mount says so.
        .u32s(&[1])
        .pad(INODE_LEN);
    node(INODE, sqnum, &body)
}

fn entry_len(name: &str) -> usize {
    ENTRY_LEN + name.len() + 1
}

/// The R5 hash of a name, as the keys hold it.
fn hash(name: &[u8]) -> u32 {
    let hash = name.iter().fold(0u32, |a, &c| {
        // The C code has signed characters.
        let c = c as i8 as i32 as u32;
        a.wrapping_add(c << 4)
            .wrapping_add(((c as i32) >> 4) as u32)
            .wrapping_mul(11)
    });
    match hash & 0x1fff_ffff {
        // Those of `.` and `..`.
        h @ 0..=2 => h + 3,
        h => h,
    }
}

/// The part of `space` bytes that UBIFS counts as dark.
fn dark_space(space: usize) -> usize {
    match space {
        ..DARK => space,
        _ if space - DARK < MIN_WRITE => space - MIN_WRITE,
        _ => DARK,
    }
}

/// An LPT node of `len` bytes: a CRC, a type, and numbers of a few bits.
fn packed(len: usize, kind: u32, numbers: impl IntoIterator<Item = (usize, u32)>) -> Vec<u8> {
    let mut out = vec![0; len];
    let mut at = 16;
    for (value, bits) in core::iter::once((kind as usize, 4)).chain(numbers) {
        for bit in 0..bits {
            out[at / 8] |= ((value >> bit & 1) as u8) << (at % 8);
            at += 1;
        }
    }
    let crc = LPT_CRC.checksum(&out[2..]);
    out[..2].copy_from_slice(&crc.to_le_bytes());
    out
}
