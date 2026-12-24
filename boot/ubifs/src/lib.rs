//! Makes a UBIFS of format version 4, as an empty volume has after a kernel
//! mounted the volume and wrote the files.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::mem;

use crc::{CRC_16_MODBUS, CRC_32_JAMCRC, Crc};
use lzokay::compress::{Dict, compress_no_alloc};
pub use odp_boot_ubi::LEB;

const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_JAMCRC);
const LPT_CRC: Crc<u16> = Crc::<u16>::new(&CRC_16_MODBUS);

const PAGE: usize = odp_boot_ubi::PAGE;
/// The bytes of a data node.
const DATA_BLOCK: u32 = 4096;
const MAGIC: u32 = 0x0610_1831;
const FORMAT: u32 = 4;

const INODE: u8 = 0;
const DATA: u8 = 1;
const DENTRY: u8 = 2;
const PAD: u8 = 5;
const SUPERBLOCK: u8 = 6;
const MASTER: u8 = 7;
const INDEX: u8 = 9;
const COMMIT_START: u8 = 10;

const HEADER: usize = 24;
const INODE_LEN: usize = 160;
const DENTRY_LEN: usize = 56;
const DATA_LEN: usize = 48;
const INDEX_LEN: usize = 28;
const BRANCH_LEN: usize = 20;
const FANOUT: usize = 8;
/// Of a volume.
pub const LEBS_MIN: u32 = 32;

const LZO: u32 = 1;
/// The kernel's limits for data that is worth a compression.
const LZO_LEN_MIN: usize = 128;
const LZO_GAIN_MIN: usize = 64;

const ROOT: u32 = 1;
/// The numbers up to this one, besides the root's, are reserved.
const FIRST: u32 = 64;

/// The sequence number at which each inode was created, below those of all
/// nodes.
const CREATION: u64 = 1;

const LOG: u32 = 3;
/// The lprops of a node of the LEB properties tree (LPT).
const LPT_FANOUT: u32 = 4;
const LPT_LEBS: u32 = 2;
const ORPHAN_LEBS: u32 = 2;

/// The smallest write, a header of a data node.
const MIN_WRITE: u32 = 56;
/// With less space than this, a LEB takes no node for sure.
const DEAD: u32 = PAGE as u32;
/// Space that can stay unused at the end of a LEB, for the largest node.
const DARK: u32 = (INODE_LEN + DATA_BLOCK as usize).next_multiple_of(PAGE) as u32;

pub struct Entry {
    /// From the root, without a slash at the start or the end.
    pub path: String,
    pub kind: Kind,
    /// The permissions.
    pub mode: u16,
    pub mtime: u32,
}

pub enum Kind {
    Dir,
    /// With this size.
    File(u32),
    /// A symbolic link to this path.
    Link(String),
}

/// The files, of which root owns all.
pub trait Files {
    type Error;

    fn next(&mut self) -> Result<Option<Entry>, Self::Error>;
    /// Reads the next bytes of the entry that came last.
    fn read(&mut self, buf: &mut [u8]) -> Result<(), Self::Error>;
}

#[derive(Debug)]
pub enum Error<E> {
    Files(E),
    /// The files do not fit in the volume.
    Full,
    /// Two entries have this path, or a parent of the path is not a
    /// directory.
    Path(String),
}

type Key = [u32; 2];

#[derive(Clone, Copy)]
struct Branch {
    key: Key,
    leb: u32,
    at: u32,
    len: u32,
}

struct Inode {
    mode: u32,
    size: u32,
    mtime: u32,
    links: u32,
    target: String,
}

struct Dentry {
    key: Key,
    name: String,
    inode: usize,
}

/// The properties of a main LEB.
#[derive(Clone, Copy)]
struct Space {
    free: u32,
    dirty: u32,
    is_index: bool,
}

/// Where the areas are.
struct Geometry {
    lebs: u32,
    journal: u32,
    log: u32,
    lpt: u32,
    main: u32,
}

