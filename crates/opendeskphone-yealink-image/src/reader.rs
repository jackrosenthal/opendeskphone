//! Reading a ROM from any [`std::io::Read`] in memory that does not grow
//! with the file: what a phone needs, whose updater has little RAM to spare.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use std::io::{self, Chain, Cursor, Read, Take};
use std::mem;

use lzma_rust2::LzmaReader;

use crate::cypher::{Crypto, Cypher3};
use crate::lzma;
use crate::rom::{BlockCipher, BlockHeader, Digest, Error, HEADER_LEN, Header, is_end_record};

/// The bytes read from the file at a time.
const CHUNK: usize = 64 * 1024;

enum Phase {
    /// The next bytes are a block header.
    Header,
    /// The next bytes are the rest of the current block: `data` bytes of
    /// data, then its padding.
    Rest {
        data: usize,
        left: usize,
        sum: Digest,
    },
}

/// Where the blocks end.
#[derive(PartialEq, Eq)]
enum End {
    /// At the length in the header.
    Length,
    /// There, or where the file ends after a whole block.
    File,
    /// At an end record, wherever that is.
    Record,
    /// The end record was read.
    Reached,
}

/// The source of a nested ROM: the bytes [`RomReader::peek`] showed, then
/// the rest of the block.
pub type Nested<R> = RomReader<Chain<Cursor<Vec<u8>>, Take<R>>>;

/// Streams the blocks of a ROM.
pub struct RomReader<R> {
    inner: R,
    header: Header,
    /// The offsets in the body of the next byte to read and of the first
    /// byte of the block it belongs to.
    at: usize,
    block_at: usize,
    phase: Phase,
    block: Option<BlockHeader>,
    end: End,
    /// Decrypted bytes in `buf[pos..len]`, not handed out yet.
    buf: Vec<u8>,
    pos: usize,
    len: usize,
}

impl<R: Read> RomReader<R> {
    /// Reads and checks the ROM header.
    pub fn new(mut inner: R) -> Result<Self, Error> {
        let mut h = [0u8; HEADER_LEN];
        let n = read_full(&mut inner, &mut h)?;
        let header = Header::parse(&h[..n], 0)?;
        Ok(RomReader {
            inner,
            header,
            at: 0,
            block_at: 0,
            phase: Phase::Header,
            block: None,
            end: End::Length,
            buf: vec![0; CHUNK],
            pos: 0,
            len: 0,
        })
    }

    /// Also takes a file that ends after a whole block, before the length in
    /// the header: stock's updater leaves the length as it was when it takes
    /// the `tool` block out of `/tmp/firmware.rom`.
    pub fn allow_missing_blocks(mut self) -> Self {
        self.end = End::File;
        self
    }

