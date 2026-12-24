//! A file in the root directory of a UBIFS volume, read only.
//!
//! The reader uses the index of the last commit and does not replay the
//! journal.  Stock writes a volume as an image, and Open Desk Phone's
//! updater unmounts the volume, which commits the journal.

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use opendeskphone_yealink_image::ubifs::{Decoder, MAGIC_NODES, MAGIC_PLAIN, MAGIC_SUPERBLOCK};

use odp_boot_ubi::{self as ubi, CRC, Flash, LEB, PAGE, Volume};

const HEADER: usize = 24;
const SUPERBLOCK: usize = 4096;
const MASTER: usize = 512;
const MASTER_LEBS: [u32; 2] = [1, 2];
const FILE_BLOCK: usize = 4096;
/// Longer than any node of a file's data or name.
const MAX_NODE: usize = 8192;
const ATTEMPTS: u32 = 3;
const ROOT: u32 = 1;

// Node types.
const INODE: u8 = 0;
const DATA: u8 = 1;
const ENTRY: u8 = 2;
const MASTER_TYPE: u8 = 7;
const INDEX: u8 = 9;

const NO_COMPRESSION: u16 = 0;
const LZO: u16 = 1;

/// What a key's top three bits name, which are the node types.
const HASH_BITS: u32 = 29;
const HASH: u32 = (1 << HASH_BITS) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Ubi(ubi::Error),
    /// The first bytes are not those of a known file system.
    Magic,
    /// A node is corrupt, or has an unexpected type or form.
    Node,
    NotFound,
    TooLarge,
    Compression,
}

impl From<ubi::Error> for Error {
    fn from(e: ubi::Error) -> Error {
        Error::Ubi(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::Ubi(e) => return e.fmt(f),
            Error::Magic => "not a known form of UBIFS",
            Error::Node => "a UBIFS node is corrupt",
            Error::NotFound => "no such file",
            Error::TooLarge => "the file is too large",
            Error::Compression => "unknown compression",
        })
    }
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from(le16(bytes, at)) | u32::from(le16(bytes, at + 2)) << 16
}

/// An inode's number, and the type with a hash or a block number.
type Key = (u32, u32);

#[derive(Clone, Copy)]
struct Place {
    leb: u32,
    offset: usize,
    len: usize,
}

impl Place {
    fn parse(bytes: &[u8], at: usize) -> Place {
        Place {
            leb: le32(bytes, at),
            offset: le32(bytes, at + 4) as usize,
            len: le32(bytes, at + 8) as usize,
        }
    }
}

/// Whether `leb`, with plain nodes, names the file `name` in the root
/// directory.
pub fn has_entry(leb: &[u8], name: &[u8]) -> bool {
    (0..leb.len()).step_by(8).any(|at| {
        leb.get(at..at + 56 + name.len()).is_some_and(|node| {
            node.starts_with(&MAGIC_PLAIN)
                && node[20] == ENTRY
                && le32(node, 24) == ROOT
                && usize::from(le16(node, 50)) == name.len()
                && node.ends_with(name)
        })
    })
}

pub struct Ubifs<'a, F> {
    flash: &'a mut F,
    volume: Volume,
    decoder: Decoder,
    /// The last page read, by LEB and offset.
    page: Vec<u8>,
    at: Option<(u32, usize)>,
    root: Place,
}

impl<'a, F: Flash> Ubifs<'a, F> {
    pub fn mount(flash: &'a mut F, volume: Volume) -> Result<Self, Error> {
        let mut fs = Ubifs {
            flash,
            volume,
            decoder: Decoder::new(),
            page: vec![0; PAGE],
            at: None,
            root: Place {
                leb: 0,
                offset: 0,
                len: 0,
            },
        };
        fs.superblock()?;
        fs.root = fs.master()?;
        Ok(fs)
    }

    /// Gives the decoder the superblock, which has the other nodes' key.
    fn superblock(&mut self) -> Result<(), Error> {
        let mut node = vec![0; SUPERBLOCK];
        for _ in 0..ATTEMPTS {
            self.at = None;
            self.read(0, 0, &mut node)?;
            if node.starts_with(&MAGIC_PLAIN) || node.starts_with(&MAGIC_SUPERBLOCK) {
                return Ok(());
            }
            if node.starts_with(&MAGIC_NODES) && self.decoder.leb(&mut node).is_ok() {
                return Ok(());
            }
        }
        Err(Error::Magic)
    }

    /// Where the index of the last commit starts.
    fn master(&mut self) -> Result<Place, Error> {
        let mut newest: Option<(u64, Place)> = None;
        for leb in MASTER_LEBS {
            for offset in (0..LEB).step_by(PAGE) {
                let place = Place {
                    leb,
                    offset,
                    len: MASTER,
                };
                let Ok(node) = self.node(place, MASTER_TYPE) else {
                    break;
                };
                let commit = u64::from(le32(&node, 36)) << 32 | u64::from(le32(&node, 32));
                if newest.is_none_or(|(c, _)| commit > c) {
                    newest = Some((commit, Place::parse(&node, 48)));
                }
            }
        }
        newest.map(|(_, root)| root).ok_or(Error::Node)
    }