impl Geometry {
    /// The kernel's choice for an empty volume.
    fn new(lebs: u32) -> Geometry {
        let journal = (lebs * 5 / 100).clamp(3, (32 << 20) / LEB as u32);
        let log = (2 * PAGE as u32 * journal).div_ceil(LEB as u32) + 2;
        let lpt = LOG + log;
        Geometry {
            lebs,
            journal,
            log,
            lpt,
            main: lpt + LPT_LEBS + ORPHAN_LEBS,
        }
    }

    fn main_lebs(&self) -> u32 {
        self.lebs - self.main
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Files,
    Inodes(usize),
    Dentries(usize),
    Index,
    /// The LEBs outside of the main area, counted from 0.
    Areas(u32),
}

/// The volume's content, a LEB at a time.
pub struct Image<F> {
    files: F,
    geometry: Geometry,
    phase: Phase,
    sequence: u64,
    inodes: Vec<Inode>,
    paths: BTreeMap<String, usize>,
    dentries: Vec<Dentry>,
    /// Of the file that is read: the inode, and the bytes so far.
    file: (usize, u32),
    /// What did not fit in the last LEB.
    pending: Option<(Key, Vec<u8>)>,
    spaces: Vec<Space>,
    /// The level of the index that nodes are made for, and the one above.
    children: Vec<Branch>,
    parents: Vec<Branch>,
    next_child: usize,
    level: u16,
    index_size: u64,
    index_head: (u32, u32),
    /// With LZO: the compressor's state, and the last output.
    lzo: Option<(Box<Dict>, Vec<u8>)>,
}

impl<F: Files> Image<F> {
    /// For a volume of `lebs` LEBs, whose data LZO compresses if `is_lzo`.
    pub fn new(files: F, lebs: u32, is_lzo: bool) -> Result<Image<F>, Error<F::Error>> {
        if lebs < LEBS_MIN {
            return Err(Error::Full);
        }
        let root = Inode {
            mode: S_DIR | 0o755,
            size: INODE_LEN as u32,
            mtime: 0,
            links: 2,
            target: String::new(),
        };
        Ok(Image {
            files,
            geometry: Geometry::new(lebs),
            phase: Phase::Files,
            sequence: CREATION,
            inodes: vec![root],
            paths: BTreeMap::from([(String::new(), 0)]),
            dentries: Vec::new(),
            file: (0, 0),
            pending: None,
            spaces: Vec::new(),
            children: Vec::new(),
            parents: Vec::new(),
            next_child: 0,
            level: 0,
            index_size: 0,
            index_head: (0, 0),
            // LZO's worst case is far below.
            lzo: is_lzo.then(|| (Dict::new(), vec![0; 2 * DATA_BLOCK as usize])),
        })
    }

    /// Fills `leb`, of [`LEB`] bytes, and returns the number of the LEB, or
    /// `None` at the end.  The LEBs that do not come are empty.
    pub fn next(&mut self, leb: &mut [u8]) -> Result<Option<u32>, Error<F::Error>> {
        leb.fill(0xff);
        loop {
            if let Phase::Areas(n) = self.phase {
                self.phase = Phase::Areas(n + 1);
                return Ok(self.area(n, leb));
            }
            let is_index = self.phase == Phase::Index;
            let number = self.geometry.main + self.spaces.len() as u32;
            let end = self.fill(leb, number, is_index)?;
            if self.pending.is_none() {
                if is_index {
                    self.index_head = (number, end.next_multiple_of(PAGE) as u32);
                    self.phase = Phase::Areas(0);
                } else {
                    self.children = mem::take(&mut self.parents);
                    // Stable, so names with the same hash stay in order.
                    self.children.sort_by_key(|b| b.key);
                    self.phase = Phase::Index;
                }
            }
            if end > 0 {
                let whole = pad(leb, end);
                self.spaces.push(Space {
                    free: (LEB - whole) as u32,
                    dirty: (whole - end) as u32,
                    is_index,
                });
                // The journal and the garbage collector need LEBs.
                let used = self.spaces.len() as u32;
                if used + self.geometry.journal + 3 > self.geometry.main_lebs() {
                    return Err(Error::Full);
                }
                return Ok(Some(number));
            }
        }
    }

