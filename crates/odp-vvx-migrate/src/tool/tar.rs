//! A tar archive of a directory's files, read as the archive is made, so
//! that a large file never sits in memory whole.

use std::io::{self, Read};

use crate::system::{Entry, System};

const BLOCK: u64 = 512;

/// The archive's length: each file's header and data, padded to 512
/// bytes, then two blocks of zeros.
pub fn len(entries: &[Entry]) -> u64 {
    entries
        .iter()
        .map(|e| BLOCK + e.len.next_multiple_of(BLOCK))
        .sum::<u64>()
        + 2 * BLOCK
}

fn header(e: &Entry) -> io::Result<[u8; 512]> {
    let mut h = tar::Header::new_ustar();
    h.set_path(&e.path)?;
    h.set_size(e.len);
    h.set_mode(e.mode);
    h.set_mtime(e.mtime);
    h.set_entry_type(tar::EntryType::Regular);
    h.set_cksum();
    Ok(*h.as_bytes())
}

/// Reads the archive of `entries` under `dir`.  A file whose length
/// differs from its entry's fails the read.
pub struct Archive<'a> {
    system: &'a mut dyn System,
    dir: &'a str,
    entries: &'a [Entry],
    next: usize,
    /// What the current file still owes: header bytes, then data, then
    /// padding.
    head: Vec<u8>,
    data: Option<(Box<dyn Read>, u64)>,
    pad: u64,
}

impl<'a> Archive<'a> {
    pub fn new(system: &'a mut dyn System, dir: &'a str, entries: &'a [Entry]) -> Self {
        Archive {
            system,
            dir,
            entries,
            next: 0,
            head: Vec::new(),
            data: None,
            pad: 0,
        }
    }
}

impl Read for Archive<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            if !self.head.is_empty() {
                let n = out.len().min(self.head.len());
                out[..n].copy_from_slice(&self.head[..n]);
                self.head.drain(..n);
                return Ok(n);
            }
            if let Some((reader, left)) = &mut self.data {
                let entry = &self.entries[self.next - 1];
                if *left == 0 {
                    if reader.read(&mut [0])? != 0 {
                        return Err(io::Error::other(format!(
                            "{} grew during the backup",
                            entry.path
                        )));
                    }
                    self.data = None;
                    continue;
                }
                let want = out.len().min(*left as usize);
                let n = reader.read(&mut out[..want])?;
                if n == 0 {
                    return Err(io::Error::other(format!(
                        "{} shrank during the backup",
                        entry.path
                    )));
                }
                *left -= n as u64;
                return Ok(n);
            }
            if self.pad > 0 {
                let n = out.len().min(self.pad as usize);
                out[..n].fill(0);
                self.pad -= n as u64;
                return Ok(n);
            }
            match self.entries.get(self.next) {
                Some(e) => {
                    self.head = header(e)?.to_vec();
                    let path = format!("{}/{}", self.dir, e.path);
                    self.data = Some((self.system.open(&path)?, e.len));
                    self.pad = e.len.next_multiple_of(BLOCK) - e.len;
                    self.next += 1;
                }
                None if self.next == self.entries.len() => {
                    self.next += 1;
                    self.pad = 2 * BLOCK;
                }
                None => return Ok(0),
            }
        }
    }
}
