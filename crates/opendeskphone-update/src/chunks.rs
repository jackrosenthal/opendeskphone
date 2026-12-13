//! An upload's chunks, as they arrive, as the reader the updater takes.

use std::io::{self, Read};

/// Reads the chunks `next` returns, in order; `None` ends the stream.
pub struct ChunkReader<F> {
    next: F,
    chunk: Vec<u8>,
    pos: usize,
}

impl<F: FnMut() -> Option<Vec<u8>>> ChunkReader<F> {
    pub fn new(next: F) -> Self {
        ChunkReader {
            next,
            chunk: Vec::new(),
            pos: 0,
        }
    }
}

impl<F: FnMut() -> Option<Vec<u8>>> Read for ChunkReader<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.chunk.len() {
            match (self.next)() {
                Some(chunk) => (self.chunk, self.pos) = (chunk, 0),
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.pos);
        buf[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}