    /// Puts nodes in `leb` until one does not fit or the phase ends.
    fn fill(
        &mut self,
        leb: &mut [u8],
        number: u32,
        is_index: bool,
    ) -> Result<usize, Error<F::Error>> {
        let mut at = 0;
        loop {
            let next = match self.pending.take() {
                Some(node) => Some(node),
                None if is_index => self.index_node(),
                None => self.leaf()?,
            };
            let Some((key, mut node)) = next else {
                return Ok(at);
            };
            let len = node.len();
            let whole = len.next_multiple_of(8);
            if at + whole > leb.len() {
                self.pending = Some((key, node));
                return Ok(at);
            }
            self.seal(&mut node);
            leb[at..at + len].copy_from_slice(&node);
            leb[at + len..at + whole].fill(PADDING);
            self.parents.push(Branch {
                key,
                leb: number,
                at: at as u32,
                len: len as u32,
            });
            if is_index {
                self.index_size += whole as u64;
            }
            at += whole;
        }
    }

    fn seal(&mut self, node: &mut [u8]) {
        self.sequence += 1;
        put64(node, 8, self.sequence);
        seal(node);
    }

    /// The next inode, data, or directory entry node.
    #[allow(clippy::type_complexity)]
    fn leaf(&mut self) -> Result<Option<(Key, Vec<u8>)>, Error<F::Error>> {
        loop {
            match self.phase {
                Phase::Files => {
                    let (inode, done) = self.file;
                    let left = match self.inodes[inode].mode & S_TYPE {
                        S_FILE => self.inodes[inode].size - done,
                        _ => 0,
                    };
                    if left > 0 {
                        let len = left.min(DATA_BLOCK);
                        let key = [number(inode), key(DATA, done / DATA_BLOCK)];
                        let mut node = node(DATA, DATA_LEN + len as usize);
                        put_key(&mut node, key);
                        put32(&mut node, 40, len);
                        let read = self.files.read(&mut node[DATA_LEN..]);
                        read.map_err(Error::Files)?;
                        self.file.1 += len;
                        self.compress(&mut node);
                        return Ok(Some((key, node)));
                    }
                    match self.files.next().map_err(Error::Files)? {
                        Some(entry) => self.file = (self.add(entry)?, 0),
                        None => {
                            self.dentries
                                .sort_by(|a, b| (a.key, &a.name).cmp(&(b.key, &b.name)));
                            self.phase = Phase::Inodes(0);
                        }
                    }
                }
                Phase::Inodes(i) => match self.inodes.get(i) {
                    Some(inode) => {
                        self.phase = Phase::Inodes(i + 1);
                        let key = [number(i), key(INODE, 0)];
                        return Ok(Some((key, inode.node(key, self.lzo.is_some()))));
                    }
                    None => self.phase = Phase::Dentries(0),
                },
                Phase::Dentries(i) => {
                    let Some(dentry) = self.dentries.get(i) else {
                        return Ok(None);
                    };
                    self.phase = Phase::Dentries(i + 1);
                    let kind = match self.inodes[dentry.inode].mode & S_TYPE {
                        S_DIR => 1,
                        S_LINK => 2,
                        _ => 0,
                    };
                    return Ok(Some((dentry.key, dentry.node(kind))));
                }
                Phase::Index | Phase::Areas(_) => return Ok(None),
            }
        }
    }

    /// Compresses a data node with LZO, as the kernel would.
    fn compress(&mut self, node: &mut Vec<u8>) {
        let Some((dict, out)) = &mut self.lzo else {
            return;
        };
        let data = &node[DATA_LEN..];
        if data.len() < LZO_LEN_MIN {
            return;
        }
        match compress_no_alloc(data, out, dict) {
            Ok(len) if len + LZO_GAIN_MIN <= data.len() => {
                node.truncate(DATA_LEN);
                node.extend_from_slice(&out[..len]);
                put16(node, 44, LZO as u16);
            }
            _ => {}
        }
    }

