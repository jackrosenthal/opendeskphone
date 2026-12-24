//! The file to install: a FIFO, or a file in a tmpfs, i.e., in RAM.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use rustix::fs::{FallocateFlags, fallocate};

/// How much is read between two releases of RAM.
const STEP: u64 = 1 << 20;

pub struct Rom {
    file: File,
    /// Whether to free the file's RAM behind the reader.
    release: bool,
    at: u64,
    released: u64,
}

pub fn open(path: &Path, release: bool) -> io::Result<Rom> {
    let release = release && path.metadata()?.is_file();
    Ok(Rom {
        file: OpenOptions::new().read(true).write(release).open(path)?,
        release,
        at: 0,
        released: 0,
    })
}

impl Read for Rom {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.at += n as u64;
        let len = self.at - self.released;
        if self.release && len >= STEP {
            let hole = FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE;
            match fallocate(&self.file, hole, self.released, len) {
                Ok(()) => self.released = self.at,
                Err(e) => {
                    log::info!("the file keeps its RAM: {e}");
                    self.release = false;
                }
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_file_and_frees_what_was_read() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let data: Vec<u8> = (0..(5 * STEP / 2)).map(|i| (i % 251) as u8 + 1).collect();
        for release in [false, true] {
            std::fs::write(file.path(), &data).unwrap();
            let mut read = Vec::new();
            open(file.path(), release)
                .unwrap()
                .read_to_end(&mut read)
                .unwrap();
            assert!(read == data);
            let left = std::fs::read(file.path()).unwrap();
            assert_eq!(left.len(), data.len());
            assert_eq!(left == data, !release);
        }
    }
}