    fn read(&mut self, leb: u32, mut offset: usize, mut buf: &mut [u8]) -> Result<(), Error> {
        while !buf.is_empty() {
            let (start, column) = (offset / PAGE * PAGE, offset % PAGE);
            if self.at != Some((leb, start)) {
                self.at = None;
                self.volume.read(self.flash, leb, start, &mut self.page)?;
                self.at = Some((leb, start));
            }
            let (now, rest) = buf.split_at_mut(buf.len().min(PAGE - column));
            now.copy_from_slice(&self.page[column..][..now.len()]);
            offset += now.len();
            buf = rest;
        }
        Ok(())
    }

    /// A node with a correct CRC, decoded.
    fn node(&mut self, place: Place, kind: u8) -> Result<Vec<u8>, Error> {
        if !(HEADER..=MAX_NODE).contains(&place.len) || place.offset > LEB - place.len {
            return Err(Error::Node);
        }
        let mut node = vec![0; place.len];
        for _ in 0..ATTEMPTS {
            self.read(place.leb, place.offset, &mut node)?;
            if le32(&node, 16) as usize == place.len
                && node[20] == kind
                && (!node.starts_with(&MAGIC_NODES) || self.decoder.leb(&mut node).is_ok())
                && node.starts_with(&MAGIC_PLAIN)
                && CRC.checksum(&node[8..]) == le32(&node, 4)
            {
                return Ok(node);
            }
            self.at = None;
        }
        Err(Error::Node)
    }

    /// Calls `f` with each leaf from the key `from` to `to`, in order.
    fn walk(
        &mut self,
        from: Key,
        to: Key,
        f: &mut impl FnMut(&mut Self, Key, Place) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.walk_index(self.root, None, from, to, f)
    }

    fn walk_index(
        &mut self,
        place: Place,
        level: Option<u16>,
        from: Key,
        to: Key,
        f: &mut impl FnMut(&mut Self, Key, Place) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let node = self.node(place, INDEX)?;
        let (count, this) = (usize::from(le16(&node, 24)), le16(&node, 26));
        // A level below the parent's ends the recursion.
        if level.is_some_and(|l| l != this) || this > 16 {
            return Err(Error::Node);
        }
        let (branches, _) = node[28..].as_chunks::<20>();
        let branches = branches.get(..count).ok_or(Error::Node)?;
        let key = |b: &[u8; 20]| (le32(b, 12), le32(b, 16));
        for (i, branch) in branches.iter().enumerate() {
            let place = Place::parse(branch, 0);
            if key(branch) > to {
                break;
            }
            if this == 0 {
                if key(branch) >= from {
                    f(self, key(branch), place)?;
                }
            } else if branches.get(i + 1).is_none_or(|next| key(next) >= from) {
                self.walk_index(place, Some(this - 1), from, to, f)?;
            }
        }
        Ok(())
    }

    /// Reads the file `name` into `out`, and returns the file's length.
    pub fn read_file(&mut self, name: &[u8], out: &mut [u8]) -> Result<usize, Error> {
        let all = |inode, kind: u8| {
            let first = u32::from(kind) << HASH_BITS;
            ((inode, first), (inode, first | HASH))
        };
        let mut inode = None;
        let (from, to) = all(ROOT, ENTRY);
        self.walk(from, to, &mut |fs, _, place| {
            let entry = fs.node(place, ENTRY)?;
            let len = usize::from(le16(&entry, 50));
            if entry.get(56..56 + len) == Some(name) {
                inode = Some(le32(&entry, 40)).filter(|&i| i != 0);
            }
            Ok(())
        })?;
        let inode = inode.ok_or(Error::NotFound)?;

        let mut size = None;
        self.walk((inode, 0), (inode, 0), &mut |fs, _, place| {
            let node = fs.node(place, INODE)?;
            size = Some(u64::from(le32(&node, 52)) << 32 | u64::from(le32(&node, 48)));
            Ok(())
        })?;
        let size = usize::try_from(size.ok_or(Error::Node)?).map_err(|_| Error::TooLarge)?;
        let out = out.get_mut(..size).ok_or(Error::TooLarge)?;
        // What a file does not store is zero.
        out.fill(0);

        let (from, to) = all(inode, DATA);
        self.walk(from, to, &mut |fs, (_, key), place| {
            let node = fs.node(place, DATA)?;
            let len = le32(&node, 40) as usize;
            let part = ((key & HASH) as usize)
                .checked_mul(FILE_BLOCK)
                .and_then(|at| out.get_mut(at..)?.get_mut(..len))
                .ok_or(Error::Node)?;
            let data = node.get(48..).ok_or(Error::Node)?;
            match le16(&node, 44) {
                NO_COMPRESSION if data.len() == len => part.copy_from_slice(data),
                LZO if lzokay::decompress::decompress(data, part) == Ok(len) => {}
                NO_COMPRESSION | LZO => return Err(Error::Node),
                _ => return Err(Error::Compression),
            }
            Ok(())
        })?;
        Ok(size)
    }
}