    /// Returns the inode of `entry`.
    fn add(&mut self, entry: Entry) -> Result<usize, Error<F::Error>> {
        let (mode, size, links, target) = match entry.kind {
            Kind::Dir => (S_DIR, INODE_LEN as u32, 2, String::new()),
            Kind::File(size) => (S_FILE, size, 1, String::new()),
            Kind::Link(target) => (S_LINK, target.len() as u32, 1, target),
        };
        let mode = mode | u32::from(entry.mode & 0o7777);
        if let Some(&known) = self.paths.get(&entry.path) {
            let inode = &mut self.inodes[known];
            if mode & S_TYPE != S_DIR || inode.mode & S_TYPE != S_DIR {
                return Err(Error::Path(entry.path));
            }
            inode.mode = mode;
            inode.mtime = entry.mtime;
            return Ok(known);
        }
        let (parent, name) = entry.path.rsplit_once('/').unwrap_or(("", &entry.path));
        let parent = match self.paths.get(parent) {
            Some(&parent) => parent,
            None => self.add(Entry {
                path: parent.into(),
                kind: Kind::Dir,
                mode: 0o755,
                mtime: entry.mtime,
            })?,
        };
        let up = &mut self.inodes[parent];
        if up.mode & S_TYPE != S_DIR || name.is_empty() || name.len() > 255 {
            return Err(Error::Path(entry.path));
        }
        up.size += (DENTRY_LEN + name.len() + 1).next_multiple_of(8) as u32;
        up.links += u32::from(mode & S_TYPE == S_DIR);
        let inode = self.inodes.len();
        self.dentries.push(Dentry {
            key: [number(parent), key(DENTRY, hash(name))],
            name: name.into(),
            inode,
        });
        self.inodes.push(Inode {
            mode,
            size,
            mtime: entry.mtime,
            links,
            target,
        });
        self.paths.insert(entry.path, inode);
        Ok(inode)
    }

    /// The next node of the index, from the leaves to the root, which stays
    /// alone in `parents`.
    fn index_node(&mut self) -> Option<(Key, Vec<u8>)> {
        if self.next_child == self.children.len() {
            if self.parents.len() == 1 {
                return None;
            }
            self.children = mem::take(&mut self.parents);
            self.next_child = 0;
            self.level += 1;
        }
        let left = &self.children[self.next_child..];
        let children = &left[..left.len().min(FANOUT)];
        self.next_child += children.len();
        let mut node = node(INDEX, INDEX_LEN + children.len() * BRANCH_LEN);
        put16(&mut node, 24, children.len() as u16);
        put16(&mut node, 26, self.level);
        for (branch, out) in children
            .iter()
            .zip(node[INDEX_LEN..].chunks_mut(BRANCH_LEN))
        {
            let words = [
                branch.leb,
                branch.at,
                branch.len,
                branch.key[0],
                branch.key[1],
            ];
            for (i, word) in words.into_iter().enumerate() {
                put32(out, i * 4, word);
            }
        }
        Some((children[0].key, node))
    }

    /// The `n`th LEB outside of the main area.  The first master node, which
    /// the kernel takes the sequence number from, comes last.
    fn area(&mut self, n: u32, leb: &mut [u8]) -> Option<u32> {
        let (number, mut node) = match n {
            0 => (0, self.superblock()),
            1 => (LOG, node(COMMIT_START, 32)),
            2 => {
                lpt(&self.geometry, &self.spaces, leb);
                return Some(self.geometry.lpt);
            }
            3 => (2, self.master()),
            4 => (1, self.master()),
            _ => return None,
        };
        self.seal(&mut node);
        leb[..node.len()].copy_from_slice(&node);
        pad(leb, node.len());
        Some(number)
    }