    /// Takes a ROM as stock's updater passes one through a FIFO: without the
    /// `tool` block and the padding of the others, and with a block header of
    /// total size 0 at the end, where reading stops.  A file without that
    /// header is incomplete.
    pub fn until_end_record(mut self) -> Self {
        self.end = End::Record;
        self
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The current block's header, from [`Self::next_block`] until the next.
    pub fn block(&self) -> Option<&BlockHeader> {
        self.block.as_ref()
    }

    /// The next block's header, after the rest of the current block;
    /// `None` once the last block ended.
    pub fn next_block(&mut self) -> Result<Option<BlockHeader>, Error> {
        let mut sink = [0u8; 4096];
        while self.read_data(&mut sink)? != 0 {}
        let body = self.header.length as usize;
        if self.end == End::Reached || self.end != End::Record && self.at == body {
            return Ok(None);
        }
        if body.saturating_sub(self.at) < HEADER_LEN {
            return Err(Error::Eof {
                what: "The ROM's blocks end",
                at: HEADER_LEN + body,
                inside: "a block header",
            });
        }
        let at = HEADER_LEN + self.at;
        self.block_at = self.at;
        match self.pull(HEADER_LEN) {
            Err(Error::Eof { at: end, .. }) if self.end == End::File && end == at => {
                return Ok(None);
            }
            pulled => pulled?,
        }
        if self.end == End::Record && is_end_record(&self.buf, at)? {
            self.end = End::Reached;
            return Ok(None);
        }
        let h = BlockHeader::parse(&self.buf, at)?;
        let mut rest = (h.total as usize).saturating_sub(HEADER_LEN);
        let short = (h.total as usize) < HEADER_LEN || (h.length as usize) > rest;
        if short || rest > body - self.at {
            return Err(Error::BlockLayout {
                name: h.name,
                length: h.length,
                total: h.total,
            });
        }
        if self.end == End::Record {
            rest = h.length as usize;
        }
        if self.header.crypto == Crypto::Aes && !rest.is_multiple_of(16) {
            return Err(Error::Unaligned {
                name: h.name,
                total: h.total,
            });
        }
        self.phase = Phase::Rest {
            data: h.length as usize,
            left: rest,
            sum: h.checksum.digest(),
        };
        self.block = Some(h.clone());
        Ok(Some(h))
    }

    /// The current block's data as stored, through the ROM's crypto type:
    /// [`BlockHeader::length`] bytes in all, then `Ok(0)`.  The block's
    /// checksum is checked as its last bytes arrive.
    pub fn read_data(&mut self, out: &mut [u8]) -> Result<usize, Error> {
        while self.pos == self.len {
            if !matches!(self.phase, Phase::Rest { .. }) || out.is_empty() {
                return Ok(0);
            }
            self.fill()?;
        }
        let n = out.len().min(self.len - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }

    /// The start of the current block's data, as stored, without reading it:
    /// up to 0x80 bytes, fewer for a small block.
    pub fn peek(&mut self) -> Result<&[u8], Error> {
        if self.pos == self.len && matches!(self.phase, Phase::Rest { .. }) {
            self.fill()?;
        }
        Ok(&self.buf[self.pos..self.len.min(self.pos + HEADER_LEN)])
    }

    /// Whether the current block holds a ROM of its own, as the stock `app`
    /// block does: a block with no cipher whose data begins with a ROM
    /// header.
    pub fn is_nested(&mut self) -> Result<bool, Error> {
        Ok(self.nested_head()?.is_some())
    }

    /// A reader for the ROM the current block holds, when [`Self::is_nested`]
    /// says there is one.
    pub fn nested(&mut self) -> Result<Option<Nested<&mut Self>>, Error> {
        match self.nested_head()? {
            Some((length, head)) => Ok(Some(RomReader::new(self.rest_of_block(length, head)?)?)),
            None => Ok(None),
        }
    }

    /// [`Self::nested`] over a boxed source: the reader for walking ROMs
    /// nested in ROMs, since every reader then has the same type.
    pub fn nested_boxed(&mut self) -> Result<Option<RomReader<Box<dyn Read + '_>>>, Error> {
        match self.nested_head()? {
            Some((length, head)) => {
                let source: Box<dyn Read> = Box::new(self.rest_of_block(length, head)?);
                Ok(Some(RomReader::new(source)?))
            }
            None => Ok(None),
        }
    }

    /// The current block's length and its first [`HEADER_LEN`] bytes, when
    /// they are a ROM header.
    fn nested_head(&mut self) -> Result<Option<(usize, [u8; HEADER_LEN])>, Error> {
        let Some((BlockCipher::None, length)) = self.block().map(|b| (b.cipher, b.length)) else {
            return Ok(None);
        };
        let head: [u8; HEADER_LEN] = match self.peek()?.get(..HEADER_LEN) {
            Some(head) => head.try_into().unwrap(),
            None => return Ok(None),
        };
        Ok((Header::parse(&head, 0).is_ok()).then_some((length as usize, head)))
    }

    /// The nested ROM's source: the `head` its block began with, then the
    /// rest of the block's `length` bytes.
    fn rest_of_block(
        &mut self,
        length: usize,
        head: [u8; HEADER_LEN],
    ) -> Result<Chain<Cursor<Vec<u8>>, Take<&mut Self>>, Error> {
        let mut peeked = [0u8; HEADER_LEN];
        self.read_data(&mut peeked)?;
        debug_assert_eq!(peeked, head);
        let rest = (&mut *self).take((length - HEADER_LEN) as u64);
        Ok(Cursor::new(head.to_vec()).chain(rest))
    }

    /// Reads past the last block and says how many bytes followed it: 0
    /// after an end record, which nothing follows.
    pub fn finish(&mut self) -> Result<usize, Error> {
        while self.next_block()?.is_some() {}
        if self.end == End::Reached {
            return Ok(0);
        }
        let mut trailer = 0usize;
        let mut buf = [0u8; 4096];
        loop {
            match self.inner.read(&mut buf) {
                Ok(0) => return Ok(trailer),
                Ok(n) => trailer += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    pub fn into_inner(self) -> R {
        self.inner
    }

    /// Pulls the next chunk of the current block into `buf`, and checks the
    /// block's checksum when its last bytes arrive.
    fn fill(&mut self) -> Result<(), Error> {
        let left = match &self.phase {
            Phase::Rest { left, .. } => *left,
            Phase::Header => return Ok(()),
        };
        let limit = CHUNK.min(left);
        self.pull(limit)?;
        let Phase::Rest { data, left, sum } = &mut self.phase else {
            unreachable!("a block is being read");
        };
        let got = (*data).min(limit);
        sum.update(&self.buf[..got]);
        *data -= got;
        *left -= limit;
        self.pos = 0;
        self.len = got;
        if *left == 0 {
            let Phase::Rest { sum, .. } = mem::replace(&mut self.phase, Phase::Header) else {
                unreachable!("a block is being read");
            };
            let computed = sum.finalize();
            let block = self.block.as_ref().expect("a block is being read");
            if computed != block.verify {
                return Err(Error::DataChecksum {
                    name: block.name,
                    stored: block.verify,
                    computed,
                });
            }
        }
        Ok(())
    }

    /// Reads the next `limit` bytes of the body into `buf` and decrypts them.
    fn pull(&mut self, limit: usize) -> Result<(), Error> {
        let n = read_full(&mut self.inner, &mut self.buf[..limit])?;
        if n < limit {
            let inside = if matches!(self.phase, Phase::Header) {
                "a block header"
            } else {
                "a block"
            };
            return Err(Error::Eof {
                what: "The file ends",
                at: HEADER_LEN + self.at + n,
                inside,
            });
        }
        self.header
            .crypto
            .decrypt(&mut self.buf[..limit], self.at - self.block_at)?;
        self.at += limit;
        Ok(())
    }
}

impl<R> fmt::Debug for RomReader<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RomReader")
            .field("header", &self.header)
            .field("block", &self.block)
            .field("at", &self.at)
            .finish()
    }
}

impl<R: Read> Read for RomReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_data(buf).map_err(io_error)
    }
}