    fn superblock(&self) -> Vec<u8> {
        let g = &self.geometry;
        let mut node = node(SUPERBLOCK, 4096);
        let buds = (g.journal - g.log.min(g.journal)).max(3);
        let reserved = (u64::from(g.main_lebs()) * LEB as u64 * 5 / 100).min(5 << 20);
        let words = [
            (32, PAGE as u32),
            (36, LEB as u32),
            (40, g.lebs),
            (44, g.lebs),
            (56, g.log),
            (60, LPT_LEBS),
            (64, ORPHAN_LEBS),
            // The journal heads besides those that every journal has.
            (68, 1),
            (72, FANOUT as u32),
            // The LEBs that a big LPT would save.
            (76, 256),
            (80, FORMAT),
            (84, if self.lzo.is_some() { LZO } else { 0 }),
            // The timestamps' granularity in ns.
            (104, 1_000_000_000),
        ];
        for (at, word) in words {
            put32(&mut node, at, word);
        }
        put64(&mut node, 48, u64::from(buds) * LEB as u64);
        put64(&mut node, 96, reserved);
        node
    }

    fn master(&self) -> Vec<u8> {
        let g = &self.geometry;
        let used = self.spaces.len() as u32;
        let empty = g.main_lebs() - used;
        let sum = |f: fn(&Space) -> u32| self.spaces.iter().map(|s| u64::from(f(s))).sum::<u64>();
        let files = || self.spaces.iter().filter(|s| !s.is_index);
        let left = || files().map(|s| s.free + s.dirty);
        let dead: u32 = left().filter(|&l| l < DEAD).sum();
        let dark: u64 = left().filter(|&l| l >= DEAD).map(dark).sum();
        let root = self.parents[0];
        let layout = LptLayout::new(g);

        let mut node = node(MASTER, 512);
        put64(&mut node, 24, u64::from(FIRST) + self.inodes.len() as u64);
        let words = [
            // No orphans.
            (40, 2),
            (44, LOG),
            (48, root.leb),
            (52, root.at),
            (56, root.len),
            // For the garbage collector.
            (60, g.main + used),
            (64, self.index_head.0),
            (68, self.index_head.1),
            (120, g.lpt),
            (124, layout.root as u32),
            (128, g.lpt),
            (132, layout.end.next_multiple_of(PAGE) as u32),
            (136, g.lpt),
            (140, layout.table as u32),
            // Where the scan for free space goes on.
            (152, g.main),
            (156, empty),
            (
                160,
                self.spaces.iter().filter(|s| s.is_index).count() as u32,
            ),
            (164, g.lebs),
        ];
        for (at, word) in words {
            put32(&mut node, at, word);
        }
        let empty = u64::from(empty);
        let sums = [
            (72, self.index_size),
            (80, sum(|s| s.free) + empty * LEB as u64),
            (88, sum(|s| s.dirty)),
            (
                96,
                files()
                    .map(|s| LEB as u64 - u64::from(s.free + s.dirty))
                    .sum(),
            ),
            (104, dead.into()),
            (112, dark + empty * u64::from(DARK)),
        ];
        for (at, sum) in sums {
            put64(&mut node, at, sum);
        }
        node
    }
}

/// Of a LEB with `left` bytes, those that can stay unused.
fn dark(left: u32) -> u64 {
    let dark = match left {
        l if l < DARK => l,
        l if l - DARK < MIN_WRITE => l - MIN_WRITE,
        _ => DARK,
    };
    dark.into()
}

/// The offsets in the LEB of the LPT: the leaves are first, then the levels
/// up to the root, then the table of the LPT's LEBs.
struct LptLayout {
    leaves: u32,
    root: usize,
    table: usize,
    end: usize,
}

const LEB_BITS: u32 = LEB.ilog2() + 1;
/// Free and dirty space in 8 bytes, and the flag for the index.
const SPACE_BITS: u32 = LEB_BITS - 3;
const LPT_LEB_BITS: u32 = LPT_LEBS.ilog2() + 1;
const LPT_AT_BITS: u32 = (LEB as u32 - 1).ilog2() + 1;
const LEAF: usize = lpt_len((2 * SPACE_BITS + 1) * LPT_FANOUT);
const BRANCHES: usize = lpt_len((LPT_LEB_BITS + LPT_AT_BITS) * LPT_FANOUT);
const TABLE: usize = lpt_len(2 * LEB_BITS * LPT_LEBS);

/// With a CRC of 16 bits and a type of 4 bits.
const fn lpt_len(bits: u32) -> usize {
    (16 + 4 + bits).div_ceil(8) as usize
}

impl LptLayout {
    fn new(geometry: &Geometry) -> LptLayout {
        let leaves = geometry.main_lebs().div_ceil(LPT_FANOUT);
        let mut end = leaves as usize * LEAF;
        let mut count = leaves;
        // The tree has a level above the leaves at least.
        loop {
            count = count.div_ceil(LPT_FANOUT);
            end += count as usize * BRANCHES;
            if count == 1 {
                break;
            }
        }
        LptLayout {
            leaves,
            root: end - BRANCHES,
            table: end,
            end: end + TABLE,
        }
    }
}

struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    fn new(len: usize, kind: u32) -> Bits {
        let mut bits = Bits {
            bytes: vec![0; len],
            at: 16,
        };
        bits.put(kind, 4);
        bits
    }

    fn put(&mut self, value: u32, count: u32) {
        for i in 0..count {
            self.bytes[self.at / 8] |= ((value >> i & 1) as u8) << (self.at % 8);
            self.at += 1;
        }
    }

    fn finish(mut self, out: &mut [u8]) {
        let crc = LPT_CRC.checksum(&self.bytes[2..]);
        self.bytes[..2].copy_from_slice(&crc.to_le_bytes());
        out[..self.bytes.len()].copy_from_slice(&self.bytes);
    }
}

fn lpt(geometry: &Geometry, spaces: &[Space], leb: &mut [u8]) {
    let layout = LptLayout::new(geometry);
    let empty = Space {
        free: LEB as u32,
        dirty: 0,
        is_index: false,
    };
    // The LEBs that fill up the last leaf have no space.
    let none = Space { free: 0, ..empty };
    let space = |i: u32| match i < geometry.main_lebs() {
        true => *spaces.get(i as usize).unwrap_or(&empty),
        false => none,
    };
    let mut at = 0;
    for leaf in 0..layout.leaves {
        let mut bits = Bits::new(LEAF, 0);
        for i in 0..LPT_FANOUT {
            let space = space(leaf * LPT_FANOUT + i);
            bits.put(space.free >> 3, SPACE_BITS);
            bits.put(space.dirty >> 3, SPACE_BITS);
            bits.put(space.is_index.into(), 1);
        }
        bits.finish(&mut leb[at..]);
        at += LEAF;
    }

    let (mut below, mut count, mut len) = (0, layout.leaves, LEAF);
    loop {
        let parents = count.div_ceil(LPT_FANOUT);
        let start = at;
        for parent in 0..parents {
            let mut bits = Bits::new(BRANCHES, 1);
            for child in (parent * LPT_FANOUT..).take(LPT_FANOUT as usize) {
                // A branch to the LEB after the LPT is absent.
                let (leb, at) = match child < count {
                    true => (0, below + child as usize * len),
                    false => (LPT_LEBS, 0),
                };
                bits.put(leb, LPT_LEB_BITS);
                bits.put(at as u32, LPT_AT_BITS);
            }
            bits.finish(&mut leb[at..]);
            at += BRANCHES;
        }
        (below, count, len) = (start, parents, BRANCHES);
        if parents == 1 {
            break;
        }
    }

    let whole = layout.end.next_multiple_of(PAGE);
    let mut bits = Bits::new(TABLE, 2);
    bits.put((LEB - whole) as u32, LEB_BITS);
    bits.put((whole - layout.end) as u32, LEB_BITS);
    for _ in 1..LPT_LEBS {
        bits.put(LEB as u32, LEB_BITS);
        bits.put(0, LEB_BITS);
    }
    bits.finish(&mut leb[at..]);
}