fn io_error(e: Error) -> io::Error {
    match e {
        Error::Io(e) => e,
        e => io::Error::new(io::ErrorKind::InvalidData, e),
    }
}

/// Reads as much of `buf` as `inner` has, stopping at the end of the file.
fn read_full(inner: &mut impl Read, buf: &mut [u8]) -> Result<usize, Error> {
    let mut n = 0;
    while n < buf.len() {
        match inner.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(n)
}

enum Stream<S> {
    Stored(S),
    Cypher3 { stored: S, at: usize },
    Lzma(Box<LzmaReader<S>>),
}

/// A block's data through its cipher, read from the stored data that
/// `stored` yields: what [`RomReader::read_data`] gives for the block.
pub struct Decoded<S> {
    stream: Stream<S>,
    scratch: Vec<u8>,
}

impl<S: Read> Decoded<S> {
    pub fn new(stored: S, block: &BlockHeader) -> Result<Self, Error> {
        let stream = match block.cipher {
            BlockCipher::None => Stream::Stored(stored),
            BlockCipher::Cypher3 => Stream::Cypher3 { stored, at: 0 },
            BlockCipher::Lzma => Stream::Lzma(Box::new(
                LzmaReader::new_mem_limit(stored, lzma::MEM_LIMIT_KB, None).map_err(Error::Io)?,
            )),
            cipher => {
                return Err(Error::Cipher {
                    name: block.name,
                    cipher,
                });
            }
        };
        Ok(Decoded {
            stream,
            scratch: vec![0; CHUNK],
        })
    }
}

impl<S: Read> Read for Decoded<S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match &mut self.stream {
            Stream::Stored(s) => s.read(out),
            Stream::Lzma(l) => l.read(out),
            Stream::Cypher3 { stored, at } => {
                let n = stored.read(&mut self.scratch[..out.len().min(CHUNK)])?;
                Cypher3::decrypt(&mut self.scratch[..n], *at);
                *at += n;
                out[..n].copy_from_slice(&self.scratch[..n]);
                Ok(n)
            }
        }
    }
}