const S_TYPE: u32 = 0o170000;
const S_FILE: u32 = 0o100000;
const S_DIR: u32 = 0o040000;
const S_LINK: u32 = 0o120000;

/// The number of an inode.
fn number(inode: usize) -> u32 {
    match inode {
        0 => ROOT,
        n => FIRST + n as u32,
    }
}

impl Inode {
    fn node(&self, key: Key, is_lzo: bool) -> Vec<u8> {
        let mut node = node(INODE, INODE_LEN + self.target.len());
        put_key(&mut node, key);
        put64(&mut node, 40, CREATION);
        put64(&mut node, 48, self.size.into());
        for at in [56, 64, 72] {
            put64(&mut node, at, self.mtime.into());
        }
        put32(&mut node, 92, self.links);
        put32(&mut node, 104, self.mode);
        put32(&mut node, 112, self.target.len() as u32);
        if is_lzo {
            // The flag for compression.
            put32(&mut node, 108, 1);
            put16(&mut node, 132, LZO as u16);
        }
        node[INODE_LEN..].copy_from_slice(self.target.as_bytes());
        node
    }
}

impl Dentry {
    fn node(&self, kind: u8) -> Vec<u8> {
        let mut node = node(DENTRY, DENTRY_LEN + self.name.len() + 1);
        put_key(&mut node, self.key);
        put64(&mut node, 40, number(self.inode).into());
        node[49] = kind;
        put16(&mut node, 50, self.name.len() as u16);
        node[DENTRY_LEN..][..self.name.len()].copy_from_slice(self.name.as_bytes());
        node
    }
}

fn key(kind: u8, value: u32) -> u32 {
    u32::from(kind) << 29 | value
}

/// R5, in 29 bits, less the values for `.` and `..`.
fn hash(name: &str) -> u32 {
    let hash = name.bytes().fold(0u32, |hash, byte| {
        let c = byte as i8 as i32;
        hash.wrapping_add((c << 4) as u32)
            .wrapping_add((c >> 4) as u32)
            .wrapping_mul(11)
    });
    match hash & 0x1fff_ffff {
        h if h <= 2 => h + 3,
        h => h,
    }
}

/// A node of `len` bytes for [`seal`].
fn node(kind: u8, len: usize) -> Vec<u8> {
    let mut node = vec![0; len];
    node[20] = kind;
    node
}

fn seal(node: &mut [u8]) {
    put32(node, 0, MAGIC);
    put32(node, 16, node.len() as u32);
    let crc = CRC.checksum(&node[8..]);
    put32(node, 4, crc);
}

const PADDING: u8 = 0xce;

/// Fills the page that ends the first `end` bytes, and returns the end of
/// the page.
fn pad(leb: &mut [u8], end: usize) -> usize {
    let whole = end.next_multiple_of(PAGE);
    let gap = &mut leb[end..whole];
    if gap.len() >= PAD_LEN {
        gap.fill(0);
        gap[20] = PAD;
        let rest = gap.len() - PAD_LEN;
        put32(gap, 24, rest as u32);
        seal(&mut gap[..PAD_LEN]);
    } else {
        gap.fill(PADDING);
    }
    whole
}

const PAD_LEN: usize = HEADER + 4;

fn put_key(node: &mut [u8], key: Key) {
    put32(node, HEADER, key[0]);
    put32(node, HEADER + 4, key[1]);
}

fn put16(out: &mut [u8], at: usize, value: u16) {
    out[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(out: &mut [u8], at: usize, value: u64) {
    out[at..at + 8].copy_from_slice(&value.to_le_bytes());
}
